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
    Sub,
    Logic,
    Inc,
    Dec,
}
#[derive(Debug, Clone, Copy)]
struct Pending {
    kind: Kind,
    a: u32,
    b: u32,
    r: u32,
}
#[derive(Debug, Clone, Copy)]
pub struct LazyFlags {
    bits: u32,
    pending: Option<Pending>,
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
    pub(crate) fn record(&mut self, kind: Kind, a: u32, b: u32, r: u32) {
        if matches!(kind, Kind::Inc | Kind::Dec) {
            self.materialize();
        }
        self.pending = Some(Pending { kind, a, b, r });
    }
    pub fn materialize(&mut self) -> u32 {
        if let Some(Pending { kind, a, b, r }) = self.pending.take() {
            let mut f = self.bits & !MASK;
            if r == 0 {
                f |= ZF
            }
            if (r as u8).count_ones() % 2 == 0 {
                f |= PF
            }
            if (r as i32) < 0 {
                f |= SF
            }
            if !matches!(kind, Kind::Logic) {
                f |= (a ^ b ^ r) & AF;
                let overflow = match kind {
                    Kind::Sub | Kind::Dec => (a ^ b) & (a ^ r),
                    _ => !(a ^ b) & (a ^ r),
                };
                if overflow >> 31 != 0 {
                    f |= OF
                }
                f |= match kind {
                    Kind::Inc | Kind::Dec => self.bits & CF,
                    Kind::Sub => (a < b) as u32,
                    _ => (r < a) as u32,
                };
            }
            self.bits = f;
        }
        self.bits
    }
    pub fn condition(&mut self, cc: u8) -> bool {
        let f = self.materialize();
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
        f.record(Kind::Sub, 0, 1, u32::MAX);
        f.record(Kind::Inc, 0x7fffffff, 1, 0x80000000);
        assert_eq!(f.materialize() & MASK, CF | OF | SF | PF | AF);
        assert!(!f.condition(12));
        f.record(Kind::Add, u32::MAX, 1, 0);
        assert!(f.condition(4) && f.condition(2));
        f.record(Kind::Logic, 1, 1, 1);
        assert_eq!(f.materialize() & MASK, 0);
    }
}
