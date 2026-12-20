//! Spoken replies: text-to-speech for `say` lines and playback of the Live
//! agent's `voice_out` PCM16 frames.
//!
//! Windows speaks through SAPI (`ISpVoice`) and plays PCM through winmm
//! (`waveOut`), both on their own threads. Linux speaks through
//! `spd-say` (speech-dispatcher) and plays PCM through `aplay`, started at
//! run time; a machine without them stays silent without failing. Other
//! systems compile a silent stub.

use std::sync::mpsc::Sender;

enum SpeechCmd {
    Speak(String),
    Stop,
    Quit,
}

/// A spoken-replies engine. Cheap to hold; `speak` queues text in order,
/// `stop` silences it at once (Esc, Stop, before a new push to talk).
pub struct Speech {
    tx: Option<Sender<SpeechCmd>>,
}

impl Speech {
    pub fn new() -> Speech {
        #[cfg(windows)]
        {
            Speech {
                tx: win::start_speech(),
            }
        }
        #[cfg(target_os = "linux")]
        {
            Speech {
                tx: linux::start_speech(),
            }
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            Speech { tx: None }
        }
    }

    pub fn speak(&self, text: &str) {
        if !text.trim().is_empty()
            && let Some(tx) = &self.tx
        {
            let _ = tx.send(SpeechCmd::Speak(text.to_string()));
        }
    }

    pub fn stop(&self) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(SpeechCmd::Stop);
        }
    }
}

impl Default for Speech {
    fn default() -> Self {
        Speech::new()
    }
}

impl Drop for Speech {
    fn drop(&mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(SpeechCmd::Quit);
        }
    }
}

/// Plays PCM16 24 kHz mono frames as they arrive (the Live agent's voice).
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
    use std::sync::mpsc::Sender;

    use super::{PcmCmd, SpeechCmd};

    pub fn start_speech() -> Option<Sender<SpeechCmd>> {
        let (tx, rx) = std::sync::mpsc::channel::<SpeechCmd>();
        std::thread::Builder::new()
            .name("freefall-tts".into())
            .spawn(move || speech_thread(rx))
            .ok()?;
        Some(tx)
    }

    fn speech_thread(rx: std::sync::mpsc::Receiver<SpeechCmd>) {
        use windows::Win32::Media::Speech::{ISpVoice, SPF_ASYNC, SPF_IS_NOT_XML, SPF_PURGEBEFORESPEAK, SpVoice};
        use windows::Win32::System::Com::{
            CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
        };
        use windows::core::PCWSTR;

        // SAFETY: this thread owns its COM apartment and creation.
        unsafe {
            let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            let voice: Option<ISpVoice> = CoCreateInstance(&SpVoice, None, CLSCTX_ALL).ok();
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
                        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
                        // Purge queued speech, then speak asynchronously; not XML
                        // so characters like `<` in the answer are read as text.
                        let _ = voice.Speak(
                            PCWSTR(wide.as_ptr()),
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

    pub fn start_pcm() -> Option<Sender<PcmCmd>> {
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

    use super::{PcmCmd, SpeechCmd};

    pub fn start_speech() -> Option<Sender<SpeechCmd>> {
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
                            // One process per line, queued by speech-dispatcher;
                            // `--` keeps a line starting with '-' as text.
                            let _ = Command::new("spd-say")
                                .args(["-N", "freefall", "--", &text])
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
