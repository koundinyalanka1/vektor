use super::{Bus, Extended, Fault, GuestResult, Source, Width, X86Cpu, read, rounded};

fn signaling(bits: u32) -> bool {
    matches!(bits & 0x7fff_ffff, 0x7f80_0001..=0x7fbf_ffff)
}
fn denormal(bits: u32) -> u32 {
    if f32::from_bits(bits).is_subnormal() {
        2
    } else {
        0
    }
}
fn estimate(op: u8, b: u32) -> u32 {
    let y = f32::from_bits(b);
    if y.is_nan() {
        return b | 0x400000;
    }
    if y.is_subnormal() || y == 0. {
        return (b & 0x80000000) | 0x7f800000;
    }
    if op == 0x52 && y < 0. {
        return 0xffc00000;
    }
    let value = if op == 0x52 {
        y.sqrt().recip()
    } else {
        y.recip()
    };
    // RCP and RSQRT ignore RC, treat denormals as signed zero and do
    // not update exception status. Retain 12 explicit fraction bits.
    if value.is_subnormal() {
        value.to_bits() & 0x80000000
    } else {
        value.to_bits() & !0x7ff
    }
}
fn lane(op: u8, a: u32, b: u32, imm: u8, mxcsr: u32) -> (u32, u32) {
    let (x, y) = (f32::from_bits(a), f32::from_bits(b));
    match op {
        0x52 | 0x53 => return (estimate(op, b), 0),
        0x54 => return (a & b, 0),
        0x55 => return (!a & b, 0),
        0x56 => return (a | b, 0),
        0x57 => return (a ^ b, 0),
        _ => (),
    }
    let mut flags = denormal(b) | if op == 0x51 { 0 } else { denormal(a) };
    let unordered = x.is_nan() || y.is_nan();
    if matches!(op, 0x5d | 0x5f) {
        // MIN/MAX select the source on ties and unordered comparisons.
        let choose_a = if op == 0x5d { x < y } else { x > y };
        return (
            if choose_a { a } else { b },
            if unordered { 1 } else { flags },
        );
    }
    if op == 0xc2 {
        let result = match imm & 3 {
            0 => x == y,
            1 => x < y,
            2 => x <= y,
            _ => unordered,
        };
        if unordered {
            flags = u32::from(signaling(a) || signaling(b) || matches!(imm & 3, 1 | 2));
        }
        return (if result ^ (imm & 4 != 0) { u32::MAX } else { 0 }, flags);
    }
    if (x.is_nan() && op != 0x51) || y.is_nan() {
        let nan = if x.is_nan() && op != 0x51 { a } else { b };
        return (
            nan | 0x400000,
            u32::from((op != 0x51 && signaling(a)) || signaling(b)),
        );
    }
    // A wider integer intermediate avoids changing the host rounding mode.
    let cw = 0x37f | ((mxcsr >> 3) as u16 & 0xc00);
    let rhs = Extended::from_f64(f64::from(y));
    let (value, arith) = if op == 0x51 {
        rhs.sqrt(cw)
    } else {
        let ext = match op {
            0x58 => 0,
            0x59 => 1,
            0x5c => 4,
            _ => 6,
        };
        Extended::from_f64(f64::from(x)).arithmetic(ext, rhs, cw)
    };
    let (bits, store) = value.narrow(true, cw);
    let mut result = bits as u32;
    flags |= u32::from((arith | store) & 0x3f);
    if flags & 5 != 0 {
        flags &= !2;
    }
    if mxcsr & 0x8000 != 0 && f32::from_bits(result).is_subnormal() {
        result &= 0x80000000;
        flags |= 0x30;
    }
    (result, flags)
}

fn convert_integer(bits: u32, mode: u32) -> (u32, u32) {
    let input = f64::from(f32::from_bits(bits));
    let value = rounded(input, mode);
    if !(f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&value) {
        return (0x80000000, 1);
    }
    (value as i32 as u32, if value == input { 0 } else { 32 })
}
impl super::NumericState {
    fn exceptions_sse(&mut self, flags: u32) -> GuestResult<()> {
        self.mxcsr |= flags;
        if flags & !(self.mxcsr >> 7) & 0x3f != 0 {
            return Err(Fault::Simd);
        }
        Ok(())
    }
}

fn aligned(va: u32) -> GuestResult<u32> {
    if va & 15 != 0 {
        Err(Fault::Protection(0))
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
                let va = addr.access(self, if reg <= 1 { 512 } else { 4 }, matches!(reg, 0 | 3))?;
                match reg {
                    0 => self.numeric.fxsave(bus, aligned(va)?)?,
                    1 => self.numeric.fxrstor(bus, aligned(va)?)?,
                    2 => {
                        let value = u32::from_le_bytes(read(bus, va)?);
                        if value & !0xffbf != 0 {
                            return Err(Fault::Protection(0));
                        }
                        self.numeric.mxcsr = value;
                    }
                    3 => bus.write_bytes(va, &self.numeric.mxcsr.to_le_bytes())?,
                    _ => return Err(bad),
                }
                return Ok(());
            }
            0x18 => {
                if !matches!(rm, Source::Mem(_)) || reg > 3 {
                    return Err(bad);
                }
                // PREFETCH hints never perform architecturally visible reads.
                return Ok(());
            }
            0x12 | 0x16 => {
                let pair = match rm {
                    Source::Reg(i) => {
                        let v = self.numeric.xmm[i as usize];
                        if op == 0x12 {
                            [v[2], v[3]]
                        } else {
                            [v[0], v[1]]
                        }
                    }
                    Source::Mem(addr) => {
                        let bits = u64::from_le_bytes(read(bus, addr.access(self, 8, false)?)?);
                        [bits as u32, (bits >> 32) as u32]
                    }
                    _ => return Err(bad),
                };
                let at = if op == 0x12 { 0 } else { 2 };
                self.numeric.xmm[reg][at..at + 2].copy_from_slice(&pair);
                return Ok(());
            }
            0x13 | 0x17 => {
                let Source::Mem(addr) = rm else {
                    return Err(bad);
                };
                let start = if op == 0x13 { 0 } else { 8 };
                return bus.write_bytes(
                    addr.access(self, 8, true)?,
                    &a.map(u32::to_le_bytes).as_flattened()[start..start + 8],
                );
            }
            0x11 | 0x29 | 0x2b => {
                if op == 0x2b && !matches!(rm, Source::Mem(_)) {
                    return Err(bad);
                }
                match rm {
                    Source::Reg(i) if scalar => self.numeric.xmm[i as usize][0] = a[0],
                    Source::Reg(i) => self.numeric.xmm[i as usize] = a,
                    Source::Mem(addr) => {
                        let va = addr.access(self, if scalar { 4 } else { 16 }, true)?;
                        if matches!(op, 0x29 | 0x2b) {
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
                let src = if scalar {
                    u64::from(rm.read(self, bus, Width::Dword)?)
                } else {
                    match rm {
                        Source::Reg(i) => self.numeric.slots[i as usize].significand,
                        Source::Mem(addr) => {
                            u64::from_le_bytes(read(bus, addr.access(self, 8, false)?)?)
                        }
                        _ => return Err(bad),
                    }
                };
                let mut result = a;
                let mut flags = 0;
                for (i, lane) in result
                    .iter_mut()
                    .enumerate()
                    .take(if scalar { 1 } else { 2 })
                {
                    let value = Extended::from_i64((src >> (32 * i)) as i32 as i64);
                    let (word, status) = value.narrow(true, ((mode & 3) << 10) as u16);
                    flags |= u32::from(status & 0x3f);
                    *lane = word as u32;
                }
                self.numeric.exceptions_sse(flags)?;
                if !scalar && matches!(rm, Source::Reg(_)) {
                    self.numeric.enter_mmx();
                }
                self.numeric.xmm[reg] = result;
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
                let size = if scalar || matches!(op, 0x2e | 0x2f) {
                    4
                } else if matches!(op, 0x2c | 0x2d) {
                    8
                } else {
                    16
                };
                let va = addr.access(self, size, false)?;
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
                let (lo, ls) = convert_integer(b[0], round);
                let (hi, hs) = if scalar {
                    (0, 0)
                } else {
                    convert_integer(b[1], round)
                };
                self.numeric.exceptions_sse(ls | hs)?;
                if scalar {
                    self.gpr[reg] = lo;
                } else {
                    self.numeric.enter_mmx();
                    self.numeric.slots[reg] = Extended::mmx(u64::from(lo) | (u64::from(hi) << 32));
                }
                return Ok(());
            }
            0x2e | 0x2f => {
                let result = f32::from_bits(a[0]).partial_cmp(&f32::from_bits(b[0]));
                let flags = if result.is_none() {
                    u32::from(op == 0x2f || signaling(a[0]) || signaling(b[0]))
                } else {
                    denormal(a[0]) | denormal(b[0])
                };
                self.numeric.exceptions_sse(flags)?;
                self.flags.float_compare(result);
                return Ok(());
            }
            0xc6 => std::array::from_fn(|i| {
                let source = if i < 2 { a } else { b };
                source[((imm >> (2 * i)) & 3) as usize]
            }),
            _ => {
                let mut out = a;
                let mut status = 0;
                for i in 0..if scalar { 1 } else { 4 } {
                    let (value, flags) = lane(op, a[i], b[i], imm, self.numeric.mxcsr);
                    status |= flags;
                    out[i] = value;
                }
                self.numeric.exceptions_sse(status)?;
                out
            }
        };
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn binary32_hardware_fingerprint() {
        // Scalar x86-64 EPYC 7763, one operation per fresh MXCSR setting.
        // Hash raw output and the six exception flags as little-endian u32s.
        let mut seed = 47u64;
        let mut next = || {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 32) as u32
        };
        let mut hash = 0xcbf29ce484222325u64;
        for ftz in [0, 0x8000] {
            for rc in 0..4 {
                let csr = 0x1f80 | ftz | (rc << 13);
                for k in 0..10000 {
                    let mut a = next();
                    let mut b = next();
                    if k % 4 == 0 {
                        a &= 0x807fffff;
                    }
                    if k % 5 == 0 {
                        b &= 0x807fffff;
                    }
                    if k % 13 == 0 {
                        b = 0;
                    }
                    if k % 17 == 0 {
                        a = 0x7f800000;
                    }
                    if k % 29 == 0 {
                        a = 0x7fc00000;
                    }
                    for op in [0x58, 0x59, 0x5c, 0x5e, 0x5d, 0x5f, 0x51] {
                        let (result, flags) = lane(op, a, b, 0, csr);
                        for byte in result
                            .to_le_bytes()
                            .into_iter()
                            .chain((flags & 63).to_le_bytes())
                        {
                            hash = (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3);
                        }
                    }
                }
            }
        }
        assert_eq!(hash, 0xa3fffb293c2ff70a);
    }
}
