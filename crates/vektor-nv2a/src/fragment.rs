//! NV097 final combiner. Translate the packed ABCD/EFG inputs once per
//! draw. The reference pipeline works in BGRA order, including constants.
use super::{graph::Kelvin, texture::Texture};
use vektor_common::{Fault, GuestResult};
use vektor_mem::XboxMemory;

type Color = [u8; 4];
#[derive(Clone, Copy)]
enum Source {
    Zero,
    Constant(usize),
    Diffuse,
    Texture,
    Product,
}
#[derive(Clone, Copy)]
struct Input {
    source: Source,
    alpha: bool,
    invert: bool,
}
impl Input {
    fn decode(byte: u8, product_allowed: bool) -> GuestResult<Self> {
        let source = match byte & 15 {
            0 => Source::Zero,
            n @ (1 | 2) => Source::Constant((n - 1) as usize),
            4 => Source::Diffuse,
            8 => Source::Texture,
            15 if product_allowed => Source::Product,
            _ => return Err(Fault::Unsupported("final combiner input source")),
        };
        if byte & 0xc0 != 0 {
            return Err(Fault::Unsupported("final combiner mapping"));
        }
        Ok(Self {
            source,
            alpha: byte & 16 != 0,
            invert: byte & 32 != 0,
        })
    }
}
pub(super) struct Fragment {
    args: [Input; 7],
    factors: [Color; 2],
    pub image: Option<Texture>,
    copy_texture: bool,
}
impl Fragment {
    pub fn compile(
        state: &Kelvin,
        mem: &XboxMemory,
        budget: &mut usize,
    ) -> GuestResult<Option<Self>> {
        if state.final_words.is_none() && state.texture.program == 0 {
            return Ok(None);
        }
        let [w0, w1] = state
            .final_words
            .ok_or(Fault::Unsupported("texture without final combiner"))?;
        let combiner = FinalCombiner::decode([w0, w1])?;
        let image = state.texture.snapshot(state.regions, mem, budget)?;
        if image.is_none() && combiner.textured() {
            return Err(Fault::Unsupported("missing stage zero texture"));
        }
        Ok(Some(Self {
            args: combiner.args,
            factors: state.factors.map(u32::to_le_bytes),
            image,
            copy_texture: w0 == 8 && w1 as u16 >> 8 == 0x18,
        }))
    }
    pub fn apply(&self, diffuse: Color, uv: [f64; 3]) -> Color {
        let texel = self
            .image
            .as_ref()
            .map_or([0; 4], |t| t.sample([uv[0] / uv[2], uv[1] / uv[2]]));
        if self.copy_texture {
            return texel;
        }
        std::array::from_fn(|i| {
            // With the alpha bit clear, a scalar input takes the blue channel.
            let read = |index: usize, product: u32| {
                let input = self.args[index];
                let component = if input.alpha {
                    3
                } else if i == 3 {
                    0
                } else {
                    i
                };
                let v = match input.source {
                    Source::Zero => 0,
                    Source::Constant(n) => self.factors[n][component] as u32,
                    Source::Diffuse => diffuse[component] as u32,
                    Source::Texture => texel[component] as u32,
                    Source::Product => product,
                };
                if input.invert { 255 - v } else { v }
            };
            if i == 3 {
                return read(6, 0) as u8;
            }
            let prod = (read(4, 0) * read(5, 0) + 127) / 255;
            let [a, b, c, d] = std::array::from_fn(|j| read(j, prod));
            ((a * b + (255 - a) * c + 127) / 255 + d).min(255) as u8
        })
    }
}

/// A decoded NV097 final combiner. All register selectors are validated
/// before either a shader or a scalar draw can use them.
#[derive(Clone, Copy)]
pub struct FinalCombiner {
    args: [Input; 7],
}
impl FinalCombiner {
    pub fn decode([w0, w1]: [u32; 2]) -> GuestResult<Self> {
        let [a, b, c, d] = w0.to_be_bytes();
        let [e, f, g, _] = w1.to_be_bytes();
        Ok(Self {
            args: [
                Input::decode(a, true)?,
                Input::decode(b, true)?,
                Input::decode(c, true)?,
                Input::decode(d, true)?,
                Input::decode(e, false)?,
                Input::decode(f, false)?,
                Input::decode(g, false)?,
            ],
        })
    }
    fn textured(&self) -> bool {
        self.args
            .iter()
            .any(|i| matches!(i.source, Source::Texture))
    }

    /// Vulkan 1.0 fragment shader. Set 0 binding 1 holds two RGBA factor
    /// vectors in std140 layout. Binding 2 is a combined sampler when used.
    /// The shader expects normalized coordinates and matching sampler state.
    pub fn spirv(&self) -> Vec<u32> {
        use crate::spirv::*;
        let mut m = Module::new(Stage::Fragment);
        let diffuse = m.input(0);
        let texel = if self.textured() {
            let tex = m.input(1);
            let q = m.shuffle(tex, tex, [3; 4]);
            let projected = m.op(136, V4, &[tex, q]);
            let uv = m.op(79, V2, &[projected, projected, 0, 1]);
            m.texture(2, uv)
        } else {
            ZEROS
        };
        let mut factors = [ZEROS; 2];
        if self
            .args
            .iter()
            .any(|a| matches!(a.source, Source::Constant(_)))
        {
            let block = m.uniforms(1, 2);
            for (i, value) in factors.iter_mut().enumerate() {
                let index = m.int(i as u32);
                *value = m.uniform(block, index);
            }
        }
        let read = |m: &mut Module, index: usize, product: Id| {
            let src = self.args[index];
            let base = match src.source {
                Source::Zero => ZEROS,
                Source::Diffuse => diffuse,
                Source::Texture => texel,
                Source::Constant(n) => factors[n],
                Source::Product => product,
            };
            let v = if src.alpha {
                m.shuffle(base, base, [3; 4])
            } else {
                base
            };
            if src.invert {
                m.op(131, V4, &[ONES, v])
            } else {
                v
            }
        };
        let e = read(&mut m, 4, ZEROS);
        let f = read(&mut m, 5, ZEROS);
        let product = m.op(133, V4, &[e, f]);
        let [a, b, c, d] = std::array::from_fn(|i| read(&mut m, i, product));
        let ab = m.op(133, V4, &[a, b]);
        let inverse = m.op(131, V4, &[ONES, a]);
        let ic = m.op(133, V4, &[inverse, c]);
        let mix = m.op(129, V4, &[ab, ic]);
        let rgb = m.op(129, V4, &[mix, d]);
        let g = read(&mut m, 6, ZEROS);
        // G selects blue unless the alpha selector replicated A.
        let rgba = m.shuffle(rgb, g, [0, 1, 2, 6]);
        let result = m.clamp(rgba);
        m.store(Some(0), result);
        m.finish()
    }
}
