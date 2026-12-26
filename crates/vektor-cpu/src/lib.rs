//! Bounded 32-bit interpreter. All translated code is Rust data.
#![forbid(unsafe_code)]
mod decode;
mod flags;
use flags::Kind;
pub use flags::LazyFlags;
use vektor_common::{Bus, CodeStamp, Fault, GuestResult};

pub const EAX: usize = 0;
pub const ECX: usize = 1;
pub const EDX: usize = 2;
pub const ESP: usize = 4;
const MAX_OPS: usize = 32;
const SLOTS: usize = 2048;

#[derive(Debug, Clone, Copy)]
struct Address {
    base: u8,
    index: u8,
    shift: u8,
    disp: u32,
}
impl Address {
    fn resolve(self, cpu: &X86Cpu) -> u32 {
        let reg = |n: u8| cpu.gpr.get(n as usize).copied().unwrap_or(0);
        reg(self.base)
            .wrapping_add(reg(self.index) << self.shift)
            .wrapping_add(self.disp)
    }
}
#[derive(Debug, Clone, Copy)]
enum Source {
    Reg(u8),
    Imm(u32),
    Mem(Address),
}
impl Source {
    fn read(self, cpu: &X86Cpu, bus: &mut impl Bus) -> GuestResult<u32> {
        match self {
            Self::Reg(i) => Ok(cpu.gpr[i as usize]),
            Self::Imm(v) => Ok(v),
            Self::Mem(a) => bus.read32(a.resolve(cpu)),
        }
    }
    fn write(self, value: u32, cpu: &mut X86Cpu, bus: &mut impl Bus) -> GuestResult<()> {
        match self {
            Self::Reg(i) => cpu.gpr[i as usize] = value,
            Self::Mem(a) => bus.write32(a.resolve(cpu), value)?,
            Self::Imm(_) => return Err(Fault::Unsupported("immediate destination")),
        }
        Ok(())
    }
}
#[derive(Debug, Clone, Copy)]
enum Op {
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
    dst: Source,
    src: Source,
    next: u32,
}
impl MicroOp {
    // End on every potential store, even implicit stack writes. Revalidate before continuing.
    fn ends_block(self) -> bool {
        matches!(
            self.op,
            Op::Call | Op::Import(_) | Op::Push | Op::Jump | Op::Return | Op::Branch(_)
        ) || matches!(self.dst, Source::Mem(_))
    }
}
pub struct DecodedBlock {
    start: u32,
    last: u32,
    stamps: [CodeStamp; 2],
    ops: Box<[MicroOp]>,
}
impl DecodedBlock {
    fn valid(&self, bus: &impl Bus, pc: u32) -> bool {
        self.start == pc
            && bus.stamp(pc) == Ok(self.stamps[0])
            && (pc >> 12 == self.last >> 12 || bus.stamp(self.last) == Ok(self.stamps[1]))
    }
    fn decode(bus: &impl Bus, start: u32, imports: &[(u32, u16)]) -> GuestResult<Self> {
        let mut pc = start;
        let mut ops = Vec::new();
        for _ in 0..MAX_OPS {
            let op = match decode::decode(bus, pc, imports) {
                Ok(op) => op,
                Err(e) if ops.is_empty() => return Err(e),
                Err(_) => break, // Deliver faults only when EIP reaches that instruction.
            };
            pc = op.next;
            ops.push(op);
            if op.ends_block() || pc >> 12 != start >> 12 {
                break;
            }
        }
        let last = pc.wrapping_sub(1);
        Ok(Self {
            start,
            last,
            stamps: [bus.stamp(start)?, bus.stamp(last)?],
            ops: ops.into_boxed_slice(),
        })
    }
}
pub struct BlockCache {
    blocks: Vec<Option<DecodedBlock>>,
    imports: Vec<(u32, u16)>,
    pub decodes: u64,
}
impl BlockCache {
    pub fn new(mut imports: Vec<(u32, u16)>) -> Self {
        imports.sort_unstable();
        Self {
            blocks: (0..SLOTS).map(|_| None).collect(),
            imports,
            decodes: 0,
        }
    }
    fn get(&mut self, bus: &impl Bus, pc: u32) -> GuestResult<&DecodedBlock> {
        let slot = &mut self.blocks[(pc as usize ^ (pc as usize >> 11)) & (SLOTS - 1)];
        if !slot.as_ref().is_some_and(|b| b.valid(bus, pc)) {
            *slot = Some(DecodedBlock::decode(bus, pc, &self.imports)?);
            self.decodes += 1;
        }
        Ok(slot.as_ref().unwrap())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Budget,
    Kernel(u16),
}
#[derive(Default, Debug, Clone)]
pub struct X86Cpu {
    pub eip: u32,
    pub gpr: [u32; 8],
    pub flags: LazyFlags,
}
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
        let mut count = 0;
        while count < budget {
            if (0x80000001..=0x80000176).contains(&self.eip) {
                return Ok((count, Exit::Kernel(self.eip as u16)));
            }
            let block = cache.get(bus, self.eip)?;
            for &op in &block.ops {
                let trap = self.execute(op, bus)?;
                count += 1;
                if let Some(n) = trap {
                    return Ok((count, Exit::Kernel(n)));
                }
                if count == budget {
                    break;
                }
            }
        }
        Ok((count, Exit::Budget))
    }
    fn push(&mut self, value: u32, bus: &mut impl Bus) -> GuestResult<()> {
        let sp = self.gpr[ESP].wrapping_sub(4);
        bus.write32(sp, value)?;
        self.gpr[ESP] = sp;
        Ok(())
    }
    fn execute(&mut self, i: MicroOp, bus: &mut impl Bus) -> GuestResult<Option<u16>> {
        let mut next = i.next;
        let mut trap = None;
        let b = match (i.op, i.src) {
            (Op::Lea, Source::Mem(a)) => a.resolve(self),
            _ => i.src.read(self, bus)?,
        };
        match i.op {
            Op::Nop => (),
            Op::Mov | Op::Lea => i.dst.write(b, self, bus)?,
            Op::Push => self.push(b, bus)?,
            Op::Pop => {
                let v = bus.read32(self.gpr[ESP])?;
                self.gpr[ESP] = self.gpr[ESP].wrapping_add(4);
                i.dst.write(v, self, bus)?;
            }
            Op::Call | Op::Import(_) => {
                self.push(next, bus)?;
                next = b;
                // Preserve guest IAT rebinding. Only trap when the slot still matches.
                if let Op::Import(n) = i.op {
                    if b == 0x80000000 | n as u32 {
                        trap = Some(n)
                    }
                }
            }
            Op::Return => {
                next = bus.read32(self.gpr[ESP])?;
                self.gpr[ESP] = self.gpr[ESP].wrapping_add(4 + b);
            }
            Op::Jump => next = b,
            Op::Branch(cc) => {
                if self.flags.condition(cc) {
                    next = b
                }
            }
            op => {
                let a = i.dst.read(self, bus)?;
                let (kind, result) = match op {
                    Op::Add => (Kind::Add, a.wrapping_add(b)),
                    Op::Inc => (Kind::Inc, a.wrapping_add(b)),
                    Op::Sub | Op::Cmp => (Kind::Sub, a.wrapping_sub(b)),
                    Op::Dec => (Kind::Dec, a.wrapping_sub(b)),
                    Op::Xor => (Kind::Logic, a ^ b),
                    Op::Test => (Kind::Logic, a & b),
                    _ => unreachable!(),
                };
                if !matches!(op, Op::Test | Op::Cmp) {
                    i.dst.write(result, self, bus)?
                }
                self.flags.record(kind, a, b, result);
            }
        }
        self.eip = next;
        Ok(trap)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
        fn read32(&mut self, va: u32) -> GuestResult<u32> {
            Ok(u32::from_le_bytes(
                self.0[va as usize..][..4].try_into().unwrap(),
            ))
        }
        fn write32(&mut self, va: u32, v: u32) -> GuestResult<()> {
            self.0[va as usize..][..4].copy_from_slice(&v.to_le_bytes());
            self.1 += 1;
            Ok(())
        }
    }
    #[test]
    fn loop_cache_and_precise_decode_fault() {
        let mut bus = Flat(vec![0xb9, 3, 0, 0, 0, 0x40, 0x49, 0x75, 0xfc, 0xf4], 0);
        let mut cpu = X86Cpu::default();
        let mut cache = BlockCache::new(vec![]);
        assert_eq!(
            cpu.run(&mut bus, &mut cache, 12),
            Err(Fault::Instruction {
                eip: 9,
                opcode: 0xf4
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
}
