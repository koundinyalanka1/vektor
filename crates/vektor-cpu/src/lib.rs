//! Bounded 32-bit interpreter. All translated code is Rust data.
#![forbid(unsafe_code)]
mod decode;
mod flags;
mod integer;
use integer::IntOp;
mod numeric;
mod protected;
use flags::Kind;
pub use flags::LazyFlags;
use numeric::NumericOp;
pub use numeric::NumericState;
use protected::{SysOp, SystemState};
use vektor_common::{Bus, CodeStamp, Fault, GuestResult};

/// Deterministic approximation until instruction-specific timing is available.
pub const OP_CYCLES: u64 = 4;
pub const EAX: usize = 0;
pub const ECX: usize = 1;
pub const EDX: usize = 2;
pub const ESP: usize = 4;
const MAX_OPS: usize = 32;
const SLOTS: usize = 2048;

#[derive(Debug, Clone, Copy)]
struct AddressMode {
    segment: u8,
    short: bool,
}
impl AddressMode {
    fn mask(self) -> u32 {
        if self.short { 0xffff } else { u32::MAX }
    }
    fn resolve(self, offset: u32, cpu: &X86Cpu) -> u32 {
        (offset & self.mask()).wrapping_add(cpu.segment_base(self.segment))
    }
    fn access(self, offset: u32, cpu: &X86Cpu, len: usize, write: bool) -> GuestResult<u32> {
        cpu.data_address(self.segment, offset & self.mask(), len, write)
    }
    /// Address-size changes the low half only, even for dword strings.
    fn adjust(self, reg: &mut u32, delta: u32) {
        *reg = (*reg & !self.mask()) | (reg.wrapping_add(delta) & self.mask());
    }
}
#[derive(Debug, Clone, Copy)]
struct Address {
    mode: AddressMode,
    base: u8,
    index: u8,
    shift: u8,
    disp: u32,
}
impl Address {
    fn offset(self, cpu: &X86Cpu) -> u32 {
        let reg = |n: u8| cpu.gpr.get(n as usize).copied().unwrap_or(0);
        reg(self.base)
            .wrapping_add(reg(self.index) << self.shift)
            .wrapping_add(self.disp)
            & self.mode.mask()
    }
    fn access(self, cpu: &X86Cpu, len: usize, write: bool) -> GuestResult<u32> {
        self.mode.access(self.offset(cpu), cpu, len, write)
    }
}
#[derive(Debug, Clone, Copy)]
enum Source {
    Reg(u8),
    Imm(u32),
    Mem(Address),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Width {
    Byte,
    Word,
    Dword,
}
impl Width {
    fn bits(self) -> u32 {
        match self {
            Self::Byte => 8,
            Self::Word => 16,
            Self::Dword => 32,
        }
    }
    fn bytes(self) -> usize {
        self.bits() as usize / 8
    }
    fn mask(self) -> u32 {
        u32::MAX >> (32 - self.bits())
    }
    fn signed(self, v: u32) -> i32 {
        let n = 32 - self.bits();
        ((v << n) as i32) >> n
    }
    fn reg(self, index: u8) -> (usize, u32) {
        if self == Self::Byte && index >= 4 {
            ((index - 4) as usize, 8)
        } else {
            (index as usize, 0)
        }
    }
}
impl Source {
    fn read(self, cpu: &X86Cpu, bus: &mut impl Bus, width: Width) -> GuestResult<u32> {
        let value = match self {
            Self::Reg(i) => {
                let (n, shift) = width.reg(i);
                cpu.gpr[n] >> shift
            }
            Self::Imm(v) => v,
            Self::Mem(a) if width == Width::Dword => {
                bus.read32(a.access(cpu, width.bytes(), false)?)?
            }
            Self::Mem(a) => {
                let mut bytes = [0; 4];
                bus.read_bytes(
                    a.access(cpu, width.bytes(), false)?,
                    &mut bytes[..width.bytes()],
                )?;
                u32::from_le_bytes(bytes)
            }
        };
        Ok(value & width.mask())
    }
    fn write(
        self,
        value: u32,
        cpu: &mut X86Cpu,
        bus: &mut impl Bus,
        width: Width,
    ) -> GuestResult<()> {
        match self {
            Self::Reg(i) => {
                let (n, shift) = width.reg(i);
                let mask = width.mask() << shift;
                cpu.gpr[n] = (cpu.gpr[n] & !mask) | ((value << shift) & mask);
            }
            Self::Mem(a) if width == Width::Dword => {
                bus.write32(a.access(cpu, width.bytes(), true)?, value)?
            }
            Self::Mem(a) => bus.write_bytes(
                a.access(cpu, width.bytes(), true)?,
                &value.to_le_bytes()[..width.bytes()],
            )?,
            Self::Imm(_) => return Err(Fault::Unsupported("immediate destination")),
        }
        Ok(())
    }
}
#[derive(Debug, Clone, Copy)]
enum Shift {
    Left,
    Right,
    Arithmetic,
}
#[derive(Debug, Clone, Copy)]
enum StringKind {
    Move,
    Compare,
    Store,
    Load,
    Scan,
}
#[derive(Debug, Clone, Copy)]
enum Op {
    System(SysOp),
    Numeric(NumericOp),
    Integer(IntOp),
    Adc,
    Sbb,
    Loop(u8, AddressMode),
    And,
    Or,
    Not,
    Neg,
    Shift(Shift),
    Multiply(Option<u32>),
    Extend(Width, bool),
    Cmov(u8),
    Set(u8),
    Direction(bool),
    String {
        kind: StringKind,
        repeat: Option<bool>,
        mode: AddressMode,
    },
    Leave,
    Nop,
    Mov,
    Lea,
    Add,
    Inc,
    Dec,
    Sub,
    Cmp,
    Xor,
    Test,
    Push,
    Pop,
    Call,
    Import(u16),
    Jump,
    Branch(u8),
    Return,
}
#[derive(Debug, Clone, Copy)]
pub struct MicroOp {
    op: Op,
    width: Width,
    dst: Source,
    src: Source,
    next: u32,
}
impl MicroOp {
    // End on every potential store, even implicit stack writes. Revalidate before continuing.
    fn ends_block(self) -> bool {
        matches!(
            self.op,
            Op::Call
                | Op::System(_)
                | Op::Numeric(NumericOp::Mmx { opcode: 0xf7, .. })
                | Op::String { .. }
                | Op::Loop(..)
                | Op::Integer(
                    IntOp::PushFlags | IntOp::PopFlags | IntOp::PushAll | IntOp::Enter(_)
                )
                | Op::Import(_)
                | Op::Push
                | Op::Jump
                | Op::Return
                | Op::Branch(_)
        ) || matches!(self.dst, Source::Mem(_))
            || matches!((self.op, self.src), (Op::Numeric(_), Source::Mem(_)))
    }
}
#[derive(Clone, Copy)]
struct Link {
    slot: usize,
    pc: u32,
    epoch: u64,
}

/// EIP is an offset even for nonzero CS. A cached decode depends on
/// both the source bytes and the segment defaults that interpreted them.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
struct CodeSegment {
    base: u32,
    limit: u32,
    short: bool,
}
impl CodeSegment {
    fn linear(self, offset: u32) -> u32 {
        self.base.wrapping_add(offset)
    }
    fn hle(self) -> bool {
        self.base == 0 && !self.short && self.limit == u32::MAX
    }
}

pub struct DecodedBlock {
    code: CodeSegment,
    epoch: u64,
    successors: [Option<Link>; 2],
    start: u32,
    last: u32,
    stamps: [CodeStamp; 2],
    ops: Box<[MicroOp]>,
}
impl DecodedBlock {
    fn valid(&self, bus: &impl Bus, pc: u32, code: CodeSegment) -> bool {
        let linear = code.linear(pc);
        self.start == pc
            && self.code == code
            && bus.stamp(linear) == Ok(self.stamps[0])
            && (linear >> 12 == self.last >> 12 || bus.stamp(self.last) == Ok(self.stamps[1]))
    }
    fn decode(
        bus: &impl Bus,
        start: u32,
        code: CodeSegment,
        imports: &[(u32, u16)],
    ) -> GuestResult<Self> {
        let mut pc = start;
        let mut ops = Vec::new();
        for _ in 0..MAX_OPS {
            let op = match decode::decode(bus, pc, code, if code.hle() { imports } else { &[] }) {
                Ok(op) => op,
                Err(e) if ops.is_empty() => return Err(e),
                Err(_) => break, // Deliver faults only when EIP reaches that instruction.
            };
            pc = op.next;
            ops.push(op);
            if op.ends_block() || code.linear(pc) >> 12 != code.linear(start) >> 12 || pc < start {
                break;
            }
        }
        let last = code.linear(pc.wrapping_sub(1));
        Ok(Self {
            code,
            epoch: 0,
            successors: [None; 2],
            start,
            last,
            stamps: [bus.stamp(code.linear(start))?, bus.stamp(last)?],
            ops: ops.into_boxed_slice(),
        })
    }
}
pub struct BlockCache {
    pub fast_fpu: bool,
    blocks: Vec<Option<DecodedBlock>>,
    imports: Vec<(u32, u16)>,
    pub decodes: u64,
    pub chains: u64,
    victim: Box<[usize]>,
}
impl BlockCache {
    /// Keep the current executable's validated imports. Saved states never
    /// supply decoded instructions, import targets or cached successor links.
    pub fn cold(&self) -> Self {
        let mut fresh = Self::new(self.imports.clone());
        fresh.fast_fpu = self.fast_fpu;
        fresh
    }

    pub fn new(mut imports: Vec<(u32, u16)>) -> Self {
        imports.sort_unstable();
        Self {
            fast_fpu: false,
            blocks: (0..SLOTS).map(|_| None).collect(),
            imports,
            decodes: 0,
            chains: 0,
            victim: vec![0; SLOTS / 2].into_boxed_slice(),
        }
    }
    /// Two ways per set. Links are hints only: validate both the cache epoch
    /// and current guest code permissions/generations on every transition.
    #[inline]
    fn resolve(
        &mut self,
        bus: &impl Bus,
        pc: u32,
        code: CodeSegment,
        previous: Option<usize>,
    ) -> GuestResult<usize> {
        if let Some(from) = previous {
            for link in self.blocks[from]
                .as_ref()
                .unwrap()
                .successors
                .iter()
                .flatten()
            {
                if link.pc == pc
                    && self.blocks[link.slot]
                        .as_ref()
                        .is_some_and(|b| b.epoch == link.epoch && b.valid(bus, pc, code))
                {
                    self.chains += 1;
                    self.victim[link.slot / 2] = 1 - (link.slot & 1);
                    return Ok(link.slot);
                }
            }
        }
        self.lookup_block(bus, pc, code, previous)
    }
    fn lookup_block(
        &mut self,
        bus: &impl Bus,
        pc: u32,
        code: CodeSegment,
        previous: Option<usize>,
    ) -> GuestResult<usize> {
        let set = (pc as usize ^ (pc as usize >> 11)) & (SLOTS / 2 - 1);
        let base = set * 2;
        let hit = (base..base + 2).find(|&i| {
            self.blocks[i]
                .as_ref()
                .is_some_and(|b| b.start == pc && b.code == code)
        });
        let slot = hit.unwrap_or(base + self.victim[set]);
        if !self.blocks[slot]
            .as_ref()
            .is_some_and(|b| b.valid(bus, pc, code))
        {
            let mut b = DecodedBlock::decode(bus, pc, code, &self.imports)?;
            self.decodes += 1;
            b.epoch = self.decodes;
            self.blocks[slot] = Some(b);
        }
        self.victim[set] = 1 - (slot & 1);
        let epoch = self.blocks[slot].as_ref().unwrap().epoch;
        if let Some(from) = previous {
            if from != slot || hit == Some(slot) {
                let links = &mut self.blocks[from].as_mut().unwrap().successors;
                if links[0].is_none_or(|l| l.pc != pc) {
                    links[1] = links[0]
                }
                links[0] = Some(Link { slot, pc, epoch });
            }
        }
        Ok(slot)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    CallbackReturn,
    Budget,
    Device,
    Idle,
    Kernel(u16),
}
#[derive(Default, Debug, Clone)]
pub struct X86Cpu {
    pub eip: u32,
    pub tsc: u64,
    pub fs_base: u32,
    pub gpr: [u32; 8],
    pub flags: LazyFlags,
    pub numeric: NumericState,
    system: SystemState,
}
vektor_common::state_fields!(X86Cpu {
    eip,
    tsc,
    fs_base,
    gpr,
    flags,
    numeric,
    system
});

impl X86Cpu {
    pub fn new(eip: u32, esp: u32) -> Self {
        let mut cpu = Self {
            eip,
            ..Self::default()
        };
        cpu.gpr[ESP] = esp;
        cpu
    }
    pub fn run(
        &mut self,
        bus: &mut impl Bus,
        cache: &mut BlockCache,
        budget: u32,
    ) -> GuestResult<(u32, Exit)> {
        self.configure_pages(bus);
        let mut count = 0;
        let mut last = None;
        while count < budget {
            if self.deliver_irq(bus)? {
                count += 1;
                self.tsc = self.tsc.wrapping_add(OP_CYCLES);
                continue;
            }
            if self.halted() {
                return Ok((count, Exit::Idle));
            }
            let code = self.code_segment();
            let hle = code.hle() && !self.real();
            if self.eip == vektor_common::CALLBACK_RETURN && hle {
                return Ok((count, Exit::CallbackReturn));
            }
            if (0x80000001..=0x80000176).contains(&self.eip) && hle {
                return Ok((count, Exit::Kernel(self.eip as u16)));
            }
            let slot = match cache.resolve(bus, self.eip, code, last) {
                Ok(slot) => slot,
                Err(e) => {
                    self.handle_fault(e, bus)?;
                    count += 1;
                    self.tsc = self.tsc.wrapping_add(OP_CYCLES);
                    continue;
                }
            };
            let block = cache.blocks[slot].as_ref().unwrap();
            last = Some(slot);
            // POPF and system instructions end their block, so debug
            // enables, CPL and alignment checks stay fixed inside the loop.
            let debug = self.debug_active();
            for op in &block.ops {
                let result = if debug {
                    self.debug_step(*op, bus, cache.fast_fpu)
                } else {
                    self.execute_cached(op, bus, cache.fast_fpu)
                };
                count += 1;
                self.tsc = self.tsc.wrapping_add(OP_CYCLES);
                let trap = match result {
                    Ok(t) => t,
                    Err(e) => {
                        self.handle_fault(e, bus)?;
                        break;
                    }
                };
                if let Some(n) = trap {
                    return Ok((count, Exit::Kernel(n)));
                }
                if self.retire_shadow() || count == budget || debug {
                    break;
                }
            }
            if bus.device_work() {
                return Ok((count, Exit::Device));
            }
        }
        Ok((count, Exit::Budget))
    }
    fn push(&mut self, value: u32, width: Width, bus: &mut impl Bus) -> GuestResult<()> {
        let sp = self.stack_adjust(self.gpr[ESP], (width.bytes() as u32).wrapping_neg());
        let address = self.stack_address(sp, width.bytes(), true)?;
        if width == Width::Word {
            bus.write_bytes(address, &(value as u16).to_le_bytes())?;
        } else {
            bus.write32(address, value)?;
        }
        self.gpr[ESP] = sp;
        Ok(())
    }
    /// Keep the common 32-bit register and stack forms out of the general
    /// operand decoder. Single stepping still uses the general interpreter.
    #[inline(always)]
    fn execute_cached(
        &mut self,
        i: &MicroOp,
        bus: &mut impl Bus,
        fast_fpu: bool,
    ) -> GuestResult<Option<u16>> {
        use Source::{Imm, Mem, Reg};
        if i.width != Width::Dword {
            return self.execute(*i, bus, fast_fpu);
        }
        let mut next = i.next;
        match (i.op, i.dst, i.src) {
            (Op::Numeric(op), _, src) => self.execute_numeric(op, src, bus, fast_fpu)?,
            (Op::Mov, Reg(d), Reg(s)) => self.gpr[d as usize] = self.gpr[s as usize],
            (Op::Mov, Reg(d), Imm(v)) => self.gpr[d as usize] = v,
            (Op::Mov, Reg(d), Mem(a)) => {
                self.gpr[d as usize] = bus.read32(a.access(self, 4, false)?)?;
            }
            (Op::Mov, Mem(a), Reg(s)) => {
                bus.write32(a.access(self, 4, true)?, self.gpr[s as usize])?;
            }
            (Op::Lea, Reg(d), Mem(a)) => self.gpr[d as usize] = a.offset(self),
            (Op::Push, _, Reg(s)) => self.push(self.gpr[s as usize], Width::Dword, bus)?,
            (Op::Push, _, Imm(v)) => self.push(v, Width::Dword, bus)?,
            (Op::Pop, Reg(d), _) => {
                let sp = self.gpr[ESP];
                let mut word = [0; 4];
                bus.read_bytes(self.stack_address(sp, 4, false)?, &mut word)?;
                self.gpr[ESP] = self.stack_adjust(sp, 4);
                self.gpr[d as usize] = u32::from_le_bytes(word);
            }
            (Op::Call, _, Imm(target)) => {
                next = self.near_target(target)?;
                self.push(i.next, Width::Dword, bus)?;
            }
            (Op::Return, _, Imm(extra)) => {
                let sp = self.gpr[ESP];
                let mut word = [0; 4];
                bus.read_bytes(self.stack_address(sp, 4, false)?, &mut word)?;
                next = self.near_target(u32::from_le_bytes(word))?;
                self.gpr[ESP] = self.stack_adjust(sp, 4 + extra);
            }
            (Op::Jump, _, Imm(target)) => next = self.near_target(target)?,
            (Op::Branch(cc), _, Imm(target)) => {
                if self.flags.condition(cc) {
                    next = self.near_target(target)?;
                }
            }
            (Op::Add | Op::And | Op::Sub | Op::Cmp, Reg(d), Imm(b)) => {
                let a = self.gpr[d as usize];
                let (kind, result) = match i.op {
                    Op::Add => (Kind::Add, a.wrapping_add(b)),
                    Op::And => (Kind::Logic, a & b),
                    _ => (Kind::Sub, a.wrapping_sub(b)),
                };
                if !matches!(i.op, Op::Cmp) {
                    self.gpr[d as usize] = result;
                }
                self.flags.record(kind, a, b, result, Width::Dword);
            }
            _ => return self.execute(*i, bus, fast_fpu),
        }
        self.retired(i.op, next);
        self.eip = next;
        Ok(None)
    }
    fn execute(
        &mut self,
        i: MicroOp,
        bus: &mut impl Bus,
        fast_fpu: bool,
    ) -> GuestResult<Option<u16>> {
        let mut next = i.next;
        let mut trap = None;
        let width = i.width;
        let mask = width.mask();
        let b = match (i.op, i.src) {
            (Op::Numeric(_) | Op::System(_), _) => 0,
            (Op::Lea, Source::Mem(a)) => a.offset(self),
            (Op::Extend(src, signed), operand) => {
                let raw = operand.read(self, bus, src)?;
                if signed { src.signed(raw) as u32 } else { raw }
            }
            (Op::Shift(_), operand) => operand.read(self, bus, Width::Byte)? & 31,
            _ => i.src.read(self, bus, width)?,
        };
        match i.op {
            Op::Nop => (),
            Op::System(op) => {
                self.system_op(op, i, bus, &mut next)?;
                self.configure_pages(bus);
            }
            Op::Numeric(op) => self.execute_numeric(op, i.src, bus, fast_fpu)?,
            Op::Integer(op) => self.execute_integer(op, i, b, bus)?,
            Op::Loop(kind, mode) => {
                if kind != 3 {
                    mode.adjust(&mut self.gpr[ECX], u32::MAX);
                }
                let count = self.gpr[ECX] & mode.mask();
                let take = match kind {
                    0 | 1 => count != 0 && self.flags.condition(5 - kind),
                    2 => count != 0,
                    _ => count == 0,
                };
                if take {
                    next = self.near_target(b)?;
                }
            }
            Op::Mov | Op::Lea | Op::Extend(..) => i.dst.write(b, self, bus, width)?,
            Op::Set(cc) => {
                let v = self.flags.condition(cc);
                i.dst.write(u32::from(v), self, bus, width)?
            }
            Op::Cmov(cc) => {
                if self.flags.condition(cc) {
                    i.dst.write(b, self, bus, width)?
                }
            }
            Op::Direction(neg) => self.flags.set_direction(neg),
            Op::String { kind, repeat, mode } => {
                if self.string_element(kind, repeat, mode, width, bus)? {
                    next = self.eip;
                }
            }
            Op::Push => self.push(b, width, bus)?,
            Op::Leave => {
                let bp = self.stack_set(self.gpr[ESP], self.gpr[5]);
                let mut bytes = [0; 4];
                bus.read_bytes(
                    self.stack_address(bp, width.bytes(), false)?,
                    &mut bytes[..width.bytes()],
                )?;
                Source::Reg(5).write(u32::from_le_bytes(bytes), self, bus, width)?;
                self.gpr[ESP] = self.stack_adjust(bp, width.bytes() as u32);
            }
            Op::Pop => {
                let sp = self.gpr[ESP];
                let mut bytes = [0; 4];
                bus.read_bytes(
                    self.stack_address(sp, width.bytes(), false)?,
                    &mut bytes[..width.bytes()],
                )?;
                // POP [esp+disp] computes its address after the increment.
                self.gpr[ESP] = self.stack_adjust(sp, width.bytes() as u32);
                if let Err(e) = i.dst.write(u32::from_le_bytes(bytes), self, bus, width) {
                    self.gpr[ESP] = sp;
                    return Err(e);
                }
            }
            Op::Call | Op::Import(_) => {
                self.near_target(b)?;
                self.push(next, width, bus)?;
                next = b;
                if let Op::Import(n) = i.op {
                    if b == 0x80000000 | n as u32 {
                        trap = Some(n)
                    }
                }
            }
            Op::Return => {
                let mut bytes = [0; 4];
                bus.read_bytes(
                    self.stack_address(self.gpr[ESP], width.bytes(), false)?,
                    &mut bytes[..width.bytes()],
                )?;
                next = self.near_target(u32::from_le_bytes(bytes))?;
                self.gpr[ESP] = self.stack_adjust(self.gpr[ESP], width.bytes() as u32 + b);
            }
            Op::Jump => next = self.near_target(b)?,
            Op::Branch(cc) => {
                if self.flags.condition(cc) {
                    next = self.near_target(b)?
                }
            }
            Op::Multiply(factor) => {
                let a = match factor {
                    Some(v) => v,
                    None => i.dst.read(self, bus, width)?,
                };
                let product = i64::from(width.signed(a)) * i64::from(width.signed(b));
                let truncated = product as u32 & mask;
                i.dst.write(truncated, self, bus, width)?;
                let overflow = product != i64::from(width.signed(truncated));
                self.flags.carry_overflow(overflow, overflow);
            }
            Op::Shift(kind) => {
                let a = i.dst.read(self, bus, width)?;
                if b != 0 {
                    let msb = 1 << (width.bits() - 1);
                    let (r, cf, of) = match kind {
                        Shift::Left => {
                            let r = (a << b) & mask;
                            let cf = a << (b - 1) & msb != 0;
                            (r, cf, (r & msb != 0) ^ cf)
                        }
                        Shift::Right => (a >> b, (a >> (b - 1)) & 1 != 0, a & msb != 0),
                        Shift::Arithmetic => {
                            let v = width.signed(a);
                            ((v >> b) as u32 & mask, (v >> (b - 1)) & 1 != 0, false)
                        }
                    };
                    i.dst.write(r, self, bus, width)?;
                    self.flags.record(Kind::Logic, 0, 0, r, width);
                    self.flags.carry_overflow(cf, b == 1 && of);
                }
            }
            Op::Not | Op::Neg => {
                let a = i.dst.read(self, bus, width)?;
                if matches!(i.op, Op::Neg) {
                    let r = a.wrapping_neg() & mask;
                    i.dst.write(r, self, bus, width)?;
                    self.flags.record(Kind::Sub, 0, a, r, width)
                } else {
                    i.dst.write(!a, self, bus, width)?
                }
            }
            op => {
                let a = i.dst.read(self, bus, width)?;
                let (kind, result) = match op {
                    Op::Adc if self.flags.carry() => {
                        (Kind::AddCarry, a.wrapping_add(b).wrapping_add(1))
                    }
                    Op::Sbb if self.flags.carry() => {
                        (Kind::SubBorrow, a.wrapping_sub(b).wrapping_sub(1))
                    }
                    Op::Add | Op::Adc => (Kind::Add, a.wrapping_add(b)),
                    Op::Inc => (Kind::Inc, a.wrapping_add(b)),
                    Op::Sub | Op::Sbb | Op::Cmp => (Kind::Sub, a.wrapping_sub(b)),
                    Op::Dec => (Kind::Dec, a.wrapping_sub(b)),
                    Op::Xor => (Kind::Logic, a ^ b),
                    Op::Or => (Kind::Logic, a | b),
                    Op::And | Op::Test => (Kind::Logic, a & b),
                    _ => unreachable!(),
                };
                let result = result & mask;
                if !matches!(op, Op::Test | Op::Cmp) {
                    i.dst.write(result, self, bus, width)?
                }
                self.flags.record(kind, a, b, result, width);
            }
        }
        self.retired(i.op, next);
        self.eip = next;
        Ok(trap)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    mod cached;
    mod encodings;
    mod integer;
    mod numeric;
    mod opcode_map;
    struct Flat(Vec<u8>, u64);
    impl Bus for Flat {
        fn fetch8(&self, va: u32) -> GuestResult<u8> {
            self.0.get(va as usize).copied().ok_or(Fault::Execute(va))
        }
        fn stamp(&self, va: u32) -> GuestResult<CodeStamp> {
            Ok(CodeStamp {
                generation: if va >= 4096 { self.1 } else { 0 },
                ..CodeStamp::default()
            })
        }
        fn read_bytes(&self, va: u32, out: &mut [u8]) -> GuestResult<()> {
            let data = self
                .0
                .get(va as usize..)
                .and_then(|tail| tail.get(..out.len()))
                .ok_or(Fault::Read(va))?;
            out.copy_from_slice(data);
            Ok(())
        }
        fn write_bytes(&mut self, va: u32, data: &[u8]) -> GuestResult<()> {
            self.0
                .get_mut(va as usize..)
                .and_then(|tail| tail.get_mut(..data.len()))
                .ok_or(Fault::Write(va))?
                .copy_from_slice(data);
            self.1 += 1;
            Ok(())
        }
        fn validate_read(&self, va: u32, len: usize) -> GuestResult<()> {
            self.validate_write(va, len).map_err(|_| Fault::Read(va))
        }
        fn validate_write(&self, va: u32, len: usize) -> GuestResult<()> {
            self.0
                .get(va as usize..)
                .filter(|data| data.len() >= len)
                .map(|_| ())
                .ok_or(Fault::Write(va))
        }

        fn read32(&mut self, va: u32) -> GuestResult<u32> {
            let mut value = [0; 4];
            self.read_bytes(va, &mut value)?;
            Ok(u32::from_le_bytes(value))
        }
        fn write32(&mut self, va: u32, v: u32) -> GuestResult<()> {
            self.write_bytes(va, &v.to_le_bytes())
        }
    }
    #[test]
    fn loop_cache_and_precise_decode_fault() {
        let mut bus = Flat(
            vec![0xb9, 3, 0, 0, 0, 0x40, 0x49, 0x75, 0xfc, 0x0f, 0x0b],
            0,
        );
        let mut cpu = X86Cpu::default();
        let mut cache = BlockCache::new(vec![]);
        assert_eq!(
            cpu.run(&mut bus, &mut cache, 12),
            Err(Fault::Instruction {
                eip: 9,
                opcode: 0x0f
            })
        );
        assert_eq!(
            (cpu.gpr[EAX], cpu.gpr[ECX], cpu.eip, cache.decodes),
            (3, 0, 9, 2)
        );
    }
    #[test]
    fn split_immediate_invalidation() {
        let mut bus = Flat(vec![0; 8192], 0);
        bus.0[4095] = 0xb8;
        let mut cpu = X86Cpu::new(4095, 0);
        let mut cache = BlockCache::new(vec![]);
        for n in [0, 42] {
            cpu.eip = 4095;
            bus.write32(4096, n).unwrap();
            cpu.run(&mut bus, &mut cache, 1).unwrap();
            assert_eq!(cpu.gpr[EAX], n);
        }
        assert_eq!(cache.decodes, 2);
    }
    #[test]
    fn sib_and_rebound_import() {
        let mut bus = Flat(vec![0; 512], 0);
        bus.0[..10].copy_from_slice(&[0x8d, 0x44, 0x8b, 0xfc, 0xff, 0x15, 100, 0, 0, 0]);
        let mut cpu = X86Cpu::new(0, 512);
        cpu.gpr[3] = 64;
        cpu.gpr[1] = 2;
        let mut cache = BlockCache::new(vec![(100, 126)]);
        bus.write32(100, 0x8000007e).unwrap();
        assert_eq!(cpu.run(&mut bus, &mut cache, 2), Ok((2, Exit::Kernel(126))));
        assert_eq!(cpu.gpr[0], 68);
        assert_eq!(bus.read32(508), Ok(10));
        bus.write32(100, 64).unwrap();
        cpu.eip = 0;
        assert_eq!(cpu.run(&mut bus, &mut cache, 2), Ok((2, Exit::Budget)));
        assert_eq!(cpu.eip, 64);
    }

    #[test]
    fn partial_registers_extend_and_use_guest_segment() {
        let mut bus = Flat(vec![0; 256], 0);
        let code = [
            0xb8, 0x78, 0x56, 0x34, 0x12, 0xb4, 0x80, // AH
            0x0f, 0xbe, 0xcc, // movsx ecx,ah
            0x66, 0x89, 0x05, 0x80, 0, 0, 0, // store AX
            0x64, 0x0f, 0xb7, 0x15, 0, 0, 0, 0, // movzx edx,word fs:[0]
            0x66, 0x05, 0x88, 0x7f, // wrap AX to zero
            0x0f, 0x94, 0xc3, // setz bl
        ];
        bus.0[..code.len()].copy_from_slice(&code);
        let mut cpu = X86Cpu {
            fs_base: 128,
            ..Default::default()
        };
        cpu.run(&mut bus, &mut BlockCache::new(vec![]), 7).unwrap();
        assert_eq!(cpu.gpr[..4], [0x12340000, 0xffffff80, 0x8078, 1]);
        assert!(cpu.flags.condition(2));
        assert_eq!(bus.0[128..131], [0x78, 0x80, 0]);
    }
    #[test]
    fn imul_and_shift_conditions() {
        let mut cpu = X86Cpu::default();
        let mut cache = BlockCache::new(vec![]);
        let mut bus = Flat(
            vec![
                0xb8, 0, 0, 0, 0x40, 0x6b, 0xc0, 2, 0x0f, 0x40, 0xc8, 0xc1, 0xf9, 3, 0xc1, 0xe1, 32,
            ],
            0,
        );
        cpu.run(&mut bus, &mut cache, 3).unwrap();
        assert!(cpu.flags.condition(0) && cpu.flags.condition(2));
        assert_eq!(cpu.gpr[ECX], 0x80000000);
        cpu.run(&mut bus, &mut cache, 2).unwrap();
        assert_eq!(cpu.gpr[ECX], 0xf0000000);
        assert!(cpu.flags.condition(8) && !cpu.flags.condition(2));
    }
    #[test]
    fn repeat_respects_preemption_and_direction() {
        let mut bus = Flat(vec![0; 128], 0);
        bus.0[..4].copy_from_slice(&[0xfd, 0xf3, 0xa4, 0xfc]);
        bus.0[32..35].copy_from_slice(&[4, 5, 6]);
        let mut cpu = X86Cpu::default();
        cpu.gpr[ECX] = 3;
        cpu.gpr[6] = 34;
        cpu.gpr[7] = 66;
        let mut cache = BlockCache::new(vec![]);
        cpu.run(&mut bus, &mut cache, 2).unwrap();
        assert_eq!((cpu.eip, cpu.gpr[ECX]), (1, 2));
        assert_eq!(bus.0[64..67], [0, 0, 6]);
        cpu.run(&mut bus, &mut cache, 3).unwrap();
        assert_eq!(bus.0[64..67], [4, 5, 6]);
        assert_eq!((cpu.eip, cpu.gpr[ECX]), (4, 0));
        assert!(!cpu.flags.direction());
    }
    #[test]
    fn decoder_rejects_overlong_prefixes() {
        let mut bus = Flat(vec![0x66; 16], 0);
        bus.0[15] = 0x90;
        assert!(matches!(
            X86Cpu::default().run(&mut bus, &mut BlockCache::new(vec![]), 1),
            Err(Fault::Instruction { eip: 0, .. })
        ));
    }

    #[test]
    fn chain_revalidates_code_after_self_modification_and_eviction() {
        let mut bus = Flat(vec![0; 8192], 0);
        bus.0[4096..4099].copy_from_slice(&[0x40, 0xeb, 0xfd]);
        let mut cache = BlockCache::new(vec![]);
        let mut cpu = X86Cpu::new(4096, 0);
        cpu.run(&mut bus, &mut cache, 8).unwrap();
        assert_eq!((cpu.gpr[0], cache.chains, cache.decodes), (4, 2, 1));
        bus.write_bytes(4096, &[0x48]).unwrap();
        cpu.run(&mut bus, &mut cache, 4).unwrap();
        assert_eq!((cpu.gpr[0], cache.decodes), (2, 2));
        // Map two other blocks to the same set and force eviction.
        for pc in [2, 1026] {
            bus.0[pc] = 0x90;
            cpu.eip = pc as u32;
            cpu.run(&mut bus, &mut cache, 1).unwrap();
        }
        cpu.eip = 4096;
        cpu.run(&mut bus, &mut cache, 2).unwrap();
        assert_eq!((cpu.gpr[0], cache.decodes), (1, 5));
    }
}
