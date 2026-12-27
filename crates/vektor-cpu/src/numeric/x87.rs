use super::{
    Bus, Extended, Fault, GuestResult, NumericState, Source, Width, X86Cpu, read, rounded,
};
use std::cmp::Ordering;

fn read_real(bus: &impl Bus, va: u32, single: bool) -> GuestResult<(Extended, u16)> {
    let bits = if single {
        u64::from(u32::from_le_bytes(read(bus, va)?))
    } else {
        u64::from_le_bytes(read(bus, va)?)
    };
    Ok(Extended::real(bits, single))
}
impl NumericState {
    fn push_real(&mut self, mut x: Extended, flags: u16) -> GuestResult<()> {
        if self.valid & (1 << ((self.top + 7) & 7)) != 0 {
            return self.push_raw(x);
        }
        // Invalid suppresses the push if unmasked. FLD of a denormal
        // completes the push even when it latches a pending #MF.
        if flags == 1 {
            self.exceptions(flags)?;
            x.significand |= 1 << 62;
        }
        self.push_raw(x)?;
        self.exceptions(flags)
    }
    fn raw(&mut self, index: u8) -> GuestResult<Extended> {
        let slot = (self.top + index) & 7;
        self.mmx = false;
        if self.valid & (1 << slot) == 0 {
            self.exceptions(0x41)?;
            return Ok(super::wide::INDEFINITE);
        }
        Ok(self.slots[slot as usize])
    }
    fn set(&mut self, index: u8, x: f64) {
        self.put(index, Extended::from_f64(x));
    }
    fn put(&mut self, index: u8, x: Extended) {
        let slot = (self.top + index) & 7;
        self.slots[slot as usize] = x;
        self.valid |= 1 << slot;
    }
    fn push(&mut self, x: f64) -> GuestResult<()> {
        self.push_raw(Extended::from_f64(x))
    }
    fn push_raw(&mut self, x: Extended) -> GuestResult<()> {
        let slot = (self.top + 7) & 7;
        let value = if self.valid & (1 << slot) != 0 {
            self.exceptions(0x241)?;
            super::wide::INDEFINITE
        } else {
            x
        };
        self.top = slot;
        self.mmx = false;
        self.put(0, value);
        Ok(())
    }
    fn pop(&mut self) {
        self.valid &= !(1 << self.top);
        self.top = (self.top + 1) & 7;
    }
    fn compare(&mut self, a: Extended, b: Extended, quiet: bool) -> GuestResult<()> {
        self.exceptions(a.comparison_flags(b, quiet))?;
        self.status = (self.status & !0x4700)
            | match a.compare(b) {
                Some(Ordering::Less) => 0x0100,
                Some(Ordering::Equal) => 0x4000,
                Some(Ordering::Greater) => 0,
                None => 0x4500,
            };
        Ok(())
    }
    // D8 writes ST(0), DC/DE register forms write ST(i). In both encodings
    // /4 subtracts the other operand from ST(0) and /5 reverses that order.
    fn checked_store(
        &mut self,
        bus: &mut impl Bus,
        va: u32,
        data: &[u8],
        flags: u16,
    ) -> GuestResult<()> {
        // A memory range error leaves the destination and TOP unchanged.
        // Unmasked precision alone still retires the store and its pop.
        if flags & !self.control & 0x1f != 0 {
            self.exceptions(flags)?;
            return Err(Fault::FloatingPoint);
        }
        bus.write_bytes(va, data)?;
        self.exceptions(flags)
    }
    fn exceptions(&mut self, flags: u16) -> GuestResult<()> {
        // Operand errors prevent the operation. Result exceptions are
        // deferred until the next waiting instruction and write ST first.
        let operand = flags & !self.control & 7 != 0;
        let flags = if operand { flags & 0x247 } else { flags };
        self.status = (self.status & !0x200) | flags;
        if flags & !self.control & 0x3f != 0 {
            self.status |= 0x8080;
            if operand {
                return Err(Fault::FloatingPoint);
            }
        }
        Ok(())
    }
    fn arithmetic(
        &mut self,
        ext: u8,
        b: Extended,
        dest: u8,
        pop: bool,
        fast: bool,
    ) -> GuestResult<()> {
        let a = self.raw(0)?;
        if matches!(ext, 2 | 3) {
            self.compare(a, b, false)?;
        } else if fast && self.control & 0x3f == 0x3f {
            let (x, y) = (a.to_f64(), b.to_f64());
            self.set(
                dest,
                match ext {
                    0 => x + y,
                    1 => x * y,
                    4 => x - y,
                    5 => y - x,
                    6 => x / y,
                    _ => y / x,
                },
            );
        } else {
            let (result, flags) = a.arithmetic(ext, b, self.control);
            self.exceptions(flags)?;
            self.put(dest, result);
        }
        if pop || ext == 3 {
            self.pop();
        }
        Ok(())
    }
}

impl X86Cpu {
    pub(super) fn x87(
        &mut self,
        op: u8,
        ext: u8,
        rm: Source,
        bus: &mut impl Bus,
        fast: bool,
        short: bool,
    ) -> GuestResult<()> {
        let bad = self.invalid_numeric(op);
        let paragraph = self.real() || self.flags.virtual_mode();
        match rm {
            Source::Mem(addr) => {
                let len = match (op, ext) {
                    (0xd9, 4 | 6) => {
                        if short {
                            14
                        } else {
                            28
                        }
                    }
                    (0xdd, 4 | 6) => {
                        if short {
                            94
                        } else {
                            108
                        }
                    }
                    (0xd9, 5 | 7) | (0xdd, 7) | (0xde, _) | (0xdf, 0 | 2 | 3) => 2,
                    (0xdb, 5 | 7) | (0xdf, 4 | 6) => 10,
                    (0xdc | 0xdd, _) | (0xdf, 5 | 7) => 8,
                    _ => 4,
                };
                let store = op & 1 != 0 && matches!(ext, 2 | 3 | 6 | 7);
                let va = addr.access(self, len, store)?;
                if store {
                    bus.validate_write(va, len)?;
                }
                let f = &mut self.numeric;
                match (op, ext) {
                    (0xd8 | 0xda | 0xdc | 0xde, _) => {
                        let (b, flags) = match op {
                            0xd8 | 0xdc => read_real(bus, va, op == 0xd8)?,
                            0xda => (
                                Extended::from_i64(i32::from_le_bytes(read(bus, va)?) as i64),
                                0,
                            ),
                            _ => (
                                Extended::from_i64(i16::from_le_bytes(read(bus, va)?) as i64),
                                0,
                            ),
                        };
                        if flags == 2 {
                            let a = f.raw(0)?;
                            if a.compare(b).is_some() && !(ext == 7 && a.significand == 0) {
                                f.exceptions(2)?;
                            }
                        }
                        f.arithmetic(ext, b, 0, false, fast)?;
                    }
                    (0xd9 | 0xdd, 0) => {
                        let (value, flags) = read_real(bus, va, op == 0xd9)?;
                        f.push_real(value, flags)?;
                    }
                    (0xdf, 0) => f.push(i16::from_le_bytes(read(bus, va)?) as f64)?,
                    (0xdb, 0) => f.push(i32::from_le_bytes(read(bus, va)?) as f64)?,
                    (0xdf, 4) => f.push_raw(Extended::from_bcd(read(bus, va)?))?,
                    (0xdf, 6) => {
                        let (bytes, flags) = f.raw(0)?.bcd(f.control);
                        f.checked_store(bus, va, &bytes, flags)?;
                        f.pop();
                    }
                    (0xd9 | 0xdd, 4) => {
                        f.load_environment(bus, va, short, op == 0xdd, paragraph)?
                    }
                    (0xd9 | 0xdd, 6) => {
                        f.store_environment(bus, va, short, op == 0xdd, paragraph)?
                    }
                    (0xdf, 5) => {
                        f.push_raw(Extended::from_i64(i64::from_le_bytes(read(bus, va)?)))?
                    }
                    (0xdb, 5) => f.push_raw(Extended::from_bytes(read(bus, va)?))?,
                    (0xdb, 7) => {
                        bus.write_bytes(va, &f.raw(0)?.bytes())?;
                        f.pop();
                    }
                    (0xd9 | 0xdd | 0xdb | 0xdf, 2 | 3) | (0xdf, 7) => {
                        let x = f.raw(0)?;
                        let (value, flags, count) = if matches!(op, 0xd9 | 0xdd) {
                            let (bits, flags) = x.narrow(op == 0xd9, f.control);
                            (bits, flags, if op == 0xd9 { 4 } else { 8 })
                        } else {
                            let bits = if op == 0xdb {
                                32
                            } else if ext == 7 {
                                64
                            } else {
                                16
                            };
                            let (v, flags) = x.to_integer(bits, f.control);
                            (v as u64, flags, bits as usize / 8)
                        };
                        f.checked_store(bus, va, &value.to_le_bytes()[..count], flags)?;
                        if ext != 2 {
                            f.pop();
                        }
                    }
                    (0xd9, 5) => {
                        f.control = u16::from_le_bytes(read(bus, va)?);
                        f.status = (f.status & !0x8080) | if f.pending() { 0x8080 } else { 0 }
                    }
                    (0xd9, 7) => bus.write_bytes(va, &f.control.to_le_bytes())?,
                    (0xdd, 7) => bus.write_bytes(va, &f.status_word().to_le_bytes())?,
                    _ => return Err(bad),
                }
            }
            Source::Reg(i) => {
                let f = &mut self.numeric;
                match (op, ext, i) {
                    // The P6 family also accepts register aliases for
                    // FCOM, FCOMP, FXCH and FSTP.
                    (0xd8, _, _) | (0xdc, 2 | 3, _) | (0xde, 2, _) => {
                        let x = f.raw(i)?;
                        f.arithmetic(ext, x, 0, op == 0xde, fast)?
                    }
                    (0xdc | 0xde, 0 | 1 | 4..=7, _) => {
                        let x = f.raw(i)?;
                        f.arithmetic(ext, x, i, op == 0xde, fast)?
                    }
                    (0xde, 3, 1) | (0xda, 5, 1) => {
                        let (a, b) = (f.raw(0)?, f.raw(1)?);
                        f.compare(a, b, op == 0xda)?;
                        f.pop();
                        f.pop();
                    }
                    (0xda | 0xdb, 0..=3, _) => {
                        let cc = [2, 4, 6, 10][ext as usize] ^ u8::from(op == 0xdb);
                        if self.flags.condition(cc) {
                            let x = f.raw(i)?;
                            f.raw(0)?;
                            f.put(0, x);
                        }
                        f.status &= !0x200;
                    }
                    (0xd9, 0, _) => {
                        let x = f.raw(i)?;
                        f.push_raw(x)?
                    }
                    (0xd9 | 0xdd | 0xdf, 1, _) => {
                        let (a, b) = (f.raw(0)?, f.raw(i)?);
                        f.put(0, b);
                        f.put(i, a);
                    }
                    (0xd9, 2, 0) => (), // FNOP
                    (0xd9, 4, 0 | 1) => {
                        let mut x = f.raw(0)?;
                        if i == 0 {
                            x.sign_exp ^= 0x8000;
                        } else {
                            x.sign_exp &= 0x7fff;
                        }
                        f.put(0, x);
                    }
                    (0xd9, 4, 4) => {
                        let x = f.raw(0)?;
                        f.compare(x, Extended::default(), false)?
                    }
                    (0xd9, 4, 5) => {
                        f.status = (f.status & !0x4700)
                            | f.slots[f.top as usize].examine(f.valid & (1 << f.top) == 0);
                    }
                    (0xd9, 6, 0) => {
                        let (x, flags) = f.raw(0)?.exp2_m1();
                        f.exceptions(flags)?;
                        f.put(0, x);
                    }
                    (0xd9, 6, 1 | 3) | (0xd9, 7, 1) => {
                        let (x, y) = (f.raw(0)?, f.raw(1)?);
                        let (value, flags) = if i == 3 {
                            y.atan2(x)
                        } else {
                            x.log_product(y, ext == 7, f.control)
                        };
                        f.exceptions(flags)?;
                        f.put(1, value);
                        f.pop();
                    }
                    (0xd9, 6, 2) | (0xd9, 7, 3 | 6 | 7) => {
                        let arg = f.raw(0)?;
                        if let Some((sin, cos, flags)) = arg.sin_cos() {
                            let tangent = i == 2;
                            let (bottom, extra) = if tangent {
                                sin.arithmetic(6, cos, 0x37f)
                            } else {
                                (sin, 0)
                            };
                            f.exceptions(flags | extra)?;
                            f.status &= !0x400;
                            match i {
                                2 | 3 => {
                                    f.push_raw(if tangent { Extended::from_i64(1) } else { cos })?;
                                    f.put(1, bottom);
                                }
                                6 => f.put(0, sin),
                                _ => f.put(0, cos),
                            }
                        } else {
                            f.status |= 0x400;
                        }
                    }
                    (0xd9, 6, 6 | 7) => {
                        f.top = (f.top + if i == 6 { 7 } else { 1 }) & 7;
                        f.status &= !0x200;
                    }
                    (0xd9, 6, 4) => {
                        let (sig, exp, flags) = f.raw(0)?.extract();
                        f.exceptions(flags)?;
                        f.push_raw(sig)?;
                        f.put(1, exp);
                    }
                    (0xd9, 7, 5) => {
                        let (x, flags) = f.raw(0)?.scale(f.raw(1)?, f.control);
                        f.exceptions(flags)?;
                        f.put(0, x);
                    }
                    (0xd9, 6, 5) | (0xd9, 7, 0) => {
                        let (x, flags, cc) = f.raw(0)?.remainder(f.raw(1)?, ext == 6);
                        f.exceptions(flags)?;
                        f.status = (f.status & !0x4700) | cc;
                        f.put(0, x);
                    }
                    (0xd9, 5, 0..=6) => f.push_raw(Extended::constant(i, f.control))?,
                    (0xd9, 7, 2 | 4) if !fast || f.control & 63 != 63 => {
                        let a = f.raw(0)?;
                        let (value, flags) = if i == 2 {
                            a.sqrt(f.control)
                        } else {
                            a.integral(f.control)
                        };
                        f.exceptions(flags)?;
                        f.put(0, value);
                    }
                    (0xd9, 7, 2) => {
                        let x = f.raw(0)?.to_f64();
                        f.set(0, x.sqrt())
                    }
                    (0xd9, 7, 4) => {
                        let x = f.raw(0)?.to_f64();
                        f.set(0, rounded(x, (f.control >> 10) as u32))
                    }
                    (0xdb, 4, 2) => f.status &= !0x80ff, // FNCLEX
                    (0xdb, 4, 0 | 1 | 4) => (),          // Legacy no-ops on P6
                    (0xdb, 4, 3) => f.init_x87(),
                    (0xdb | 0xdf, 5 | 6, _) => {
                        let (x, y) = (f.raw(0)?, f.raw(i)?);
                        f.exceptions(x.comparison_flags(y, ext == 5))?;
                        self.flags.float_compare(x.compare(y));
                        if op == 0xdf {
                            f.pop()
                        }
                    }
                    (0xdd | 0xdf, 0, _) => {
                        f.valid &= !(1 << ((f.top + i) & 7));
                        if op == 0xdf {
                            f.pop();
                        }
                    }
                    (0xdd | 0xdf, 2 | 3, _) | (0xd9, 3, _) => {
                        let x = f.raw(0)?;
                        f.put(i, x);
                        if ext == 3 || op == 0xdf {
                            f.pop();
                        }
                    }
                    (0xdd, 4 | 5, _) => {
                        let (x, y) = (f.raw(0)?, f.raw(i)?);
                        f.compare(x, y, true)?;
                        if ext == 5 {
                            f.pop();
                        }
                    }
                    (0xdf, 4, 0) => {
                        Source::Reg(0).write(f.status_word() as u32, self, bus, Width::Word)?;
                    }
                    _ => return Err(bad),
                }
            }
            _ => return Err(bad),
        }
        Ok(())
    }
}
