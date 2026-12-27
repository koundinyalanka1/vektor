//! NV097 register combiners. One decoded program drives both the scalar
//! reference evaluator and the geometry-shader-free Vulkan shader writer.
use super::{graph::Kelvin, texture::Texture};
use vektor_common::{
    Fault, GuestResult,
    snapshot::{Decoder, Snapshot, StateResult},
};
use vektor_mem::XboxMemory;
mod operations;
use operations::{Arithmetic, Scalar};
type Color = [u8; 4];
type Rgba = [f32; 4];
pub(super) const FACTORS: usize = 18;
#[derive(Default)]
pub(super) struct Registers {
    control: u32,
    words: [[u32; 4]; 8],
    factors: [u32; 16],
}
impl Snapshot for Registers {
    fn encode(&self, out: &mut Vec<u8>) {
        self.control.encode(out);
        self.words.encode(out);
        self.factors.encode(out)
    }
    fn decode(d: &mut Decoder<'_>) -> StateResult<Self> {
        if d.version() < 11 {
            return Ok(Self::default());
        }
        Ok(Self {
            control: d.read()?,
            words: d.read()?,
            factors: d.read()?,
        })
    }
}
impl Registers {
    pub fn set(&mut self, offset: u16, value: u32) -> GuestResult<()> {
        let i = usize::from(offset & 31) / 4;
        match offset {
            0x260..=0x27c => self.words[i][1] = value,
            0xa60..=0xa7c => self.factors[i * 2] = value,
            0xa80..=0xa9c => self.factors[i * 2 + 1] = value,
            0xaa0..=0xabc => self.words[i][3] = value,
            0xac0..=0xadc => self.words[i][0] = value,
            0x1e40..=0x1e5c => self.words[i][2] = value,
            0x1e60 => self.control = value,
            _ => return Err(Fault::InvalidPacket(offset.into())),
        }
        Ok(())
    }
    pub fn program(&self, words: Option<[u32; 2]>) -> GuestResult<FinalCombiner> {
        let count = (self.control & 255) as usize;
        let stages = self
            .words
            .get(..count)
            .ok_or(Fault::Unsupported("combiner stage count"))?;
        FinalCombiner::with_stages(words.unwrap_or([4, 0x1400]), self.control, stages)
    }
    pub fn uniforms(&self, final_factors: [u32; 2]) -> [Rgba; FACTORS] {
        std::array::from_fn(|i| {
            rgba(
                if i < 2 {
                    final_factors[i]
                } else {
                    self.factors[i - 2]
                }
                .to_le_bytes(),
            )
        })
    }
}

fn rgba([b, g, r, a]: Color) -> Rgba {
    [r, g, b, a].map(|x| f32::from(x) / 255.)
}
pub(super) struct Fragment {
    pub(super) program: FinalCombiner,
    factors: [Rgba; FACTORS],
    pub image: Option<Texture>,
}
impl Fragment {
    pub fn compile(g: &Kelvin, mem: &XboxMemory, budget: &mut usize) -> GuestResult<Option<Self>> {
        if g.final_words.is_none() && g.texture.program == 0 && g.combiners.control == 0 {
            return Ok(None);
        }
        if g.final_words.is_none() {
            return Err(Fault::Unsupported("missing final combiner"));
        }
        let program = g.combiners.program(g.final_words)?;
        let image = g.texture.snapshot(g.regions, mem, budget)?;
        if image.is_none() && program.textured {
            return Err(Fault::Unsupported("missing stage zero texture"));
        }
        Ok(Some(Self {
            program,
            factors: g.combiners.uniforms(g.factors),
            image,
        }))
    }
    pub fn apply(&self, diffuse: Color, uv: [f64; 3]) -> Color {
        let texel = self
            .image
            .as_ref()
            .map_or([0; 4], |t| t.sample([uv[0] / uv[2], uv[1] / uv[2]]));
        if self.program.stages.is_empty() {
            match self.program.final_words {
                [8, 0x1800] => return texel,
                [4, 0x1400] => return diffuse,
                [0x08040000, 0x1400] => {
                    let mut out = diffuse;
                    for i in 0..3 {
                        out[i] = ((u32::from(texel[i]) * u32::from(diffuse[i]) + 127) / 255) as u8
                    }
                    return out;
                }
                _ => {}
            }
        }
        let [r, g, b, a] = self
            .program
            .run(&mut Scalar(&self.factors), rgba(diffuse), rgba(texel));
        [b, g, r, a].map(|v| (v * 255.).round() as u8)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Channel {
    src: [u8; 4],
    dst: [usize; 3],
    control: u32,
}
impl Channel {
    fn decode(inputs: u32, outputs: u32, alpha: bool) -> GuestResult<Self> {
        let dst = [4, 0, 8].map(|shift: u32| ((outputs >> shift) & 15) as usize);
        let src = inputs.to_be_bytes();
        if (outputs >> if alpha { 18 } else { 20 }) != 0
            || alpha && outputs & 0x3000 != 0
            || !matches!((outputs >> 15) & 7, 0..=4 | 6)
            || dst.iter().any(|n| !matches!(n, 0 | 4 | 5 | 8 | 12 | 13))
            || src
                .iter()
                .any(|n| !matches!(n & 15, 0..=2 | 4 | 5 | 8 | 12 | 13))
        {
            return Err(Fault::Unsupported("combiner channel"));
        }
        Ok(Self {
            src,
            dst,
            control: outputs,
        })
    }
    fn evaluate<A: Arithmetic>(
        self,
        m: &mut A,
        r: &[A::V; 16],
        alpha: bool,
        msb: bool,
    ) -> [A::V; 3] {
        if self.dst == [0; 3] {
            return [m.zero(); 3];
        }
        let [a, b, c, d] = self.src.map(|s| m.read(r, s, alpha));
        let ab = if self.control & 0x2000 != 0 {
            m.dot(a, b)
        } else {
            m.mul(a, b)
        };
        let cd = if self.control & 0x1000 != 0 {
            m.dot(c, d)
        } else {
            m.mul(c, d)
        };
        let sum = if self.control & 0x4000 != 0 {
            m.mux(r[12], msb, ab, cd)
        } else {
            m.add(ab, cd)
        };
        [ab, cd, sum].map(|mut v| {
            if self.control & 0x8000 != 0 {
                let half = m.constant(0.5);
                v = m.sub(v, half);
            }
            let scale = match self.control >> 16 & 3 {
                0 => 1.,
                1 => 2.,
                2 => 4.,
                _ => 0.5,
            };
            if scale != 1. {
                let factor = m.constant(scale);
                v = m.mul(v, factor);
            }
            m.signed(v)
        })
    }
    fn write<A: Arithmetic>(self, m: &mut A, r: &mut [A::V; 16], alpha: bool, values: [A::V; 3]) {
        for (i, (dst, v)) in self.dst.into_iter().zip(values).enumerate() {
            if dst == 0 {
                continue;
            }
            r[dst] = if alpha {
                m.combine(r[dst], v, 3)
            } else if (i == 0 && self.control & 0x80000 != 0)
                || (i == 1 && self.control & 0x40000 != 0)
            {
                m.combine(v, v, 2)
            } else {
                m.combine(v, r[dst], 3)
            };
        }
    }
}

/// Validated program. Each general stage reads both channels before either
/// writes a register. The final stage performs A*B+(1-A)*C+D and selects G.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FinalCombiner {
    control: u32,
    stages: Vec<[Channel; 2]>,
    final_words: [u32; 2],
    textured: bool,
}
impl FinalCombiner {
    pub fn decode(words: [u32; 2]) -> GuestResult<Self> {
        Self::with_stages(words, 0, &[])
    }
    /// Rows contain RGB input, alpha input, RGB output, alpha output in that order.
    pub fn with_stages(
        final_words: [u32; 2],
        control: u32,
        words: &[[u32; 4]],
    ) -> GuestResult<Self> {
        if control & !0x111ff != 0 || words.len() > 8 || control & 255 != words.len() as u32 {
            return Err(Fault::Unsupported("combiner control"));
        }
        let mut textured = false;
        let mut stages = Vec::with_capacity(words.len());
        for &[rgb, a, ro, ao] in words {
            let stage = [
                Channel::decode(rgb, ro, false)?,
                Channel::decode(a, ao, true)?,
            ];
            textured |= stage
                .iter()
                .any(|c| c.dst != [0; 3] && c.src.iter().any(|s| s & 15 == 8));
            stages.push(stage);
        }
        let [w0, w1] = final_words;
        let iter = w0.to_be_bytes().into_iter().chain(w1.to_be_bytes()).take(7);
        for (i, s) in iter.enumerate() {
            if s >= 64
                || !(matches!(s & 15, 0..=2 | 4 | 5 | 8 | 12 | 13)
                    || (i < 4 && matches!(s & 15, 14 | 15)))
            {
                return Err(Fault::Unsupported("final combiner input"));
            }
            textured |= s & 15 == 8;
        }
        Ok(Self {
            control,
            stages,
            final_words,
            textured,
        })
    }
    pub(super) fn key(&self) -> Vec<u32> {
        let mut key = self.final_words.to_vec();
        key.push(self.control);
        for [rgb, a] in &self.stages {
            key.extend([
                u32::from_be_bytes(rgb.src),
                u32::from_be_bytes(a.src),
                rgb.control,
                a.control,
            ]);
        }
        key
    }
    fn run<A: Arithmetic>(&self, m: &mut A, diffuse: A::V, texel: A::V) -> A::V {
        let mut r = [m.zero(); 16];
        r[4] = diffuse;
        r[8] = texel;
        r[12] = m.combine(r[0], texel, 3);
        for (i, &[rgb, a]) in self.stages.iter().enumerate() {
            let msb = self.control & 0x100 != 0;
            r[1] = m.factor(if self.control & 0x1000 == 0 {
                2
            } else {
                2 + i * 2
            });
            r[2] = m.factor(if self.control & 0x10000 == 0 {
                3
            } else {
                3 + i * 2
            });
            let color = rgb.evaluate(m, &r, false, msb);
            let alpha = a.evaluate(m, &r, true, msb);
            rgb.write(m, &mut r, false, color);
            a.write(m, &mut r, true, alpha);
        }
        r[1] = m.factor(0);
        r[2] = m.factor(1);
        let [w0, w1] = self.final_words;
        let [e, f, g, settings] = w1.to_be_bytes();
        let mut spare = r[12];
        let mut spec = r[5];
        if settings & 32 != 0 {
            spare = m.invert(spare)
        }
        if settings & 64 != 0 {
            spec = m.invert(spec)
        }
        let sum = m.add(spare, spec);
        r[14] = if settings & 128 != 0 {
            m.clamp(sum)
        } else {
            sum
        };
        let e = m.read(&r, e, false);
        let f = m.read(&r, f, false);
        r[15] = m.mul(e, f);
        let [a, b, c, d] = w0.to_be_bytes().map(|x| m.read(&r, x, false));
        let ab = m.mul(a, b);
        let ia = m.invert(a);
        let ic = m.mul(ia, c);
        let mix = m.add(ab, ic);
        let color = m.add(mix, d);
        let alpha = m.read(&r, g, true);
        let rgba = m.combine(color, alpha, 3);
        m.clamp(rgba)
    }
    /// Vulkan 1.0 fragment shader with a std140 factor array at binding 1.
    pub fn spirv(&self) -> Vec<u32> {
        operations::translate(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn pixel(control: u32, rows: &[[u32; 4]], alpha: u8) -> Color {
        let program = FinalCombiner::with_stages([12, 0x1c00], control, rows).unwrap();
        let mut factors = [[0.; 4]; FACTORS];
        factors[2] = [1., 0., 0., 0.];
        factors[3] = [0., 0., 1., 1.];
        let fragment = Fragment {
            program,
            factors,
            image: None,
        };
        fragment.apply([64, 128, 192, alpha], [0., 0., 1.])
    }
    #[test]
    fn alpha_selects_two_products_on_the_next_stage() {
        let rows = [[0, 0x14200000, 0, 0xc0], [0x01200220, 0, 0x4c00, 0]];
        assert_eq!(pixel(2, &rows, 1), [255, 0, 0, 1]);
        assert_eq!(pixel(0x102, &rows, 1), [0, 0, 255, 1]);
        assert_eq!(pixel(2, &rows, 128), [0, 0, 255, 128]);
        assert_eq!(pixel(0x102, &rows, 128), [255, 0, 0, 128]);
    }
    #[test]
    fn dot_and_blue_to_alpha_and_signed_bias() {
        // Expand diffuse, dot with (1,0,0), and route AB.b to R0.a.
        assert_eq!(pixel(1, &[[0x44010000, 0, 0x820c0, 0]], 255), [129; 4]);
        let bias = [0x04200000, 0, 0x180c0, 0];
        assert_eq!(pixel(1, &[bias], 255), [0, 1, 129, 0]);
        // Recover the negative blue stored in the previous stage.
        assert_eq!(
            pixel(2, &[bias, [0xec200000, 0, 0xc0, 0]], 255),
            [127, 0, 0, 0]
        );
    }
    #[test]
    fn keys_include_routing_but_exclude_factor_data() {
        let mut state = Registers::default();
        state.set(0x1e60, 1).unwrap();
        let key = state.program(None).unwrap().key();
        state.set(0xa60, 0x12345678).unwrap();
        assert_eq!(state.program(None).unwrap().key(), key);
        state.set(0x1e40, 0xc0).unwrap();
        assert_ne!(state.program(None).unwrap().key(), key);
        assert!(FinalCombiner::with_stages([4, 0x1400], 1, &[[0, 0, 0x30, 0]]).is_err());
    }
}
