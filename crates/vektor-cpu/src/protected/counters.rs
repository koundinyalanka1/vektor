//! P6 performance counter register interface. Count deterministic guest
//! events only. Host elapsed time and PMU state never enter the guest.
use super::{Decoder, Snapshot, StateResult, SysOp};
use crate::{Fault, GuestResult, OP_CYCLES, Op, X86Cpu};

const MASK: u64 = (1 << 40) - 1;
const ENABLE: u32 = 1 << 22;
#[derive(Default, Debug, Clone)]
pub(super) struct Counters {
    values: [u64; 2],
    selectors: [u32; 2],
    prior: [bool; 2],
}
impl Snapshot for Counters {
    fn encode(&self, out: &mut Vec<u8>) {
        self.values.encode(out);
        self.selectors.encode(out);
        self.prior.encode(out);
    }
    fn decode(d: &mut Decoder<'_>) -> StateResult<Self> {
        if d.version() < 18 {
            return Ok(Self::default());
        }
        let values = d.read::<[u64; 2]>()?;
        if values.iter().any(|&n| n > MASK) {
            return Err(vektor_common::snapshot::StateError::Corrupt);
        }
        Ok(Self {
            values,
            selectors: d.read()?,
            prior: d.read()?,
        })
    }
}
impl Counters {
    pub(super) fn msr(&mut self, id: u32, write: bool, v: u64) -> GuestResult<u64> {
        let i = (id & 1) as usize;
        match id {
            0xc1 | 0xc2 => {
                // P6 WRMSR sign-extends the low 32 bits into the 40-bit counter.
                let n = (id - 0xc1) as usize;
                if write {
                    self.values[n] = (v as i32 as u64) & MASK;
                }
                Ok(self.values[n])
            }
            0x186 | 0x187 => {
                if write {
                    // EVNTSEL0.EN controls both counters. Interrupt and pin
                    // control outputs have no emulated destination yet.
                    if v >> 32 != 0 || v & 0x00380000 != 0 || i == 1 && v & u64::from(ENABLE) != 0 {
                        return Err(Fault::Protection(0));
                    }
                    self.selectors[i] = v as u32;
                    self.prior[i] = false;
                }
                Ok(u64::from(self.selectors[i]))
            }
            _ => Err(Fault::Protection(0)),
        }
    }
}
impl X86Cpu {
    pub(super) fn rdpmc(&mut self) -> GuestResult<()> {
        if self.system.selectors[1] & 3 != 0 && self.system.cr[4] & (1 << 8) == 0 {
            return Err(Fault::Protection(0));
        }
        let v = *self
            .system
            .counters
            .values
            .get(self.gpr[1] as usize)
            .ok_or(Fault::Protection(0))?;
        self.gpr[0] = v as u32;
        self.gpr[2] = (v >> 32) as u32;
        Ok(())
    }
    pub(crate) fn read_timestamp(&self) -> GuestResult<u64> {
        if self.system.selectors[1] & 3 != 0 && self.system.cr[4] & 4 != 0 {
            return Err(Fault::Protection(0));
        }
        Ok(self.timestamp())
    }
    #[inline]
    pub(crate) fn retired(&mut self, op: Op, next: u32) {
        if self.system.counters.selectors[0] & ENABLE != 0 {
            self.count_events(op, next)
        }
    }
    #[inline(never)]
    fn count_events(&mut self, op: Op, next: u32) {
        if matches!(op, Op::System(SysOp::Msr(true))) {
            return;
        }
        let repeated = next == self.eip
            && matches!(
                op,
                Op::String { .. }
                    | Op::System(SysOp::Port {
                        string: Some(_),
                        ..
                    })
            );
        let branch = matches!(
            op,
            Op::Branch(_)
                | Op::Loop(..)
                | Op::Jump
                | Op::Call
                | Op::Import(_)
                | Op::Return
                | Op::System(SysOp::Far(_) | SysOp::Return { .. })
        );
        let mode = if self.system.selectors[1] & 3 == 0 {
            1 << 17
        } else {
            1 << 16
        };
        let c = &mut self.system.counters;
        for i in 0..2 {
            let s = c.selectors[i];
            if s & mode == 0 {
                continue;
            }
            let events = match s as u8 {
                0x79 => OP_CYCLES,            // CPU_CLK_UNHALTED
                0xc0 => u64::from(!repeated), // INST_RETIRED
                0xc4 => u64::from(branch),    // BR_INST_RETIRED
                _ => continue,
            };
            let threshold = u64::from(s >> 24);
            let invert = s & (1 << 23) != 0;
            let edge = s & (1 << 18) != 0;
            let active = (events >= threshold.max(1)) ^ invert;
            let increment = if edge {
                u64::from(active && !c.prior[i])
            } else if threshold != 0 || invert {
                u64::from(active)
            } else {
                events
            };
            c.prior[i] = active;
            c.values[i] = (c.values[i] + increment) & MASK;
        }
    }
}
