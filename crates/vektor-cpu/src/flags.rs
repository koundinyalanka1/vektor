const CF: u32 = 1;
const PF: u32 = 4;
const AF: u32 = 16;
const ZF: u32 = 64;
const SF: u32 = 128;
const OF: u32 = 2048;
const MASK: u32 = CF | PF | AF | ZF | SF | OF;

#[derive(Debug, Clone, Copy)]
pub(crate) enum Kind {
    Add,
    AddCarry,
    Sub,
    SubBorrow,
    Logic,
    Inc,
    Dec,
}
#[derive(Debug, Clone, Copy)]
struct Pending {
    kind: Kind,
    sign: u32,
    a: u32,
    b: u32,
    r: u32,
}
impl Pending {
    #[inline]
    fn carry(self, previous: u32) -> bool {
        match self.kind {
            Kind::Inc | Kind::Dec => previous & CF != 0,
            Kind::Sub => self.a < self.b,
            Kind::SubBorrow => self.a <= self.b,
            Kind::AddCarry => self.r <= self.a,
            Kind::Add => self.r < self.a,
            Kind::Logic => false,
        }
    }
    #[inline]
    fn overflow(self) -> bool {
        let differing = self.a ^ self.b;
        let signed = match self.kind {
            Kind::Sub | Kind::SubBorrow | Kind::Dec => differing,
            Kind::Logic => 0,
            _ => !differing,
        };
        signed & (self.a ^ self.r) & self.sign != 0
    }
}
#[derive(Debug, Clone, Copy)]
pub struct LazyFlags {
    bits: u32,
    pending: Option<Pending>,
}
// Pending arithmetic is a host optimization. Store architectural EFLAGS.
impl vektor_common::snapshot::Snapshot for LazyFlags {
    fn encode(&self, out: &mut Vec<u8>) {
        let mut flags = *self;
        flags.materialize().encode(out);
    }
    fn decode(
        input: &mut vektor_common::snapshot::Decoder<'_>,
    ) -> vektor_common::snapshot::StateResult<Self> {
        Ok(Self {
            bits: input.read()?,
            pending: None,
        })
    }
}

impl Default for LazyFlags {
    fn default() -> Self {
        Self {
            bits: 0x202,
            pending: None,
        }
    }
}
impl LazyFlags {
    pub(crate) fn record(&mut self, kind: Kind, a: u32, b: u32, r: u32, width: super::Width) {
        let sign = 1 << (width.bits() - 1);
        if matches!(kind, Kind::Inc | Kind::Dec) {
            // INC and DEC inherit only CF. Discard every other pending bit.
            self.bits = (self.bits & !CF) | u32::from(self.carry());
        }
        self.pending = Some(Pending {
            kind,
            a,
            b,
            r,
            sign,
        });
    }
    pub fn materialize(&mut self) -> u32 {
        if let Some(
            p @ Pending {
                kind,
                a,
                b,
                r,
                sign,
            },
        ) = self.pending.take()
        {
            let mut f = self.bits & !MASK;
            if r == 0 {
                f |= ZF
            }
            if (r as u8).count_ones() % 2 == 0 {
                f |= PF
            }
            if r & sign != 0 {
                f |= SF
            }
            if !matches!(kind, Kind::Logic) {
                f |= (a ^ b ^ r) & AF;
                f |= u32::from(p.overflow()) << 11;
                f |= u32::from(p.carry(self.bits));
            }
            self.bits = f;
        }
        self.bits
    }
    pub(crate) fn carry(&self) -> bool {
        self.pending
            .map_or(self.bits & CF != 0, |p| p.carry(self.bits))
    }
    pub(crate) fn set_carry(&mut self, carry: bool) {
        self.bits = (self.materialize() & !CF) | u32::from(carry);
    }
    pub(crate) fn set_zero(&mut self, zero: bool) {
        self.bits = (self.materialize() & !ZF) | (u32::from(zero) << 6);
    }
    pub(crate) fn load_status(&mut self, value: u32) {
        const LOW: u32 = SF | ZF | AF | PF | CF;
        self.bits = (self.materialize() & !LOW) | (value & LOW);
    }
    pub(crate) fn alignment_check(&self) -> bool {
        self.bits & (1 << 18) != 0
    }
    pub(crate) fn debug_bits(&self) -> u32 {
        self.bits & 0x10100
    }
    pub(crate) fn set_resume(&mut self, on: bool) {
        self.bits = (self.bits & !0x10000) | (u32::from(on) << 16);
    }
    pub(crate) fn virtual_mode(&self) -> bool {
        self.bits & (1 << 17) != 0
    }
    pub(crate) fn set_virtual_if(&mut self, on: bool) {
        self.bits = (self.bits & !(1 << 19)) | (u32::from(on) << 19);
    }
    pub(crate) fn load_virtual(&mut self, value: u32) {
        const MASK: u32 = (1 << 17) | (1 << 19) | (1 << 20);
        self.bits = (self.bits & !MASK) | (value & MASK);
    }
    pub(crate) fn load_flags(&mut self, value: u32, width: super::Width) {
        // Preserve VM, VIF, VIP and RF. Privileged instructions update those separately.
        let mask = 0x0024_7fd5 & width.mask();
        self.bits = (self.materialize() & !mask) | (value & mask) | 2;
    }
    pub(crate) fn float_compare(&mut self, order: Option<std::cmp::Ordering>) {
        use std::cmp::Ordering::*;
        let bits = match order {
            Some(Less) => CF,
            Some(Equal) => ZF,
            Some(Greater) => 0,
            None => CF | PF | ZF,
        };
        self.bits = (self.materialize() & !MASK) | bits;
    }
    pub(crate) fn carry_overflow(&mut self, cf: bool, of: bool) {
        self.bits = (self.materialize() & !(CF | OF)) | u32::from(cf) | (u32::from(of) << 11);
    }
    pub(crate) fn interrupts(&self) -> bool {
        self.bits & 0x200 != 0
    }
    pub(crate) fn direction(&self) -> bool {
        self.bits & 0x400 != 0
    }
    pub(crate) fn set_direction(&mut self, neg: bool) {
        self.bits = (self.bits & !0x400) | (u32::from(neg) << 10)
    }
    pub fn condition(&self, cc: u8) -> bool {
        // A Jcc, SETcc or CMOVcc often consumes a single bit before the
        // next arithmetic operation. Leave the pending record intact.
        if let Some(p) = self.pending {
            let negative = p.r & p.sign != 0;
            let yes = match cc >> 1 {
                0 => p.overflow(),
                1 => p.carry(self.bits),
                2 => p.r == 0,
                3 => p.r == 0 || p.carry(self.bits),
                4 => negative,
                5 => (p.r as u8).count_ones() % 2 == 0,
                6 => negative ^ p.overflow(),
                _ => p.r == 0 || (negative ^ p.overflow()),
            };
            return yes ^ (cc & 1 != 0);
        }
        let f = self.bits;
        let lt = (f & SF != 0) ^ (f & OF != 0);
        let yes = match cc >> 1 {
            0 => f & OF != 0,
            1 => f & CF != 0,
            2 => f & ZF != 0,
            3 => f & (CF | ZF) != 0,
            4 => f & SF != 0,
            5 => f & PF != 0,
            6 => lt,
            _ => lt || f & ZF != 0,
        };
        yes ^ (cc & 1 != 0)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn overflow_parity_and_preserved_carry() {
        let mut f = LazyFlags::default();
        f.record(Kind::Sub, 0, 1, u32::MAX, crate::Width::Dword);
        f.record(Kind::Inc, 0x7fffffff, 1, 0x80000000, crate::Width::Dword);
        assert_eq!(f.materialize() & MASK, CF | OF | SF | PF | AF);
        assert!(!f.condition(12));
        f.record(Kind::Add, u32::MAX, 1, 0, crate::Width::Dword);
        assert!(f.condition(4) && f.condition(2));
        f.record(Kind::Logic, 1, 1, 1, crate::Width::Dword);
        assert_eq!(f.materialize() & MASK, 0);
    }

    #[test]
    fn pending_conditions_match_full_flags_without_consuming_them() {
        use crate::Width::{Byte, Dword, Word};
        let mut flags = LazyFlags::default();
        let mut seed = 0x8b31_5317u32;
        let mut next = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            seed
        };
        for width in [Byte, Word, Dword] {
            for i in 0..4096 {
                let a = next() & width.mask();
                let b = if i % 11 == 0 {
                    a
                } else {
                    next() & width.mask()
                };
                let sum = a.wrapping_add(b);
                let diff = a.wrapping_sub(b);
                for (kind, rhs, r) in [
                    (Kind::Add, b, sum),
                    (Kind::Inc, 1, a.wrapping_add(1)),
                    (Kind::AddCarry, b, sum.wrapping_add(1)),
                    (Kind::Sub, b, diff),
                    (Kind::Dec, 1, a.wrapping_sub(1)),
                    (Kind::SubBorrow, b, diff.wrapping_sub(1)),
                    (Kind::Logic, b, a & b),
                ] {
                    let mut full = flags;
                    full.materialize();
                    flags.record(kind, a, rhs, r & width.mask(), width);
                    full.record(kind, a, rhs, r & width.mask(), width);
                    full.materialize();
                    for cc in 0..16 {
                        assert_eq!(flags.condition(cc), full.condition(cc), "{kind:?} cc={cc}");
                    }
                    assert_eq!(flags.carry(), full.carry());
                    assert!(flags.pending.is_some());
                }
            }
        }
    }

    #[test]
    fn all_byte_add_sub_pairs() {
        let mut flags = LazyFlags::default();
        for a in 0u8..=255 {
            for b in 0u8..=255 {
                for (kind, r, cf, of) in [
                    (
                        Kind::Add,
                        a.wrapping_add(b),
                        a.overflowing_add(b).1,
                        (a as i8).overflowing_add(b as i8).1,
                    ),
                    (
                        Kind::Sub,
                        a.wrapping_sub(b),
                        a.overflowing_sub(b).1,
                        (a as i8).overflowing_sub(b as i8).1,
                    ),
                ] {
                    flags.record(kind, a as u32, b as u32, r as u32, crate::Width::Byte);
                    let f = flags.materialize();
                    assert_eq!(
                        (f & CF != 0, f & OF != 0, f & SF != 0, f & ZF != 0),
                        (cf, of, r >= 128, r == 0)
                    );
                }
            }
        }
    }
}
