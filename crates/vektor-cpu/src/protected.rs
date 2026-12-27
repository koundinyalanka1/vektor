//! Ring-zero protected-mode operations. The HLE loader supplies flat 32-bit
//! code/stack segments and a per-thread FS until guest tables take over.
use super::{Bus, ESP, Fault, GuestResult, MicroOp, Source, Width, X86Cpu};
use Width::{Dword, Word};
mod counters;
mod debug;
mod privilege;
#[cfg(test)]
mod recordings;
mod segments;
use segments::Bounds;
use vektor_common::snapshot::{Decoder, Snapshot, StateResult};

#[derive(Debug, Clone, Copy)]
pub(super) enum SysOp {
    Halt,
    Cache,
    Rdpmc,
    Wait,
    ClearTs,
    Special {
        debug: bool,
        write: bool,
        id: u8,
    },
    Msr(bool),
    Sysenter(bool),
    Port {
        input: bool,
        string: Option<super::AddressMode>,
        repeat: bool,
    },
    Move(u8, bool),
    Stack(u8, bool),
    Load(u8),
    Far(bool),
    Return {
        flags: bool,
        pop: u16,
    },
    Group(u8),
    Inspect(bool),
    Arpl,
    Bound,
    Enable(bool),
    Interrupt(u8, bool, bool, bool),
}

#[derive(Default, Clone, Copy, Debug)]
struct Table {
    base: u32,
    limit: u32,
}
vektor_common::state_fields!(Table { base, limit });
impl Table {
    fn entry(self, index: u16) -> Option<u32> {
        let offset = u32::from(index) * 8;
        (offset + 7 <= self.limit).then(|| self.base.wrapping_add(offset))
    }
}
#[derive(Debug, Clone)]
pub(super) struct SystemState {
    selectors: [u16; 6],
    bases: [u32; 6],
    bounds: [Bounds; 6],
    gdt: Option<Table>,
    idt: Option<Table>,
    ldt: Table,
    ldtr: u16,
    tr: u16,
    task: Option<Table>,
    cr: [u32; 5],
    dr: [u32; 8],
    sysenter: [u32; 3],
    halted: bool,
    short_task: bool,
    task_trap: bool,
    shadow: u8,
    tsc_offset: u64,
    counters: counters::Counters,
}
impl Default for SystemState {
    fn default() -> Self {
        Self {
            selectors: [16, 8, 16, 16, 48, 0],
            bases: [0; 6],
            bounds: Bounds::initial([16, 8, 16, 16, 48, 0]),
            gdt: None,
            idt: None,
            ldt: Table::default(),
            ldtr: 0,
            tr: 0,
            task: None,
            cr: [0x80010033, 0, 0, 0, 0x600],
            dr: [0, 0, 0, 0, 0, 0, 0xffff0ff0, 0x400],
            sysenter: [0; 3],
            halted: false,
            short_task: false,
            task_trap: false,
            shadow: 0,
            tsc_offset: 0,
            counters: Default::default(),
        }
    }
}
impl Snapshot for SystemState {
    fn encode(&self, out: &mut Vec<u8>) {
        self.selectors.encode(out);
        self.bases.encode(out);
        self.bounds.encode(out);
        self.gdt.encode(out);
        self.idt.encode(out);
        self.ldt.encode(out);
        self.ldtr.encode(out);
        self.tr.encode(out);
        self.task.encode(out);
        self.cr.encode(out);
        self.dr.encode(out);
        self.sysenter.encode(out);
        self.halted.encode(out);
        self.short_task.encode(out);
        self.task_trap.encode(out);
        self.shadow.encode(out);
        self.tsc_offset.encode(out);
        self.counters.encode(out);
    }
    fn decode(input: &mut Decoder<'_>) -> StateResult<Self> {
        if input.version() < 9 {
            return Ok(Self::default());
        }
        let selectors = input.read()?;
        Ok(Self {
            selectors,
            bases: input.read()?,
            bounds: if input.version() >= 23 {
                input.read()?
            } else {
                Bounds::initial(selectors)
            },
            gdt: input.read()?,
            idt: input.read()?,
            ldt: input.read()?,
            ldtr: input.read()?,
            tr: input.read()?,
            task: if input.version() >= 22 {
                input.read()?
            } else {
                None
            },
            cr: input.read()?,
            dr: input.read()?,
            sysenter: input.read()?,
            halted: input.version() >= 10 && input.read()?,
            short_task: input.version() >= 27 && input.read()?,
            task_trap: input.version() >= 27 && input.read()?,
            shadow: if input.version() >= 10 {
                input.read()?
            } else {
                0
            },
            tsc_offset: if input.version() >= 10 {
                input.read()?
            } else {
                0
            },
            counters: input.read()?,
        })
    }
}

#[derive(Clone, Copy)]
struct Descriptor {
    base: u32,
    limit: u32,
    rights: u32,
}
impl Descriptor {
    fn decode(lo: u32, hi: u32) -> Self {
        let base = (lo >> 16) | ((hi & 255) << 16) | (hi & 0xff000000);
        let limit = (lo & 0xffff) | (hi & 0xf0000);
        let limit = if hi & 0x800000 != 0 {
            (limit << 12) | 4095
        } else {
            limit
        };
        Self {
            base,
            limit,
            rights: hi & 0xf0ff00,
        }
    }
    fn kind(self) -> u32 {
        (self.rights >> 8) & 31
    }
    fn visible(self, sel: u16) -> bool {
        self.kind() & 28 == 28 || (u32::from(sel) & 3) <= ((self.rights >> 13) & 3)
    }
    fn accessible(self, sel: u16, write: bool) -> bool {
        let t = self.kind();
        self.visible(sel)
            && if write {
                t & 26 == 18
            } else {
                t >= 16 && (t & 8 == 0 || t & 2 != 0)
            }
    }
}
fn word_at(bus: &impl Bus, address: u32, w: Width) -> GuestResult<u32> {
    let mut bytes = [0; 4];
    bus.read_bytes(address, &mut bytes[..w.bytes()])?;
    Ok(u32::from_le_bytes(bytes))
}
fn memory(src: Source, cpu: &X86Cpu, len: usize, write: bool) -> GuestResult<u32> {
    if let Source::Mem(a) = src {
        a.access(cpu, len, write)
    } else {
        Err(Fault::Unsupported("expected memory operand"))
    }
}
const BAD_GATE: Fault = Fault::Unsupported("missing or unsupported IDT gate");

impl X86Cpu {
    pub fn context_segments(&self) -> (u16, u16) {
        (self.selector(1), self.selector(2))
    }
    pub fn restore_context_flags(&mut self, flags: u32) {
        self.flags.load_flags(flags, Width::Dword);
    }
    pub(super) fn selector(&self, segment: u8) -> u16 {
        self.system.selectors[if segment == 6 { 3 } else { segment as usize }]
    }
    pub(super) fn segment_base(&self, s: u8) -> u32 {
        match s {
            4 => self.fs_base,
            6 => self.system.bases[3],
            _ => self.system.bases[s as usize],
        }
    }
    fn descriptor(&self, bus: &impl Bus, sel: u16) -> GuestResult<Option<Descriptor>> {
        if sel & !3 == 0 {
            return Ok(None);
        }
        let table = if sel & 4 != 0 {
            self.system.ldt
        } else if let Some(table) = self.system.gdt {
            table
        } else {
            let rights = match sel & !3 {
                8 => 0xc09b00,
                16 | 48 => 0xc09300,
                _ => return Ok(None),
            };
            return Ok(Some(Descriptor {
                base: if sel & !3 == 48 { self.fs_base } else { 0 },
                limit: u32::MAX,
                rights,
            }));
        };
        let Some(p) = table.entry(sel >> 3) else {
            return Ok(None);
        };
        let [lo, hi] = privilege::pair(bus, p)?;
        Ok(Some(Descriptor::decode(lo, hi)))
    }
    fn install(&mut self, s: u8, sel: u16, base: u32) {
        self.system.selectors[s as usize] = sel;
        self.system.bases[s as usize] = base;
        self.system.bounds[s as usize] = Bounds::flat(s as usize, sel);
        if s == 2 {
            self.system.shadow = 4; // SS additionally inhibits debug exceptions
        }
        if s == 4 {
            self.fs_base = base;
        }
    }
    pub(super) fn real(&self) -> bool {
        self.system.cr[0] & 1 == 0
    }
    /// Standalone real-address execution, with no BIOS, ROM or A20 wrap.
    /// XBE boot continues to use the flat, protected-mode constructor.
    pub fn real_mode(cs: u16, ip: u16, ss: u16, sp: u16) -> Self {
        let mut c = Self::new(ip.into(), sp.into());
        c.system.cr[0] = 0x10;
        c.system.cr[4] = 0;
        c.system.idt = Some(Table {
            base: 0,
            limit: 1023,
        });
        for (i, sel) in [0, cs, ss, 0, 0, 0].into_iter().enumerate() {
            c.paragraph(i as u8, sel);
        }
        c.system.shadow = 0;
        c.flags.load_flags(2, Dword);
        c
    }
    fn load_segment(&mut self, bus: &impl Bus, s: u8, sel: u16) -> GuestResult<()> {
        if self.real() || self.flags.virtual_mode() {
            self.paragraph(s, sel);
            return Ok(());
        }
        let d = self.segment(bus, s, sel)?;
        self.install(s, sel, d.base);
        self.system.bounds[s as usize] = d.into();
        Ok(())
    }
    fn save_frame(&mut self, bus: &mut impl Bus, w: Width, values: &[u32]) -> GuestResult<()> {
        // A privilege-changing CALL may copy up to 31 parameters.
        let mut addresses = [0u32; 35];
        let n = w.bytes();
        let mut sp = self.gpr[ESP];
        // Push slots from high to low. The stack pointer can wrap between
        // slots, but a single slot must fit within the segment.
        for i in (0..values.len()).rev() {
            sp = self.stack_adjust(sp, (n as u32).wrapping_neg());
            let addr = self.stack_address(sp, n, true)?;
            bus.validate_write(addr, n)?;
            addresses[i] = addr;
        }
        for i in (0..values.len()).rev() {
            bus.write_bytes(addresses[i], &values[i].to_le_bytes()[..n])?;
        }
        self.gpr[ESP] = sp;
        Ok(())
    }
    fn interrupt(&mut self, bus: &mut impl Bus, vector: u8, ret: u32) -> GuestResult<u32> {
        self.gate(bus, vector, ret, None, false)
    }
    pub(super) fn configure_pages(&self, bus: &mut impl Bus) {
        self.set_access(bus, self.cpl());
    }
    pub fn interruptible(&self) -> bool {
        !self.system.task_trap && self.system.shadow == 0 && self.flags.interrupts()
    }
    pub(super) fn timestamp(&self) -> u64 {
        self.tsc.wrapping_add(self.system.tsc_offset)
    }
    pub(super) fn numeric_access(&self, op: super::NumericOp) -> GuestResult<()> {
        use super::NumericOp::*;
        let cr0 = self.system.cr[0];
        let em = cr0 & 4 != 0;
        let osfxsr = self.system.cr[4] & 512 != 0;
        match op {
            Sse { opcode: 0x18, .. }
            | Sse {
                opcode: 0xae,
                reg: 7,
                ..
            } => return Ok(()),
            Sse {
                opcode: 0xae,
                reg: 0 | 1,
                ..
            } => {}
            X87 { .. } if em => return Err(Fault::DeviceUnavailable),
            Sse { .. } if !osfxsr || em => {
                return Err(Fault::Instruction {
                    eip: self.eip,
                    opcode: 15,
                });
            }
            Mmx { .. } | Emms if em => {
                return Err(Fault::Instruction {
                    eip: self.eip,
                    opcode: 15,
                });
            }
            _ => {}
        }
        if cr0 & 8 != 0 {
            return Err(Fault::DeviceUnavailable);
        }
        Ok(())
    }
    pub fn wake_from_halt(&mut self) {
        self.system.halted = false;
    }
    pub fn halted(&self) -> bool {
        self.system.halted
    }
    pub(super) fn retire_shadow(&mut self) -> bool {
        if self.system.shadow == 0 {
            return false;
        }
        self.system.shadow = match self.system.shadow {
            4 => 3,
            2 => 1,
            _ => 0,
        };
        self.system.shadow == 0
    }
    pub(super) fn deliver_irq(&mut self, bus: &mut impl Bus) -> GuestResult<bool> {
        // A task with the T bit set traps before the first instruction,
        // even with IF clear. Defer delivery to avoid recursive task gates.
        if self.system.task_trap {
            self.system.task_trap = false;
            if let Err(e) = self.debug_gate(bus, 1 << 15, false) {
                self.system.task_trap = true;
                return Err(e);
            }
            return Ok(true);
        }
        if (!self.real() && self.system.idt.is_none()) || !self.interruptible() {
            return Ok(false);
        }
        let Some(vector) = bus.pending_irq() else {
            return Ok(false);
        };
        self.eip = self.interrupt(bus, vector, self.eip)?;
        bus.acknowledge_irq();
        self.system.halted = false;
        Ok(true)
    }
    fn exception(&mut self, e: Fault, bus: &impl Bus) -> GuestResult<(u8, Option<u32>)> {
        let mut error = None;
        let vector = match e {
            Fault::Instruction { .. } => 6,
            Fault::Divide { .. } => 0,
            Fault::DeviceUnavailable => 7,
            Fault::FloatingPoint => 16,
            Fault::Simd => {
                if self.system.cr[4] & 0x400 != 0 {
                    19
                } else {
                    6
                }
            }
            Fault::Segment { vector, code } => {
                error = Some(code);
                vector
            }
            Fault::Protection(code) => {
                error = Some(code);
                13
            }
            Fault::Page { address, code } => {
                self.system.cr[2] = address;
                error = Some(code);
                14
            }
            Fault::Read(va) | Fault::Write(va) | Fault::Execute(va) => {
                self.system.cr[2] = va;
                // Coppermine predates the instruction-fetch error bit.
                let present = u32::from(bus.page_present(va));
                let write = u32::from(matches!(e, Fault::Write(_)));
                let user = u32::from(self.cpl() == 3);
                error = Some(present | write << 1 | user << 2);
                14
            }
            _ => return Err(e),
        };
        Ok((vector, error))
    }

    /// Intel's exception-pair matrix is asymmetric. A page fault while
    /// delivering #GP can be handled normally, but #GP during #PF is #DF.
    /// No recursive instruction execution occurs while looking up the gate.
    pub(super) fn handle_fault(&mut self, e: Fault, bus: &mut impl Bus) -> GuestResult<()> {
        if !self.real() && self.system.idt.is_none() {
            return Err(e);
        }
        let (mut vector, mut error) = self.exception(e, bus)?;
        let saved = self.flags;
        loop {
            self.flags.set_resume(true);
            let fault = match self.gate(bus, vector, self.eip, error, false) {
                Ok(handler) => {
                    self.eip = handler;
                    return Ok(());
                }
                Err(fault) => {
                    self.flags = saved;
                    fault
                }
            };
            let (second, code) = self.exception(fault, bus)?;
            if vector == 8 {
                return Err(Fault::TripleFault { eip: self.eip });
            }
            let contributory = |v| matches!(v, 0 | 10..=13);
            if (contributory(vector) && contributory(second))
                || (vector == 14 && (contributory(second) || second == 14))
            {
                (vector, error) = (8, Some(0));
            } else {
                // EXT marks a selector exception during delivery of another
                // exception. Page-fault error codes use their own bit layout.
                (vector, error) = (
                    second,
                    code.map(|c| if matches!(second, 10..=13) { c | 1 } else { c }),
                );
            }
        }
    }
    fn pointer(&self, bus: &impl Bus, p: u32, w: Width) -> GuestResult<(u32, u16)> {
        Ok((
            word_at(bus, p, w)?,
            word_at(bus, p.wrapping_add(w.bytes() as u32), Word)? as u16,
        ))
    }

    pub(super) fn system_op(
        &mut self,
        op: SysOp,
        i: MicroOp,
        bus: &mut impl Bus,
        next: &mut u32,
    ) -> GuestResult<()> {
        if (self.real() || self.flags.virtual_mode())
            && matches!(op, SysOp::Arpl | SysOp::Inspect(_) | SysOp::Group(0..=5))
        {
            return Err(Fault::Instruction {
                eip: self.eip,
                opcode: if matches!(op, SysOp::Arpl) { 0x63 } else { 15 },
            });
        }
        if self.cpl() != 0
            && matches!(
                op,
                SysOp::Halt
                    | SysOp::Cache
                    | SysOp::ClearTs
                    | SysOp::Special { .. }
                    | SysOp::Msr(_)
                    | SysOp::Sysenter(false)
                    | SysOp::Group(2 | 3 | 10 | 11 | 14 | 15)
            )
        {
            return Err(Fault::Protection(0));
        }
        let w = i.width;
        let n = w.bytes() as u32;
        let sp = self.gpr[ESP];
        let src = i.src;
        let target = if matches!(src, Source::Mem(_)) {
            Word
        } else {
            w
        };
        match op {
            SysOp::Wait => {
                if self.system.cr[0] & 10 == 10 {
                    return Err(Fault::DeviceUnavailable);
                }
                if self.numeric.pending() {
                    return Err(Fault::FloatingPoint);
                }
            }
            SysOp::Cache => (), // Guest caches are coherent in the software bus.
            SysOp::Rdpmc => self.rdpmc()?,
            SysOp::ClearTs => self.system.cr[0] &= !8,
            SysOp::Special { debug, write, id } => {
                let pae = self.system.cr[4] & 32 != 0;
                let slot = if debug {
                    let mut n = id as usize;
                    if matches!(n, 4 | 5) {
                        if self.system.cr[4] & 8 != 0 {
                            return Err(Fault::Instruction {
                                eip: self.eip,
                                opcode: 0x0f,
                            });
                        }
                        n += 2;
                    }
                    &mut self.system.dr[n]
                } else {
                    &mut self.system.cr[id as usize]
                };
                if write {
                    let Source::Reg(idx) = src else {
                        unreachable!()
                    };
                    let value = self.gpr[idx as usize];
                    *slot = match (debug, id) {
                        (false, 0) => {
                            if value & 0x80000001 == 0x80000000 {
                                return Err(Fault::Protection(0));
                            }
                            if value & 0x60000000 == 0x20000000 {
                                return Err(Fault::Protection(0));
                            }
                            (value & 0xe005003f) | 16
                        }
                        (false, 3) if pae => value & !31,
                        (false, 3) => value & 0xfffff018,
                        (false, 4) if value & !0x7ff != 0 => return Err(Fault::Protection(0)),
                        (true, 4 | 6) => (value & 0xe00f) | 0xffff0ff0,
                        (true, 5 | 7) => (value & 0xffff23ff) | 0x400,
                        _ => value,
                    }
                } else {
                    let value = *slot;
                    src.write(value, self, bus, Dword)?;
                }
            }
            SysOp::Msr(write) => {
                let msr = self.gpr[1];
                let v = u64::from(self.gpr[0]) | (u64::from(self.gpr[2]) << 32);
                let result = match (msr, write) {
                    (0x10, true) => {
                        self.system.tsc_offset = v.wrapping_sub(self.tsc);
                        0
                    }
                    (0x10, false) => self.timestamp(),
                    // P6 EBL_CR_POWERON. Ratio code 000100 selects 5.5x
                    // on the retail 133 MHz front-side bus.
                    (0x2a, false) => 4 << 22,
                    (0xc1 | 0xc2 | 0x186 | 0x187, _) => self.system.counters.msr(msr, write, v)?,
                    (0x174..=0x176, _) => {
                        let slot = &mut self.system.sysenter[(msr - 0x174) as usize];
                        if write {
                            *slot = if msr == 0x174 {
                                v as u16 as u32
                            } else {
                                v as u32
                            };
                        }
                        u64::from(*slot)
                    }
                    _ => return Err(Fault::Protection(0)),
                };
                if !write {
                    self.gpr[0] = result as u32;
                    self.gpr[2] = (result >> 32) as u32;
                }
            }
            SysOp::Sysenter(enter) => {
                let [cs, sp, pc] = self.system.sysenter;
                let cs = cs as u16 & !3;
                if self.real() || cs == 0 {
                    return Err(Fault::Protection(0));
                }
                let sel = if enter { cs } else { cs.wrapping_add(16) | 3 };
                self.install(1, sel, 0);
                self.install(2, sel.wrapping_add(8), 0);
                self.system.shadow = 0;
                self.gpr[ESP] = if enter { sp } else { self.gpr[1] };
                *next = if enter { pc } else { self.gpr[2] };
                if enter {
                    let flags = self.flags.materialize();
                    self.flags.load_virtual(flags & !0x20000);
                    self.flags.load_flags(flags & !0x200, Dword);
                }
            }
            SysOp::Halt => self.system.halted = true,
            SysOp::Port {
                input,
                string,
                repeat,
            } => {
                let port = src.read(self, bus, Word)? as u16;
                self.check_io(bus, port, w)?;
                if let Some(mode) = string {
                    if repeat && self.gpr[1] & mode.mask() == 0 {
                        return Ok(());
                    }
                    let index = if input { 7 } else { 6 };
                    if input {
                        let to =
                            self.data_address(0, self.gpr[index] & mode.mask(), w.bytes(), true)?;
                        bus.validate_write(to, w.bytes())?;
                        let value = bus.io_read(port, w.bytes())?;
                        bus.write_bytes(to, &value.to_le_bytes()[..w.bytes()])?;
                    } else {
                        let from = mode.access(self.gpr[index], self, w.bytes(), false)?;
                        let value = word_at(bus, from, w)?;
                        bus.io_write(port, w.bytes(), value)?;
                    }
                    mode.adjust(
                        &mut self.gpr[index],
                        if self.flags.direction() {
                            n.wrapping_neg()
                        } else {
                            n
                        },
                    );
                    if repeat {
                        mode.adjust(&mut self.gpr[1], u32::MAX);
                        if self.gpr[1] & mode.mask() != 0 {
                            *next = self.eip
                        }
                    }
                } else if input {
                    let value = bus.io_read(port, w.bytes())?;
                    Source::Reg(0).write(value, self, bus, w)?;
                } else {
                    bus.io_write(port, w.bytes(), self.gpr[0] & w.mask())?;
                }
            }
            SysOp::Move(s, true) => {
                let sel = src.read(self, bus, Word)?;
                self.load_segment(bus, s, sel as u16)?
            }
            SysOp::Move(s, false) => src.write(
                u32::from(self.system.selectors[s as usize]),
                self,
                bus,
                target,
            )?,
            SysOp::Stack(s, true) => {
                // POP SS reads and advances with the original SS.B bit.
                let value = word_at(bus, self.stack_address(sp, w.bytes(), false)?, w)?;
                let next_sp = self.stack_adjust(sp, n);
                self.load_segment(bus, s, value as u16)?;
                self.gpr[ESP] = next_sp;
            }
            SysOp::Stack(s, false) => {
                self.push(u32::from(self.system.selectors[s as usize]), w, bus)?
            }
            SysOp::Load(s) => {
                let (v, sel) = self.pointer(bus, memory(src, self, w.bytes() + 2, false)?, w)?;
                self.load_segment(bus, s, sel)?;
                i.dst.write(v, self, bus, w)?;
            }
            SysOp::Far(call) => {
                let (pc, sel) = if let Source::Imm(pc) = src {
                    (pc, i.dst.read(self, bus, Word)? as u16)
                } else {
                    self.pointer(bus, memory(src, self, w.bytes() + 2, false)?, w)?
                };
                *next = self.far_transfer(bus, sel, pc, w, call, *next)?;
            }
            SysOp::Return { flags: true, .. }
                if !self.real()
                    && !self.flags.virtual_mode()
                    && self.flags.materialize() & 0x4000 != 0 =>
            {
                *next = self.return_task(bus, *next)?;
            }
            SysOp::Return { flags, pop } => *next = self.return_far(bus, w, flags, pop)?,
            SysOp::Enable(set) => {
                if self.cpl() > self.iopl() {
                    return self.virtual_enable(set);
                }
                if set && !self.flags.interrupts() {
                    self.system.shadow = 2
                }
                let f = self.flags.materialize();
                self.flags
                    .load_flags((f & !512) | (u32::from(set) << 9), Dword);
            }
            SysOp::Interrupt(vector, conditional, software, immediate) => {
                if immediate {
                    if let Some(pc) = self.v86_int(bus, vector, *next)? {
                        *next = pc;
                        return Ok(());
                    }
                }
                if !conditional || self.flags.condition(0) {
                    *next = self.gate(bus, vector, *next, None, software)?;
                }
            }
            SysOp::Bound => {
                let p = memory(src, self, 2 * w.bytes(), false)?;
                let lo = w.signed(word_at(bus, p, w)?);
                let hi = w.signed(word_at(bus, p.wrapping_add(n), w)?);
                let v = w.signed(i.dst.read(self, bus, w)?);
                if v < lo || v > hi {
                    *next = self.interrupt(bus, 5, self.eip)?;
                }
            }
            SysOp::Arpl => {
                let value = i.dst.read(self, bus, Word)?;
                let rpl = src.read(self, bus, Word)? & 3;
                let change = value & 3 < rpl;
                if change {
                    i.dst.write((value & !3) | rpl, self, bus, Word)?;
                }
                self.flags.set_zero(change)
            }
            SysOp::Inspect(limit) => {
                let sel = src.read(self, bus, Word)? as u16;
                let valid = self.descriptor(bus, sel)?.filter(|d| {
                    d.visible(self.effective_selector(sel))
                        && (matches!(d.kind(), 1 | 2 | 3 | 9 | 11 | 16..=31)
                            || (!limit && matches!(d.kind(), 4 | 5 | 12)))
                });
                if let Some(d) = valid {
                    i.dst
                        .write(if limit { d.limit } else { d.rights }, self, bus, w)?;
                }
                self.flags.set_zero(valid.is_some());
            }
            SysOp::Group(g) => match g {
                0 | 1 => src.write(
                    u32::from(if g == 0 {
                        self.system.ldtr
                    } else {
                        self.system.tr
                    }),
                    self,
                    bus,
                    target,
                )?,
                2 | 3 => {
                    let sel = src.read(self, bus, Word)? as u16;
                    let bad = privilege::fault(sel, 13);
                    if sel & 4 != 0 {
                        return Err(bad);
                    }
                    if sel & !3 == 0 && g == 2 {
                        self.system.ldt = Table::default();
                        self.system.ldtr = 0;
                    } else {
                        let d = self
                            .descriptor(bus, sel)?
                            .filter(|d| match g {
                                2 => d.kind() == 2,
                                _ => matches!(d.kind(), 1 | 9),
                            })
                            .ok_or(bad)?;
                        if d.rights & 0x8000 == 0 {
                            return Err(privilege::fault(sel, 11));
                        }
                        if g == 2 {
                            self.system.ldt = Table {
                                base: d.base,
                                limit: d.limit,
                            };
                            self.system.ldtr = sel;
                        } else {
                            let p = self.system.gdt.and_then(|t| t.entry(sel >> 3)).ok_or(bad)?;
                            bus.write_bytes(p.wrapping_add(5), &[((d.rights >> 8) as u8) | 2])?;
                            self.system.tr = sel;
                            self.system.short_task = d.kind() == 1;
                            self.system.task = Some(Table {
                                base: d.base,
                                limit: d.limit,
                            });
                        }
                    }
                }
                4 | 5 => {
                    let sel = src.read(self, bus, Word)? as u16;
                    let ok = self
                        .descriptor(bus, sel)?
                        .is_some_and(|d| d.accessible(self.effective_selector(sel), g == 5));
                    self.flags.set_zero(ok);
                }
                8 | 9 => {
                    let t = if g == 8 {
                        self.system.gdt
                    } else {
                        self.system.idt
                    }
                    .unwrap_or_default();
                    let mut bytes = [0; 6];
                    bytes[..2].copy_from_slice(&(t.limit as u16).to_le_bytes());
                    bytes[2..].copy_from_slice(&t.base.to_le_bytes());
                    bus.write_bytes(memory(src, self, 6, true)?, &bytes)?;
                }
                10 | 11 => {
                    let mut bytes = [0; 6];
                    bus.read_bytes(memory(src, self, 6, false)?, &mut bytes)?;
                    let t = Some(Table {
                        limit: u16::from_le_bytes([bytes[0], bytes[1]]) as u32,
                        base: u32::from_le_bytes([
                            bytes[2],
                            bytes[3],
                            bytes[4],
                            if w == Word { 0 } else { bytes[5] },
                        ]),
                    });
                    if g == 10 {
                        self.system.gdt = t
                    } else {
                        self.system.idt = t
                    }
                }
                12 => src.write(self.system.cr[0], self, bus, target)?,
                14 => {
                    let v = src.read(self, bus, Word)?;
                    self.system.cr[0] = (self.system.cr[0] & !14) | (v & 15);
                }
                // HLE software mappings are checked at every bus access.
                15 => {
                    memory(src, self, 1, false)?;
                }
                _ => return Err(Fault::Unsupported("system group")),
            },
        }
        Ok(())
    }
}
