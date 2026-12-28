//! Per-fragment tests and color operations for fixed-point Z24S8 targets.
use super::graph::Kelvin;
use vektor_common::{
    Fault, GuestResult,
    snapshot::{Decoder, Snapshot, StateResult},
};

pub(super) struct Tests {
    pub alpha: bool,
    alpha_func: u32,
    alpha_ref: u8,
    pub stencil: bool,
    stencil_func: u32,
    stencil_ref: u8,
    read_mask: u8,
    write_mask: u8,
    write_enable: bool,
    ops: [u32; 3],
    pub logic: bool,
    logic_op: u32,
    constant: [u8; 4],
}

impl Default for Tests {
    fn default() -> Self {
        Self {
            alpha: false,
            alpha_func: 0x207,
            alpha_ref: 0,
            stencil: false,
            stencil_func: 0x207,
            stencil_ref: 0,
            read_mask: 255,
            write_mask: 255,
            write_enable: false,
            ops: [0x1e00; 3],
            logic: false,
            logic_op: 0x1503,
            constant: [0; 4],
        }
    }
}
impl Snapshot for Tests {
    fn encode(&self, out: &mut Vec<u8>) {
        self.alpha.encode(out);
        self.alpha_func.encode(out);
        self.alpha_ref.encode(out);
        self.stencil.encode(out);
        self.stencil_func.encode(out);
        self.stencil_ref.encode(out);
        self.read_mask.encode(out);
        self.write_mask.encode(out);
        self.write_enable.encode(out);
        self.ops.encode(out);
        self.logic.encode(out);
        self.logic_op.encode(out);
        self.constant.encode(out);
    }
    fn decode(d: &mut Decoder<'_>) -> StateResult<Self> {
        if d.version() < 15 {
            return Ok(Self::default());
        }
        Ok(Self {
            alpha: d.read()?,
            alpha_func: d.read()?,
            alpha_ref: d.read()?,
            stencil: d.read()?,
            stencil_func: d.read()?,
            stencil_ref: d.read()?,
            read_mask: d.read()?,
            write_mask: d.read()?,
            write_enable: d.read()?,
            ops: d.read()?,
            logic: d.read()?,
            logic_op: d.read()?,
            constant: d.read()?,
        })
    }
}
impl Tests {
    pub fn set(&mut self, offset: u16, value: u32) -> GuestResult<()> {
        match offset {
            0x290 if value & !0x11_0001 == 0 => self.write_enable = value & 1 != 0,
            0x290 => return Err(Fault::Unsupported("Kelvin CONTROL0 options")),
            0x300 => self.alpha = value != 0,
            0x32c => self.stencil = value != 0,
            0x33c => self.alpha_func = value,
            0x340 => self.alpha_ref = value as u8,
            0x34c => self.constant = value.to_le_bytes(),
            0x360 => self.write_mask = value as u8,
            0x364 => self.stencil_func = value,
            0x368 => self.stencil_ref = value as u8,
            0x36c => self.read_mask = value as u8,
            0x370..=0x378 => self.ops[usize::from(offset - 0x370) / 4] = value,
            0x17bc => self.logic = value != 0,
            0x17c0 => self.logic_op = value,
            _ => return Err(Fault::InvalidPacket(offset.into())),
        }
        Ok(())
    }
    pub fn validate(&self, g: &Kelvin) -> GuestResult<()> {
        for (enabled, func) in [
            (self.alpha, self.alpha_func),
            (self.stencil, self.stencil_func),
            (g.depth_test, g.depth_func),
        ] {
            if enabled && !(0x200..=0x207).contains(&func) {
                return Err(Fault::Unsupported("Kelvin test function"));
            }
        }
        if self.stencil
            && !self
                .ops
                .iter()
                .all(|op| matches!(op, 0 | 0x1e00..=0x1e03 | 0x150a | 0x8507 | 0x8508))
        {
            return Err(Fault::Unsupported("Kelvin stencil operation"));
        }
        if self.logic {
            if !(0x1500..=0x150f).contains(&self.logic_op) {
                return Err(Fault::Unsupported("Kelvin logic operation"));
            }
        } else if g.blend
            && (!matches!(g.equation, 0x8006..=0x8008 | 0x800a | 0x800b)
                || ![g.src, g.dst]
                    .iter()
                    .all(|v| matches!(v,0|1|0x300..=0x308|0x8001..=0x8004)))
        {
            return Err(Fault::Unsupported("Kelvin blend state"));
        }
        Ok(())
    }
    // The scalar pass owns guest Z24S8, including the stencil updates.
    // Host D32 replay is valid only if stencil cannot reject a fragment.
    pub fn stencil_unconditional(&self) -> bool {
        !self.stencil || self.stencil_func == 0x207
    }
    #[inline]
    pub fn alpha_passes(&self, a: u8) -> bool {
        !self.alpha || compare(self.alpha_func, a.into(), self.alpha_ref.into())
    }
}

#[inline]
fn compare(function: u32, source: u32, stored: u32) -> bool {
    match function {
        0x201 => source < stored,
        0x202 => source == stored,
        0x203 => source <= stored,
        0x204 => source > stored,
        0x205 => source != stored,
        0x206 => source >= stored,
        0x207 => true,
        _ => false,
    }
}

/// Straight source alpha with complementary destination weight. Widen
/// the four channels into separate 16-bit lanes before multiplying.
/// The largest rounded lane is 255² + 128 + 254, so no carry can cross.
#[inline]
pub(super) fn blend_alpha(src: u32, dst: u32) -> u32 {
    const BYTES: u64 = 0x00ff_00ff_00ff_00ff;
    let widen = |v: u32| (u64::from(v) | (u64::from(v) << 24)) & BYTES;
    let a = u64::from(src >> 24);
    let sum = widen(src) * a + widen(dst) * (255 - a) + 0x0080_0080_0080_0080;
    // Exact round-to-nearest division by 255 over [0, 255²].
    let channels = ((sum + ((sum >> 8) & BYTES)) >> 8) & BYTES;
    channels as u32 | (channels >> 24) as u32
}

impl Kelvin {
    #[inline]
    pub(super) fn uses_source_alpha(&self) -> bool {
        self.blend
            && !self.tests.logic
            && self.equation == 0x8006
            && self.src == 0x302
            && self.dst == 0x303
    }

    /// Returns color visibility and the complete, masked Z24S8 word.
    #[inline]
    pub(super) fn test_zeta(&self, z: u32, old: u32) -> (bool, u32) {
        let t = &self.tests;
        let s = old as u8;
        let stencil_ok = !t.stencil
            || compare(
                t.stencil_func,
                (t.stencil_ref & t.read_mask).into(),
                (s & t.read_mask).into(),
            );
        let pass = stencil_ok && (!self.depth_test || compare(self.depth_func, z, old >> 8));
        let mut next = if pass && self.depth_test && self.depth_write {
            (z << 8) | u32::from(s)
        } else {
            old
        };
        if t.stencil && t.write_enable {
            let op = t.ops[usize::from(stencil_ok) + usize::from(pass)];
            let value = match op {
                0 => 0,
                0x1e01 => t.stencil_ref,
                0x1e02 => s.saturating_add(1),
                0x1e03 => s.saturating_sub(1),
                0x150a => !s,
                0x8507 => s.wrapping_add(1),
                0x8508 => s.wrapping_sub(1),
                _ => s,
            };
            next ^= u32::from((value ^ s) & t.write_mask);
        }
        (pass, next)
    }

    #[inline]
    pub(super) fn combine(&self, src: [u8; 4], old: u32) -> u32 {
        if self.tests.logic {
            let s = u32::from_le_bytes(src);
            return match self.tests.logic_op {
                0x1500 => 0,
                0x1501 => s & old,
                0x1502 => s & !old,
                0x1503 => s,
                0x1504 => !s & old,
                0x1505 => old,
                0x1506 => s ^ old,
                0x1507 => s | old,
                0x1508 => !(s | old),
                0x1509 => !(s ^ old),
                0x150a => !old,
                0x150b => s | !old,
                0x150c => !s,
                0x150d => !s | old,
                0x150e => !(s & old),
                _ => u32::MAX,
            };
        }
        if self.uses_source_alpha() {
            return blend_alpha(u32::from_le_bytes(src), old);
        }
        u32::from_le_bytes(if self.blend {
            self.blend_color(src, old.to_le_bytes())
        } else {
            src
        })
    }
    fn blend_color(&self, src: [u8; 4], dst: [u8; 4]) -> [u8; 4] {
        let c = self.tests.constant;
        std::array::from_fn(|i| {
            let factor = |mode: u32| -> u32 {
                u32::from(match mode {
                    0 => 0,
                    1 => 255,
                    0x300 => src[i],
                    0x301 => 255 - src[i],
                    0x302 => src[3],
                    0x303 => 255 - src[3],
                    0x304 => dst[3],
                    0x305 => 255 - dst[3],
                    0x306 => dst[i],
                    0x307 => 255 - dst[i],
                    0x308 if i == 3 => 255,
                    0x308 => src[3].min(255 - dst[3]),
                    0x8001 => c[i],
                    0x8002 => 255 - c[i],
                    0x8003 => c[3],
                    _ => 255 - c[3],
                })
            };
            let a = src[i] as u32 * factor(self.src);
            let b = dst[i] as u32 * factor(self.dst);
            let combined = match self.equation {
                0x8007 => return src[i].min(dst[i]),
                0x8008 => return src[i].max(dst[i]),
                0x800a => a.saturating_sub(b),
                0x800b => b.saturating_sub(a),
                _ => a + b,
            };
            ((combined + 127) / 255).min(255) as u8
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn packed_source_alpha_matches_channel_arithmetic() {
        for a in 0..=255u32 {
            for x in 0..=255u32 {
                for y in 0..=255u32 {
                    let src = (a << 24) | (x << 16) | ((255 - y) << 8) | y;
                    let dst = (x << 24) | (y << 16) | (x << 8) | (255 - x);
                    let mix = |s, d| (s * a + d * (255 - a) + 127) / 255;
                    let expected = (mix(a, x) << 24)
                        | (mix(x, y) << 16)
                        | (mix(255 - y, x) << 8)
                        | mix(y, 255 - x);
                    assert_eq!(blend_alpha(src, dst), expected);
                }
            }
        }
    }
    #[test]
    fn wrapping_saturation_and_state_restore() {
        let mut g = Kelvin::default();
        for (o, v) in [(0x290, 1), (0x32c, 1), (0x378, 0x8507)] {
            g.tests.set(o, v).unwrap();
        }
        let mut buf = vec![];
        g.tests.encode(&mut buf);
        g.tests = Decoder::with_version(&buf, 15).read().unwrap();
        assert_eq!(g.test_zeta(5, 0x42ff), (true, 0x4200));
        for (op, from, to) in [
            (0x8508, 0, 255),
            (0x1e02, 255, 255),
            (0x1e03, 0, 0),
            (0x1e00, 33, 33),
            (0, 33, 0),
        ] {
            g.tests.set(0x378, op).unwrap();
            assert_eq!(g.test_zeta(3, from), (true, to));
        }
        g.tests = Decoder::with_version(&[], 14).read().unwrap();
        assert!(!g.tests.stencil);
    }
    #[test]
    fn logic_operations_cover_all_two_input_truth_tables() {
        let mut g = Kelvin::default();
        g.tests.set(0x17bc, 1).unwrap();
        for op in 0..16 {
            g.tests.set(0x17c0, 0x1500 + op).unwrap();
            assert_eq!(g.combine([3; 4], 5) & 15, op);
        }
    }
}
