//! Bit-level x87 classification, integer conversion and exponent operations.
use super::*;

impl Extended {
    /// FXAM condition bits C3 C2 C0 and C1 sign. An empty physical register
    /// retains its old sign bit.
    pub(in crate::numeric) fn examine(self, empty: bool) -> u16 {
        let class = if empty {
            0x4100
        } else if self.unsupported() {
            0
        } else if self.is_nan() {
            0x0100
        } else if self.infinite() {
            0x0500
        } else if self.is_zero() {
            0x4000
        } else if self.exponent() == 0 {
            0x4400
        } else {
            0x0400
        };
        class | self.sign() >> 6
    }

    pub(in crate::numeric) fn comparison_flags(self, b: Self, quiet: bool) -> u16 {
        if let Some((_, flags)) = self.exceptional(b) {
            return if quiet { flags } else { INVALID };
        }
        self.denormal_flag() | b.denormal_flag()
    }

    pub(in crate::numeric) fn to_integer(self, bits: u32, cw: u16) -> (i64, u16) {
        let min = i64::MIN >> (64 - bits);
        let (n, flags) = self.integral(cw);
        let v = n.integer(bits, 3);
        if v == min && n.compare(Self::from_i64(min)) != Some(Ordering::Equal) {
            (min, INVALID)
        } else {
            (v, flags & (INEXACT | ROUND_UP))
        }
    }
    pub(in crate::numeric) fn from_bcd(data: [u8; 10]) -> Self {
        let mut value = 0i64;
        for &pair in data[..9].iter().rev() {
            value = value * 100 + i64::from(pair >> 4) * 10 + i64::from(pair & 15);
        }
        let mut x = Self::from_i64(value);
        x.sign_exp |= u16::from(data[9] & 0x80) << 8;
        x
    }
    pub(in crate::numeric) fn bcd(self, cw: u16) -> ([u8; 10], u16) {
        let (n, flags) = self.to_integer(64, cw);
        let mut mag = n.unsigned_abs();
        if mag >= 1_000_000_000_000_000_000 {
            return ([0, 0, 0, 0, 0, 0, 0, 0xc0, 0xff, 0xff], INVALID);
        }
        let mut data = [0; 10];
        for pair in &mut data[..9] {
            *pair = (mag % 10) as u8 | ((mag / 10 % 10) as u8) << 4;
            mag /= 100;
        }
        data[9] = (self.sign() >> 8) as u8;
        (data, flags)
    }

    pub(in crate::numeric) fn extract(self) -> (Self, Self, u16) {
        if let Some((v, flags)) = self.exceptional(self) {
            return (v, v, flags);
        }
        if self.is_zero() {
            return (self, Self::infinity(SIGN), DIV_ZERO);
        }
        if self.infinite() {
            return (self, Self::infinity(0), 0);
        }
        let (e, m) = self.normalized_parts();
        (
            Self {
                sign_exp: self.sign() | BIAS as u16,
                significand: m,
            },
            Self::from_i64(e.into()),
            self.denormal_flag(),
        )
    }
    pub(in crate::numeric) fn scale(self, b: Self, cw: u16) -> Result80 {
        if let Some(result) = self.exceptional(b) {
            return result;
        }
        let flags = self.denormal_flag() | b.denormal_flag();
        if b.infinite() {
            return match (b.sign(), self.is_zero(), self.infinite()) {
                (0, true, _) | (SIGN, _, true) => (INDEFINITE, INVALID),
                (0, _, _) => (Self::infinity(self.sign()), flags),
                _ => (Self::zero(self.sign()), flags),
            };
        }
        if self.is_zero() || self.infinite() {
            return (self, flags);
        }
        let (e, m) = self.normalized_parts();
        let n = if b.exponent() >= BIAS as u16 + 16 {
            if b.sign() == 0 { 65536 } else { -65536 }
        } else {
            b.integer(32, 3) as i32
        };
        let (v, f) = pack(self.sign(), e + n, u128::from(m) << 63, cw | 0x300);
        (v, f | flags)
    }
    /// Return the exact partial remainder, exception flags and quotient bits.
    /// With a gap >=64, eliminate between 32 and 63 bits and request a retry.
    pub(in crate::numeric) fn remainder(self, b: Self, nearest: bool) -> (Self, u16, u16) {
        if let Some((v, f)) = self.exceptional(b) {
            return (v, f, 0);
        }
        if b.is_zero() || self.infinite() {
            return (INDEFINITE, INVALID, 0);
        }
        let flags = self.denormal_flag() | b.denormal_flag();
        let (e, m) = self.normalized_parts();
        let (f, n) = b.normalized_parts();
        let gap = e - f;
        if b.infinite() || self.is_zero() || gap < -1 {
            return (self, flags, 0);
        }
        let partial = gap >= 64;
        let shift = if partial { 32 + (gap & 31) } else { gap.max(0) };
        let dividend = u128::from(m) << shift;
        let divisor = u128::from(n) << u32::from(gap < 0);
        let mut q = dividend / divisor;
        let mut r = dividend % divisor;
        let mut sign = self.sign();
        if nearest && !partial && (r * 2 > divisor || (r * 2 == divisor && q & 1 != 0)) {
            q += 1;
            r = divisor - r;
            sign ^= SIGN;
        }
        let value = pack(sign, e - shift, r << 63, 0x37f).0;
        let q = q as u16;
        let cc = if partial {
            0x0400
        } else {
            ((q & 4) << 6) | ((q & 2) << 13) | ((q & 1) << 9)
        };
        (value, flags, cc)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hardware_remainder_and_scale_fingerprint() {
        // Raw ten-byte results from an AMD EPYC 7763 x87 in extended mode.
        // Restrict FPREM to completed reductions since partial steps may differ.
        let mut seed = 8u64;
        let mut next = || {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            seed
        };
        let mut hash = 0xcbf29ce484222325u64;
        let mut absorb = |v: Extended| {
            for c in v.bytes() {
                hash = (hash ^ u64::from(c)).wrapping_mul(0x100000001b3);
            }
        };
        for _ in 0..20000 {
            let a = Extended {
                sign_exp: (next() as u16 & SIGN) | (16383 + (next() % 125) as u16 - 62),
                significand: next() | INT,
            };
            let b = Extended {
                sign_exp: (next() as u16 & SIGN) | (16383 + (next() % 32) as u16 - 16),
                significand: next() | INT,
            };
            if i32::from(a.exponent()) - i32::from(b.exponent()) < 64 {
                absorb(a.remainder(b, false).0);
                absorb(a.remainder(b, true).0);
            }
            absorb(a.scale(b, 0x37f).0);
        }
        assert_eq!(hash, 0x1f0431f4d2f7c977);
    }
}
