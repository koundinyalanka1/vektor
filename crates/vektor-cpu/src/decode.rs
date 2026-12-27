use super::{Address, MicroOp, Op, Shift, Source, Width, numeric::NumericOp};
use Source::{Imm, Mem, Reg};
use vektor_common::{Bus, Fault, GuestResult};
struct Reader<'a, B> {
    bus: &'a B,
    pc: u32,
    start: u32,
    fs: bool,
}
impl<B: Bus> Reader<'_, B> {
    fn byte(&mut self) -> GuestResult<u8> {
        if self.pc.wrapping_sub(self.start) >= 15 {
            return Err(Fault::Instruction {
                eip: self.start,
                opcode: self.bus.fetch8(self.start)?,
            });
        }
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
    fn imm(&mut self, w: Width) -> GuestResult<u32> {
        match w {
            Width::Byte => Ok(self.byte()? as u32),
            Width::Word => Ok(u16::from_le_bytes([self.byte()?, self.byte()?]) as u32),
            Width::Dword => self.word(),
        }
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
                fs: self.fs,
                base,
                index,
                shift,
                disp,
            }),
        ))
    }
}
pub(super) fn decode(bus: &impl Bus, pc: u32, slots: &[(u32, u16)]) -> GuestResult<MicroOp> {
    use Width::{Byte, Dword, Word};
    let mut r = Reader {
        bus,
        pc,
        start: pc,
        fs: false,
    };
    let mut width = Dword;
    let mut repeat = false;
    let opcode = loop {
        match r.byte()? {
            0x66 => width = Word,
            0x64 => r.fs = true,
            0xf3 => repeat = true,
            b => break b,
        }
    };
    let bad = Fault::Instruction { eip: pc, opcode };
    if repeat && !matches!(opcode, 0x0f | 0x90 | 0xa4 | 0xa5 | 0xaa | 0xab) {
        return Err(bad);
    }
    let alu = |ext: u8| match ext & 7 {
        0 => Ok(Op::Add),
        1 => Ok(Op::Or),
        4 => Ok(Op::And),
        5 => Ok(Op::Sub),
        6 => Ok(Op::Xor),
        7 => Ok(Op::Cmp),
        _ => Err(bad),
    };
    let mut dst = Reg(0);
    let mut src = Imm(0);
    let op = match opcode {
        0x90 | 0x9b => Op::Nop, // FWAIT has no pending exceptions in fast mode.
        0xfc | 0xfd => Op::Direction(opcode == 0xfd),
        0xa4 | 0xa5 | 0xaa | 0xab => {
            if opcode & 1 == 0 {
                width = Byte
            }
            Op::String {
                copy: opcode < 0xaa,
                repeat,
                fs: r.fs,
            }
        }
        0x40..=0x4f => {
            dst = Reg(opcode & 7);
            src = Imm(1);
            if opcode < 0x48 { Op::Inc } else { Op::Dec }
        }
        0x50..=0x57 if width == Dword => {
            src = Reg(opcode & 7);
            Op::Push
        }
        0x58..=0x5f if width == Dword => {
            dst = Reg(opcode & 7);
            Op::Pop
        }
        0x68 | 0x6a if width == Dword => {
            src = Imm(if opcode == 0x68 {
                r.word()?
            } else {
                r.signed()?
            });
            Op::Push
        }
        0x69 | 0x6b => {
            let (reg, rm) = r.modrm()?;
            (dst, src) = (Reg(reg), rm);
            Op::Multiply(Some(if opcode == 0x69 {
                r.imm(width)?
            } else {
                r.signed()?
            }))
        }
        0xb0..=0xbf => {
            if opcode < 0xb8 {
                width = Byte
            }
            dst = Reg(opcode & 7);
            src = Imm(r.imm(width)?);
            Op::Mov
        }
        0xa0..=0xa3 => {
            if opcode & 1 == 0 {
                width = Byte
            }
            src = Mem(Address {
                base: 8,
                index: 8,
                shift: 0,
                disp: r.word()?,
                fs: r.fs,
            });
            if opcode & 2 != 0 {
                std::mem::swap(&mut dst, &mut src)
            }
            Op::Mov
        }
        0x00..=0x3d if opcode & 7 <= 5 => {
            let op = alu(opcode >> 3)?;
            if opcode & 1 == 0 {
                width = Byte
            }
            if opcode & 4 != 0 {
                src = Imm(r.imm(width)?)
            } else {
                let (reg, rm) = r.modrm()?;
                (dst, src) = (rm, Reg(reg));
                if opcode & 2 != 0 {
                    std::mem::swap(&mut dst, &mut src)
                }
            }
            op
        }
        0x88..=0x8b | 0x8d | 0x84 | 0x85 => {
            if opcode & 1 == 0 {
                width = Byte
            }
            let (reg, rm) = r.modrm()?;
            (dst, src) = (rm, Reg(reg));
            if opcode & 2 != 0 || opcode == 0x8d {
                std::mem::swap(&mut dst, &mut src)
            }
            match opcode {
                0x88..=0x8b => Op::Mov,
                0x8d if matches!(src, Mem(_)) => Op::Lea,
                0x84 | 0x85 => Op::Test,
                _ => return Err(bad),
            }
        }
        0xa8 | 0xa9 => {
            if opcode == 0xa8 {
                width = Byte
            }
            src = Imm(r.imm(width)?);
            Op::Test
        }
        0x80 | 0x81 | 0x83 | 0xc6 | 0xc7 => {
            if opcode & 1 == 0 {
                width = Byte
            }
            let (ext, rm) = r.modrm()?;
            dst = rm;
            src = Imm(if opcode == 0x83 {
                r.signed()?
            } else {
                r.imm(width)?
            });
            match (opcode, ext) {
                (0xc6 | 0xc7, 0) => Op::Mov,
                (0xc6 | 0xc7, _) => return Err(bad),
                _ => alu(ext)?,
            }
        }
        0xf6 | 0xf7 => {
            if opcode == 0xf6 {
                width = Byte
            }
            let (ext, rm) = r.modrm()?;
            dst = rm;
            match ext {
                0 => {
                    src = Imm(r.imm(width)?);
                    Op::Test
                }
                2 => Op::Not,
                3 => Op::Neg,
                _ => return Err(bad),
            }
        }
        0xc0 | 0xc1 | 0xd0..=0xd3 => {
            if opcode & 1 == 0 {
                width = Byte
            }
            let (ext, rm) = r.modrm()?;
            dst = rm;
            src = match opcode {
                0xc0 | 0xc1 => Imm(r.byte()? as u32),
                0xd0 | 0xd1 => Imm(1),
                _ => Reg(1),
            };
            Op::Shift(match ext {
                4 => Shift::Left,
                5 => Shift::Right,
                7 => Shift::Arithmetic,
                _ => return Err(bad),
            })
        }
        0xfe | 0xff => {
            if opcode == 0xfe {
                width = Byte
            }
            let (ext, rm) = r.modrm()?;
            src = rm;
            match ext {
                0 | 1 => {
                    dst = rm;
                    src = Imm(1);
                    if ext == 0 { Op::Inc } else { Op::Dec }
                }
                _ if width != Dword => return Err(bad),
                2 => {
                    if let Mem(Address {
                        base: 8,
                        index: 8,
                        disp,
                        fs: false,
                        ..
                    }) = rm
                    {
                        if let Ok(i) = slots.binary_search_by_key(&disp, |s| s.0) {
                            return Ok(MicroOp {
                                op: Op::Import(slots[i].1),
                                dst,
                                src,
                                next: r.pc,
                                width,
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
        0xc9 if width == Dword => Op::Leave,
        0xc2 | 0xc3 if width == Dword => {
            if opcode == 0xc2 {
                src = Imm(r.imm(Word)?)
            }
            Op::Return
        }
        0xeb | 0xe9 | 0xe8 | 0x70..=0x7f if width == Dword => {
            let rel = if matches!(opcode, 0xe9 | 0xe8) {
                r.word()?
            } else {
                r.signed()?
            };
            src = Imm(r.pc.wrapping_add(rel));
            match opcode {
                0xe8 => Op::Call,
                0xe9 | 0xeb => Op::Jump,
                _ => Op::Branch(opcode & 15),
            }
        }
        0xd8..=0xdf if width == Dword => {
            let (reg, rm) = r.modrm()?;
            src = rm;
            Op::Numeric(NumericOp::X87 { opcode, reg })
        }
        0x0f => {
            let second = r.byte()?;
            match second {
                0x10
                | 0x11
                | 0x2a
                | 0x2c
                | 0x2d
                | 0x51
                | 0x58
                | 0x59
                | 0x5c..=0x5f
                | 0x14
                | 0x15
                | 0x28
                | 0x29
                | 0x2e
                | 0x2f
                | 0x50
                | 0x54..=0x57
                | 0xc2
                | 0xc6
                | 0xae
                    if width == Dword =>
                {
                    if repeat
                        && !matches!(
                            second,
                            0x10 | 0x11 | 0x2a | 0x2c | 0x2d | 0x51 | 0x58 | 0x59 | 0x5c
                                ..=0x5f | 0xc2
                        )
                    {
                        return Err(bad);
                    }
                    let (reg, rm) = r.modrm()?;
                    src = rm;
                    let imm = if matches!(second, 0xc2 | 0xc6) {
                        r.byte()?
                    } else {
                        0
                    };
                    Op::Numeric(NumericOp::Sse {
                        opcode: second,
                        reg,
                        scalar: repeat,
                        imm,
                    })
                }
                _ if repeat => return Err(bad),
                0x77 if width == Dword => Op::Numeric(NumericOp::Emms),
                0x6e
                | 0x6f
                | 0x7e
                | 0x7f
                | 0x74..=0x76
                | 0x64..=0x66
                | 0xdb
                | 0xdf
                | 0xeb
                | 0xef
                | 0xd5
                | 0xe5
                | 0xfc..=0xfe
                | 0xf8..=0xfa
                | 0xec
                | 0xed
                | 0xdc
                | 0xdd
                | 0xe8
                | 0xe9
                | 0xd8
                | 0xd9
                    if width == Dword =>
                {
                    let (reg, rm) = r.modrm()?;
                    src = rm;
                    Op::Numeric(NumericOp::Mmx {
                        opcode: second,
                        reg,
                    })
                }
                0x80..=0x8f if width == Dword => {
                    let rel = r.word()?;
                    src = Imm(r.pc.wrapping_add(rel));
                    Op::Branch(second & 15)
                }
                0x90..=0x9f => {
                    width = Byte;
                    dst = r.modrm()?.1;
                    Op::Set(second & 15)
                }
                0x1f => {
                    r.modrm()?;
                    Op::Nop
                }
                0x40..=0x4f | 0xaf | 0xb6 | 0xb7 | 0xbe | 0xbf => {
                    let (reg, rm) = r.modrm()?;
                    (dst, src) = (Reg(reg), rm);
                    match second {
                        0x40..=0x4f => Op::Cmov(second & 15),
                        0xaf => Op::Multiply(None),
                        _ => Op::Extend(if second & 1 == 0 { Byte } else { Word }, second & 8 != 0),
                    }
                }
                _ => return Err(bad),
            }
        }
        _ => return Err(bad),
    };
    Ok(MicroOp {
        op,
        dst,
        src,
        next: r.pc,
        width,
    })
}
