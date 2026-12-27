use super::{FACTORS, FinalCombiner, Rgba};
use crate::spirv::*;

/// The two implementations share the NV097 register routing, signed mappings,
/// parallel channel updates and final combiner equation.
pub(super) trait Arithmetic {
    type V: Copy;
    fn zero(&self) -> Self::V;
    fn constant(&mut self, x: f32) -> Self::V;
    fn factor(&mut self, i: usize) -> Self::V;
    fn add(&mut self, a: Self::V, b: Self::V) -> Self::V;
    fn sub(&mut self, a: Self::V, b: Self::V) -> Self::V;
    fn mul(&mut self, a: Self::V, b: Self::V) -> Self::V;
    fn dot(&mut self, a: Self::V, b: Self::V) -> Self::V;
    fn signed(&mut self, v: Self::V) -> Self::V;
    fn positive(&mut self, v: Self::V) -> Self::V;
    fn clamp(&mut self, v: Self::V) -> Self::V;
    fn replicate(&mut self, v: Self::V, component: usize) -> Self::V;
    fn combine(&mut self, rgb: Self::V, alpha: Self::V, component: usize) -> Self::V;
    fn mux(&mut self, r0: Self::V, msb: bool, ab: Self::V, cd: Self::V) -> Self::V;
    fn invert(&mut self, v: Self::V) -> Self::V {
        let one = self.constant(1.);
        self.sub(one, v)
    }
    fn read(&mut self, r: &[Self::V; 16], s: u8, scalar: bool) -> Self::V {
        let mut v = r[usize::from(s & 15)];
        if s & 16 != 0 {
            v = self.replicate(v, 3)
        } else if scalar {
            v = self.replicate(v, 2)
        }
        let map = s >> 5;
        if map < 6 {
            v = self.positive(v)
        }
        match map {
            1 => self.invert(v),
            2 | 3 => {
                let twice = self.add(v, v);
                let one = self.constant(1.);
                if map == 2 {
                    self.sub(twice, one)
                } else {
                    self.sub(one, twice)
                }
            }
            4 | 5 => {
                let half = self.constant(0.5);
                if map == 4 {
                    self.sub(v, half)
                } else {
                    self.sub(half, v)
                }
            }
            7 => self.sub(self.zero(), v),
            _ => v,
        }
    }
}

pub(super) struct Scalar<'a>(pub &'a [Rgba; FACTORS]);
impl Arithmetic for Scalar<'_> {
    type V = Rgba;
    fn zero(&self) -> Rgba {
        [0.; 4]
    }
    fn constant(&mut self, x: f32) -> Rgba {
        [x; 4]
    }
    fn factor(&mut self, i: usize) -> Rgba {
        self.0[i]
    }
    fn add(&mut self, a: Rgba, b: Rgba) -> Rgba {
        std::array::from_fn(|i| a[i] + b[i])
    }
    fn sub(&mut self, a: Rgba, b: Rgba) -> Rgba {
        std::array::from_fn(|i| a[i] - b[i])
    }
    fn mul(&mut self, a: Rgba, b: Rgba) -> Rgba {
        std::array::from_fn(|i| a[i] * b[i])
    }
    fn dot(&mut self, a: Rgba, b: Rgba) -> Rgba {
        [a[0] * b[0] + a[1] * b[1] + a[2] * b[2]; 4]
    }
    fn signed(&mut self, v: Rgba) -> Rgba {
        v.map(|x| x.clamp(-1., 1.))
    }
    fn positive(&mut self, v: Rgba) -> Rgba {
        v.map(|x| x.max(0.))
    }
    fn clamp(&mut self, v: Rgba) -> Rgba {
        v.map(|x| x.clamp(0., 1.))
    }
    fn replicate(&mut self, v: Rgba, i: usize) -> Rgba {
        [v[i]; 4]
    }
    fn combine(&mut self, mut rgb: Rgba, alpha: Rgba, i: usize) -> Rgba {
        rgb[3] = alpha[i];
        rgb
    }
    fn mux(&mut self, r0: Rgba, msb: bool, ab: Rgba, cd: Rgba) -> Rgba {
        let x = (r0[3].clamp(0., 1.) * 255.).round_ties_even() as u8;
        if x & if msb { 128 } else { 1 } != 0 {
            cd
        } else {
            ab
        }
    }
}
struct Shader {
    m: Module,
    block: Id,
    loaded: [Option<Id>; FACTORS],
}
impl Arithmetic for Shader {
    type V = Id;
    fn zero(&self) -> Id {
        ZEROS
    }
    fn constant(&mut self, x: f32) -> Id {
        if x == 1. {
            return ONES;
        }
        let scalar = self.m.float(x);
        self.m.splat(scalar)
    }
    fn factor(&mut self, i: usize) -> Id {
        *self.loaded[i].get_or_insert_with(|| {
            let index = self.m.int(i as u32);
            self.m.uniform(self.block, index)
        })
    }
    fn add(&mut self, a: Id, b: Id) -> Id {
        self.m.op(129, V4, &[a, b])
    }
    fn sub(&mut self, a: Id, b: Id) -> Id {
        self.m.op(131, V4, &[a, b])
    }
    fn mul(&mut self, a: Id, b: Id) -> Id {
        self.m.op(133, V4, &[a, b])
    }
    fn dot(&mut self, a: Id, b: Id) -> Id {
        let x = self.m.op(79, V3, &[a, a, 0, 1, 2]);
        let y = self.m.op(79, V3, &[b, b, 0, 1, 2]);
        let d = self.m.op(148, F32, &[x, y]);
        self.m.splat(d)
    }
    fn signed(&mut self, v: Id) -> Id {
        let lo = self.constant(-1.);
        self.m.math(43, V4, &[v, lo, ONES])
    }
    fn positive(&mut self, v: Id) -> Id {
        self.m.math(40, V4, &[v, ZEROS])
    }
    fn clamp(&mut self, v: Id) -> Id {
        self.m.clamp(v)
    }
    fn replicate(&mut self, v: Id, i: usize) -> Id {
        self.m.shuffle(v, v, [i as u32; 4])
    }
    fn combine(&mut self, rgb: Id, alpha: Id, i: usize) -> Id {
        self.m.shuffle(rgb, alpha, [0, 1, 2, 4 + i as u32])
    }
    fn mux(&mut self, r0: Id, msb: bool, ab: Id, cd: Id) -> Id {
        let a = self.replicate(r0, 3);
        let a = self.clamp(a);
        let units = self.constant(255.);
        let scaled = self.mul(a, units);
        let byte = self.m.math(2, V4, &[scaled]);
        let pick = if msb {
            let high = self.constant(128.);
            self.m.op(190, B4, &[byte, high])
        } else {
            let two = self.constant(2.);
            let low = self.m.op(141, V4, &[byte, two]);
            self.m.op(190, B4, &[low, ONES])
        };
        self.m.op(169, V4, &[pick, cd, ab])
    }
}
pub(super) fn translate(program: &FinalCombiner) -> Vec<u32> {
    let mut m = Module::new(Stage::Fragment);
    let diffuse = m.input(0);
    let texel = if program.textured {
        let tex = m.input(1);
        let q = m.shuffle(tex, tex, [3; 4]);
        let projected = m.op(136, V4, &[tex, q]);
        let uv = m.op(79, V2, &[projected, projected, 0, 1]);
        m.texture(2, uv)
    } else {
        ZEROS
    };
    let block = m.uniforms(1, FACTORS as u32);
    let mut shader = Shader {
        m,
        block,
        loaded: [None; FACTORS],
    };
    let result = program.run(&mut shader, diffuse, texel);
    shader.m.store(Some(0), result);
    shader.m.finish()
}
