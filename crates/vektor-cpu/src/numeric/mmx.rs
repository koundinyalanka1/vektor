use super::{Bus, Extended, GuestResult, Source, Width, X86Cpu, read};

/// Compute lanes in a wider signed type. Mask *after* arithmetic for wrapping
/// operations so a carry or borrow can never cross into the adjacent lane.
fn packed(op: u8, a: u64, b: u64) -> u64 {
    match op {
        0xdb => return a & b,
        0xdf => return !a & b,
        0xeb => return a | b,
        0xef => return a ^ b,
        _ => (),
    }
    let bits = 8 << (op & 3);
    let mask = (1_i64 << bits) - 1;
    let sign = 1_i64 << (bits - 1);
    let signed = |x: i64| (x ^ sign) - sign;
    let mut out = 0;
    for i in 0..64 / bits {
        let shift = i * bits;
        let x = (a >> shift) as i64 & mask;
        let y = (b >> shift) as i64 & mask;
        let (sx, sy) = (signed(x), signed(y));
        let result = match op {
            0x64..=0x66 => -i64::from(sx > sy),
            0x74..=0x76 => -i64::from(x == y),
            0xd5 => sx * sy,
            0xe5 => (sx * sy) >> 16,
            0xd8 | 0xd9 => (x - y).max(0),
            0xdc | 0xdd => (x + y).min(mask),
            0xe8 | 0xe9 => (sx - sy).clamp(-sign, sign - 1),
            0xec | 0xed => (sx + sy).clamp(-sign, sign - 1),
            0xf8..=0xfa => x - y,
            _ => x + y,
        };
        out |= ((result & mask) as u64) << shift;
    }
    out
}

impl X86Cpu {
    pub(super) fn mmx(
        &mut self,
        op: u8,
        reg: usize,
        rm: Source,
        bus: &mut impl Bus,
    ) -> GuestResult<()> {
        let a = self.numeric.slots[reg].significand;
        match op {
            0x6e => {
                self.numeric.slots[reg] = Extended::mmx(rm.read(self, bus, Width::Dword)? as u64)
            }
            0x7e => rm.write(a as u32, self, bus, Width::Dword)?,
            0x7f => match rm {
                Source::Reg(i) => self.numeric.slots[i as usize] = Extended::mmx(a),
                Source::Mem(addr) => bus.write_bytes(addr.resolve(self), &a.to_le_bytes())?,
                _ => return Err(self.invalid_numeric(0x0f)),
            },
            _ => {
                let b = match rm {
                    Source::Reg(i) => self.numeric.slots[i as usize].significand,
                    Source::Mem(addr) => u64::from_le_bytes(read(bus, addr.resolve(self))?),
                    _ => return Err(self.invalid_numeric(0x0f)),
                };
                self.numeric.slots[reg] =
                    Extended::mmx(if op == 0x6f { b } else { packed(op, a, b) });
            }
        }
        self.numeric.enter_mmx();
        Ok(())
    }
}

impl super::NumericState {
    pub(super) fn enter_mmx(&mut self) {
        self.valid = 0xff;
        self.top = 0;
        self.mmx = true;
    }
}
