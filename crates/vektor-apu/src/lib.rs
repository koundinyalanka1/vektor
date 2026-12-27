//! Deterministic mono/stereo PCM and Xbox ADPCM mixer. Guest voice tables and AC’97 output.
#![forbid(unsafe_code)]
pub mod aci;
mod adpcm;
mod dsp;
pub mod voice;

use std::ops::Range;
use vektor_common::{AUDIO_FRAMES, AUDIO_HZ};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Pcm8,
    Pcm16,
    /// Use 64 frames for a 64-frame descriptor. Select 65 to include the
    /// predictor plus all 64 deltas when inspecting complete IMA blocks.
    XboxAdpcm {
        frames_per_block: u8,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioError {
    Channels,
    SampleRate,
    BlockLength,
    StepIndex(u8),
    LoopPoints,
    Capacity,
}

pub struct Voice {
    samples: Box<[i16]>,
    channels: usize,
    rate: u32,
    phase: u64,
    gains: [u16; 2],
    repeat: Option<Range<usize>>,
}
impl Voice {
    /// Linear gains in unsigned Q1.15, 32768 = unity.
    pub fn pcm(mono: Box<[i16]>, rate: u32, gains: [u16; 2]) -> Option<Self> {
        Self::new(mono, 1, rate, gains).ok()
    }
    fn new(
        samples: Box<[i16]>,
        channels: usize,
        rate: u32,
        gains: [u16; 2],
    ) -> Result<Self, AudioError> {
        if !(1..=192000).contains(&rate) {
            return Err(AudioError::SampleRate);
        }
        if samples.is_empty() {
            return Err(AudioError::BlockLength);
        }
        if (samples.len() / channels) as u64 > (u64::MAX - 192000) / AUDIO_HZ as u64 {
            return Err(AudioError::Capacity);
        }
        Ok(Self {
            samples,
            channels,
            rate,
            phase: 0,
            gains,
            repeat: None,
        })
    }
    /// Decode a complete raw payload. PCM16 words and ADPCM headers are little-endian.
    pub fn from_bytes(
        bytes: &[u8],
        format: Format,
        channels: u8,
        rate: u32,
        gains: [u16; 2],
    ) -> Result<Self, AudioError> {
        if !(1..=2).contains(&channels) {
            return Err(AudioError::Channels);
        }
        let channels = usize::from(channels);
        let (block, frames) = match format {
            Format::Pcm8 => (channels, 1),
            Format::Pcm16 => (2 * channels, 1),
            Format::XboxAdpcm {
                frames_per_block: n @ (64 | 65),
            } => (36 * channels, n as usize),
            _ => return Err(AudioError::BlockLength),
        };
        if bytes.is_empty() || bytes.len() % block != 0 {
            return Err(AudioError::BlockLength);
        }
        let count = (bytes.len() / block)
            .checked_mul(frames * channels)
            .ok_or(AudioError::Capacity)?;
        let mut samples = Vec::new();
        samples
            .try_reserve_exact(count)
            .map_err(|_| AudioError::Capacity)?;
        match format {
            Format::Pcm8 => samples.extend(bytes.iter().map(|&x| (i16::from(x) - 128) << 8)),
            Format::Pcm16 => samples.extend(
                bytes
                    .chunks_exact(2)
                    .map(|s| i16::from_le_bytes([s[0], s[1]])),
            ),
            Format::XboxAdpcm { .. } => {
                samples.resize(count, 0);
                for (input, out) in bytes
                    .chunks_exact(block)
                    .zip(samples.chunks_exact_mut(frames * channels))
                {
                    adpcm::decode(input, channels, out)?;
                }
            }
        }
        Self::new(samples.into_boxed_slice(), channels, rate, gains)
    }
    /// Play the intro from sample zero, then loop this half-open frame range.
    pub fn with_loop(mut self, frames: Range<usize>) -> Result<Self, AudioError> {
        if frames.is_empty() || frames.end > self.len() {
            return Err(AudioError::LoopPoints);
        }
        self.phase = 0;
        self.repeat = Some(frames);
        Ok(self)
    }
    fn len(&self) -> usize {
        self.samples.len() / self.channels
    }
    fn active(&self) -> bool {
        self.phase / (AUDIO_HZ as u64) < self.len() as u64
    }
    fn next(&mut self) -> Option<[i64; 2]> {
        if !self.active() {
            return None;
        }
        let i = (self.phase / AUDIO_HZ as u64) as usize;
        let frac = (self.phase % AUDIO_HZ as u64) as i64;
        let mut next = (i + 1).min(self.len() - 1);
        self.phase += self.rate as u64;
        if let Some(range) = &self.repeat {
            if i + 1 == range.end {
                next = range.start;
            }
            let end = range.end as u64 * AUDIO_HZ as u64;
            if self.phase >= end {
                let start = range.start as u64 * AUDIO_HZ as u64;
                self.phase = start + (self.phase - end) % (end - start);
            }
        }
        Some(std::array::from_fn(|side| {
            let channel = side.min(self.channels - 1);
            let a = self.samples[i * self.channels + channel] as i64;
            let b = self.samples[next * self.channels + channel] as i64;
            let sample = a + (b - a) * frac / AUDIO_HZ as i64;
            sample * self.gains[side] as i64 / 32768
        }))
    }
}
#[derive(Default)]
pub struct Mixer {
    pub voices: Vec<Voice>,
}
impl Mixer {
    pub fn frame(&mut self, out: &mut [i16; AUDIO_FRAMES * 2]) {
        let mut mix = [[0i64; 2]; AUDIO_FRAMES];
        for v in &mut self.voices {
            for pair in &mut mix {
                let Some([l, r]) = v.next() else { break };
                pair[0] += l;
                pair[1] += r;
            }
        }
        self.voices.retain(Voice::active);
        for (s, v) in out.iter_mut().zip(mix.into_iter().flatten()) {
            *s = v.clamp(-32768, 32767) as i16;
        }
    }
}

impl vektor_common::snapshot::Snapshot for Mixer {
    fn encode(&self, out: &mut Vec<u8>) {
        (self.voices.len() as u32).encode(out);
        for v in &self.voices {
            (v.channels as u8).encode(out);
            v.rate.encode(out);
            v.gains.encode(out);
            v.phase.encode(out);
            v.repeat
                .as_ref()
                .map(|r| [r.start as u32, r.end as u32])
                .encode(out);
            (v.samples.len() as u32).encode(out);
            for sample in &v.samples {
                sample.encode(out);
            }
        }
    }
    fn decode(
        input: &mut vektor_common::snapshot::Decoder<'_>,
    ) -> vektor_common::snapshot::StateResult<Self> {
        use vektor_common::snapshot::StateError;
        let mut voices = Vec::new();
        for _ in 0..input.count(256)? {
            let channels = usize::from(input.read::<u8>()?);
            let rate = input.read()?;
            let gains = input.read()?;
            let phase = input.read()?;
            let repeat = input.read::<Option<[u32; 2]>>()?;
            let count = input.count(16 * 1024 * 1024)?;
            if !(1..=2).contains(&channels) || count % channels != 0 {
                return Err(StateError::Corrupt);
            }
            let samples = input
                .take(count * 2)?
                .chunks_exact(2)
                .map(|p| i16::from_le_bytes([p[0], p[1]]))
                .collect();
            let mut voice =
                Voice::new(samples, channels, rate, gains).map_err(|_| StateError::Corrupt)?;
            if let Some([a, b]) = repeat {
                voice = voice
                    .with_loop(a as usize..b as usize)
                    .map_err(|_| StateError::Corrupt)?;
            }
            voice.phase = phase;
            if !voice.active()
                || voice
                    .repeat
                    .as_ref()
                    .is_some_and(|r| phase >= r.end as u64 * AUDIO_HZ as u64)
            {
                return Err(StateError::Corrupt);
            }
            voices.push(voice);
        }
        Ok(Self { voices })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resample_mix_clip_and_retire() {
        let mut m = Mixer::default();
        for _ in 0..2 {
            m.voices
                .push(Voice::pcm(vec![0, 30000].into(), 24000, [32768, 0]).unwrap())
        }
        let mut out = [0; AUDIO_FRAMES * 2];
        m.frame(&mut out);
        assert_eq!(&out[..10], &[0, 0, 30000, 0, 32767, 0, 32767, 0, 0, 0]);
        assert!(m.voices.is_empty());
    }

    const UNITY: [u16; 2] = [32768, 32768];
    const ADPCM: Format = Format::XboxAdpcm {
        frames_per_block: 64,
    };
    #[test]
    fn pcm_byte_bias_stereo_order_and_gain() {
        let mut v =
            Voice::from_bytes(&[0, 128, 255, 64], Format::Pcm8, 2, 48000, [32768, 16384]).unwrap();
        assert_eq!(v.next(), Some([-32768, 0]));
        assert_eq!(v.next(), Some([32512, -8192]));
        assert_eq!(v.next(), None);
        let mut v =
            Voice::from_bytes(&[0x34, 0x12, 0xff, 0xff], Format::Pcm16, 2, 48000, UNITY).unwrap();
        assert_eq!(v.next(), Some([0x1234, -1]));
    }
    #[test]
    fn xbox_adpcm_channel_words_predictors_and_step_growth() {
        let mut data = [0; 72];
        data[0..2].copy_from_slice(&100i16.to_le_bytes());
        data[4..6].copy_from_slice(&(-100i16).to_le_bytes());
        data[8] = 0x77;
        data[12] = 0xff;
        // At index 16 a zero nibble adds +4 on both channels.
        let v = Voice::from_bytes(&data, ADPCM, 2, 48000, UNITY).unwrap();
        assert_eq!(v.len(), 64);
        assert_eq!(
            &v.samples[..8],
            &[100, -100, 111, -111, 141, -141, 145, -137]
        );
        let mut data = [0; 72];
        data[8] = 0x12;
        data[16] = 0x43;
        let v = Voice::from_bytes(&data, ADPCM, 2, 48000, UNITY).unwrap();
        assert_eq!(&v.samples[..6], &[0, 0, 3, 0, 4, 0]);
        assert_eq!(&v.samples[16..22], &[4, 0, 8, 0, 15, 0]);
    }
    #[test]
    fn adpcm_clamps_and_restarts_at_every_header() {
        let mut data = [0x77; 72];
        data[..4].copy_from_slice(&[0xfe, 0x7f, 88, 0]);
        data[36..].fill(0xff);
        data[36..40].copy_from_slice(&[1, 0x80, 88, 0]);
        for frames in [64, 65] {
            let v = Voice::from_bytes(
                &data,
                Format::XboxAdpcm {
                    frames_per_block: frames,
                },
                1,
                48000,
                UNITY,
            )
            .unwrap();
            let n = frames as usize;
            assert_eq!(v.len(), 2 * n);
            assert_eq!(&v.samples[..2], &[32766, 32767]);
            assert_eq!(&v.samples[n - 1..n + 2], &[32767, -32767, -32768]);
            assert_eq!(v.samples[n * 2 - 1], -32768);
        }
    }
    #[test]
    fn invalid_payloads_and_ranges_are_rejected() {
        let mut data = [0; 72];
        data[6] = 89;
        for n in 0..72 {
            assert!(matches!(
                Voice::from_bytes(&data[..n], ADPCM, 2, 48000, UNITY),
                Err(AudioError::BlockLength)
            ));
        }
        assert!(matches!(
            Voice::from_bytes(&data, ADPCM, 2, 48000, UNITY),
            Err(AudioError::StepIndex(89))
        ));
        for (format, ch, rate) in [
            (Format::Pcm16, 0, 48000),
            (Format::Pcm8, 3, 48000),
            (Format::Pcm8, 1, 0),
            (
                Format::XboxAdpcm {
                    frames_per_block: 63,
                },
                1,
                44100,
            ),
        ] {
            assert!(Voice::from_bytes(&data, format, ch, rate, UNITY).is_err());
        }
        for range in [0..0, 1..3, 2..2] {
            assert!(
                Voice::pcm(vec![1, 2].into(), 48000, UNITY)
                    .unwrap()
                    .with_loop(range)
                    .is_err()
            );
        }
    }
    #[test]
    fn fractional_phase_interpolates_across_loop_and_handles_multiple_wraps() {
        let build = |rate| {
            Voice::pcm(vec![0, 200, 400, 900].into(), rate, UNITY)
                .unwrap()
                .with_loop(1..3)
                .unwrap()
        };
        let mut v = build(24000);
        for x in [0, 100, 200, 300, 400, 300, 200, 300, 400] {
            assert_eq!(v.next(), Some([x, x]));
        }
        let mut v = build(192000);
        for x in [0, 400, 400, 400] {
            assert_eq!(v.next(), Some([x, x]));
        }
    }
}
