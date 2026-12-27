//! IA-32 operations with implicit operands, partial flags and multiword results.
use super::{EAX, ECX, EDX, ESP, Kind, MicroOp, Source, Width, X86Cpu};
use vektor_common::{Bus, Fault, GuestResult};

#[derive(Debug, Clone, Copy)]
pub(super) enum IntOp {
    Wide { divide: bool, signed: bool },
    SignExtend { pair: bool },
    Exchange,
    ExchangeAdd,
    CompareExchange,
    CompareExchange8,
    ByteSwap,
    Adjust(u8),
    Translate(super::AddressMode),
    Enter(u8),
    Bit(u8),
    Scan(bool),
    Rotate { right: bool, carry: bool },
    DoubleShift { right: bool, count: Option<u8> },
    SetCarry(Option<bool>),
    LoadStatus,
    StoreStatus,
    PushFlags,
    PopFlags,
    PushAll,
    PopAll,
    CpuId,
    Timestamp,
    Salc,
}

impl X86Cpu {
    /// Divide faults leave the entire register pair and EIP unchanged.
    fn wide(&mut self, width: Width, operand: u32, divide: bool, signed: bool) -> GuestResult<()> {
        let bits = width.bits();
        let mask = u64::from(width.mask());
        let a = self.gpr[EAX] & width.mask();
        let (low, high) = if divide {
            let fault = Fault::Divide { eip: self.eip };
            let dividend = if width == Width::Byte {
                u64::from(self.gpr[EAX] & 0xffff)
            } else {
                (u64::from(self.gpr[EDX] & width.mask()) << bits) | u64::from(a)
            };
            if signed {
                let shift = 64 - 2 * bits;
                let x = ((dividend << shift) as i64) >> shift;
                let y = i64::from(width.signed(operand));
                let q = x.checked_div(y).ok_or(fault)?;
                if i64::from(width.signed(q as u32)) != q {
                    return Err(fault);
                }
                (q as u32, (x % y) as u32)
            } else {
                let y = u64::from(operand);
                let q = dividend.checked_div(y).ok_or(fault)?;
                if q > mask {
                    return Err(fault);
                }
                (q as u32, (dividend % y) as u32)
            }
        } else {
            let x = if signed {
                (i64::from(width.signed(a)) * i64::from(width.signed(operand))) as u64
            } else {
                u64::from(a) * u64::from(operand)
            };
            let overflow = if signed {
                x as i64 != i64::from(width.signed(x as u32))
            } else {
                x > mask
            };
            self.flags.carry_overflow(overflow, overflow);
            (x as u32, (x >> bits) as u32)
        };
        let mask = width.mask();
        self.gpr[EAX] = (self.gpr[EAX] & !mask) | (low & mask);
        if width == Width::Byte {
            self.gpr[EAX] = (self.gpr[EAX] & !0xff00) | ((high & 0xff) << 8);
        } else {
            self.gpr[EDX] = (self.gpr[EDX] & !mask) | (high & mask);
        }
        Ok(())
    }

    fn stack_registers(&mut self, bus: &mut impl Bus, width: Width, push: bool) -> GuestResult<()> {
        let size = width.bytes() * 8;
        let sp = self.gpr[ESP];
        let mut temp = [0; 32];
        let data = &mut temp[..size];
        if push {
            for (chunk, value) in data
                .chunks_exact_mut(width.bytes())
                .zip(self.gpr.iter().rev())
            {
                chunk.copy_from_slice(&value.to_le_bytes()[..width.bytes()]);
            }
            let next = self.stack_adjust(sp, (size as u32).wrapping_neg());
            bus.write_bytes(self.stack_address(next, size, true)?, data)?;
            self.gpr[ESP] = next;
        } else {
            bus.read_bytes(self.stack_address(sp, size, false)?, data)?;
            for (index, chunk) in data.chunks_exact(width.bytes()).rev().enumerate() {
                if index == ESP {
                    continue;
                }
                let mut bytes = self.gpr[index].to_le_bytes();
                bytes[..width.bytes()].copy_from_slice(chunk);
                self.gpr[index] = u32::from_le_bytes(bytes);
            }
            self.gpr[ESP] = self.stack_adjust(sp, size as u32);
        }
        Ok(())
    }

    fn adjust_decimal(&mut self, opcode: u8, radix: u32) -> GuestResult<()> {
        let ax = self.gpr[EAX] & 0xffff;
        let al = ax & 0xff;
        let result = if opcode >= 0xd4 {
            let value = if opcode == 0xd4 {
                let ah = al
                    .checked_div(radix)
                    .ok_or(Fault::Divide { eip: self.eip })?;
                (ah << 8) | (al % radix)
            } else {
                ((ax >> 8) * radix + al) & 255
            };
            self.flags
                .record(Kind::Logic, 0, 0, value & 255, Width::Byte);
            value
        } else {
            let flags = self.flags.materialize();
            let low = al & 15 > 9 || flags & 0x10 != 0;
            let subtract = opcode & 8 != 0;
            let adjust = |v: u32, n: u32| {
                if subtract {
                    v.wrapping_sub(n)
                } else {
                    v.wrapping_add(n)
                }
            };
            if opcode & 16 != 0 {
                self.flags
                    .load_status((flags & !0x11) | if low { 0x11 } else { 0 });
                (if low { adjust(ax, 0x106) } else { ax }) & 0xff0f
            } else {
                let high = al > 0x99 || flags & 1 != 0;
                let carry = high || (subtract && low && al < 6);
                let value = adjust(al, u32::from(low) * 6 + u32::from(high) * 0x60) & 255;
                self.flags.record(Kind::Logic, 0, 0, value, Width::Byte);
                let status = self.flags.materialize() | u32::from(low) << 4 | u32::from(carry);
                self.flags.load_status(status);
                (ax & 0xff00) | value
            }
        };
        self.gpr[EAX] = self.gpr[EAX] & !0xffff | result;
        Ok(())
    }

    /// Stage the lexical display before committing the new stack frame. A source
    /// in the partially built display must observe the earlier push.
    fn enter(
        &mut self,
        bus: &mut impl Bus,
        width: Width,
        nesting: u8,
        locals: u32,
    ) -> GuestResult<()> {
        let n = width.bytes();
        let sp = self.gpr[ESP];
        let frame = self.stack_adjust(sp, (n as u32).wrapping_neg());
        let count = usize::from(nesting) + 1;
        let bytes = count * n;
        let start = self.stack_adjust(sp, (bytes as u32).wrapping_neg());
        let next = self.stack_adjust(start, locals.wrapping_neg());
        let dest = self.stack_address(start, bytes, true)?;
        bus.validate_write(dest, bytes)?;
        bus.validate_write(self.stack_address(next, n, true)?, n)?;
        let mut display = [0; 128];
        let mut parent = self.gpr[5];
        display[bytes - n..bytes].copy_from_slice(&parent.to_le_bytes()[..n]);
        for level in 1..usize::from(nesting) {
            let end = bytes - n * level;
            parent = parent.wrapping_sub(n as u32) & width.mask();
            let mut data = [0; 4];
            let source = self.data_address(2, parent, n, false)?;
            bus.read_bytes(source, &mut data[..n])?;
            for (offset, value) in data[..n].iter_mut().enumerate() {
                let index = source.wrapping_add(offset as u32).wrapping_sub(dest) as usize;
                if (end..bytes).contains(&index) {
                    *value = display[index];
                }
            }
            display[end - n..end].copy_from_slice(&data[..n]);
        }
        if nesting != 0 {
            display[..n].copy_from_slice(&frame.to_le_bytes()[..n]);
        }
        bus.write_bytes(dest, &display[..bytes])?;
        self.gpr[5] = (self.gpr[5] & !width.mask()) | (frame & width.mask());
        self.gpr[ESP] = next;
        Ok(())
    }

    pub(super) fn execute_integer(
        &mut self,
        op: IntOp,
        i: MicroOp,
        b: u32,
        bus: &mut impl Bus,
    ) -> GuestResult<()> {
        use IntOp::*;
        let width = i.width;
        let bits = width.bits();
        let mask = width.mask();
        let dst = i.dst;
        match op {
            Enter(nesting) => self.enter(bus, width, nesting, b)?,
            Adjust(opcode) => self.adjust_decimal(opcode, b)?,
            Translate(mode) => {
                let offset = self.gpr[3].wrapping_add(self.gpr[EAX] & 255);
                let mut byte = [0];
                bus.read_bytes(mode.access(offset, self, 1, false)?, &mut byte)?;
                self.gpr[EAX] = (self.gpr[EAX] & !255) | u32::from(byte[0]);
            }
            Salc => {
                let val = if self.flags.carry() { 255 } else { 0 };
                Source::Reg(0).write(val, self, bus, Width::Byte)?;
            }
            Timestamp => {
                let cycles = self.read_timestamp()?;
                self.gpr[EAX] = cycles as u32;
                self.gpr[EDX] = (cycles >> 32) as u32;
            }
            CpuId => {
                // Fixed retail Coppermine identity. No host capabilities or SSE2.
                let [a, b, c, d] = match self.gpr[EAX] {
                    0 => [
                        2,
                        u32::from_le_bytes(*b"Genu"),
                        u32::from_le_bytes(*b"ntel"),
                        u32::from_le_bytes(*b"ineI"),
                    ],
                    1 => [0x68a, 0, 0, 0x0380_8931],
                    // L1 I/D caches, L2 128 KiB, instruction/data TLBs.
                    2 => [0x0302_0101, 0, 0, 0x410c_0804],
                    _ => [0; 4],
                };
                self.gpr[EAX] = a;
                self.gpr[3] = b;
                self.gpr[ECX] = c;
                self.gpr[EDX] = d;
            }
            Wide { divide, signed } => self.wide(width, b, divide, signed)?,
            SignExtend { pair } => {
                if pair {
                    let value = (width.signed(self.gpr[EAX]) >> 31) as u32;
                    Source::Reg(2).write(value, self, bus, width)?;
                } else {
                    let src = if width == Width::Word {
                        Width::Byte
                    } else {
                        Width::Word
                    };
                    let value = src.signed(self.gpr[EAX]) as u32;
                    Source::Reg(0).write(value, self, bus, width)?;
                }
            }
            Exchange | ExchangeAdd => {
                let a = dst.read(self, bus, width)?;
                let add = matches!(op, ExchangeAdd);
                let result = if add { a.wrapping_add(b) & mask } else { b };
                // Resolve a memory destination before changing the source register,
                // which may itself be the address base. A register alias gets the sum.
                dst.write(result, self, bus, width)?;
                if !matches!((dst,i.src),(Source::Reg(x),Source::Reg(y)) if x==y) {
                    i.src.write(a, self, bus, width)?;
                }
                if add {
                    self.flags.record(Kind::Add, a, b, result, width);
                }
            }
            CompareExchange => {
                let a = dst.read(self, bus, width)?;
                let old = self.gpr[EAX] & mask;
                // Even an unsuccessful CMPXCHG checks write permission.
                dst.write(if old == a { b } else { a }, self, bus, width)?;
                if old != a {
                    Source::Reg(0).write(a, self, bus, width)?;
                }
                self.flags
                    .record(Kind::Sub, old, a, old.wrapping_sub(a) & mask, width);
            }
            CompareExchange8 => {
                let Source::Mem(addr) = dst else {
                    return Err(Fault::Unsupported("CMPXCHG8B requires memory"));
                };
                let va = addr.access(self, 8, true)?;
                let mut bytes = [0; 8];
                bus.read_bytes(va, &mut bytes)?;
                let old = u64::from_le_bytes(bytes);
                let pair = |hi: u32, lo: u32| (u64::from(hi) << 32) | u64::from(lo);
                let equal = old == pair(self.gpr[EDX], self.gpr[EAX]);
                let new = if equal {
                    pair(self.gpr[ECX], self.gpr[3])
                } else {
                    old
                };
                bus.write_bytes(va, &new.to_le_bytes())?;
                if !equal {
                    self.gpr[EAX] = old as u32;
                    self.gpr[EDX] = (old >> 32) as u32;
                }
                self.flags.set_zero(equal);
            }
            ByteSwap => dst.write(dst.read(self, bus, width)?.swap_bytes(), self, bus, width)?,
            Bit(kind) => {
                let target = if let (Source::Mem(mut addr), Source::Reg(_)) = (dst, i.src) {
                    // The bit-string index is signed for register-indexed memory
                    // operands. An immediate selects a bit within the addressed word.
                    let step = width.signed(b).div_euclid(bits as i32) * width.bytes() as i32;
                    addr.disp = addr.disp.wrapping_add_signed(step);
                    Source::Mem(addr)
                } else {
                    dst
                };
                let value = target.read(self, bus, width)?;
                let bit = 1u32 << (b % bits);
                if kind != 0 {
                    let result = match kind {
                        1 => value | bit,
                        2 => value & !bit,
                        _ => value ^ bit,
                    };
                    target.write(result, self, bus, width)?;
                }
                self.flags.set_carry(value & bit != 0);
            }
            Scan(reverse) => {
                if b != 0 {
                    let result = if reverse {
                        31 - b.leading_zeros()
                    } else {
                        b.trailing_zeros()
                    };
                    dst.write(result, self, bus, width)?;
                }
                self.flags.set_zero(b == 0);
            }
            Rotate { right, carry } => {
                let value = u64::from(dst.read(self, bus, width)?);
                let size = bits + u32::from(carry);
                let count = (b & 31) % size;
                if count == 0 && (carry || b & 31 == 0) {
                    return Ok(());
                }
                let extended = value
                    | if carry {
                        u64::from(self.flags.carry()) << bits
                    } else {
                        0
                    };
                let shift = if right { size - count } else { count };
                let rotated = (extended << shift) | (extended >> (size - shift));
                let r = rotated as u32 & mask;
                let cf = if carry {
                    (rotated >> bits) & 1 != 0
                } else if right {
                    r >> (bits - 1) != 0
                } else {
                    r & 1 != 0
                };
                dst.write(r, self, bus, width)?;
                if b & 31 == 1 {
                    let top = r >> (bits - 1) != 0;
                    let of = top
                        ^ if right {
                            r & (1 << (bits - 2)) != 0
                        } else {
                            cf
                        };
                    self.flags.carry_overflow(cf, of);
                } else {
                    self.flags.set_carry(cf);
                }
            }
            DoubleShift { right, count } => {
                let a = dst.read(self, bus, width)?;
                let n = count.map(u32::from).unwrap_or(self.gpr[ECX]) & 31;
                if n == 0 {
                    return Ok(());
                }
                let pair = if right {
                    (u64::from(b) << bits) | u64::from(a)
                } else {
                    (u64::from(a) << bits) | u64::from(b)
                };
                let (r, cf) = if right {
                    ((pair >> n) as u32 & mask, pair >> (n - 1) & 1 != 0)
                } else {
                    (
                        ((pair << n) >> bits) as u32 & mask,
                        pair >> (2 * bits - n) & 1 != 0,
                    )
                };
                // Counts 17..31 for a 16-bit destination are architecturally
                // undefined. Both the 386EX capture and EPYC repeat the
                // source word instead of shifting zeroes into it.
                let r = if n > bits {
                    let source = b as u16;
                    u32::from(if right {
                        source.rotate_right(n - bits)
                    } else {
                        source.rotate_left(n - bits)
                    })
                } else {
                    r
                };
                dst.write(r, self, bus, width)?;
                self.flags.record(Kind::Logic, 0, 0, r, width);
                self.flags
                    .carry_overflow(cf, n == 1 && (a ^ r) >> (bits - 1) != 0);
            }
            SetCarry(value) => {
                let bit = value.unwrap_or_else(|| !self.flags.carry());
                self.flags.set_carry(bit);
            }
            LoadStatus => self.flags.load_status(self.gpr[EAX] >> 8),
            StoreStatus => {
                let value = self.flags.materialize();
                Source::Reg(4).write(value, self, bus, Width::Byte)?;
            }
            PushFlags => {
                let value = self.push_flags_word(width)?;
                self.push(value, width, bus)?;
            }
            PopFlags => {
                let mut data = [0; 4];
                bus.read_bytes(
                    self.stack_address(self.gpr[ESP], width.bytes(), false)?,
                    &mut data[..width.bytes()],
                )?;
                self.pop_flags_word(u32::from_le_bytes(data), width, false)?;
                self.gpr[ESP] = self.stack_adjust(self.gpr[ESP], width.bytes() as u32);
            }
            PushAll | PopAll => self.stack_registers(bus, width, matches!(op, PushAll))?,
        }
        Ok(())
    }
}

impl X86Cpu {
    /// Execute at most one string element. Both addresses must succeed before
    /// index or repetition state changes. The caller retains the prefix EIP on
    /// a fault, preemption or a repeat that still has work to do.
    pub(super) fn string_element(
        &mut self,
        kind: super::StringKind,
        repeat: Option<bool>,
        mode: super::AddressMode,
        width: Width,
        bus: &mut impl Bus,
    ) -> GuestResult<bool> {
        use super::StringKind::*;
        if repeat.is_some() && self.gpr[ECX] & mode.mask() == 0 {
            return Ok(false);
        }
        let from = matches!(kind, Move | Compare | Load);
        let to = !matches!(kind, Load);
        let n = width.bytes();
        let mut lhs = self.gpr[EAX].to_le_bytes();
        if from {
            let va = mode.access(self.gpr[6], self, n, false)?;
            bus.read_bytes(va, &mut lhs[..n])?;
        }
        let mut again = true;
        match kind {
            Move | Store => bus.write_bytes(
                self.data_address(0, self.gpr[7] & mode.mask(), n, true)?,
                &lhs[..n],
            )?,
            Load => Source::Reg(0).write(u32::from_le_bytes(lhs), self, bus, width)?,
            Compare | Scan => {
                let mut rhs = [0; 4];
                bus.read_bytes(
                    self.data_address(0, self.gpr[7] & mode.mask(), n, false)?,
                    &mut rhs[..n],
                )?;
                let a = u32::from_le_bytes(lhs) & width.mask();
                let b = u32::from_le_bytes(rhs);
                let r = a.wrapping_sub(b) & width.mask();
                self.flags.record(Kind::Sub, a, b, r, width);
                again = repeat == Some(r == 0);
            }
        }
        let delta = if self.flags.direction() {
            (n as u32).wrapping_neg()
        } else {
            n as u32
        };
        if from {
            mode.adjust(&mut self.gpr[6], delta);
        }
        if to {
            mode.adjust(&mut self.gpr[7], delta);
        }
        if repeat.is_some() {
            mode.adjust(&mut self.gpr[ECX], u32::MAX);
            Ok(again && self.gpr[ECX] & mode.mask() != 0)
        } else {
            Ok(false)
        }
    }
}
