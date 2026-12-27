use super::{Bus, Extended, Fault, GuestResult, Source, Width, X86Cpu, read};

/// MMX shifts saturate the entire count operand, not its low five bits.
fn shift(op: u8, x: u64, count: u64) -> u64 {
    let width = 16u32 << (op & 3).saturating_sub(1);
    let mut out = 0;
    let mask = u64::MAX >> (64 - width);
    let n = count.min(u64::from(width)) as u32;
    for i in 0..64 / width {
        let bits = (x >> (i * width)) & mask;
        let y = match op >> 4 {
            0xe => {
                let sign_extended = ((bits << (64 - width)) as i64) >> (64 - width);
                (sign_extended >> n) as u64
            }
            _ if n == width => 0,
            0xd => bits >> n,
            _ => bits << n,
        };
        out |= (y & mask) << (i * width);
    }
    out
}
fn unpack(op: u8, a: u64, b: u64) -> u64 {
    let width = 8 << (op & 3);
    let mask = (1u64 << width) - 1;
    let start = if op >= 0x68 { 32 } else { 0 };
    let mut out = 0;
    for i in 0..32 / width {
        let at = start + i * width;
        let pair = ((a >> at) & mask) | (((b >> at) & mask) << width);
        out |= pair << (2 * i * width);
    }
    out
}
fn pack(op: u8, a: u64, b: u64) -> u64 {
    let width = if op == 0x6b { 16 } else { 8 };
    let mask = (1i64 << width) - 1;
    let (min, max) = if op == 0x67 {
        (0, mask)
    } else {
        (!(mask >> 1), mask >> 1)
    };
    let mut out = 0;
    for (offset, src) in [(0, a), (32, b)] {
        for i in 0..32 / width {
            let word = src >> (i * width * 2);
            let signed = if width == 8 {
                word as i16 as i64
            } else {
                word as i32 as i64
            };
            out |= ((signed.clamp(min, max) & mask) as u64) << (offset + i * width);
        }
    }
    out
}
fn multiply_add(a: u64, b: u64) -> u64 {
    let product = |i: u32| (a >> (16 * i)) as i16 as i32 * (b >> (16 * i)) as i16 as i32;
    let pair = |i| product(i).wrapping_add(product(i + 1)) as u32;
    u64::from(pair(0)) | (u64::from(pair(2)) << 32)
}

/// Compute lanes in a wider signed type. Mask *after* arithmetic for wrapping
/// operations so a carry or borrow can never cross into the adjacent lane.
fn packed(op: u8, a: u64, b: u64) -> u64 {
    match op {
        0x60..=0x62 | 0x68..=0x6a => return unpack(op, a, b),
        0x63 | 0x67 | 0x6b => return pack(op, a, b),
        0xd1..=0xd3 | 0xe1 | 0xe2 | 0xf1..=0xf3 => return shift(op, a, b),
        0xf5 => return multiply_add(a, b),
        0xf6 => {
            return a
                .to_le_bytes()
                .into_iter()
                .zip(b.to_le_bytes())
                .map(|(x, y)| u64::from(x.abs_diff(y)))
                .sum();
        }
        0xdb => return a & b,
        0xdf => return !a & b,
        0xeb => return a | b,
        0xef => return a ^ b,
        _ => (),
    }
    let bits = match op {
        0xda | 0xde | 0xe0 => 8,
        0xe3 | 0xe4 | 0xea | 0xee => 16,
        _ => 8 << (op & 3),
    };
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
            0xda => x.min(y),
            0xde => x.max(y),
            0xea => sx.min(sy),
            0xee => sx.max(sy),
            0xe0 | 0xe3 => (x + y + 1) >> 1,
            0xe4 => (x * y) >> 16,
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
        imm: u8,
        mode: crate::AddressMode,
        bus: &mut impl Bus,
    ) -> GuestResult<()> {
        let a = self.numeric.slots[reg].significand;
        match op {
            0x71..=0x73 => {
                let Source::Reg(i) = rm else {
                    return Err(self.invalid_numeric(0x0f));
                };
                let slot = &mut self.numeric.slots[i as usize];
                let method = match reg {
                    2 => 0xd0,
                    4 => 0xe0,
                    _ => 0xf0,
                } | (op & 3);
                *slot = Extended::mmx(shift(method, slot.significand, imm.into()));
            }
            0xc4 => {
                let n = (imm & 3) * 16;
                let word = u64::from(rm.read(self, bus, Width::Word)?) & 0xffff;
                self.numeric.slots[reg] = Extended::mmx((a & !(0xffffu64 << n)) | (word << n));
            }
            0xc5 | 0xd7 => {
                let Source::Reg(i) = rm else {
                    return Err(self.invalid_numeric(0x0f));
                };
                let src = self.numeric.slots[i as usize].significand;
                self.gpr[reg] = if op == 0xc5 {
                    (src >> ((imm & 3) * 16)) as u32 & 0xffff
                } else {
                    src.to_le_bytes()
                        .iter()
                        .rev()
                        .fold(0u32, |v, b| (v << 1) | u32::from(b >> 7))
                };
            }
            0xf7 => {
                let Source::Reg(i) = rm else {
                    return Err(self.invalid_numeric(0x0f));
                };
                let mask = self.numeric.slots[i as usize].significand;
                let base = mode.resolve(self.gpr[7], self);
                for (i, byte) in mask.to_le_bytes().iter().enumerate() {
                    if byte & 128 != 0 {
                        let offset = (self.gpr[7] & mode.mask())
                            .checked_add(i as u32)
                            .ok_or(Fault::Protection(0))?;
                        self.data_address(mode.segment, offset, 1, true)?;
                    }
                }
                bus.masked_store(base, a.to_le_bytes(), mask.to_le_bytes())?;
            }
            0xe7 => {
                let Source::Mem(addr) = rm else {
                    return Err(self.invalid_numeric(0x0f));
                };
                bus.write_bytes(addr.access(self, 8, true)?, &a.to_le_bytes())?;
            }
            0x6e => {
                self.numeric.slots[reg] = Extended::mmx(rm.read(self, bus, Width::Dword)? as u64)
            }
            0x7e => rm.write(a as u32, self, bus, Width::Dword)?,
            0x7f => match rm {
                Source::Reg(i) => self.numeric.slots[i as usize] = Extended::mmx(a),
                Source::Mem(addr) => {
                    bus.write_bytes(addr.access(self, 8, true)?, &a.to_le_bytes())?
                }
                _ => return Err(self.invalid_numeric(0x0f)),
            },
            _ => {
                let b = match rm {
                    Source::Reg(i) => self.numeric.slots[i as usize].significand,
                    Source::Mem(addr) if matches!(op, 0x60..=0x62) => {
                        u64::from(u32::from_le_bytes(read(bus, addr.access(self, 4, false)?)?))
                    }
                    Source::Mem(addr) => {
                        u64::from_le_bytes(read(bus, addr.access(self, 8, false)?)?)
                    }
                    _ => return Err(self.invalid_numeric(0x0f)),
                };
                self.numeric.slots[reg] = Extended::mmx(match op {
                    0x6f => b,
                    0x70 => (0..4).fold(0, |value, i| {
                        value | ((b >> (((imm >> (i * 2)) & 3) * 16)) & 0xffff) << (16 * i)
                    }),
                    _ => packed(op, a, b),
                });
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
