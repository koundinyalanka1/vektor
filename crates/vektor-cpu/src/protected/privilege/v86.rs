//! Virtual-8086 execution retains paging at user privilege. Segment values
//! are paragraph numbers and remain valid even when their low bits are zero.
use super::*;
const VM: u32 = 1 << 17;
const VIF: u32 = 1 << 19;
const VIP: u32 = 1 << 20;
const IF: u32 = 1 << 9;
const TF: u32 = 1 << 8;

impl X86Cpu {
    pub(in crate::protected) fn paragraph(&mut self, index: u8, selector: u16) {
        self.install(index, selector, u32::from(selector) << 4);
        self.system.bounds[index as usize] = Descriptor {
            base: u32::from(selector) << 4,
            limit: 65535,
            // In real mode CS overrides can also write memory.
            rights: if self.real() {
                0x9300
            } else if index == 1 {
                0xfb00
            } else {
                0xf300
            },
        }
        .into();
    }
    pub(super) fn enter_v86(
        &mut self,
        pc: u32,
        flags: u32,
        sp: u32,
        selectors: [u16; 6],
    ) -> GuestResult<u32> {
        if pc > 65535 {
            return Err(Fault::Protection(0));
        }
        for (i, sel) in selectors.into_iter().enumerate() {
            self.paragraph(i as u8, sel);
        }
        self.flags.load_flags(flags, Dword);
        self.flags.set_resume(flags & 0x10000 != 0);
        self.flags.load_virtual(flags | VM);
        self.system.shadow = 0;
        self.gpr[ESP] = sp;
        Ok(pc)
    }
    pub(super) fn v86_frame(
        &mut self,
        bus: &impl Bus,
        pc: u32,
        cs: u16,
        flags: u32,
    ) -> GuestResult<u32> {
        let read = |i: u32| {
            word_at(
                bus,
                self.stack_address(self.stack_adjust(self.gpr[ESP], i * 4), 4, false)?,
                Dword,
            )
        };
        let sp = read(3)?;
        let ss = read(4)? as u16;
        let data = [
            read(5)? as u16,
            cs,
            ss,
            read(6)? as u16,
            read(7)? as u16,
            read(8)? as u16,
        ];
        self.enter_v86(pc, flags, sp, data)
    }
    fn restricted_v86(&mut self) -> bool {
        self.flags.virtual_mode() && self.iopl() < 3
    }
    pub(crate) fn push_flags_word(&mut self, width: Width) -> GuestResult<u32> {
        let value = self.flags.materialize() & !0x30000;
        if !self.restricted_v86() {
            return Ok(value);
        }
        if self.system.cr[4] & 1 == 0 || width != Word {
            return Err(Fault::Protection(0));
        }
        Ok((value & !IF) | 0x3000 | ((value & VIF) >> 10))
    }
    pub(crate) fn pop_flags_word(
        &mut self,
        word: u32,
        width: Width,
        iret: bool,
    ) -> GuestResult<()> {
        if self.restricted_v86() {
            if self.system.cr[4] & 1 == 0
                || width != Word
                || word & TF != 0
                || (word & IF != 0 && self.flags.materialize() & VIP != 0)
            {
                return Err(Fault::Protection(0));
            }
            self.flags.set_virtual_if(word & IF != 0);
        }
        self.restore_flags(word, width);
        if iret {
            self.flags.set_resume(width == Dword && word & 0x10000 != 0);
        }
        Ok(())
    }
    pub(in crate::protected) fn virtual_enable(&mut self, set: bool) -> GuestResult<()> {
        let mode = if self.flags.virtual_mode() { 1 } else { 2 }; // VME or PVI
        if self.cpl() != 3
            || self.system.cr[4] & mode == 0
            || (set && self.flags.materialize() & VIP != 0)
        {
            return Err(Fault::Protection(0));
        }
        self.flags.set_virtual_if(set);
        Ok(())
    }
    /// INT imm8 can be redirected through the first KiB of virtual memory
    /// when the per-task interrupt-redirection bit is clear.
    pub(in crate::protected) fn v86_int(
        &mut self,
        bus: &mut impl Bus,
        vector: u8,
        ret: u32,
    ) -> GuestResult<Option<u32>> {
        if !self.restricted_v86() {
            return Ok(None);
        }
        let denied = Fault::Protection(0);
        if self.system.cr[4] & 1 == 0 || self.system.short_task {
            return Err(denied);
        }
        let t = self.task(bus)?.filter(|t| t.limit >= 103).ok_or(denied)?;
        let mut bytes = [0; 2];
        bus.read_system(t.base.wrapping_add(102), &mut bytes)?;
        let map = u32::from(u16::from_le_bytes(bytes))
            .checked_sub(32)
            .ok_or(denied)?;
        let byte = map + u32::from(vector / 8);
        if byte > t.limit {
            return Err(denied);
        }
        let mut flags = [0];
        bus.read_system(t.base.wrapping_add(byte), &mut flags)?;
        if flags[0] & (1 << (vector & 7)) != 0 {
            return Err(denied);
        }
        let mut raw = [0; 4];
        bus.read_bytes(u32::from(vector) * 4, &mut raw)?;
        let new = u32::from_le_bytes(raw);
        let word = self.push_flags_word(Word)?;
        self.save_frame(bus, Word, &[ret, u32::from(self.system.selectors[1]), word])?;
        self.paragraph(1, (new >> 16) as u16);
        self.flags.set_virtual_if(false);
        let f = self.flags.materialize();
        self.flags.load_flags(f & !TF, Word);
        Ok(Some(new & 65535))
    }
}
