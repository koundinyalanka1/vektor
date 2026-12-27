//! Protected-mode privilege changes, interrupt stack selection and I/O checks.
use super::*;
mod task;
mod v86;
use task::Transfer;

pub(super) fn pair(bus: &impl Bus, address: u32) -> GuestResult<[u32; 2]> {
    let mut bytes = [0; 8];
    bus.read_system(address, &mut bytes)?;
    Ok([
        u32::from_le_bytes(bytes[..4].try_into().unwrap()),
        u32::from_le_bytes(bytes[4..].try_into().unwrap()),
    ])
}
pub(super) fn fault(selector: u16, vector: u8) -> Fault {
    let code = u32::from(selector & !3);
    if vector == 13 {
        Fault::Protection(code)
    } else {
        Fault::Segment { vector, code }
    }
}
impl Descriptor {
    fn dpl(self) -> u16 {
        ((self.rights >> 13) & 3) as u16
    }
    fn present(self) -> bool {
        self.rights & 0x8000 != 0
    }
    fn conforming(self) -> bool {
        self.kind() >= 28
    }
}
impl X86Cpu {
    pub(super) fn cpl(&self) -> u16 {
        if self.real() {
            0
        } else if self.flags.virtual_mode() {
            3
        } else {
            self.system.selectors[1] & 3
        }
    }
    pub(super) fn effective_selector(&self, sel: u16) -> u16 {
        (sel & !3) | (sel & 3).max(self.cpl())
    }
    pub(super) fn iopl(&mut self) -> u16 {
        ((self.flags.materialize() >> 12) & 3) as u16
    }
    pub(crate) fn restore_flags(&mut self, word: u32, width: Width) {
        let old = self.flags.materialize();
        let mut keep = if self.cpl() == 0 { 0 } else { 0x3000 };
        if self.cpl() > self.iopl() {
            keep |= 0x200;
        }
        self.flags.load_flags((word & !keep) | (old & keep), width);
    }
    pub(super) fn set_access(&self, bus: &mut impl Bus, level: u16) {
        bus.set_paging(self.paging_for(level));
    }
    pub fn paging(&self) -> Option<vektor_common::Paging> {
        self.paging_for(self.cpl())
    }
    fn paging_for(&self, level: u16) -> Option<vektor_common::Paging> {
        let cr = self.system.cr;
        let enabled = cr[0] >> 31 != 0;
        (!enabled || cr[3] & !31 != 0).then_some(vektor_common::Paging {
            enabled,
            cr3: cr[3],
            cr4: cr[4],
            user: level == 3,
            write_protect: cr[0] & (1 << 16) != 0,
        })
    }
    pub(super) fn segment(&self, bus: &impl Bus, s: u8, sel: u16) -> GuestResult<Descriptor> {
        if sel & !3 == 0 && !matches!(s, 1 | 2) {
            return Ok(Descriptor {
                base: 0,
                limit: 0,
                rights: 0,
            });
        }
        let d = self.descriptor(bus, sel)?.ok_or_else(|| fault(sel, 13))?;
        let ok = match s {
            1 => {
                d.kind() >= 24
                    && if d.conforming() {
                        d.dpl() <= self.cpl()
                    } else {
                        sel & 3 <= self.cpl() && d.dpl() == self.cpl()
                    }
            }
            2 => d.dpl() == self.cpl() && sel & 3 == self.cpl() && d.accessible(sel, true),
            _ => d.accessible(self.effective_selector(sel), false),
        };
        if !ok {
            return Err(fault(sel, 13));
        }
        if !d.present() {
            return Err(fault(sel, if s == 2 { 12 } else { 11 }));
        }
        Ok(d)
    }

    fn task(&self, bus: &impl Bus) -> GuestResult<Option<Table>> {
        if self.system.task.is_some() {
            return Ok(self.system.task);
        }
        // Before state v22 only the visible TR selector was stored.
        Ok(self
            .descriptor(bus, self.system.tr)?
            .filter(|d| d.kind() == 11 && d.present())
            .map(|d| Table {
                base: d.base,
                limit: d.limit,
            }))
    }
    pub(super) fn check_io(&mut self, bus: &impl Bus, port: u16, width: Width) -> GuestResult<()> {
        if !self.flags.virtual_mode() && self.cpl() <= self.iopl() {
            return Ok(());
        }
        let deny = Fault::Protection(0);
        if self.system.short_task {
            return Err(deny);
        }
        let t = self.task(bus)?.filter(|t| t.limit >= 103).ok_or(deny)?;
        let mut raw = [0; 2];
        bus.read_system(t.base.wrapping_add(102), &mut raw)?;
        let p = u32::from(u16::from_le_bytes(raw)) + u32::from(port / 8);
        if p + 1 > t.limit {
            return Err(deny);
        }
        bus.read_system(t.base.wrapping_add(p), &mut raw)?;
        if (u16::from_le_bytes(raw) >> (port & 7)) & ((1 << width.bytes()) - 1) != 0 {
            return Err(deny);
        }
        Ok(())
    }
    fn check_stack(
        &self,
        bus: &impl Bus,
        ss: u16,
        level: u16,
        from_task: bool,
    ) -> GuestResult<Descriptor> {
        let bad = fault(ss, if from_task { 10 } else { 13 });
        let d = self.descriptor(bus, ss)?.ok_or(bad)?;
        if d.dpl() != level || ss & 3 != level || !d.accessible(ss, true) {
            return Err(bad);
        }
        if !d.present() {
            return Err(fault(ss, 12));
        }
        Ok(d)
    }
    fn task_stack(&self, bus: &impl Bus, level: u16) -> GuestResult<(u32, u16, Descriptor)> {
        if self.system.short_task {
            let at = 2 + u32::from(level) * 4;
            let t = self
                .task(bus)?
                .filter(|t| t.limit >= at + 3)
                .ok_or_else(|| fault(self.system.tr, 10))?;
            let mut bytes = [0; 4];
            bus.read_system(t.base.wrapping_add(at), &mut bytes)?;
            let ss = u16::from_le_bytes([bytes[2], bytes[3]]);
            let d = self.check_stack(bus, ss, level, true)?;
            return Ok((u32::from(u16::from_le_bytes([bytes[0], bytes[1]])), ss, d));
        }
        let at = 4 + u32::from(level) * 8;
        let t = self
            .task(bus)?
            .filter(|t| t.limit >= at + 7)
            .ok_or_else(|| fault(self.system.tr, 10))?;
        let [sp, ss] = pair(bus, t.base.wrapping_add(at))?;
        let d = self.check_stack(bus, ss as u16, level, true)?;
        Ok((sp, ss as u16, d))
    }
    // Temporarily select the target stack bounds for the entire write.
    // Neither a page fault nor #SS may commit a partial switch.
    fn switch_frame(
        &mut self,
        bus: &mut impl Bus,
        level: u16,
        (sp, ss, d): (u32, u16, Descriptor),
        width: Width,
        slots: &[u32],
    ) -> GuestResult<()> {
        let old = (
            self.gpr[ESP],
            self.system.selectors[2],
            self.system.bases[2],
            self.system.bounds[2],
            self.system.shadow,
        );
        self.set_access(bus, level);
        self.install(2, ss, d.base);
        self.system.bounds[2] = d.into();
        self.system.shadow = 0;
        self.gpr[ESP] = sp;
        if let Err(e) = self.save_frame(bus, width, slots) {
            (
                self.gpr[ESP],
                self.system.selectors[2],
                self.system.bases[2],
                self.system.bounds[2],
                self.system.shadow,
            ) = old;
            self.configure_pages(bus);
            return Err(e);
        }
        Ok(())
    }
    /// A call gate fixes the destination offset and operand size. Its selector
    /// privilege governs access to the gate, separately from the target code.
    pub(super) fn far_transfer(
        &mut self,
        bus: &mut impl Bus,
        sel: u16,
        pc: u32,
        width: Width,
        call: bool,
        resume: u32,
    ) -> GuestResult<u32> {
        if self.real() || self.flags.virtual_mode() {
            if pc > 65535 {
                return Err(Fault::Protection(0));
            }
            if call {
                self.save_frame(bus, width, &[resume, u32::from(self.system.selectors[1])])?;
            }
            self.paragraph(1, sel);
            return Ok(pc);
        }
        let ret = call.then_some(resume);
        let table = if sel & 4 != 0 {
            Some(self.system.ldt)
        } else {
            self.system.gdt
        };
        if let Some(addr) = table
            .and_then(|t| t.entry(sel >> 3))
            .filter(|_| sel & !3 != 0)
        {
            let [lo, hi] = pair(bus, addr)?;
            let gate = Descriptor::decode(lo, hi);
            if matches!(gate.kind(), 1 | 3 | 5 | 9 | 11) {
                if !gate.visible(self.effective_selector(sel)) {
                    return Err(fault(sel, 13));
                }
                if !gate.present() {
                    return Err(fault(sel, 11));
                }
                let task = if gate.kind() == 5 {
                    (lo >> 16) as u16
                } else {
                    sel
                };
                return self.switch_task(
                    bus,
                    task,
                    if call { Transfer::Call } else { Transfer::Jump },
                    resume,
                    None,
                );
            }
            if matches!(gate.kind(), 4 | 12) {
                if !gate.visible(self.effective_selector(sel)) {
                    return Err(fault(sel, 13));
                }
                if !gate.present() {
                    return Err(fault(sel, 11));
                }
                let cs = (lo >> 16) as u16;
                let d = self.descriptor(bus, cs)?.ok_or_else(|| fault(cs, 13))?;
                if d.kind() < 24 || d.dpl() > self.cpl() {
                    return Err(fault(cs, 13));
                }
                let level = if d.conforming() { self.cpl() } else { d.dpl() };
                if ret.is_none() && level != self.cpl() {
                    return Err(fault(cs, 13));
                }
                if !d.present() {
                    return Err(fault(cs, 11));
                }
                let w = if gate.kind() == 4 { Word } else { Dword };
                let target = ((lo & 65535) | (hi & 0xffff0000)) & w.mask();
                if target > d.limit {
                    return Err(Fault::Protection(0));
                }
                if let Some(ret) = ret {
                    let return_address = [ret, u32::from(self.system.selectors[1])];
                    if level == self.cpl() {
                        self.save_frame(bus, w, &return_address)?;
                    } else {
                        let stack = self.task_stack(bus, level)?;
                        let count = (hi & 31) as usize;
                        let old_sp = self.gpr[ESP];
                        let mut frame = [0u32; 35];
                        frame[..2].copy_from_slice(&return_address);
                        // Capture arguments under the caller's page permissions.
                        for (i, param) in frame[2..2 + count].iter_mut().enumerate() {
                            let at = self.stack_adjust(old_sp, (i * w.bytes()) as u32);
                            *param = word_at(bus, self.stack_address(at, w.bytes(), false)?, w)?;
                        }
                        frame[count + 2] = old_sp;
                        frame[count + 3] = u32::from(self.system.selectors[2]);
                        self.switch_frame(bus, level, stack, w, &frame[..count + 4])?;
                    }
                }
                self.install(1, (cs & !3) | level, d.base);
                self.system.bounds[1] = d.into();
                return Ok(target);
            }
        }
        let d = self.segment(bus, 1, sel)?;
        if pc > d.limit {
            return Err(Fault::Protection(0));
        }
        if let Some(ret) = ret {
            self.save_frame(bus, width, &[ret, u32::from(self.system.selectors[1])])?;
        }
        self.install(1, (sel & !3) | self.cpl(), d.base);
        self.system.bounds[1] = d.into();
        Ok(pc)
    }
    pub(super) fn gate(
        &mut self,
        bus: &mut impl Bus,
        vector: u8,
        ret: u32,
        error: Option<u32>,
        software: bool,
    ) -> GuestResult<u32> {
        if self.real() {
            let table = self.system.idt.unwrap_or(Table {
                base: 0,
                limit: 1023,
            });
            let offset = u32::from(vector) * 4;
            if offset + 3 > table.limit {
                return Err(Fault::Protection(0));
            }
            let ptr = word_at(bus, table.base.wrapping_add(offset), Dword)?;
            let flags = self.flags.materialize();
            self.save_frame(
                bus,
                Word,
                &[ret, u32::from(self.system.selectors[1]), flags],
            )?;
            self.paragraph(1, (ptr >> 16) as u16);
            self.flags.load_flags(flags & !0x40300, Dword);
            self.flags.set_resume(false);
            self.system.shadow = 0;
            return Ok(ptr & 0xffff);
        }
        let idt_code = u32::from(vector) * 8 + 2;
        let bad = if self.system.idt.is_some() {
            Fault::Protection(idt_code)
        } else {
            BAD_GATE
        };
        let p = self
            .system
            .idt
            .and_then(|t| t.entry(u16::from(vector)))
            .ok_or(bad)?;
        let [lo, hi] = pair(bus, p)?;
        let kind = (hi >> 8) & 31;
        if !matches!(kind, 5 | 6 | 7 | 14 | 15)
            || software && u32::from(self.cpl()) > (hi >> 13) & 3
        {
            return Err(bad);
        }
        if hi & 0x8000 == 0 {
            return Err(Fault::Segment {
                vector: 11,
                code: idt_code,
            });
        }
        if kind == 5 {
            return self.switch_task(bus, (lo >> 16) as u16, Transfer::Call, ret, error);
        }
        let w = if kind & 8 == 0 { Word } else { Dword };
        let cs = (lo >> 16) as u16;
        let d = self.descriptor(bus, cs)?.ok_or_else(|| fault(cs, 13))?;
        if d.kind() < 24 || d.dpl() > self.cpl() {
            return Err(fault(cs, 13));
        }
        if !d.present() {
            return Err(fault(cs, 11));
        }
        let level = if d.conforming() { self.cpl() } else { d.dpl() };
        let target = ((lo & 65535) | (hi & 0xffff0000)) & w.mask();
        if target > d.limit {
            return Err(Fault::Protection(0));
        }
        let vm = self.flags.virtual_mode();
        if vm && (level != 0 || w != Dword) {
            return Err(fault(cs, 13));
        }
        let switch = level < self.cpl();
        let old_sp = self.gpr[ESP];
        let flags = self.flags.materialize();
        let frame = [
            error.unwrap_or(0),
            ret,
            u32::from(self.system.selectors[1]),
            flags,
            old_sp,
            u32::from(self.system.selectors[2]),
            u32::from(self.system.selectors[0]),
            u32::from(self.system.selectors[3]),
            u32::from(self.system.selectors[4]),
            u32::from(self.system.selectors[5]),
        ];
        let slots = &frame[usize::from(error.is_none())..if vm {
            10
        } else if switch {
            6
        } else {
            4
        }];
        if switch {
            let stack = self.task_stack(bus, level)?;
            self.switch_frame(bus, level, stack, w, slots)?;
        } else {
            self.save_frame(bus, w, slots)?;
        }
        self.install(1, (cs & !3) | level, d.base);
        self.system.bounds[1] = d.into();
        if vm {
            for i in [0, 3, 4, 5] {
                self.install(i, 0, 0);
            }
            self.flags.load_virtual(flags & !0x20000);
        }
        self.flags.load_flags(
            flags & !(0x4100 | if kind & 1 == 0 { 512 } else { 0 }),
            Dword,
        );
        self.flags.set_resume(false);
        self.system.shadow = 0;
        Ok(target)
    }

    fn return_pair(&self, bus: &impl Bus, sp: u32, w: Width) -> GuestResult<(u32, u16)> {
        let n = w.bytes();
        let pc = word_at(bus, self.stack_address(sp, n, false)?, w)?;
        let next = self.stack_adjust(sp, n as u32);
        let selector = word_at(bus, self.stack_address(next, n, false)?, w)?;
        Ok((pc, selector as u16))
    }
    pub(super) fn return_far(
        &mut self,
        bus: &impl Bus,
        w: Width,
        flags: bool,
        pop: u16,
    ) -> GuestResult<u32> {
        let sp = self.gpr[ESP];
        let n = w.bytes() as u32;
        let (pc, cs) = self.return_pair(bus, sp, w)?;
        let word = if flags {
            word_at(
                bus,
                self.stack_address(self.stack_adjust(sp, 2 * n), w.bytes(), false)?,
                w,
            )?
        } else {
            0
        };
        let cursor = self.stack_adjust(sp, (2 + u32::from(flags)) * n + u32::from(pop));
        if self.real() || self.flags.virtual_mode() {
            if pc > 65535 {
                return Err(Fault::Protection(0));
            }
            if flags {
                self.pop_flags_word(word, w, true)?;
            }
            self.paragraph(1, cs);
            self.gpr[ESP] = cursor;
            return Ok(pc);
        }
        if word & 0x20000 != 0 && self.cpl() == 0 {
            return self.v86_frame(bus, pc, cs, word);
        }
        let level = cs & 3;
        let d = self.descriptor(bus, cs)?.ok_or_else(|| fault(cs, 13))?;
        if level < self.cpl()
            || d.kind() < 24
            || if d.conforming() {
                d.dpl() > level
            } else {
                d.dpl() != level
            }
        {
            return Err(fault(cs, 13));
        }
        if !d.present() {
            return Err(fault(cs, 11));
        }
        if pc > d.limit {
            return Err(Fault::Protection(0));
        }
        let outer = level > self.cpl();
        let mut clear = [false; 6];
        let (mut new_sp, stack) = if outer {
            let (esp, ss) = self.return_pair(bus, cursor, w)?;
            let ss_d = self.check_stack(bus, ss, level, false)?;
            for i in [0, 3, 4, 5] {
                clear[i] = self.system.bounds[i].clear_on_return(level);
            }
            (esp, Some((ss, ss_d)))
        } else {
            (cursor, None)
        };
        if flags {
            if w == Dword && self.cpl() == 0 {
                self.flags.load_virtual(word);
            }
            self.restore_flags(word, w);
            self.flags.set_resume(w == Dword && word & 0x10000 != 0);
        }
        if let Some((ss, ss_d)) = stack {
            self.install(2, ss, ss_d.base);
            self.system.bounds[2] = ss_d.into();
            new_sp = self.stack_adjust(new_sp, u32::from(pop));
            self.system.shadow = 0;
            for (i, reset) in clear.into_iter().enumerate() {
                if reset {
                    self.install(i as u8, 0, 0);
                }
            }
        }
        self.install(1, cs, d.base);
        self.system.bounds[1] = d.into();
        self.gpr[ESP] = new_sp;
        Ok(pc)
    }
}
