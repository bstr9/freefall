//! Spoken replies: text-to-speech for `say` lines and playback of the Live
//! agent's `voice_out` PCM16 frames.
//!
//! Windows speaks through SAPI (`ISpVoice`, with the chosen voice and rate)
//! and plays PCM through winmm (`waveOut`), both on their own threads. Linux
//! speaks through `spd-say` (speech-dispatcher) and plays PCM through `aplay`,
//! started at run time; a machine without them stays silent without failing.
//! The optional OpenAI cloud voice sends the line to OpenAI's speech API with
//! the user's OpenAI key and plays the PCM16 24 kHz mono it returns; without
//! a key, or when it fails, the on-device voice speaks.
//!
//! HTTP goes through `crate::http` (WinHTTP on Windows, `curl` elsewhere), so
//! the key never appears in arguments, logs or files.

use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

/// What the user picked in Settings > Voice (ported from the macOS app's
/// `SpeechSettings`): on-device voice by default, or the OpenAI cloud voice
/// when enabled with a key (falls back to the system voice without one),
/// the voice (system id/name or OpenAI voice name) and the rate (0..1,
/// 0.5 normal).
#[derive(Debug, Clone, PartialEq)]
pub struct SpeechSettings {
    pub enabled: bool,
    pub engine: SpeechEngine,
    pub voice: Option<String>,
    pub rate: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpeechEngine {
    System,
    OpenAi,
}

impl Default for SpeechSettings {
    fn default() -> Self {
        SpeechSettings {
            enabled: false,
            engine: SpeechEngine::System,
            voice: None,
            rate: 0.5,
        }
    }
}

enum SpeechCmd {
    Speak(String),
    Stop,
    #[allow(dead_code)] // sent by Drop; the threads also exit when the channel closes
    Quit,
}

/// The state shared with the speech threads: the current settings and the
/// OpenAI key (in memory only).
struct Cloud {
    settings: SpeechSettings,
    key: Option<String>,
}

/// A spoken-replies engine. Cheap to hold; `speak` queues text in order,
/// `stop` silences it at once (Esc, Stop, before a new push to talk).
pub struct Speech {
    tx: Option<Sender<SpeechCmd>>,
    cloud: Arc<Mutex<Cloud>>,
    player: Arc<PcmPlayer>,
}

impl Default for Speech {
    fn default() -> Self {
        Speech::new()
    }
}

impl Speech {
    pub fn new() -> Speech {
        Speech::with(
            SpeechSettings::default(),
            None,
            Arc::new(crate::speech::PcmPlayer::new()),
        )
    }

    /// A speech engine for the given settings; `player` plays the cloud
    /// voice's PCM16 24 kHz mono chunks (the same player Live uses).
    pub fn with(settings: SpeechSettings, openai_key: Option<String>, player: Arc<PcmPlayer>) -> Speech {
        let cloud = Arc::new(Mutex::new(Cloud {
            settings,
            key: openai_key.filter(|k| !k.trim().is_empty()),
        }));
        #[cfg(windows)]
        let tx = win::start_speech(cloud.clone());
        #[cfg(target_os = "linux")]
        let tx = linux::start_speech(cloud.clone());
        #[cfg(not(any(windows, target_os = "linux")))]
        let tx = {
            let _ = &cloud;
            None
        };
        Speech { tx, cloud, player }
    }

    /// Apply new settings and key to the running engine (the macOS app's
    /// `setSpeech`); stops anything speaking when the voice changes.
    pub fn configure(&self, settings: SpeechSettings, openai_key: Option<String>) {
        let mut c = self.cloud.lock().unwrap_or_else(|e| e.into_inner());
        let changed = c.settings != settings || c.key.as_deref() != openai_key.as_deref();
        c.settings = settings;
        c.key = openai_key.filter(|k| !k.trim().is_empty());
        drop(c);
        if changed {
            self.stop();
        }
    }

    /// Whether a line would be spoken by the cloud engine right now.
    pub fn cloud_active(&self) -> bool {
        let c = self.cloud.lock().unwrap_or_else(|e| e.into_inner());
        c.settings.enabled && c.settings.engine == SpeechEngine::OpenAi && c.key.is_some()
    }

    pub fn speak(&self, text: &str) {
        if text.trim().is_empty() {
            return;
        }
        if self.cloud_active() {
            let cloud = self.cloud.clone();
            let player = self.player.clone();
            let local = self.tx.clone();
            let text = text.to_string();
            std::thread::Builder::new()
                .name("freefall-cloud-tts".into())
                .spawn(move || {
                    let (settings, key) = {
                        let c = cloud.lock().unwrap_or_else(|e| e.into_inner());
                        (c.settings.clone(), c.key.clone().unwrap_or_default())
                    };
                    if cloud_speak(&settings, &key, &text, &player).is_err() {
                        // Fall back to the voice on this computer (the macOS
                        // app does the same without a key or when OpenAI fails).
                        if let Some(tx) = &local {
                            let _ = tx.send(SpeechCmd::Speak(text));
                        }
                    }
                })
                .ok();
            return;
        }
        if let Some(tx) = &self.tx {
            let _ = tx.send(SpeechCmd::Speak(text.to_string()));
        }
    }

    pub fn stop(&self) {
        self.player.stop();
        if let Some(tx) = &self.tx {
            let _ = tx.send(SpeechCmd::Stop);
        }
    }

    /// Installed voices for the Settings picker: (id, "Name (language)").
    pub fn voices() -> Vec<(String, String)> {
        #[cfg(windows)]
        {
            win::voices()
        }
        #[cfg(target_os = "linux")]
        {
            linux::voices()
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            Vec::new()
        }
    }
}

/// One line through OpenAI's speech API: PCM16 24 kHz mono, played in 40 ms
/// chunks. The key travels only in the Authorization header.
fn cloud_speak(settings: &SpeechSettings, key: &str, line: &str, player: &PcmPlayer) -> Result<(), String> {
    let speed = 2f64.powf((settings.rate.clamp(0.0, 1.0) - 0.5) * 2.0);
    let speed = (speed * 100.0).round() / 100.0;
    let voice = settings
        .voice
        .as_deref()
        .filter(|v| crate::ui_state::CLOUD_VOICES.contains(v))
        .unwrap_or("alloy");
    let body = serde_json::json!({
        "model": crate::ui_state::CLOUD_TTS_MODEL,
        "input": line.chars().take(4000).collect::<String>(),
        "voice": voice,
        "response_format": "pcm",
        "speed": speed,
    })
    .to_string();
    let headers = vec![
        ("Authorization".to_string(), format!("Bearer {key}")),
        ("Content-Type".to_string(), "application/json".to_string()),
    ];
    let res = crate::http::post("https://api.openai.com/v1/audio/speech", &headers, body.as_bytes());
    if !res.ok() {
        return Err(format!(
            "cloud voice: {}",
            res.status.map(|s| s.to_string()).unwrap_or_else(|| "no answer".into())
        ));
    }
    for chunk in res.body.chunks(1920) {
        player.play(chunk.to_vec());
    }
    Ok(())
}

/// Plays PCM16 24 kHz mono frames as they arrive (the Live agent's voice and
/// the cloud spoken replies).
pub struct PcmPlayer {
    tx: Option<Sender<PcmCmd>>,
}

enum PcmCmd {
    Play(Vec<u8>),
    Stop,
    Quit,
}

impl PcmPlayer {
    pub fn new() -> PcmPlayer {
        #[cfg(windows)]
        {
            PcmPlayer { tx: win::start_pcm() }
        }
        #[cfg(target_os = "linux")]
        {
            PcmPlayer { tx: linux::start_pcm() }
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            PcmPlayer { tx: None }
        }
    }
    pub fn play(&self, pcm: Vec<u8>) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(PcmCmd::Play(pcm));
        }
    }
    pub fn stop(&self) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(PcmCmd::Stop);
        }
    }
}

impl Default for PcmPlayer {
    fn default() -> Self {
        PcmPlayer::new()
    }
}

impl Drop for PcmPlayer {
    fn drop(&mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(PcmCmd::Quit);
        }
    }
}

// ------------------------------------------------------------------ Windows

#[cfg(windows)]
mod win {
    use std::sync::Arc;
    use std::sync::Mutex;

    use super::{Cloud, PcmCmd, SpeechCmd};

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn start_speech(cloud: Arc<Mutex<Cloud>>) -> Option<std::sync::mpsc::Sender<SpeechCmd>> {
        let (tx, rx) = std::sync::mpsc::channel::<SpeechCmd>();
        std::thread::Builder::new()
            .name("freefall-tts".into())
            .spawn(move || speech_thread(rx, cloud))
            .ok()?;
        Some(tx)
    }

    /// Installed SAPI voices: (id, "Name (Language)").
    pub fn voices() -> Vec<(String, String)> {
        use windows::Win32::Media::Speech::{
            IEnumSpObjectTokens, ISpDataKey, ISpObjectToken, ISpObjectTokenCategory, SPCAT_VOICES,
            SpObjectTokenCategory,
        };
        use windows::Win32::System::Com::{
            CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
        };
        use windows::core::PCWSTR;
        // SAFETY: COM is initialised on this call and balanced before return;
        // every COM object and returned string is released here.
        unsafe {
            let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            let initialized = hr.is_ok();
            let mut out = Vec::new();
            if let Ok(cat) = CoCreateInstance::<_, ISpObjectTokenCategory>(&SpObjectTokenCategory, None, CLSCTX_ALL)
                && cat.SetId(SPCAT_VOICES, false).is_ok()
                && let Ok(enum_) = cat.EnumTokens(PCWSTR::null(), PCWSTR::null())
            {
                let _ = std::mem::size_of::<IEnumSpObjectTokens>();
                let take = |pw: windows::core::PWSTR| -> String {
                    let s = pw.to_string().unwrap_or_default();
                    CoTaskMemFree(Some(pw.0 as *const core::ffi::c_void));
                    s
                };
                // On this system the token's own "Name" and "Language" values
                // are empty: SAPI stores them under the token's Attributes
                // subkey. Try both.
                let value = |token: &ISpObjectToken, key: &str| -> String {
                    let w = wide(key);
                    let direct = token
                        .GetStringValue(PCWSTR(w.as_ptr()))
                        .ok()
                        .map(take)
                        .unwrap_or_default();
                    if !direct.is_empty() {
                        return direct;
                    }
                    let attrs = wide("Attributes");
                    let Ok(sub): Result<ISpDataKey, _> = token.OpenKey(PCWSTR(attrs.as_ptr())) else {
                        return String::new();
                    };
                    sub.GetStringValue(PCWSTR(w.as_ptr()))
                        .ok()
                        .map(take)
                        .unwrap_or_default()
                };
                let mut n = 0u32;
                let _ = enum_.GetCount(&mut n);
                for i in 0..n {
                    let Ok(token) = enum_.Item(i) else { continue };
                    let id = token.GetId().ok().map(take).unwrap_or_default();
                    let name = value(&token, "Name");
                    let lang = value(&token, "Language");
                    if !id.is_empty() && !name.is_empty() {
                        let label = if lang.is_empty() {
                            name
                        } else {
                            format!("{name} ({})", language_name(&lang))
                        };
                        out.push((id, label));
                    }
                }
            }
            if initialized {
                CoUninitialize();
            }
            let _ = std::mem::size_of::<ISpObjectToken>();
            out
        }
    }

    /// SAPI's Language attribute is a hex LCID ("409" = en-US, "804" =
    /// zh-CN). Show the culture name when known, else the raw value.
    fn language_name(raw: &str) -> String {
        let lcid = u32::from_str_radix(raw.trim(), 16).unwrap_or(0);
        let name = match lcid {
            0x0409 => "en-US",
            0x0809 => "en-GB",
            0x0407 => "de-DE",
            0x040c => "fr-FR",
            0x040a => "es-ES",
            0x0410 => "it-IT",
            0x0411 => "ja-JP",
            0x0412 => "ko-KR",
            0x0804 => "zh-CN",
            0x0404 => "zh-TW",
            0x0419 => "ru-RU",
            0x0416 => "pt-BR",
            _ => return raw.trim().to_string(),
        };
        name.to_string()
    }

    fn speech_thread(rx: std::sync::mpsc::Receiver<SpeechCmd>, cloud: Arc<Mutex<Cloud>>) {
        use windows::Win32::Media::Speech::{
            ISpObjectToken, SPF_ASYNC, SPF_IS_NOT_XML, SPF_PURGEBEFORESPEAK, SpObjectToken, SpVoice,
        };
        use windows::Win32::System::Com::{
            CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
        };
        use windows::core::PCWSTR;

        // SAFETY: this thread owns its COM apartment and creation.
        unsafe {
            let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            let voice: Option<windows::Win32::Media::Speech::ISpVoice> =
                CoCreateInstance(&SpVoice, None, CLSCTX_ALL).ok();
            let Some(voice) = voice else {
                // No SAPI voice on this system: drain commands and stay silent.
                while let Ok(cmd) = rx.recv() {
                    if matches!(cmd, SpeechCmd::Quit) {
                        break;
                    }
                }
                if hr.is_ok() {
                    CoUninitialize();
                }
                return;
            };
            while let Ok(cmd) = rx.recv() {
                match cmd {
                    SpeechCmd::Speak(text) => {
                        // Apply the current voice and rate (0..1 -> SAPI -10..10).
                        let (voice_id, rate) = {
                            let c = cloud.lock().unwrap_or_else(|e| e.into_inner());
                            (c.settings.voice.clone(), c.settings.rate)
                        };
                        if let Some(id) = voice_id {
                            let wide_id = wide(&id);
                            if let Ok(token) = CoCreateInstance::<_, ISpObjectToken>(&SpObjectToken, None, CLSCTX_ALL)
                                && token.SetId(None, PCWSTR(wide_id.as_ptr()), false).is_ok()
                            {
                                let _ = voice.SetVoice(&token);
                            }
                        }
                        let _ = voice.SetRate(crate::ui_state::sapi_rate(rate));
                        let wide_text = wide(&text);
                        // Purge queued speech, then speak asynchronously; not XML
                        // so characters like `<` in the answer are read as text.
                        let _ = voice.Speak(
                            PCWSTR(wide_text.as_ptr()),
                            (SPF_ASYNC.0 | SPF_IS_NOT_XML.0 | SPF_PURGEBEFORESPEAK.0) as u32,
                            None,
                        );
                    }
                    SpeechCmd::Stop => {
                        // An empty purge-only Speak stops the current utterance.
                        let empty = [0u16];
                        let _ = voice.Speak(PCWSTR(empty.as_ptr()), SPF_PURGEBEFORESPEAK.0 as u32, None);
                    }
                    SpeechCmd::Quit => break,
                }
            }
            if hr.is_ok() {
                CoUninitialize();
            }
        }
    }

    pub fn start_pcm() -> Option<std::sync::mpsc::Sender<PcmCmd>> {
        let (tx, rx) = std::sync::mpsc::channel::<PcmCmd>();
        std::thread::Builder::new()
            .name("freefall-voice".into())
            .spawn(move || pcm_thread(rx))
            .ok()?;
        Some(tx)
    }

    fn pcm_thread(rx: std::sync::mpsc::Receiver<PcmCmd>) {
        use windows::Win32::Media::Audio::{
            CALLBACK_NULL, HWAVEOUT, MIDI_WAVE_OPEN_TYPE, WAVE_FORMAT_PCM, WAVE_MAPPER, WAVEFORMATEX, WAVEHDR,
            WHDR_DONE, waveOutClose, waveOutOpen, waveOutPrepareHeader, waveOutReset, waveOutUnprepareHeader,
            waveOutWrite,
        };
        use windows::core::PSTR;

        let fmt = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: 1,
            nSamplesPerSec: 24_000,
            nAvgBytesPerSec: 48_000,
            nBlockAlign: 2,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        let mut handle = HWAVEOUT::default();
        // SAFETY: opening the default wave output device with a valid format.
        let open = unsafe {
            waveOutOpen(
                Some(&mut handle),
                WAVE_MAPPER,
                &fmt,
                None,
                None,
                MIDI_WAVE_OPEN_TYPE(CALLBACK_NULL.0),
            )
        };
        if open != 0 {
            // No output device: drop frames.
            while let Ok(cmd) = rx.recv() {
                if matches!(cmd, PcmCmd::Quit) {
                    break;
                }
            }
            return;
        }
        let mut pending: Option<Vec<u8>> = None;
        let mut quit = false;
        while !quit {
            let Some(mut data) = pending.take() else {
                match rx.recv() {
                    Ok(PcmCmd::Play(pcm)) => {
                        if !pcm.is_empty() {
                            pending = Some(pcm);
                        }
                        continue;
                    }
                    Ok(PcmCmd::Stop) => {
                        // SAFETY: reset the device opened above.
                        unsafe {
                            let _ = waveOutReset(handle);
                        }
                        continue;
                    }
                    Ok(PcmCmd::Quit) | Err(_) => break,
                }
            };
            let mut hdr = WAVEHDR {
                lpData: PSTR(data.as_mut_ptr()),
                dwBufferLength: data.len() as u32,
                ..Default::default()
            };
            // SAFETY: `data` outlives `hdr`; we wait for DONE or a reset
            // before unpreparing and dropping it.
            unsafe {
                if waveOutPrepareHeader(handle, &mut hdr, std::mem::size_of::<WAVEHDR>() as u32) != 0 {
                    continue;
                }
                let _ = waveOutWrite(handle, &mut hdr, std::mem::size_of::<WAVEHDR>() as u32);
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
                while hdr.dwFlags & WHDR_DONE == 0 && std::time::Instant::now() < deadline {
                    match rx.try_recv() {
                        Ok(PcmCmd::Stop) => {
                            let _ = waveOutReset(handle);
                            break;
                        }
                        Ok(PcmCmd::Quit) => {
                            let _ = waveOutReset(handle);
                            quit = true;
                            break;
                        }
                        Ok(PcmCmd::Play(next)) => {
                            // A newer frame preempts the old one (interrupt / barge-in).
                            let _ = waveOutReset(handle);
                            if !next.is_empty() {
                                pending = Some(next);
                            }
                            break;
                        }
                        Err(_) => {}
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                let _ = waveOutUnprepareHeader(handle, &mut hdr, std::mem::size_of::<WAVEHDR>() as u32);
            }
        }
        // SAFETY: closing the handle opened above.
        unsafe {
            let _ = waveOutClose(handle);
        }
    }
}

// ------------------------------------------------------------------ Linux

#[cfg(target_os = "linux")]
mod linux {
    use std::io::Write;
    use std::process::{Child, Command, Stdio};
    use std::sync::mpsc::Sender;
    use std::sync::{Arc, Mutex};

    use super::{Cloud, PcmCmd, SpeechCmd};

    /// Installed speech-dispatcher voices: (name, "Name (language)").
    pub fn voices() -> Vec<(String, String)> {
        let Ok(out) = Command::new("spd-say").arg("-L").output() else {
            return Vec::new();
        };
        let text = String::from_utf8_lossy(&out.stdout);
        let mut voices: Vec<(String, String)> = Vec::new();
        for line in text.lines().skip(1) {
            // Lines look like "          English (America)+Alex        en-US   Alex";
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() < 3 {
                continue;
            }
            let lang = cols[cols.len() - 2];
            let variant = cols[cols.len() - 1];
            let display = cols[..cols.len() - 2].join(" ");
            let (lang_part, name_part) = match display.rsplit_once('+') {
                Some((l, n)) => (l.to_string(), n.to_string()),
                None => (display.clone(), variant.to_string()),
            };
            let name = format!("{lang_part}+{name_part}");
            if voices.iter().any(|(n, _)| n == &name) {
                continue;
            }
            let label = format!("{name} ({lang})");
            voices.push((name, label));
        }
        voices.sort_by_key(|a| a.1.to_lowercase());
        voices
    }

    pub fn start_speech(cloud: Arc<Mutex<Cloud>>) -> Option<Sender<SpeechCmd>> {
        // Only if speech-dispatcher's client is present.
        if Command::new("spd-say")
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .is_err()
        {
            return None;
        }
        let (tx, rx) = std::sync::mpsc::channel::<SpeechCmd>();
        std::thread::Builder::new()
            .name("freefall-tts".into())
            .spawn(move || {
                while let Ok(cmd) = rx.recv() {
                    match cmd {
                        SpeechCmd::Speak(text) => {
                            let (voice, rate) = {
                                let c = cloud.lock().unwrap_or_else(|e| e.into_inner());
                                (c.settings.voice.clone(), c.settings.rate)
                            };
                            // One process per line, queued by speech-dispatcher;
                            // `--` keeps a line starting with '-' as text. The
                            // rate is -100..100 (0.5 normal) and the chosen voice
                            // is passed with -y (spd-say lists them with -L).
                            let mut cmd = Command::new("spd-say");
                            cmd.args(["-N", "freefall", "-r", &crate::ui_state::spd_rate(rate).to_string()]);
                            if let Some(v) = voice.filter(|v| !v.is_empty()) {
                                cmd.args(["-y", &v]);
                            }
                            cmd.arg("--").arg(&text);
                            let _ = cmd
                                .stdin(Stdio::null())
                                .stdout(Stdio::null())
                                .stderr(Stdio::null())
                                .status();
                        }
                        SpeechCmd::Stop => {
                            let _ = Command::new("spd-say")
                                .args(["-S"])
                                .stdin(Stdio::null())
                                .stdout(Stdio::null())
                                .stderr(Stdio::null())
                                .status();
                        }
                        SpeechCmd::Quit => break,
                    }
                }
            })
            .ok()?;
        Some(tx)
    }

    pub fn start_pcm() -> Option<Sender<PcmCmd>> {
        let (tx, rx) = std::sync::mpsc::channel::<PcmCmd>();
        std::thread::Builder::new()
            .name("freefall-voice".into())
            .spawn(move || {
                let mut player: Option<Child> = None;
                while let Ok(cmd) = rx.recv() {
                    match cmd {
                        PcmCmd::Play(pcm) => {
                            if player.is_none() {
                                // aplay reads raw PCM16 at 24 kHz mono from stdin.
                                player = Command::new("aplay")
                                    .args(["-q", "-t", "raw", "-f", "S16_LE", "-r", "24000", "-c", "1"])
                                    .stdin(Stdio::piped())
                                    .stdout(Stdio::null())
                                    .stderr(Stdio::null())
                                    .spawn()
                                    .ok();
                            }
                            if let Some(child) = &mut player {
                                let ok = child
                                    .stdin
                                    .as_mut()
                                    .is_some_and(|stdin| stdin.write_all(&pcm).and_then(|_| stdin.flush()).is_ok());
                                if !ok {
                                    let _ = child.kill();
                                    let _ = child.wait();
                                    player = None;
                                }
                            }
                        }
                        PcmCmd::Stop | PcmCmd::Quit => {
                            if let Some(mut child) = player.take() {
                                drop(child.stdin.take());
                                let _ = child.kill();
                                let _ = child.wait();
                            }
                            if matches!(cmd, PcmCmd::Quit) {
                                break;
                            }
                        }
                    }
                }
                if let Some(mut child) = player.take() {
                    drop(child.stdin.take());
                    let _ = child.wait();
                }
            })
            .ok()?;
        Some(tx)
    }
}
