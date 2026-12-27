//! Propagate normalized input expressions through exactly the same register
//! routing as scalar execution. Unknown values conservatively keep the full
//! program. A recognized product needs just one integer multiply per channel.
use super::{Arithmetic, Color, FinalCombiner};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Term {
    Zero,
    One,
    Diffuse(usize),
    Texture(usize),
    Product(usize),
    Unknown,
}
use Term::*;

type Vector = [Term; 4];
struct Analyze;

impl Arithmetic for Analyze {
    type V = Vector;

    fn zero(&self) -> Vector {
        [Zero; 4]
    }
    fn constant(&mut self, k: f32) -> Vector {
        [if k == 1. {
            One
        } else if k == 0. {
            Zero
        } else {
            Unknown
        }; 4]
    }
    fn factor(&mut self, _: usize) -> Vector {
        [Unknown; 4]
    }
    fn add(&mut self, a: Vector, b: Vector) -> Vector {
        std::array::from_fn(|i| match (a[i], b[i]) {
            (Zero, t) | (t, Zero) => t,
            _ => Unknown,
        })
    }
    fn sub(&mut self, a: Vector, b: Vector) -> Vector {
        std::array::from_fn(|i| match (a[i], b[i]) {
            (t, Zero) => t,
            (One, One) => Zero,
            _ => Unknown,
        })
    }
    fn mul(&mut self, a: Vector, b: Vector) -> Vector {
        std::array::from_fn(|i| match (a[i], b[i]) {
            (Zero, _) | (_, Zero) => Zero,
            (One, t) | (t, One) => t,
            (Diffuse(x), Texture(y)) | (Texture(y), Diffuse(x)) if x == y => Product(x),
            _ => Unknown,
        })
    }
    fn dot(&mut self, _: Vector, _: Vector) -> Vector {
        [Unknown; 4]
    }
    // Every known term lies in [0, 1]. Clamping cannot change it.
    fn signed(&mut self, a: Vector) -> Vector {
        a
    }
    fn positive(&mut self, a: Vector) -> Vector {
        a
    }
    fn clamp(&mut self, a: Vector) -> Vector {
        a
    }
    fn replicate(&mut self, a: Vector, i: usize) -> Vector {
        [a[i]; 4]
    }
    fn combine(&mut self, mut a: Vector, b: Vector, i: usize) -> Vector {
        a[3] = b[i];
        a
    }
    fn mux(&mut self, _: Vector, _: bool, a: Vector, b: Vector) -> Vector {
        std::array::from_fn(|i| if a[i] == b[i] { a[i] } else { Unknown })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Plan {
    Color,
    Image,
    ModulateColorAlpha,
    ModulateImageAlpha,
    Modulate,
    General,
}

impl Plan {
    pub fn compile(program: &FinalCombiner) -> Self {
        let d = std::array::from_fn(Diffuse);
        let t = std::array::from_fn(Texture);
        let out = program.run(&mut Analyze, d, t);
        if out == d {
            return Self::Color;
        }
        if out == t {
            return Self::Image;
        }
        match out {
            [Product(0), Product(1), Product(2), alpha] => match alpha {
                Diffuse(3) => Self::ModulateColorAlpha,
                Texture(3) => Self::ModulateImageAlpha,
                Product(3) => Self::Modulate,
                _ => Self::General,
            },
            _ => Self::General,
        }
    }
    #[inline]
    pub fn apply(self, d: Color, t: Color) -> Option<Color> {
        match self {
            Self::Color => Some(d),
            Self::Image => Some(t),
            Self::General => None,
            _ => {
                let mut out = std::array::from_fn(|i| {
                    ((u32::from(d[i]) * u32::from(t[i]) + 127) / 255) as u8
                });
                if self == Self::ModulateColorAlpha {
                    out[3] = d[3]
                }
                if self == Self::ModulateImageAlpha {
                    out[3] = t[3]
                }
                Some(out)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fragment::{FACTORS, Scalar, rgba};

    #[test]
    fn product_is_exact_for_every_pair_of_unorm_bytes() {
        for d in 0..=255u8 {
            for t in 0..=255u8 {
                let reference =
                    ((f32::from(d) / 255.) * (f32::from(t) / 255.) * 255.).round() as u8;
                assert_eq!(Plan::Modulate.apply([d; 4], [t; 4]), Some([reference; 4]));
            }
        }
    }

    #[test]
    fn follow_register_writes_and_reject_replicated_or_biased_products() {
        let program = |rgb, alpha, control| {
            FinalCombiner::with_stages([12, 0x1c00], 1, &[[rgb, alpha, control, 0xc0]]).unwrap()
        };
        for (p, want) in [
            (FinalCombiner::decode([4, 0x1400]).unwrap(), Plan::Color),
            (FinalCombiner::decode([8, 0x1800]).unwrap(), Plan::Image),
            (
                FinalCombiner::decode([0x08040000, 0x1400]).unwrap(),
                Plan::ModulateColorAlpha,
            ),
            (
                program(0x08040000, 0x14200000, 0xc0),
                Plan::ModulateColorAlpha,
            ),
            (program(0x04080000, 0x18140000, 0xc0), Plan::Modulate),
            (
                program(0x04080000, 0x18200000, 0xc0),
                Plan::ModulateImageAlpha,
            ),
            (program(0x04180000, 0x18140000, 0xc0), Plan::General),
            (program(0x04080000, 0x18140000, 0x80c0), Plan::General),
        ] {
            let plan = Plan::compile(&p);
            assert_eq!(plan, want);
            for x in 0..=255u8 {
                let d = [x, 255 - x, 45, 67];
                let t = [53, 102, x, 255 - x];
                if let Some(out) = plan.apply(d, t) {
                    let [r, g, b, a] = p.run(&mut Scalar(&[[0.; 4]; FACTORS]), rgba(d), rgba(t));
                    assert_eq!(out, [b, g, r, a].map(|v| (v * 255.).round() as u8));
                }
            }
        }
    }
}
