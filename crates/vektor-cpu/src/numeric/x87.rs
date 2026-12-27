use super::{
    Bus, Extended, Fault, GuestResult, NumericState, Source, Width, X86Cpu, read, rounded,
};
use std::cmp::Ordering;

impl NumericState {
    fn get(&self, index: u8) -> GuestResult<f64> {
        self.st(index)
            .ok_or(Fault::Unsupported("x87 empty or MMX register"))
    }
    fn raw(&self, index: u8) -> GuestResult<Extended> {
        let slot = (self.top + index) & 7;
        if self.mmx || self.valid & (1 << slot) == 0 {
            return Err(Fault::Unsupported("x87 empty or MMX register"));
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
        if self.valid & (1 << slot) != 0 {
            return Err(Fault::Unsupported("x87 stack overflow"));
        }
        self.top = slot;
        self.put(0, x);
        Ok(())
    }
    fn pop(&mut self) {
        self.valid &= !(1 << self.top);
        self.top = (self.top + 1) & 7;
    }
    fn compare(&mut self, a: Extended, b: Extended) {
        self.status = (self.status & !0x4700)
            | match a.compare(b) {
                Some(Ordering::Less) => 0x0100,
                Some(Ordering::Equal) => 0x4000,
                Some(Ordering::Greater) => 0,
                None => 0x4500,
            };
    }
    // D8 writes ST(0), DC/DE register forms write ST(i). In both encodings
    // /4 subtracts the other operand from ST(0) and /5 reverses that order.
    fn exceptions(&mut self, flags: u16) -> GuestResult<()> {
        self.status = (self.status & !0x200) | flags;
        if flags & !self.control & 0x3f != 0 {
            self.status |= 0x8080;
            return Err(Fault::Unsupported("unmasked x87 exception"));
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
            self.compare(a, b);
        } else if fast {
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
    ) -> GuestResult<()> {
        let bad = self.invalid_numeric(op);
        match rm {
            Source::Mem(addr) => {
                let va = addr.resolve(self);
                let f = &mut self.numeric;
                match (op, ext) {
                    (0xd8 | 0xda | 0xdc | 0xde, _) => {
                        let value = match op {
                            0xd8 => f32::from_le_bytes(read(bus, va)?) as f64,
                            0xda => i32::from_le_bytes(read(bus, va)?) as f64,
                            0xdc => f64::from_le_bytes(read(bus, va)?),
                            _ => i16::from_le_bytes(read(bus, va)?) as f64,
                        };
                        f.arithmetic(ext, Extended::from_f64(value), 0, false, fast)?;
                    }
                    (0xd9, 0) => f.push(f32::from_le_bytes(read(bus, va)?) as f64)?,
                    (0xdd, 0) => f.push(f64::from_le_bytes(read(bus, va)?))?,
                    (0xdf, 0) => f.push(i16::from_le_bytes(read(bus, va)?) as f64)?,
                    (0xdb, 0) => f.push(i32::from_le_bytes(read(bus, va)?) as f64)?,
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
                        let mode = (f.control >> 10) as u32;
                        // Complete the checked store before retiring a popping instruction.
                        match op {
                            0xd9 | 0xdd => {
                                let (bits, flags) = x.narrow(op == 0xd9, f.control);
                                if flags & !f.control & 0x3f != 0 {
                                    f.exceptions(flags)?;
                                }
                                bus.write_bytes(
                                    va,
                                    &bits.to_le_bytes()[..if op == 0xd9 { 4 } else { 8 }],
                                )?;
                                f.exceptions(flags)?;
                            }
                            0xdb => {
                                bus.write_bytes(va, &(x.integer(32, mode) as i32).to_le_bytes())?
                            }
                            0xdf if ext == 7 => {
                                bus.write_bytes(va, &x.integer(64, mode).to_le_bytes())?
                            }
                            _ => {
                                bus.write_bytes(va, &(x.integer(16, mode) as i16).to_le_bytes())?
                            }
                        }
                        if ext != 2 {
                            f.pop();
                        }
                    }
                    (0xd9, 5) => f.control = u16::from_le_bytes(read(bus, va)?),
                    (0xd9, 7) => bus.write_bytes(va, &f.control.to_le_bytes())?,
                    (0xdd, 7) => bus.write_bytes(va, &f.status_word().to_le_bytes())?,
                    _ => return Err(bad),
                }
            }
            Source::Reg(i) => {
                let f = &mut self.numeric;
                match (op, ext, i) {
                    (0xd8, _, _) => f.arithmetic(ext, f.raw(i)?, 0, false, fast)?,
                    (0xdc | 0xde, 0 | 1 | 4..=7, _) => {
                        f.arithmetic(ext, f.raw(i)?, i, op == 0xde, fast)?
                    }
                    (0xde, 3, 1) | (0xda, 5, 1) => {
                        f.compare(f.raw(0)?, f.raw(1)?);
                        f.pop();
                        f.pop();
                    }
                    (0xd9, 0, _) => f.push_raw(f.raw(i)?)?,
                    (0xd9, 1, _) => {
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
                    (0xd9, 4, 4) => f.compare(f.raw(0)?, Extended::default()),
                    (0xd9, 5, 0..=6) => f.push_raw(Extended::constant(i, f.control))?,
                    (0xd9, 7, 2 | 4) if !fast => {
                        let a = f.raw(0)?;
                        let (value, flags) = if i == 2 {
                            a.sqrt(f.control)
                        } else {
                            a.integral(f.control)
                        };
                        f.exceptions(flags)?;
                        f.put(0, value);
                    }
                    (0xd9, 7, 2) => f.set(0, f.get(0)?.sqrt()),
                    (0xd9, 7, 4) => f.set(0, rounded(f.get(0)?, (f.control >> 10) as u32)),
                    (0xdb, 4, 2) => f.status &= !0x80ff, // FNCLEX
                    (0xdb, 4, 3) => {
                        f.top = 0;
                        f.valid = 0;
                        f.mmx = false;
                        f.status = 0;
                        f.control = 0x037f;
                    }
                    (0xdb | 0xdf, 5 | 6, _) => {
                        self.flags.float_compare(f.raw(0)?.compare(f.raw(i)?));
                        if op == 0xdf {
                            f.pop()
                        }
                    }
                    (0xdd, 0, _) => f.valid &= !(1 << ((f.top + i) & 7)),
                    (0xdd, 2 | 3, _) => {
                        f.put(i, f.raw(0)?);
                        if ext == 3 {
                            f.pop();
                        }
                    }
                    (0xdd, 4 | 5, _) => {
                        f.compare(f.raw(0)?, f.raw(i)?);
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
