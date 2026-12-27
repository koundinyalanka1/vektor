//! DSP56300 Family Manual tables 12-13, 12-15 and 12-16.
//! Capture both sources before ALU writeback. A long move shares one
//! effective address. An XY move updates opposite address register banks.
use super::*;

impl Dsp {
    pub(super) fn address(&mut self, effective: bool, code: u32) -> GuestResult<u32> {
        if !effective {
            return Ok(code);
        }
        if code == 0x30 {
            return self.fetch();
        }
        let r = (code & 7) as usize;
        let base = self.core.r[r];
        let n = self.core.n[r];
        let (addr, post) = match code >> 3 {
            0 => (base, base.wrapping_sub(n)),
            1 => (base, base + n),
            2 => (base, base.wrapping_sub(1)),
            3 => (base, base + 1),
            4 => (base, base),
            5 => (base + n, base),
            7 => (base.wrapping_sub(1), base.wrapping_sub(1)),
            _ => return Err(Fault::Unsupported("DSP effective address")),
        };
        self.core.r[r] = post & MASK;
        Ok(addr & MASK)
    }
    pub(super) fn parallel(
        &mut self,
        op: u32,
        mix: &Option<&mut MixBuffer>,
    ) -> GuestResult<[Transfer; 2]> {
        let field = op >> 8;
        if field & 0x8000 != 0 {
            return self.xy(field, mix);
        }
        if field & 0xf400 == 0x4000 {
            return self.long(field, mix);
        }
        if field & 0xf000 == 0x1000 {
            return self.memory_and_register(field, mix);
        }
        if field & 0xfe40 == 0x0800 {
            // Store the previous accumulator and replace it with X0 or Y0.
            let y = field & 0x80 != 0;
            let acc = 14 + ((field >> 8) & 1) as usize;
            let addr = self.address(true, field & 63)?;
            return Ok([
                Transfer::Store(y, addr, self.get(acc)?),
                Transfer::Register(acc, self.get(if y { 6 } else { 4 })?),
            ]);
        }
        Ok([self.transfer(op, mix)?, Transfer::None])
    }
    // X:R and R:Y pack the same two operations in different bit fields.
    fn memory_and_register(
        &mut self,
        field: u32,
        mix: &Option<&mut MixBuffer>,
    ) -> GuestResult<[Transfer; 2]> {
        let y = field & 64 != 0;
        let (mem_reg, src, dst) = if y {
            (
                [6, 7, 14, 15][(field >> 8 & 3) as usize],
                14 + (field >> 11 & 1),
                4 + (field >> 10 & 1),
            )
        } else {
            (
                [4, 5, 14, 15][(field >> 10 & 3) as usize],
                14 + (field >> 9 & 1),
                6 + (field >> 8 & 1),
            )
        };
        let reg = Transfer::Register(dst as usize, self.get(src as usize)?);
        let read = field & 128 != 0;
        let memory = if read && field & 63 == 0x34 {
            Transfer::Register(mem_reg, self.fetch()?)
        } else {
            let addr = self.address(true, field & 63)?;
            if read {
                Transfer::Register(mem_reg, self.load(y, addr, mix)?)
            } else {
                Transfer::Store(y, addr, self.get(mem_reg)?)
            }
        };
        Ok([memory, reg])
    }

    fn xy(&mut self, field: u32, mix: &Option<&mut MixBuffer>) -> GuestResult<[Transfer; 2]> {
        let xreg = [4, 5, 14, 15][(field >> 10 & 3) as usize];
        let yreg = [6, 7, 14, 15][(field >> 8 & 3) as usize];
        let xread = field & 0x80 != 0;
        let yread = field & 0x4000 != 0;
        if xread && yread && xreg == yreg {
            return Err(Fault::Unsupported("DSP duplicate XY destination"));
        }
        let xr = field & 7;
        let yr = ((xr ^ 4) & 4) | (field >> 5 & 3);
        // Short mode 00 encodes (Rn), mapped to the ordinary MMM=100.
        let modes = [4, 1, 2, 3];
        let x = self.address(true, (modes[(field >> 3 & 3) as usize] << 3) | xr)?;
        let y = self.address(true, (modes[(field >> 12 & 3) as usize] << 3) | yr)?;
        let access = |space, reg, addr, read| -> GuestResult<Transfer> {
            if read {
                Ok(Transfer::Register(reg, self.load(space, addr, mix)?))
            } else {
                Ok(Transfer::Store(space, addr, self.get(reg)?))
            }
        };
        Ok([
            access(false, xreg, x, xread)?,
            access(true, yreg, y, yread)?,
        ])
    }
    fn long(&mut self, field: u32, mix: &Option<&mut MixBuffer>) -> GuestResult<[Transfer; 2]> {
        let addr = self.address(field & 64 != 0, field & 63)?;
        let pair = ((field >> 9 & 4) | (field >> 8 & 3)) as usize;
        let index = pair & 1;
        let (hi, lo) = [
            (12, 8),
            (13, 9),
            (5, 4),
            (7, 6),
            (14, 8),
            (15, 9),
            (14, 15),
            (15, 14),
        ][pair];
        if field & 0x80 != 0 {
            let x = self.load(false, addr, mix)?;
            let y = self.load(true, addr, mix)?;
            if matches!(pair, 4 | 5) {
                // A or B sign-extends the high word through the extension
                // byte. Loading A10 or B10 instead preserves that byte.
                return Ok([
                    Transfer::Accumulator(index, fractional(x) | i64::from(y)),
                    Transfer::None,
                ]);
            }
            return Ok([Transfer::Register(hi, x), Transfer::Register(lo, y)]);
        }
        let (x, y) = if matches!(pair, 4 | 5) {
            let full = self.core.acc[index].clamp(-(1i64 << 47), (1i64 << 47) - 1);
            ((full >> 24) as u32 & MASK, full as u32 & MASK)
        } else {
            (self.get(hi)?, self.get(lo)?)
        };
        Ok([
            Transfer::Store(false, addr, x),
            Transfer::Store(true, addr, y),
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn machine(words: &[u32]) -> Dsp {
        let mut d = Dsp::new(true);
        d.p[..words.len()].copy_from_slice(words);
        d.write(0xfffc, 3).unwrap();
        d
    }
    fn execute(d: &mut Dsp) {
        d.process(None, &mut dma::Bus::new(&[])).unwrap();
    }

    #[test]
    fn register_and_memory_moves_sample_the_old_accumulator() {
        let mut d = machine(&[
            0x2e4000, 0x2f2000, // A = 0.5, B = 0.25
            0x11b436, 0x765432, // NEG A  #$765432,X0  A,Y1
            0x1cf400, 0xfedcba, // B,X1  #$fedcba,Y0
            0x081800, // A,X:(R0)+  X0,A
            0x099800, // Y0,B  B,Y:(R0)+
            0x87,
        ]);
        execute(&mut d);
        assert_eq!(d.core.data, [0x765432, 0x200000, 0xfedcba, 0x400000]);
        assert_eq!(d.core.acc, [fractional(0x765432), fractional(0xfedcba)]);
        assert_eq!([d.x[0], d.y[1]], [0xc00000, 0x200000]);
        assert_eq!(d.core.r[0], 2);
    }

    #[test]
    fn dot_product_uses_both_old_operands_before_postincrement() {
        let mut d = machine(&[
            0xf09800, // X:(R0)+,X0  Y:(R4)+,Y0
            0x0603a0, // REP #3
            0xf098d2, // MAC Y0,X0,A  X:(R0)+,X0  Y:(R4)+,Y0
            0x2000d2, // MAC Y0,X0,A
            0x560a00, // A,X:10
            0x87,
        ]);
        d.x[..4].copy_from_slice(&[0x400000, 0xc00000, 0x200000, 0x400000]);
        d.y[..4].copy_from_slice(&[0x200000, 0x400000, 0x400000, 0x600000]);
        execute(&mut d);
        // 1/8 - 1/4 + 1/8 + 3/8.
        assert_eq!(d.x[10], 0x300000);
        assert_eq!(d.core.r, [4, 0, 0, 0, 4, 0, 0, 0]);
        assert_eq!(d.core.data, [0x400000, 0, 0x600000, 0]);
    }
    #[test]
    fn opposite_banks_preserve_sources_on_mixed_store_and_load() {
        let mut d = machine(&[
            0x9dad00, // X:(R5)+N5,B  Y1,Y:(R1)+N1
            0x87,
        ]);
        d.core.r[5] = 8;
        d.core.r[1] = 3;
        d.core.n[5] = 0xfffffe;
        d.core.n[1] = 4;
        d.x[8] = 0x800001;
        d.core.data[3] = 0x123456;
        execute(&mut d);
        assert_eq!(d.core.acc[1], fractional(0x800001));
        assert_eq!(d.y[3], 0x123456);
        assert_eq!([d.core.r[5], d.core.r[1]], [6, 7]);
    }
    #[test]
    fn long_moves_use_one_address_and_distinguish_limited_and_raw_accumulators() {
        let mut d = machine(&[
            0x48d800, // L:(R0)+,A
            0x480300, // A,L:3
            0x408400, // L:4,A10
            0x400500, // A10,L:5
            0x480600, // A,L:6
            0x87,
        ]);
        d.x[0] = 0xffffff;
        d.y[0] = 0x123456;
        d.x[4] = 0x456789;
        d.y[4] = 0xabcdef;
        execute(&mut d);
        assert_eq!(d.core.r[0], 1);
        assert_eq!([d.x[3], d.y[3]], [0xffffff, 0x123456]);
        assert_eq!([d.x[5], d.y[5]], [0x456789, 0xabcdef]);
        assert_eq!([d.x[6], d.y[6]], [0x800000, 0]);
        assert_eq!(d.core.acc[0] >> 48, -1);
    }
    #[test]
    fn long_xy_and_accumulator_pairs_roundtrip_in_high_low_order() {
        let mut d = machine(&[
            0x428000, 0x438100, // L:0,X and L:1,Y
            0x4a8200, 0x4b0300, // L:2,AB then BA,L:3
            0x87,
        ]);
        d.x[..3].copy_from_slice(&[1, 2, 0x800000]);
        d.y[..3].copy_from_slice(&[4, 5, 0x400000]);
        execute(&mut d);
        assert_eq!(d.core.data, [4, 1, 5, 2]);
        assert_eq!(d.core.acc, [fractional(0x800000), fractional(0x400000)]);
        assert_eq!([d.x[3], d.y[3]], [0x400000, 0x800000]);
    }
}
