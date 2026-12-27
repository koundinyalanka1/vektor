//! DR0–DR3 linear and I/O breakpoints. The common case stays on the
//! original bus. Only instrument accesses while the guest requests debugging.
use super::{Bus, GuestResult, MicroOp, SysOp, X86Cpu};
use crate::{IntOp, Op};
use std::cell::Cell;
use vektor_common::CodeStamp;

const TF: u32 = 1 << 8;
const RF: u32 = 1 << 16;
const GD: u32 = 1 << 13;
const BD: u32 = 1 << 13;
const BS: u32 = 1 << 14;

struct Watch<'a, B> {
    inner: &'a mut B,
    dr: [u32; 8],
    io: bool,
    hits: Cell<u32>,
    alignment: Option<usize>,
}
#[derive(PartialEq, Eq, Clone, Copy)]
enum Access {
    Code,
    Read,
    Write,
    Port,
}
impl<B> Watch<'_, B> {
    fn check(&self, addr: u32, len: usize, access: Access) {
        if len == 0 || (access == Access::Port && !self.io) {
            return;
        }
        for n in 0..4 {
            if self.dr[7] & (3 << (n * 2)) == 0 {
                continue;
            }
            let ctrl = self.dr[7] >> (16 + n * 4);
            let matches = match ctrl & 3 {
                0 => access == Access::Code,
                1 => access == Access::Write,
                2 => access == Access::Port,
                _ => matches!(access, Access::Read | Access::Write),
            };
            if !matches {
                continue;
            }
            // 10b is reserved on the 32-bit Pentium III.
            let size = if access == Access::Code {
                1
            } else {
                match (ctrl >> 2) & 3 {
                    0 => 1,
                    1 => 2,
                    3 => 4,
                    _ => continue,
                }
            };
            let base = self.dr[n] & !(size - 1);
            if (base.wrapping_sub(addr) as usize) < len || addr.wrapping_sub(base) < size {
                self.hits.set(self.hits.get() | (1 << n));
            }
        }
    }
}
impl<B: Bus> Watch<'_, B> {
    fn check_alignment(&self, p: u32, len: usize, write: bool) -> GuestResult<()> {
        let Some(unit) = self.alignment else {
            return Ok(());
        };
        // Bulk stack instructions operate on individual operands. MOVUPS
        // permits any alignment. MOVAPS and FXSAVE check #GP themselves.
        let n = if unit != 0 {
            unit
        } else {
            match len {
                2 | 10 | 14 | 94 => 2,
                4 | 28 | 108 => 4,
                8 => 8,
                _ => 1,
            }
        };
        if p as usize & (n - 1) == 0 {
            return Ok(());
        }
        // A split or protected page wins over #AC, including for stores.
        if write {
            self.inner.validate_write(p, len)?;
        } else {
            self.inner.validate_read(p, len)?;
        }
        Err(vektor_common::Fault::Segment {
            vector: 17,
            code: 0,
        })
    }
}
impl<B: Bus> Bus for Watch<'_, B> {
    fn set_paging(&mut self, config: Option<vektor_common::Paging>) {
        self.alignment = None; // implicit privilege-stack frames
        self.inner.set_paging(config);
    }
    fn page_present(&self, p: u32) -> bool {
        self.inner.page_present(p)
    }
    fn fetch8(&self, p: u32) -> GuestResult<u8> {
        self.inner.fetch8(p)
    }
    fn stamp(&self, p: u32) -> GuestResult<CodeStamp> {
        self.inner.stamp(p)
    }
    fn validate_read(&self, p: u32, n: usize) -> GuestResult<()> {
        self.inner.validate_read(p, n)
    }
    fn validate_write(&self, p: u32, n: usize) -> GuestResult<()> {
        self.check_alignment(p, n, true)?;
        self.inner.validate_write(p, n)
    }
    fn read_system(&self, p: u32, out: &mut [u8]) -> GuestResult<()> {
        self.inner.read_system(p, out)
    }
    fn read_bytes(&self, p: u32, out: &mut [u8]) -> GuestResult<()> {
        self.check_alignment(p, out.len(), false)?;
        self.inner.read_bytes(p, out)?;
        self.check(p, out.len(), Access::Read);
        Ok(())
    }
    fn write_bytes(&mut self, p: u32, data: &[u8]) -> GuestResult<()> {
        self.check_alignment(p, data.len(), true)?;
        self.inner.write_bytes(p, data)?;
        self.check(p, data.len(), Access::Write);
        Ok(())
    }
    fn read32(&mut self, p: u32) -> GuestResult<u32> {
        self.check_alignment(p, 4, false)?;
        let val = self.inner.read32(p)?;
        self.check(p, 4, Access::Read);
        Ok(val)
    }
    fn write32(&mut self, p: u32, val: u32) -> GuestResult<()> {
        self.check_alignment(p, 4, true)?;
        self.inner.write32(p, val)?;
        self.check(p, 4, Access::Write);
        Ok(())
    }
    fn io_read(&mut self, p: u16, n: usize) -> GuestResult<u32> {
        let val = self.inner.io_read(p, n)?;
        self.check(p.into(), n, Access::Port);
        Ok(val)
    }
    fn io_write(&mut self, p: u16, n: usize, val: u32) -> GuestResult<()> {
        self.inner.io_write(p, n, val)?;
        self.check(p.into(), n, Access::Port);
        Ok(())
    }
}
impl X86Cpu {
    fn alignment_enabled(&self) -> bool {
        self.system.cr[0] & (1 << 18) != 0 && self.cpl() == 3 && self.flags.alignment_check()
    }
    #[inline]
    pub(crate) fn debug_active(&self) -> bool {
        self.system.dr[7] & (GD | 255) != 0
            || self.flags.debug_bits() != 0
            || self.alignment_enabled()
    }
    pub(super) fn debug_gate(
        &mut self,
        bus: &mut impl Bus,
        reason: u32,
        fault: bool,
    ) -> GuestResult<()> {
        let old = self.flags;
        self.flags.set_resume(fault);
        let pc = match self.interrupt(bus, 1, self.eip) {
            Ok(v) => v,
            Err(e) => {
                self.flags = old;
                return Err(e);
            }
        };
        self.system.dr[6] = (self.system.dr[6] & !15) | reason;
        self.system.dr[7] &= !GD;
        self.system.halted = false;
        self.eip = pc;
        Ok(())
    }
    #[inline(never)]
    pub(crate) fn debug_step(
        &mut self,
        i: MicroOp,
        bus: &mut impl Bus,
        fast: bool,
    ) -> GuestResult<Option<u16>> {
        let flags = self.flags.debug_bits();
        let mut watch = Watch {
            inner: bus,
            dr: self.system.dr,
            io: self.system.cr[4] & 8 != 0,
            hits: Cell::new(0),
            alignment: self.alignment_enabled().then_some(match i.op {
                Op::Integer(IntOp::Enter(_) | IntOp::PushAll | IntOp::PopAll)
                | Op::System(SysOp::Bound) => i.width.bytes(),
                _ => 0,
            }),
        };
        if flags & RF == 0 && self.system.shadow != 3 {
            watch.check(self.code_segment().linear(self.eip), 1, Access::Code);
            if watch.hits.get() != 0 {
                self.debug_gate(watch.inner, watch.hits.get(), true)?;
                return Ok(None);
            }
        }
        if self.system.dr[7] & GD != 0
            && matches!(i.op, Op::System(SysOp::Special { debug: true, .. }))
        {
            self.debug_gate(watch.inner, BD, true)?;
            return Ok(None);
        }
        let pc = self.eip;
        let trap = self.execute(i, &mut watch, fast)?;
        let repeat = matches!(
            i.op,
            Op::String { .. }
                | Op::System(SysOp::Port {
                    string: Some(_),
                    ..
                })
        ) && self.eip == pc;
        if !repeat && !matches!(i.op, Op::System(SysOp::Return { flags: true, .. })) {
            self.flags.set_resume(false);
        }
        // MOV/POP SS delays debugging until the following instruction.
        // Software interrupt stack writes are not guest data accesses.
        if self.system.task_trap
            || self.system.shadow == 4
            || matches!(i.op, Op::System(SysOp::Interrupt(..))) && self.eip != i.next
        {
            return Ok(trap);
        }
        let hits = watch.hits.get() | if flags & TF != 0 { BS } else { 0 };
        if hits != 0 {
            self.debug_gate(watch.inner, hits, false)?;
            return Ok(None);
        }
        Ok(trap)
    }
}
