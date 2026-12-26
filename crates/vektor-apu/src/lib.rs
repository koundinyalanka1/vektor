//! Deterministic, signed 16-bit PCM mixer. Guest MCPX register programming is pending.
#![forbid(unsafe_code)]
use vektor_common::{AUDIO_FRAMES, AUDIO_HZ};

pub struct Voice {
    mono: Box<[i16]>,
    rate: u32,
    phase: u64,
    gains: [u16; 2],
}
impl Voice {
    /// Linear gains in unsigned Q1.15, 32768 = unity.
    pub fn pcm(mono: Box<[i16]>, rate: u32, gains: [u16; 2]) -> Option<Self> {
        (rate > 0 && rate <= 192000 && !mono.is_empty()).then_some(Self {
            mono,
            rate,
            phase: 0,
            gains,
        })
    }
    fn next(&mut self) -> Option<[i64; 2]> {
        let i = usize::try_from(self.phase / AUDIO_HZ as u64).ok()?;
        let frac = (self.phase % AUDIO_HZ as u64) as i64;
        let a = *self.mono.get(i)? as i64;
        let b = self.mono.get(i + 1).copied().unwrap_or(a as i16) as i64;
        let sample = a + (b - a) * frac / AUDIO_HZ as i64;
        self.phase += self.rate as u64;
        Some(self.gains.map(|gain| sample * gain as i64 / 32768))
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
        self.voices
            .retain(|v| v.phase / (AUDIO_HZ as u64) < v.mono.len() as u64);
        for (s, v) in out.iter_mut().zip(mix.into_iter().flatten()) {
            *s = v.clamp(-32768, 32767) as i16;
        }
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
}
