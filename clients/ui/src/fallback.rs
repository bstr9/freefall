//! Push to talk's last speech path on the desktop app, ported from the macOS
//! app's `OnDeviceSpeech.swift`: when the brain's configured speech-to-text
//! and every downloaded local model failed, its `audio` error carries
//! `speech_fallback`, and the app transcribes its own copy of the recording
//! on this computer.
//!
//! Windows has the Speech Recognition engine (System.Speech, the same SAPI
//! recognizer Windows ships) run through PowerShell's built-in
//! `System.Speech` assembly on a temporary WAV file; Linux has no built-in
//! speech recognizer, so this returns a plain error saying to pick a local
//! or hosted speech model. Nothing here ever sends audio anywhere.

/// The most audio kept for the fallback: the brain's cap (120 s at 24 kHz
/// PCM16).
pub const MAX_BYTES: usize = 120 * 24_000 * 2;

/// The notice said once per session the first time the fallback is used.
pub const NOTICE: &str = "Using this computer's speech recognition until your speech setting works (Settings > Voice).";

/// The pcm16 24 kHz mono recording as a WAV file (44-byte header).
pub fn wav(pcm: &[u8]) -> Vec<u8> {
    let data_len = pcm.len() as u32;
    let mut out = Vec::with_capacity(44 + pcm.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&24_000u32.to_le_bytes());
    out.extend_from_slice(&48_000u32.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.extend_from_slice(pcm);
    out
}

/// Transcribe a push-to-talk recording (PCM16 24 kHz mono) on this computer.
/// `language`: the Settings speech language ("" = the system default).
pub fn transcribe(pcm: &[u8], language: &str) -> Result<String, String> {
    if pcm.is_empty() || pcm.len() > MAX_BYTES {
        return Err("No audio to transcribe.".into());
    }
    #[cfg(windows)]
    {
        let text = win::transcribe(pcm, language)?;
        let text = text.trim().to_string();
        if text.is_empty() {
            Err("Nothing was heard.".into())
        } else {
            Ok(text)
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (pcm, language);
        Err("This computer has no built-in speech recognition. Download a local speech model or pick a hosted speech model in Settings > Voice.".into())
    }
}

#[cfg(windows)]
mod win {
    use std::process::Command;

    /// The language code is safe to put in the script only as a bare
    /// [a-z]{2,3} code; anything else falls back to the system locale.
    fn safe_lang(language: &str) -> Option<String> {
        let l = language.trim().to_ascii_lowercase();
        if (2..=3).contains(&l.len()) && l.bytes().all(|b| b.is_ascii_lowercase()) {
            Some(l)
        } else {
            None
        }
    }

    pub fn transcribe(pcm: &[u8], language: &str) -> Result<String, String> {
        let dir = std::env::temp_dir();
        let wav_path = dir.join(format!(
            "freefall-talk-{}-{}.wav",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::write(&wav_path, super::wav(pcm)).map_err(|e| format!("cannot write the recording: {e}"))?;
        let wav_arg = wav_path.display().to_string().replace('\'', "''");
        let engine = match safe_lang(language) {
            Some(l) => format!(
                "New-Object System.Speech.Recognition.SpeechRecognitionEngine([System.Globalization.CultureInfo]::GetCultureInfo('{l}'))"
            ),
            None => "New-Object System.Speech.Recognition.SpeechRecognitionEngine".to_string(),
        };
        let script = format!(
            "$ErrorActionPreference='Stop'; \
             [Console]::OutputEncoding=[System.Text.UTF8Encoding]::new($false); \
             try {{ Add-Type -AssemblyName System.Speech; \
               $r = try {{ {engine} }} catch {{ New-Object System.Speech.Recognition.SpeechRecognitionEngine }}; \
               $r.LoadGrammar((New-Object System.Speech.Recognition.DictationGrammar)); \
               $r.SetInputToWaveFile('{wav_arg}'); \
               $res = $r.Recognize(); \
               if ($res) {{ [Console]::Out.Write($res.Text) }}; \
               $r.Dispose() \
             }} catch {{ [Console]::Error.Write($_.Exception.Message); exit 1 }}"
        );
        let out = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .output();
        let _ = std::fs::remove_file(&wav_path);
        let out = out.map_err(|e| format!("this computer's speech recognition did not start: {e}"))?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(if err.is_empty() {
                "This computer's speech recognition failed. Pick a speech model in Settings > Voice.".into()
            } else {
                format!("This computer's speech recognition failed: {err}")
            });
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wav_header_describes_the_recording() {
        let pcm = vec![0x10u8; 960 * 2]; // 40 ms at 24 kHz mono PCM16
        let w = wav(&pcm);
        assert_eq!(w.len(), 44 + pcm.len());
        assert_eq!(&w[..4], b"RIFF");
        assert_eq!(&w[8..12], b"WAVE");
        assert_eq!(&w[12..16], b"fmt ");
        assert_eq!(u16::from_le_bytes([w[20], w[21]]), 1, "PCM");
        assert_eq!(u16::from_le_bytes([w[22], w[23]]), 1, "mono");
        assert_eq!(u32::from_le_bytes([w[24], w[25], w[26], w[27]]), 24_000);
        assert_eq!(u32::from_le_bytes([w[28], w[29], w[30], w[31]]), 48_000);
        assert_eq!(u16::from_le_bytes([w[34], w[35]]), 16);
        assert_eq!(&w[36..40], b"data");
        assert_eq!(u32::from_le_bytes([w[40], w[41], w[42], w[43]]) as usize, pcm.len());
    }

    #[test]
    fn no_audio_or_too_much_audio_is_refused_before_anything_starts() {
        assert!(transcribe(&[], "").is_err());
        assert!(transcribe(&vec![0u8; MAX_BYTES + 2], "").is_err());
        const { assert!(MAX_BYTES == 120 * 24_000 * 2) };
        assert!(!NOTICE.is_empty());
    }
}
