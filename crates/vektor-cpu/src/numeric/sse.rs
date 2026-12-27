use super::{Bus, Extended, Fault, GuestResult, Source, Width, X86Cpu, read, to_integer};

fn lane(op: u8, a: u32, b: u32, imm: u8) -> u32 {
    let (x, y) = (f32::from_bits(a), f32::from_bits(b));
    match op {
        0x51 => y.sqrt().to_bits(),
        0x54 => a & b,
        0x55 => !a & b,
        0x56 => a | b,
        0x57 => a ^ b,
        0x58 => (x + y).to_bits(),
        0x59 => (x * y).to_bits(),
        0x5c => (x - y).to_bits(),
        // MIN/MAX select the source operand on ties (including ±0) and NaNs.
        0x5d if x < y => a,
        0x5f if x > y => a,
        0x5d | 0x5f => b,
        0x5e => (x / y).to_bits(),
        _ => {
            let result = match imm & 3 {
                0 => x == y,
                1 => x < y,
                2 => x <= y,
                _ => x.is_nan() || y.is_nan(),
            };
            if result ^ (imm & 4 != 0) { u32::MAX } else { 0 }
        }
    }
}

fn aligned(va: u32) -> GuestResult<u32> {
    if va & 15 != 0 {
        Err(Fault::Unsupported("unaligned SSE memory operand"))
    } else {
        Ok(va)
    }
}
fn load128(bus: &impl Bus, va: u32) -> GuestResult<[u32; 4]> {
    let value = u128::from_le_bytes(read(bus, va)?);
    Ok(std::array::from_fn(|i| (value >> (32 * i)) as u32))
}

impl X86Cpu {
    pub(super) fn sse(
        &mut self,
        op: u8,
        reg: usize,
        rm: Source,
        scalar: bool,
        imm: u8,
        bus: &mut impl Bus,
    ) -> GuestResult<()> {
        let bad = self.invalid_numeric(0x0f);
        let a = self.numeric.xmm[reg];
        let mode = self.numeric.mxcsr >> 13;
        match op {
            0xae if reg == 7 && matches!(rm, Source::Reg(0)) => return Ok(()), // SFENCE
            0xae => {
                let Source::Mem(addr) = rm else {
                    return Err(bad);
                };
                let va = addr.resolve(self);
                match reg {
                    0 => self.numeric.fxsave(bus, aligned(va)?)?,
                    1 => self.numeric.fxrstor(bus, aligned(va)?)?,
                    2 => {
                        let value = u32::from_le_bytes(read(bus, va)?);
                        if value & !0xffbf != 0 {
                            return Err(Fault::Unsupported("reserved MXCSR bits"));
                        }
                        self.numeric.mxcsr = value;
                    }
                    3 => bus.write_bytes(va, &self.numeric.mxcsr.to_le_bytes())?,
                    _ => return Err(bad),
                }
                return Ok(());
            }
            0x11 | 0x29 => {
                match rm {
                    Source::Reg(i) if scalar => self.numeric.xmm[i as usize][0] = a[0],
                    Source::Reg(i) => self.numeric.xmm[i as usize] = a,
                    Source::Mem(addr) => {
                        let va = addr.resolve(self);
                        if op == 0x29 {
                            aligned(va)?;
                        }
                        let bytes = a.map(u32::to_le_bytes);
                        bus.write_bytes(va, &bytes.as_flattened()[..if scalar { 4 } else { 16 }])?;
                    }
                    _ => return Err(bad),
                }
                return Ok(());
            }
            0x2a => {
                if scalar {
                    let x = rm.read(self, bus, Width::Dword)? as i32;
                    self.numeric.xmm[reg][0] = (x as f32).to_bits();
                } else {
                    let bits = match rm {
                        Source::Reg(i) => {
                            self.numeric.enter_mmx();
                            self.numeric.slots[i as usize].significand
                        }
                        Source::Mem(addr) => u64::from_le_bytes(read(bus, addr.resolve(self))?),
                        _ => return Err(bad),
                    };
                    for (i, lane) in self.numeric.xmm[reg][..2].iter_mut().enumerate() {
                        *lane = ((bits >> (i * 32)) as i32 as f32).to_bits();
                    }
                }
                return Ok(());
            }
            0x50 => {
                let Source::Reg(i) = rm else { return Err(bad) };
                self.gpr[reg] = self.numeric.xmm[i as usize]
                    .iter()
                    .rev()
                    .fold(0, |mask, lane| mask << 1 | (lane >> 31));
                return Ok(());
            }
            _ => (),
        }
        // Scalar reads touch exactly four bytes, including at a page boundary.
        let b = match rm {
            Source::Reg(i) => self.numeric.xmm[i as usize],
            Source::Mem(addr) => {
                let va = addr.resolve(self);
                if scalar || matches!(op, 0x2e | 0x2f) {
                    [u32::from_le_bytes(read(bus, va)?), 0, 0, 0]
                } else if matches!(op, 0x2c | 0x2d) {
                    let v = u64::from_le_bytes(read(bus, va)?);
                    [v as u32, (v >> 32) as u32, 0, 0]
                } else {
                    load128(bus, if op == 0x10 { va } else { aligned(va)? })?
                }
            }
            _ => return Err(bad),
        };
        self.numeric.xmm[reg] = match op {
            0x10 if scalar && matches!(rm, Source::Reg(_)) => [b[0], a[1], a[2], a[3]],
            0x10 | 0x28 => b,
            0x14 => [a[0], b[0], a[1], b[1]],
            0x15 => [a[2], b[2], a[3], b[3]],
            0x2c | 0x2d => {
                let round = if op == 0x2c { 3 } else { mode };
                let convert = |v| to_integer(f32::from_bits(v) as f64, 32, round) as u32;
                if scalar {
                    self.gpr[reg] = convert(b[0]);
                } else {
                    self.numeric.enter_mmx();
                    self.numeric.slots[reg] =
                        Extended::mmx(convert(b[0]) as u64 | (convert(b[1]) as u64) << 32);
                }
                return Ok(());
            }
            0x2e | 0x2f => {
                self.flags
                    .float_compare(f32::from_bits(a[0]).partial_cmp(&f32::from_bits(b[0])));
                return Ok(());
            }
            0xc6 => std::array::from_fn(|i| {
                let source = if i < 2 { a } else { b };
                source[((imm >> (2 * i)) & 3) as usize]
            }),
            _ => {
                let mut out = a;
                for i in 0..if scalar { 1 } else { 4 } {
                    out[i] = lane(op, a[i], b[i], imm);
                }
                out
            }
        };
        Ok(())
    }
}
