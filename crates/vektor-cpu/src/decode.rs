use super::SysOp;
use super::integer::IntOp;
use super::{Address, MicroOp, Op, Shift, Source, Width, numeric::NumericOp};
use super::{AddressMode, StringKind};
use Source::{Imm, Mem, Reg};
use vektor_common::{Bus, Fault, GuestResult};
struct Reader<'a, B> {
    bus: &'a B,
    pc: u32,
    start: u32,
    code: super::CodeSegment,
    mode: AddressMode,
}
impl<B: Bus> Reader<'_, B> {
    fn byte(&mut self) -> GuestResult<u8> {
        if self.pc.wrapping_sub(self.start) >= 15 {
            return Err(Fault::Instruction {
                eip: self.start,
                opcode: self.bus.fetch8(self.code.linear(self.start))?,
            });
        }
        if self.pc > self.code.limit || self.pc < self.start {
            return Err(Fault::Protection(0));
        }
        let v = self.bus.fetch8(self.code.linear(self.pc))?;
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
        self.parse_modrm(m)
    }
    fn parse_modrm(&mut self, m: u8) -> GuestResult<(u8, Source)> {
        let (mode, reg, rm) = (m >> 6, (m >> 3) & 7, m & 7);
        if mode == 3 {
            return Ok((reg, Reg(rm)));
        }
        if self.mode.short {
            let (base, index) = match rm {
                0 => (3, 6),
                1 => (3, 7),
                2 => (5, 6),
                3 => (5, 7),
                4 => (6, 8),
                5 => (7, 8),
                6 if mode == 0 => (8, 8),
                6 => (5, 8),
                _ => (3, 8),
            };
            let disp = match mode {
                0 if rm == 6 => self.imm(Width::Word)?,
                1 => self.signed()?,
                2 => self.imm(Width::Word)?,
                _ => 0,
            };
            return Ok((
                reg,
                Mem(Address {
                    mode: if self.mode.segment == 6 && matches!(base, 4 | 5) {
                        AddressMode {
                            segment: 2,
                            ..self.mode
                        }
                    } else {
                        self.mode
                    },
                    base,
                    index,
                    shift: 0,
                    disp,
                }),
            ));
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
                mode: if self.mode.segment == 6 && matches!(base, 4 | 5) {
                    AddressMode {
                        segment: 2,
                        ..self.mode
                    }
                } else {
                    self.mode
                },
                base,
                index,
                shift,
                disp,
            }),
        ))
    }
}
// Reject reserved x87 encodings before address translation. In particular
// DB/DD/DF /1 are FISTTP on much later hardware, unavailable on Coppermine.
fn x87_form(op: u8, m: u8) -> bool {
    if m < 0xc0 {
        let group = m >> 3 & 7;
        return match op {
            0xd9 | 0xdf => group != 1,
            0xdb => matches!(group, 0 | 2 | 3 | 5 | 7),
            0xdd => !matches!(group, 1 | 5),
            _ => true,
        };
    }
    match op {
        0xd8 | 0xdc => true,
        0xd9 => matches!(m,0xc0..=0xd0|0xd8..=0xe1|0xe4|0xe5|0xe8..=0xee|0xf0..=0xff),
        0xda => m <= 0xdf || m == 0xe9,
        0xdb => m <= 0xe4 || (0xe8..=0xf7).contains(&m),
        0xdd => m <= 0xef,
        0xde => m <= 0xd7 || m == 0xd9 || m >= 0xe0,
        0xdf => m <= 0xe0 || (0xe8..=0xf7).contains(&m),
        _ => false,
    }
}
pub(super) fn decode(
    bus: &impl Bus,
    pc: u32,
    code: super::CodeSegment,
    slots: &[(u32, u16)],
) -> GuestResult<MicroOp> {
    use Width::{Byte, Dword, Word};
    let mut r = Reader {
        bus,
        pc,
        start: pc,
        code,
        mode: AddressMode {
            segment: 6,
            short: code.short,
        },
    };
    let mut width = if code.short { Word } else { Dword };
    let mut operand_override = false;
    let mut prefix = None;
    let mut locked = false;
    let opcode = loop {
        match r.byte()? {
            0x66 => {
                operand_override = true;
                width = if code.short { Dword } else { Word };
            }
            0x67 => r.mode.short = !code.short,
            b @ (0x26 | 0x2e | 0x36 | 0x3e) => r.mode.segment = (b >> 3) & 3,
            b @ (0x64 | 0x65) => r.mode.segment = b & 7,
            b @ (0xf2 | 0xf3) => prefix = Some(b),
            0xf0 => locked = true,
            b => break b,
        }
    };
    let bad = Fault::Instruction { eip: pc, opcode };
    let repeat = prefix.is_some();
    // REPNE repeats MOVS, LODS, STOS and port strings regardless of ZF.
    // F3 RET is used as a branch-prediction hint by some guest compilers.
    if prefix == Some(0xf2) && !matches!(opcode, 0x6c..=0x6f | 0xa4..=0xa7 | 0xaa..=0xaf) {
        return Err(bad);
    }
    if repeat && !matches!(opcode,0x0f|0x6c..=0x6f|0x90|0xa4..=0xa7|0xaa..=0xaf|0xc3) {
        return Err(bad);
    }
    let alu = |ext: u8| match ext & 7 {
        0 => Ok(Op::Add),
        1 => Ok(Op::Or),
        2 => Ok(Op::Adc),
        3 => Ok(Op::Sbb),
        4 => Ok(Op::And),
        5 => Ok(Op::Sub),
        6 => Ok(Op::Xor),
        7 => Ok(Op::Cmp),
        _ => Err(bad),
    };
    let mut dst = Reg(0);
    let mut src = Imm(0);
    let op = match opcode {
        0x06 | 0x07 | 0x0e | 0x16 | 0x17 | 0x1e | 0x1f => {
            Op::System(SysOp::Stack(opcode >> 3, opcode & 1 != 0))
        }
        0x8c | 0x8e => {
            let (seg, rm) = r.modrm()?;
            if seg >= 6 || (seg == 1 && opcode == 0x8e) {
                return Err(bad);
            }
            src = rm;
            Op::System(SysOp::Move(seg, opcode == 0x8e))
        }
        0x62 | 0xc4 | 0xc5 => {
            let (reg, rm @ Mem(_)) = r.modrm()? else {
                return Err(bad);
            };
            (dst, src) = (Reg(reg), rm);
            Op::System(match opcode {
                0x62 => SysOp::Bound,
                0xc4 => SysOp::Load(0),
                _ => SysOp::Load(3),
            })
        }
        0x63 => {
            let (reg, rm) = r.modrm()?;
            (dst, src) = (rm, Reg(reg));
            Op::System(SysOp::Arpl)
        }
        0x9a | 0xea => {
            src = Imm(r.imm(width)?);
            dst = Imm(r.imm(Word)?);
            Op::System(SysOp::Far(opcode == 0x9a))
        }
        0xca | 0xcb | 0xcf => Op::System(SysOp::Return {
            flags: opcode == 0xcf,
            pop: if opcode == 0xca {
                r.imm(Word)? as u16
            } else {
                0
            },
        }),
        0xf1 => Op::System(SysOp::Interrupt(1, false, false, false)), // ICEBP
        0xcc..=0xce => Op::System(SysOp::Interrupt(
            match opcode {
                0xcc => 3,
                0xcd => r.byte()?,
                _ => 4,
            },
            opcode == 0xce,
            true,
            opcode == 0xcd,
        )),
        0xfa | 0xfb => Op::System(SysOp::Enable(opcode == 0xfb)),
        0xf4 => Op::System(SysOp::Halt),
        0xe4..=0xe7 | 0xec..=0xef | 0x6c..=0x6f => {
            if opcode & 1 == 0 {
                width = Byte;
            }
            src = if opcode & 8 == 0 {
                Imm(u32::from(r.byte()?))
            } else {
                Reg(2)
            };
            Op::System(SysOp::Port {
                input: opcode & 2 == 0,
                string: (opcode < 128).then_some(r.mode),
                repeat,
            })
        }
        0x90 => Op::Nop,
        0x9b => Op::System(SysOp::Wait),
        0x27 | 0x2f | 0x37 | 0x3f | 0xd4 | 0xd5 => {
            if opcode >= 0xd4 {
                src = Imm(r.byte()? as u32);
            }
            Op::Integer(IntOp::Adjust(opcode))
        }
        0xd6 => Op::Integer(IntOp::Salc),
        0xd7 => Op::Integer(IntOp::Translate(r.mode)),
        0xc8 => {
            src = Imm(r.imm(Word)?);
            Op::Integer(IntOp::Enter(r.byte()? & 31))
        }
        0x60 => Op::Integer(IntOp::PushAll),
        0x61 => Op::Integer(IntOp::PopAll),
        0x86 | 0x87 => {
            if opcode == 0x86 {
                width = Byte;
            }
            let (reg, rm) = r.modrm()?;
            (dst, src) = (rm, Reg(reg));
            Op::Integer(IntOp::Exchange)
        }
        0x91..=0x97 => {
            src = Reg(opcode & 7);
            Op::Integer(IntOp::Exchange)
        }
        0x98 | 0x99 => Op::Integer(IntOp::SignExtend {
            pair: opcode == 0x99,
        }),
        0x9c => Op::Integer(IntOp::PushFlags),
        0x9d => Op::Integer(IntOp::PopFlags),
        0x9e => Op::Integer(IntOp::LoadStatus),
        0x9f => Op::Integer(IntOp::StoreStatus),
        0xe0..=0xe3 => {
            let rel = r.signed()?;
            src = Imm(r.pc.wrapping_add(rel));
            Op::Loop(opcode & 3, r.mode)
        }
        0xf5 => Op::Integer(IntOp::SetCarry(None)),
        0xf8 | 0xf9 => Op::Integer(IntOp::SetCarry(Some(opcode == 0xf9))),
        0xfc | 0xfd => Op::Direction(opcode == 0xfd),
        0xa4..=0xa7 | 0xaa..=0xaf => {
            if opcode & 1 == 0 {
                width = Byte
            }
            Op::String {
                kind: match opcode & !1 {
                    0xa4 => StringKind::Move,
                    0xa6 => StringKind::Compare,
                    0xaa => StringKind::Store,
                    0xac => StringKind::Load,
                    _ => StringKind::Scan,
                },
                repeat: prefix.map(|p| p == 0xf3),
                mode: r.mode,
            }
        }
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
        0x8f => {
            let (0, rm) = r.modrm()? else {
                return Err(bad);
            };
            dst = rm;
            Op::Pop
        }
        0x68 | 0x6a => {
            src = Imm(if opcode == 0x68 {
                r.imm(width)?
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
                disp: if r.mode.short {
                    r.imm(Word)?
                } else {
                    r.word()?
                },
                mode: r.mode,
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
        0x80..=0x83 | 0xc6 | 0xc7 => {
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
                // Group 3 /1 is a TEST alias on the recorded x86 hardware.
                0 | 1 => {
                    src = Imm(r.imm(width)?);
                    Op::Test
                }
                2 => Op::Not,
                3 => Op::Neg,
                4..=7 => {
                    src = rm;
                    Op::Integer(IntOp::Wide {
                        divide: ext >= 6,
                        signed: ext & 1 != 0,
                    })
                }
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
            match ext {
                0..=3 => Op::Integer(IntOp::Rotate {
                    right: ext & 1 != 0,
                    carry: ext & 2 != 0,
                }),
                4 | 6 => Op::Shift(Shift::Left),
                5 => Op::Shift(Shift::Right),
                7 => Op::Shift(Shift::Arithmetic),
                _ => return Err(bad),
            }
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
                6 if opcode == 0xff => Op::Push,
                3 | 5 if opcode == 0xff && matches!(rm, Mem(_)) => Op::System(SysOp::Far(ext == 3)),
                2 if opcode == 0xff && !locked && width == Dword => {
                    if let Mem(Address {
                        base: 8,
                        index: 8,
                        disp,
                        mode: AddressMode { segment: 6, .. },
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
                2 if opcode == 0xff && !locked => Op::Call,
                4 if opcode == 0xff => Op::Jump,
                _ => return Err(bad),
            }
        }
        0xc9 => Op::Leave,
        0xc2 | 0xc3 => {
            if opcode == 0xc2 {
                src = Imm(r.imm(Word)?)
            }
            Op::Return
        }
        0xeb | 0xe9 | 0xe8 | 0x70..=0x7f => {
            let rel = if matches!(opcode, 0xe9 | 0xe8) {
                r.imm(width)?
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
        0xd8..=0xdf => {
            let modrm = r.byte()?;
            if !x87_form(opcode, modrm) {
                return Err(bad);
            }
            let (_, rm) = r.parse_modrm(modrm)?;
            src = rm;
            Op::Numeric(NumericOp::X87 {
                opcode,
                modrm,
                short: width == Word,
            })
        }
        0x0f => {
            let second = r.byte()?;
            match second {
                0..=3 if !repeat => {
                    let (reg, rm) = r.modrm()?;
                    src = rm;
                    if second <= 1 {
                        if (second == 0 && reg >= 6)
                            || (second == 1
                                && (reg == 5
                                    || (matches!(reg, 0..=3 | 7) && !matches!(rm, Mem(_)))))
                        {
                            return Err(bad);
                        }
                        Op::System(SysOp::Group(second * 8 + reg))
                    } else {
                        dst = Reg(reg);
                        Op::System(SysOp::Inspect(second == 3))
                    }
                }
                0xa0 | 0xa1 | 0xa8 | 0xa9 if !repeat => {
                    Op::System(SysOp::Stack(4 + ((second >> 3) & 1), second & 1 != 0))
                }
                0xb2 | 0xb4 | 0xb5 if !repeat => {
                    let (reg, rm @ Mem(_)) = r.modrm()? else {
                        return Err(bad);
                    };
                    (dst, src) = (Reg(reg), rm);
                    Op::System(SysOp::Load(second & 7))
                }
                // 66 is a mandatory opcode prefix for SSE2, independent of
                // CS.D. Unprefixed MMX/SSE1 work in either code segment.
                0x10..=0x18 | 0x28..=0x2f | 0x50..=0x59 | 0x5c..=0x5f | 0xc2 | 0xc6 | 0xae
                    if !operand_override =>
                {
                    if repeat
                        && !matches!(
                            second,
                            0x10 | 0x11 | 0x2a | 0x2c | 0x2d | 0x51..=0x53 | 0x58 | 0x59 | 0x5c
                                ..=0x5f | 0xc2
                        )
                    {
                        return Err(bad);
                    }
                    let (reg, rm) = r.modrm()?;
                    let memory = matches!(rm, Mem(_));
                    let valid = match second {
                        0x13 | 0x17 | 0x2b => memory,
                        0x18 => memory && reg <= 3,
                        0x50 => !memory,
                        0xae => {
                            if memory {
                                reg <= 3
                            } else {
                                reg == 7
                            }
                        }
                        _ => true,
                    };
                    if !valid {
                        return Err(bad);
                    }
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
                6 => Op::System(SysOp::ClearTs),
                8 | 9 => Op::System(SysOp::Cache),
                0x33 => Op::System(SysOp::Rdpmc),
                0x20..=0x23 => {
                    let m = r.byte()?;
                    let id = (m >> 3) & 7;
                    if second & 1 == 0 && !matches!(id, 0 | 2..=4) {
                        return Err(bad);
                    }
                    src = Reg(m & 7);
                    Op::System(SysOp::Special {
                        debug: second & 1 != 0,
                        write: second & 2 != 0,
                        id,
                    })
                }
                0x30 | 0x32 => Op::System(SysOp::Msr(second == 0x30)),
                0x34 | 0x35 => Op::System(SysOp::Sysenter(second == 0x34)),
                0x31 => Op::Integer(IntOp::Timestamp),
                0xa2 => Op::Integer(IntOp::CpuId),
                0x77 if !operand_override => Op::Numeric(NumericOp::Emms),
                0x60..=0x6b
                | 0x6e..=0x76
                | 0x7e
                | 0x7f
                | 0xc4
                | 0xc5
                | 0xd1..=0xd3
                | 0xd5
                | 0xd7..=0xdf
                | 0xe0..=0xe5
                | 0xe7..=0xef
                | 0xf1..=0xf3
                | 0xf5..=0xfa
                | 0xfc..=0xfe
                    if !operand_override =>
                {
                    let (reg, rm) = r.modrm()?;
                    if matches!(second, 0x71..=0x73)
                        && (!matches!(reg, 2 | 4 | 6) || second == 0x73 && reg == 4)
                        || matches!(second, 0x71..=0x73 | 0xc5 | 0xd7 | 0xf7)
                            && !matches!(rm, Reg(_))
                        || second == 0xe7 && !matches!(rm, Mem(_))
                    {
                        return Err(bad);
                    }
                    let imm = if matches!(second, 0x70..=0x73 | 0xc4 | 0xc5) {
                        r.byte()?
                    } else {
                        0
                    };
                    src = rm;
                    Op::Numeric(NumericOp::Mmx {
                        opcode: second,
                        reg,
                        imm,
                        mode: r.mode,
                    })
                }
                0xa3 | 0xab | 0xb3 | 0xbb => {
                    let (reg, rm) = r.modrm()?;
                    (dst, src) = (rm, Reg(reg));
                    Op::Integer(IntOp::Bit((second >> 3) & 3))
                }
                0xba => {
                    let (ext, rm) = r.modrm()?;
                    if ext < 4 {
                        return Err(bad);
                    }
                    (dst, src) = (rm, Imm(u32::from(r.byte()?)));
                    Op::Integer(IntOp::Bit(ext - 4))
                }
                0xbc | 0xbd => {
                    let (reg, rm) = r.modrm()?;
                    (dst, src) = (Reg(reg), rm);
                    Op::Integer(IntOp::Scan(second == 0xbd))
                }
                0xa4 | 0xa5 | 0xac | 0xad => {
                    let (reg, rm) = r.modrm()?;
                    (dst, src) = (rm, Reg(reg));
                    let count = if second & 1 == 0 {
                        Some(r.byte()?)
                    } else {
                        None
                    };
                    Op::Integer(IntOp::DoubleShift {
                        right: second & 8 != 0,
                        count,
                    })
                }
                0xb0 | 0xb1 | 0xc0 | 0xc1 => {
                    if second & 1 == 0 {
                        width = Byte;
                    }
                    let (reg, rm) = r.modrm()?;
                    (dst, src) = (rm, Reg(reg));
                    Op::Integer(if second >= 0xc0 {
                        IntOp::ExchangeAdd
                    } else {
                        IntOp::CompareExchange
                    })
                }
                0xc7 => {
                    let (1, rm @ Mem(_)) = r.modrm()? else {
                        return Err(bad);
                    };
                    dst = rm;
                    Op::Integer(IntOp::CompareExchange8)
                }
                0xc8..=0xcf if width == Dword => {
                    dst = Reg(second & 7);
                    Op::Integer(IntOp::ByteSwap)
                }
                0x80..=0x8f => {
                    let rel = r.imm(width)?;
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
    // A scheduled guest instruction is indivisible on the single CPU. LOCK
    // is legal only for specified read-modify-write memory destinations.
    if locked
        && (!matches!(dst, Mem(_))
            || !matches!(
                op,
                Op::Add
                    | Op::Adc
                    | Op::Sub
                    | Op::Sbb
                    | Op::And
                    | Op::Or
                    | Op::Xor
                    | Op::Inc
                    | Op::Dec
                    | Op::Not
                    | Op::Neg
                    | Op::Integer(
                        IntOp::Exchange
                            | IntOp::ExchangeAdd
                            | IntOp::CompareExchange
                            | IntOp::CompareExchange8
                            | IntOp::Bit(1..=3)
                    )
            ))
    {
        return Err(bad);
    }
    Ok(MicroOp {
        op,
        dst,
        src,
        next: r.pc,
        width,
    })
}
