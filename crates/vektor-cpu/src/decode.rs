use super::{Address, MicroOp, Op, Source};
use Source::{Imm, Mem, Reg};
use vektor_common::{Bus, Fault, GuestResult};
struct Reader<'a, B> {
    bus: &'a B,
    pc: u32,
}
impl<B: Bus> Reader<'_, B> {
    fn byte(&mut self) -> GuestResult<u8> {
        let v = self.bus.fetch8(self.pc)?;
        self.pc = self.pc.wrapping_add(1);
        Ok(v)
    }
    fn word(&mut self) -> GuestResult<u32> {
        Ok(u32::from_le_bytes([
            self.byte()?,
            self.byte()?,
            self.byte()?,
            self.byte()?,
        ]))
    }
    fn signed(&mut self) -> GuestResult<u32> {
        Ok(self.byte()? as i8 as u32)
    }
    fn modrm(&mut self) -> GuestResult<(u8, Source)> {
        let m = self.byte()?;
        let (mode, reg, rm) = (m >> 6, (m >> 3) & 7, m & 7);
        if mode == 3 {
            return Ok((reg, Reg(rm)));
        }
        let (mut base, index, shift) = if rm == 4 {
            let s = self.byte()?;
            let idx = (s >> 3) & 7;
            (s & 7, if idx == 4 { 8 } else { idx }, s >> 6)
        } else {
            (rm, 8, 0)
        };
        let disp = match mode {
            0 if base == 5 => {
                base = 8;
                self.word()?
            }
            1 => self.signed()?,
            2 => self.word()?,
            _ => 0,
        };
        Ok((
            reg,
            Mem(Address {
                base,
                index,
                shift,
                disp,
            }),
        ))
    }
}

pub(super) fn decode(bus: &impl Bus, pc: u32, slots: &[(u32, u16)]) -> GuestResult<MicroOp> {
    let mut r = Reader { bus, pc };
    let opcode = r.byte()?;
    let bad = Fault::Instruction { eip: pc, opcode };
    let mut dst = Reg(0);
    let mut src = Imm(0);
    let op = match opcode {
        0x90 => Op::Nop,
        0x40..=0x4f => {
            dst = Reg(opcode & 7);
            src = Imm(1);
            if opcode < 0x48 { Op::Inc } else { Op::Dec }
        }
        0x50..=0x57 => {
            src = Reg(opcode & 7);
            Op::Push
        }
        0x58..=0x5f => {
            dst = Reg(opcode & 7);
            Op::Pop
        }
        0x68 | 0x6a => {
            src = Imm(if opcode == 0x68 {
                r.word()?
            } else {
                r.signed()?
            });
            Op::Push
        }
        0xb8..=0xbf => {
            dst = Reg(opcode & 7);
            src = Imm(r.word()?);
            Op::Mov
        }
        0xa1 | 0xa3 => {
            src = Mem(Address {
                base: 8,
                index: 8,
                shift: 0,
                disp: r.word()?,
            });
            if opcode == 0xa3 {
                std::mem::swap(&mut dst, &mut src)
            }
            Op::Mov
        }
        0x89 | 0x8b | 0x8d | 0x01 | 0x03 | 0x29 | 0x2b | 0x31 | 0x33 | 0x39 | 0x3b | 0x85 => {
            let (reg, rm) = r.modrm()?;
            (dst, src) = (rm, Reg(reg));
            if opcode & 2 != 0 || opcode == 0x8d {
                std::mem::swap(&mut dst, &mut src)
            }
            match opcode {
                0x89 | 0x8b => Op::Mov,
                0x8d if matches!(src, Mem(_)) => Op::Lea,
                0x01 | 0x03 => Op::Add,
                0x29 | 0x2b => Op::Sub,
                0x31 | 0x33 => Op::Xor,
                0x39 | 0x3b => Op::Cmp,
                0x85 => Op::Test,
                _ => return Err(bad),
            }
        }
        0x05 | 0x2d | 0x35 | 0x3d => {
            src = Imm(r.word()?);
            match opcode {
                0x05 => Op::Add,
                0x2d => Op::Sub,
                0x35 => Op::Xor,
                _ => Op::Cmp,
            }
        }
        0x81 | 0x83 | 0xc7 => {
            let (ext, rm) = r.modrm()?;
            dst = rm;
            src = Imm(if opcode == 0x83 {
                r.signed()?
            } else {
                r.word()?
            });
            match (opcode, ext) {
                (0xc7, 0) => Op::Mov,
                (0xc7, _) => return Err(bad),
                (_, 0) => Op::Add,
                (_, 5) => Op::Sub,
                (_, 6) => Op::Xor,
                (_, 7) => Op::Cmp,
                _ => return Err(bad),
            }
        }
        0xff => {
            let (ext, rm) = r.modrm()?;
            src = rm;
            match ext {
                2 => {
                    if let Mem(Address {
                        base: 8,
                        index: 8,
                        disp,
                        ..
                    }) = rm
                    {
                        if let Ok(i) = slots.binary_search_by_key(&disp, |s| s.0) {
                            return Ok(MicroOp {
                                op: Op::Import(slots[i].1),
                                dst,
                                src,
                                next: r.pc,
                            });
                        }
                    }
                    Op::Call
                }
                4 => Op::Jump,
                6 => Op::Push,
                _ => return Err(bad),
            }
        }
        0xc2 | 0xc3 => {
            if opcode == 0xc2 {
                src = Imm(u16::from_le_bytes([r.byte()?, r.byte()?]) as u32)
            }
            Op::Return
        }
        0xeb | 0xe9 | 0xe8 => {
            let rel = if opcode == 0xeb {
                r.signed()?
            } else {
                r.word()?
            };
            src = Imm(r.pc.wrapping_add(rel));
            if opcode == 0xe8 { Op::Call } else { Op::Jump }
        }
        0x70..=0x7f | 0x0f => {
            let (cc, rel) = if opcode == 0x0f {
                let second = r.byte()?;
                if !(0x80..=0x8f).contains(&second) {
                    return Err(bad);
                }
                (second & 15, r.word()?)
            } else {
                (opcode & 15, r.signed()?)
            };
            src = Imm(r.pc.wrapping_add(rel));
            Op::Branch(cc)
        }
        _ => return Err(bad),
    };
    Ok(MicroOp {
        op,
        dst,
        src,
        next: r.pc,
    })
}
