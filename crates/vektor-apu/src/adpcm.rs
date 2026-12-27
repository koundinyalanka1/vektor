//! Xbox WAVE format 0x0069. Block layout and IMA step tables are described
//! at https://xboxdevwiki.net/Xbox_ADPCM and https://wiki.multimedia.cx/index.php/IMA_ADPCM.
use super::AudioError;

const STEPS: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];
const CHANGE: [i32; 8] = [-1, -1, -1, -1, 2, 4, 6, 8];

struct Channel {
    predictor: i32,
    index: i32,
}
impl Channel {
    fn sample(&mut self, nibble: u8) -> i16 {
        let step = STEPS[self.index as usize];
        let mut delta = step >> 3;
        for bit in 0..3 {
            if nibble & (1 << bit) != 0 {
                delta += step >> (2 - bit);
            }
        }
        self.predictor = (self.predictor + if nibble & 8 == 0 { delta } else { -delta })
            .clamp(i16::MIN as i32, i16::MAX as i32);
        self.index = (self.index + CHANGE[(nibble & 7) as usize]).clamp(0, 88);
        self.predictor as i16
    }
}

/// One header per channel, then eight groups of four bytes per channel.
/// The predictor is sample zero. A 64-frame block omits the final high nibble.
pub(super) fn decode(block: &[u8], channels: usize, samples: &mut [i16]) -> Result<(), AudioError> {
    for ch in 0..channels {
        let header = &block[ch * 4..ch * 4 + 4];
        let mut state = Channel {
            predictor: i16::from_le_bytes([header[0], header[1]]) as i32,
            index: header[2] as i32,
        };
        if state.index > 88 {
            return Err(AudioError::StepIndex(header[2]));
        }
        samples[ch] = state.predictor as i16;
        for (n, frame) in samples.chunks_exact_mut(channels).skip(1).enumerate() {
            let offset = ((1 + n / 8) * channels + ch) * 4 + (n % 8) / 2;
            let nibble = (block[offset] >> (4 * (n % 2))) & 15;
            frame[ch] = state.sample(nibble);
        }
    }
    Ok(())
}
