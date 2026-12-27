//! Protected-mode hardware tasks. The HLE scheduler never creates a TSS.
//! These switches run only when the guest installs its own descriptor tables.
use super::*;

#[derive(PartialEq, Eq, Clone, Copy)]
pub(super) enum Transfer {
    Call,
    Jump,
    Return,
}
const NT: u32 = 1 << 14;
const TS: u32 = 1 << 3;
const RF: u32 = 1 << 16;

struct Incoming {
    table: Table,
    short: bool,
    selector: u16,
    descriptor: u32,
    access: u8,
    bytes: [u8; 104],
}
impl Incoming {
    fn word(&self, offset: usize) -> u32 {
        u32::from_le_bytes(self.bytes[offset..offset + 4].try_into().unwrap())
    }
    fn read(cpu: &X86Cpu, bus: &impl Bus, sel: u16, mode: Transfer) -> GuestResult<Self> {
        let returning = mode == Transfer::Return;
        let invalid = fault(sel, if returning { 10 } else { 13 });
        if sel & !3 == 0 || sel & 4 != 0 {
            return Err(invalid);
        }
        let descriptor = cpu
            .system
            .gdt
            .and_then(|g| g.entry(sel >> 3))
            .ok_or(invalid)?;
        let [lo, hi] = pair(bus, descriptor)?;
        let d = Descriptor::decode(lo, hi);
        if !matches!(d.kind(), 1 | 3 | 9 | 11) || (d.kind() & 2 != 0) != returning {
            return Err(invalid);
        }
        if !d.present() {
            return Err(fault(sel, 11));
        }
        let short = d.kind() < 8;
        if d.limit < if short { 43 } else { 103 } {
            return Err(fault(sel, 10));
        }
        let mut bytes = [0; 104];
        if short {
            // Expand the 286 task layout into common temporary slots. It has
            // no CR3, FS, GS, I/O bitmap or debug trap field.
            let mut raw = [0; 44];
            bus.read_system(d.base, &mut raw)?;
            bytes[28..32].copy_from_slice(&cpu.system.cr[3].to_le_bytes());
            for (i, src) in raw[14..42].chunks_exact(2).enumerate() {
                let p = 32 + i * 4;
                bytes[p..p + 2].copy_from_slice(src);
                if (2..10).contains(&i) {
                    bytes[p + 2..p + 4].fill(0xff);
                }
            }
            bytes[96..98].copy_from_slice(&raw[42..44]);
        } else {
            bus.read_system(d.base, &mut bytes)?;
        }
        Ok(Self {
            table: Table {
                base: d.base,
                limit: d.limit,
            },
            short,
            selector: sel,
            descriptor,
            access: (hi >> 8) as u8,
            bytes,
        })
    }

    fn prepare(&self, cpu: &mut X86Cpu, bus: &mut impl Bus, mode: Transfer) -> GuestResult<()> {
        let flags = self.word(36);
        cpu.system.task_trap = self.bytes[100] & 1 != 0;
        let cr3 = self.word(28);
        cpu.system.cr[3] = if cpu.system.cr[4] & 32 != 0 {
            cr3 & !31
        } else {
            cr3 & 0xfffff018
        };
        cpu.system.cr[0] |= TS;
        cpu.system.dr[7] &= !0x155; // local breakpoint enables, local exact
        cpu.system.tr = self.selector;
        cpu.system.short_task = self.short;
        cpu.system.task = Some(self.table);
        cpu.set_access(bus, 0);
        let ldtr = self.word(96) as u16;
        cpu.system.ldt = if ldtr & !3 == 0 {
            Table::default()
        } else {
            if ldtr & 4 != 0 {
                return Err(fault(ldtr, 10));
            }
            let d = cpu
                .descriptor(bus, ldtr)?
                .filter(|d| d.kind() == 2 && d.present())
                .ok_or_else(|| fault(ldtr, 10))?;
            Table {
                base: d.base,
                limit: d.limit,
            }
        };
        cpu.system.ldtr = ldtr;
        let selectors: [u16; 6] = std::array::from_fn(|i| self.word(72 + i * 4) as u16);
        cpu.gpr = std::array::from_fn(|i| self.word(40 + 4 * i));
        cpu.eip = self.word(32);
        let flags = if mode == Transfer::Call {
            flags | NT
        } else {
            flags
        };
        if flags & (1 << 17) != 0 {
            return cpu
                .enter_v86(cpu.eip, flags, cpu.gpr[ESP], selectors)
                .map(|_| ());
        }
        cpu.flags.load_virtual(flags);
        let cs = selectors[1];
        let level = cs & 3;
        let code = cpu.descriptor(bus, cs)?.ok_or_else(|| fault(cs, 10))?;
        if code.kind() < 24
            || (if code.conforming() {
                code.dpl() > level
            } else {
                code.dpl() != level
            })
        {
            return Err(fault(cs, 10));
        }
        if !code.present() {
            return Err(fault(cs, 11));
        }
        if cpu.eip > code.limit {
            return Err(Fault::Protection(0));
        }
        cpu.install(1, cs, code.base);
        cpu.system.bounds[1] = code.into();
        let ss = selectors[2];
        let stack = cpu.check_stack(bus, ss, level, true)?;
        cpu.install(2, ss, stack.base);
        cpu.system.bounds[2] = stack.into();
        for i in [0, 3, 4, 5] {
            let sel = selectors[i];
            let d = cpu.segment(bus, i as u8, sel).map_err(|e| {
                if matches!(e, Fault::Protection(_)) {
                    fault(sel, 10)
                } else {
                    e
                }
            })?;
            cpu.install(i as u8, sel, d.base);
            cpu.system.bounds[i] = d.into();
        }
        cpu.system.shadow = 0;
        cpu.flags.load_flags(flags, Dword);
        cpu.flags.set_resume(flags & RF != 0);
        Ok(())
    }
}

impl X86Cpu {
    pub(in crate::protected) fn return_task(
        &mut self,
        bus: &mut impl Bus,
        ret: u32,
    ) -> GuestResult<u32> {
        let t = self.task(bus)?.ok_or_else(|| fault(self.system.tr, 10))?;
        let mut link = [0; 2];
        bus.read_system(t.base, &mut link)?;
        self.switch_task(bus, u16::from_le_bytes(link), Transfer::Return, ret, None)
    }
    pub(super) fn switch_task(
        &mut self,
        bus: &mut impl Bus,
        sel: u16,
        mode: Transfer,
        ret: u32,
        error: Option<u32>,
    ) -> GuestResult<u32> {
        let tr = self.system.tr;
        let outgoing = self
            .task(bus)?
            .filter(|t| t.limit >= if self.system.short_task { 43 } else { 103 })
            .ok_or_else(|| fault(tr, 10))?;
        if tr & !3 == sel & !3 {
            return Err(fault(sel, 13));
        }
        let target = Incoming::read(self, bus, sel, mode)?;
        let old_gdt = self
            .system
            .gdt
            .and_then(|g| g.entry(tr >> 3))
            .ok_or_else(|| fault(tr, 10))?;
        let mut access = [0; 1];
        bus.read_system(old_gdt.wrapping_add(5), &mut access)?;
        let mut words = [0; 16];
        words[0] = ret;
        words[1] = self.flags.materialize()
            & if mode == Transfer::Return {
                !NT
            } else {
                u32::MAX
            };
        words[2..10].copy_from_slice(&self.gpr);
        words[10..].copy_from_slice(&self.system.selectors.map(u32::from));
        let save = outgoing
            .base
            .wrapping_add(if self.system.short_task { 14 } else { 32 });
        let full = words.map(u32::to_le_bytes);
        let compact = words.map(|v| (v as u16).to_le_bytes());
        let data = if self.system.short_task {
            &compact.as_flattened()[..28]
        } else {
            full.as_flattened()
        };
        let mut next = self.clone();
        // Resolve target descriptors in its address space. Validate writes
        // before publishing either TSS and retain the old CPU on failure.
        let stage = (|| {
            next_prepare(&target, &mut next, bus, mode, error)?;
            self.set_access(bus, 0);
            bus.validate_write(save, data.len())?;
            if mode == Transfer::Call {
                bus.validate_write(target.table.base, 2)?;
            }
            if mode != Transfer::Call {
                bus.validate_write(old_gdt.wrapping_add(5), 1)?;
            }
            if mode != Transfer::Return {
                bus.validate_write(target.descriptor.wrapping_add(5), 1)?;
            }
            bus.write_bytes(save, data)?;
            if mode == Transfer::Call {
                bus.write_bytes(target.table.base, &tr.to_le_bytes())?;
            }
            if mode != Transfer::Call {
                bus.write_bytes(old_gdt.wrapping_add(5), &[access[0] & !2])?;
            }
            if mode != Transfer::Return {
                bus.write_bytes(target.descriptor.wrapping_add(5), &[target.access | 2])?;
            }
            next.configure_pages(bus);
            if let Some(code) = error {
                next.push(code, if target.short { Word } else { Dword }, bus)?;
            }
            Ok(())
        })();
        if let Err(e) = stage {
            self.configure_pages(bus);
            return Err(e);
        }
        *self = next;
        Ok(self.eip)
    }
}
fn next_prepare(
    target: &Incoming,
    next: &mut X86Cpu,
    bus: &mut impl Bus,
    mode: Transfer,
    error: Option<u32>,
) -> GuestResult<()> {
    target.prepare(next, bus, mode)?;
    if error.is_some() {
        next.configure_pages(bus);
        let size = if target.short { 2usize } else { 4 };
        let sp = next.stack_adjust(next.gpr[ESP], (size as u32).wrapping_neg());
        bus.validate_write(next.stack_address(sp, size, true)?, size)?;
    }
    Ok(())
}
