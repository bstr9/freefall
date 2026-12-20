//! Push-to-talk audio: microphone samples of any rate, channel count and
//! format, converted to the brain's PCM16 24 kHz mono little-endian chunks
//! (40 ms, 960 samples). Pure and clock-free, so the conversion, chunking and
//! level are unit-tested on any OS; the platform microphone modules
//! (`clients/ui`) feed it.

/// Target rate of the brain's `audio_in` media frames.
pub const TARGET_RATE: u32 = 24_000;
/// Samples per chunk at `TARGET_RATE` (40 ms).
pub const CHUNK_SAMPLES: usize = 960;

/// Downmix interleaved samples to mono and resample to 24 kHz with linear
/// interpolation, keeping the fractional position across pushes so chunks
/// join without clicks.
#[derive(Debug, Clone)]
pub struct Converter {
    rate: u32,
    channels: usize,
    /// Next output position in source samples, relative to the start of the
    /// next pushed block.
    rel: f64,
    /// The last source sample of the previous block (index -1).
    prev: f32,
    started: bool,
    /// Mono samples at the source rate not yet pushed.
    buf: Vec<f32>,
}

impl Converter {
    pub fn new(rate: u32, channels: usize) -> Converter {
        Converter {
            rate: rate.max(1),
            channels: channels.max(1),
            rel: 0.0,
            prev: 0.0,
            started: false,
            buf: Vec::new(),
        }
    }

    pub fn rate(&self) -> u32 {
        self.rate
    }

    /// Push interleaved samples (already scaled to -1..1), returning 24 kHz
    /// mono samples.
    pub fn push_f32(&mut self, interleaved: &[f32]) -> Vec<f32> {
        let ch = self.channels;
        self.buf.clear();
        self.buf.reserve(interleaved.len() / ch);
        for frame in interleaved.chunks_exact(ch) {
            let sum: f32 = frame.iter().sum();
            self.buf.push(sum / ch as f32);
        }
        self.resample()
    }

    fn resample(&mut self) -> Vec<f32> {
        let len = self.buf.len();
        if len == 0 {
            return Vec::new();
        }
        if !self.started {
            self.prev = self.buf[0];
            self.rel = 0.0;
            self.started = true;
        }
        let step = self.rate as f64 / TARGET_RATE as f64;
        let mut out = Vec::new();
        while self.rel < len as f64 {
            let i = self.rel.floor() as usize;
            let frac = (self.rel - i as f64) as f32;
            let a = if i == 0 { self.prev } else { self.buf[i - 1] };
            let b = self.buf[i.min(len - 1)];
            out.push(a + (b - a) * frac);
            self.rel += step;
        }
        self.prev = self.buf[len - 1];
        self.rel -= len as f64;
        if self.rel < 0.0 {
            self.rel = 0.0;
        }
        out
    }
}

/// Chunk 24 kHz mono samples into 40 ms PCM16 little-endian frames.
#[derive(Debug, Clone, Default)]
pub struct Chunker {
    pending: Vec<i16>,
}

impl Chunker {
    pub fn new() -> Chunker {
        Chunker { pending: Vec::new() }
    }

    pub fn push(&mut self, samples: &[f32]) -> Vec<Vec<u8>> {
        for &s in samples {
            self.pending.push((s.clamp(-1.0, 1.0) * 32767.0).round() as i16);
        }
        let mut out = Vec::new();
        while self.pending.len() >= CHUNK_SAMPLES {
            let chunk: Vec<i16> = self.pending.drain(..CHUNK_SAMPLES).collect();
            out.push(pcm16_le(&chunk));
        }
        out
    }

    /// The remaining samples (the last, shorter chunk) on release.
    pub fn flush(&mut self) -> Option<Vec<u8>> {
        if self.pending.is_empty() {
            return None;
        }
        let chunk = std::mem::take(&mut self.pending);
        Some(pcm16_le(&chunk))
    }
}

pub fn pcm16_le(samples: &[i16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len() * 2);
    for &v in samples {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

/// RMS level 0...1 (dBFS -50...0 mapped linearly), drives the listening rings.
pub fn level(samples: &[i16]) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum: f64 = samples
        .iter()
        .map(|&v| {
            let f = v as f64 / 32768.0;
            f * f
        })
        .sum();
    let r = (sum / samples.len() as f64).sqrt();
    if r <= 0.0 {
        return 0.0;
    }
    let db = 20.0 * r.log10();
    ((db + 50.0) / 50.0).clamp(0.0, 1.0)
}

/// RMS level 0...1 of a PCM16 little-endian chunk (for the mic rings).
pub fn level_pcm16_le(pcm: &[u8]) -> f64 {
    let samples: Vec<i16> = pcm.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
    level(&samples)
}

/// The whole pipeline for one microphone format: interleaved samples in ->
/// PCM16 chunks ready for `audio_in` media frames.
#[derive(Debug, Clone)]
pub struct Capture {
    converter: Converter,
    chunker: Chunker,
    pub last_level: f64,
}

impl Capture {
    pub fn new(rate: u32, channels: usize) -> Capture {
        Capture {
            converter: Converter::new(rate, channels),
            chunker: Chunker::new(),
            last_level: 0.0,
        }
    }

    pub fn push_f32(&mut self, interleaved: &[f32]) -> Vec<Vec<u8>> {
        let mono = self.converter.push_f32(interleaved);
        let chunks = self.chunker.push(&mono);
        if !mono.is_empty() {
            let samples: Vec<i16> = mono
                .iter()
                .map(|s| (s.clamp(-1.0, 1.0) * 32767.0).round() as i16)
                .collect();
            self.last_level = level(&samples);
        }
        chunks
    }

    /// Convert a chunk of `i16` samples (any channel count): test and Windows
    /// PCM path.
    pub fn push_i16(&mut self, interleaved: &[i16]) -> Vec<Vec<u8>> {
        let f: Vec<f32> = interleaved.iter().map(|&v| v as f32 / 32768.0).collect();
        self.push_f32(&f)
    }

    pub fn flush(&mut self) -> Option<Vec<u8>> {
        self.chunker.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chunk_is_forty_milliseconds_of_24khz_mono_pcm16() {
        let mut cap = Capture::new(24_000, 1);
        let sine: Vec<f32> = (0..24_000).map(|i| (i as f32 * 0.05).sin() * 0.5).collect();
        let chunks = cap.push_f32(&sine);
        assert_eq!(chunks.len(), 25, "one second = 25 chunks of 40 ms");
        assert!(chunks.iter().all(|c| c.len() == CHUNK_SAMPLES * 2));
        assert_eq!(cap.push_f32(&sine[..960]).len(), 1);
        assert!(cap.last_level > 0.0);
    }

    #[test]
    fn stereo_is_downmixed_and_48k_is_resampled_to_24k() {
        // Stereo 48 kHz: left 1.0, right -1.0 -> mono 0.0.
        let mut cap = Capture::new(48_000, 2);
        let inter: Vec<f32> = (0..48_000).flat_map(|_| [1.0f32, -1.0]).collect();
        let chunks = cap.push_f32(&inter);
        // 48 kHz -> 24 kHz: 48000 frames become 24000 samples = 25 chunks.
        assert_eq!(chunks.len(), 25);
        assert!(chunks.iter().all(|c| c.len() == CHUNK_SAMPLES * 2));
        assert!(chunks.iter().all(|c| c.iter().all(|&b| b == 0)), "left + right cancel");
        // Left only: a constant level.
        let mut cap = Capture::new(48_000, 2);
        let inter: Vec<f32> = (0..4800).flat_map(|_| [0.5f32, 0.5]).collect();
        let chunks = cap.push_f32(&inter);
        assert_eq!(chunks.len(), 2, "4800 frames -> 2400 samples = 2.5 chunks");
        let tail = cap.flush().expect("the remaining half chunk");
        assert_eq!(tail.len(), 480 * 2);
        assert_eq!(i16::from_le_bytes([chunks[0][0], chunks[0][1]]), 16384);
    }

    #[test]
    fn level_maps_dbfs_and_handles_silence() {
        assert_eq!(level(&[]), 0.0);
        assert_eq!(level(&[0; 100]), 0.0);
        let full = level(&[32767; 100]);
        assert!((full - 1.0).abs() < 0.01, "{full}");
        let quiet = level(&[200; 100]);
        assert!(quiet > 0.05 && quiet < 0.5, "{quiet}");
    }

    #[test]
    fn conversion_keeps_a_continuous_tone_across_pushes() {
        // 16 kHz input: pushing 160 samples at a time (10 ms) gives 240 at 24 kHz.
        let mut c = Converter::new(16_000, 1);
        let mut out = 0usize;
        for block in 0..10 {
            let input: Vec<f32> = (0..160).map(|i| ((block * 160 + i) as f32 * 0.1).sin()).collect();
            out += c.push_f32(&input).len();
        }
        // 1600 input samples -> 2400 output samples (within a sample).
        assert!((out as i64 - 2400).abs() <= 2, "{out}");
    }
}
