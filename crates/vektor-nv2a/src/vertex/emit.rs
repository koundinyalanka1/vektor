//! Lower the paired instructions into straight-line SSA. Each temporary
//! maps to a vector value ID. Only loads, stores and uniforms touch memory.
use super::{Ilu, Mac, Register, Source, VertexProgram};
use crate::spirv::*;
use std::array::from_fn;

struct Registers {
    inputs: [Option<Id>; 16],
    temp: [Id; 12],
    outputs: [Id; 16],
    address: Id,
    block: Id,
}
impl Registers {
    fn read(&mut self, m: &mut Module, src: Option<Source>) -> Id {
        let Some(src) = src else {
            return ZEROS;
        };
        let base = match src.reg {
            Register::Temp(12) => self.outputs[0],
            Register::Temp(n) => self.temp[n],
            Register::Input(n) => *self.inputs[n].get_or_insert_with(|| m.input(n as u32)),
            Register::Constant(n, relative) => {
                let mut index = m.int(n as u32);
                if relative {
                    index = m.op(128, I32, &[index, self.address]);
                    let (low, high) = (m.int(0), m.int(191));
                    index = m.math(45, I32, &[index, low, high]);
                }
                m.uniform(self.block, index)
            }
        };
        let value = if src.lanes == [0, 1, 2, 3] {
            base
        } else {
            m.shuffle(base, base, src.lanes.map(|n| n as u32))
        };
        if src.neg {
            m.op(127, V4, &[value])
        } else {
            value
        }
    }
}
fn merge(m: &mut Module, dst: &mut Id, src: Id, mask: u8) {
    *dst = match mask {
        0 => *dst,
        15 => src,
        _ => m.shuffle(
            *dst,
            src,
            from_fn(|n| {
                if mask & (8 >> n) == 0 {
                    n as u32
                } else {
                    4 + n as u32
                }
            }),
        ),
    };
}
impl VertexProgram {
    /// Vulkan 1.0 vertex shader. Locations match v0..v15. Set 0 binding 0
    /// is a std140 block containing c[0..192] then two normalization vectors
    /// for window coordinates and TEX0. Use a positive-height viewport.
    pub fn spirv(&self) -> Vec<u32> {
        let mut m = Module::new(Stage::Vertex);
        let mut r = Registers {
            inputs: [None; 16],
            temp: [ZEROS; 12],
            outputs: [ZEROS; 16],
            address: m.int(0),
            block: m.uniforms(0, 194),
        };
        for op in &self.ops {
            let [a, b, c] = op.abc.map(|src| r.read(&mut m, src));
            let mac = op.mac.emit(&mut m, a, b, c);
            let ilu = op.ilu.emit(&mut m, c);
            if op.mac == Mac::Arl {
                let x = m.lane(a, 0);
                let floor = m.math(8, F32, &[x]);
                let (low, high) = (m.float(-192.), m.float(192.));
                let bounded = m.math(43, F32, &[floor, low, high]);
                r.address = m.op(110, I32, &[bounded]);
            }
            let paired = op.mac != Mac::Nop && op.ilu != Ilu::Nop;
            if op.mac_mask != 0 && !(paired && op.temp == 1) {
                merge(&mut m, &mut r.temp[op.temp], mac, op.mac_mask);
            }
            if op.ilu_mask != 0 {
                let dest = if paired { 1 } else { op.temp };
                merge(&mut m, &mut r.temp[dest], ilu, op.ilu_mask);
            }
            if op.out_mask != 0 {
                merge(
                    &mut m,
                    &mut r.outputs[op.output],
                    if op.from_ilu { ilu } else { mac },
                    op.out_mask,
                );
            }
        }
        let index = m.int(192);
        let scale = m.uniform(r.block, index);
        let pos = r.outputs[0];
        let w = m.lane(pos, 3);
        // Programmable outputs already include perspective division.
        // Vulkan performs its own divide, so restore clip-space XYZ here.
        let pos = if self.fixed {
            pos
        } else {
            let restore = m.vector([w, w, w, ONE]);
            m.op(133, V4, &[pos, restore])
        };
        let bias = m.vector([w, w, ZERO, ZERO]);
        let scaled = m.op(133, V4, &[pos, scale]);
        let clip = m.op(131, V4, &[scaled, bias]);
        m.store(None, clip);
        let color = m.clamp(r.outputs[3]);
        m.store(Some(0), color);
        let index = m.int(193);
        let uv_scale = m.uniform(r.block, index);
        let tex = m.op(133, V4, &[r.outputs[9], uv_scale]);
        m.store(Some(1), tex);
        m.finish()
    }
}
impl Mac {
    fn emit(self, m: &mut Module, a: Id, b: Id, c: Id) -> Id {
        use Mac::*;
        match self {
            Nop | Arl => ZEROS,
            Mov => a,
            Mul => m.op(133, V4, &[a, b]),
            Add => m.op(129, V4, &[a, c]),
            Mad => {
                let p = m.op(133, V4, &[a, b]);
                m.op(129, V4, &[p, c])
            }
            Dp3 | Dph | Dp4 => {
                let mut value = if self == Dp4 {
                    m.op(148, F32, &[a, b])
                } else {
                    let av = m.op(79, V3, &[a, a, 0, 1, 2]);
                    let bv = m.op(79, V3, &[b, b, 0, 1, 2]);
                    m.op(148, F32, &[av, bv])
                };
                if self == Dph {
                    let w = m.lane(b, 3);
                    value = m.op(129, F32, &[value, w]);
                }
                m.splat(value)
            }
            Dst => {
                let ay = m.lane(a, 1);
                let by = m.lane(b, 1);
                let y = m.op(133, F32, &[ay, by]);
                let z = m.lane(a, 2);
                let w = m.lane(b, 3);
                m.vector([ONE, y, z, w])
            }
            Min | Max => m.math(if self == Min { 37 } else { 40 }, V4, &[a, b]),
            Slt | Sge => {
                let compare = m.op(if self == Slt { 184 } else { 190 }, B4, &[a, b]);
                m.op(169, V4, &[compare, ONES, ZEROS])
            }
        }
    }
}
impl Ilu {
    fn emit(self, m: &mut Module, c: Id) -> Id {
        use Ilu::*;
        if self == Nop {
            return ZEROS;
        }
        let x = m.lane(c, 0);
        match self {
            Nop | Mov => c,
            Rcp | Rcc => {
                let mut value = m.op(136, F32, &[ONE, x]);
                if self == Rcc {
                    let negative = m.op(184, BOOL, &[value, ZERO]);
                    let magnitude = m.math(4, F32, &[value]);
                    let (min, max) = (m.float(2f32.powi(-64)), m.float(2f32.powi(64)));
                    let clamped = m.math(43, F32, &[magnitude, min, max]);
                    let neg = m.op(127, F32, &[clamped]);
                    value = m.op(169, F32, &[negative, neg, clamped]);
                }
                m.splat(value)
            }
            Rsq => {
                let abs = m.math(4, F32, &[x]);
                let v = m.math(32, F32, &[abs]);
                m.splat(v)
            }
            Exp => {
                let whole = m.math(8, F32, &[x]);
                let base = m.math(29, F32, &[whole]);
                let fract = m.op(131, F32, &[x, whole]);
                let value = m.math(29, F32, &[x]);
                m.vector([base, fract, value, ONE])
            }
            Log => {
                let abs = m.math(4, F32, &[x]);
                let value = m.math(30, F32, &[abs]);
                let whole = m.math(8, F32, &[value]);
                let scale = m.math(29, F32, &[whole]);
                let frac = m.op(136, F32, &[abs, scale]);
                let zero = m.op(180, BOOL, &[abs, ZERO]);
                let mant = m.op(169, F32, &[zero, ONE, frac]);
                m.vector([whole, mant, value, ONE])
            }
            Lit => {
                let y = m.lane(c, 1);
                let w = m.lane(c, 3);
                let low = m.float(-127.99609);
                let high = m.float(127.99609);
                let power = m.math(43, F32, &[w, low, high]);
                let a = m.math(40, F32, &[x, ZERO]);
                let b = m.math(40, F32, &[y, ZERO]);
                let p = m.math(26, F32, &[b, power]);
                let front = m.op(186, BOOL, &[x, ZERO]);
                let specular = m.op(169, F32, &[front, p, ZERO]);
                m.vector([ONE, a, specular, ONE])
            }
        }
    }
}
