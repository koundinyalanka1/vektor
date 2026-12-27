//! Raw 80-bit x87 storage. Register moves retain all 64 significand bits.
//! Fast arithmetic narrows operands to binary64 at the operation boundary.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Extended {
    pub significand: u64,
    pub sign_exp: u16,
}

vektor_common::state_fields!(Extended {
    significand,
    sign_exp
});

const INTEGER: u64 = 1 << 63;
const BIAS: i32 = 16383;
impl Extended {
    pub fn mmx(bits: u64) -> Self {
        Self {
            significand: bits,
            sign_exp: 0xffff,
        }
    }
    pub fn from_bytes(bytes: [u8; 10]) -> Self {
        let mut significand = [0; 8];
        significand.copy_from_slice(&bytes[..8]);
        Self {
            significand: u64::from_le_bytes(significand),
            sign_exp: u16::from_le_bytes([bytes[8], bytes[9]]),
        }
    }
    pub fn bytes(self) -> [u8; 10] {
        let mut bytes = [0; 10];
        bytes[..8].copy_from_slice(&self.significand.to_le_bytes());
        bytes[8..].copy_from_slice(&self.sign_exp.to_le_bytes());
        bytes
    }
    fn normalized(sign: u16, mut mantissa: u64, mut exponent: i32) -> Self {
        if mantissa == 0 {
            return Self {
                significand: 0,
                sign_exp: sign,
            };
        }
        let shift = mantissa.leading_zeros();
        mantissa <<= shift;
        exponent -= shift as i32;
        Self {
            significand: mantissa,
            sign_exp: sign | (exponent + BIAS) as u16,
        }
    }
    pub fn from_i64(value: i64) -> Self {
        Self::normalized(if value < 0 { 0x8000 } else { 0 }, value.unsigned_abs(), 63)
    }
    pub fn from_f64(value: f64) -> Self {
        Self::real(value.to_bits(), false).0
    }
    /// Decode before widening. Host casts can quiet a signaling NaN or
    /// normalize a subnormal before the x87 sees the original operand.
    pub fn real(bits: u64, single: bool) -> (Self, u16) {
        let (fraction, max_exp, bias) = if single {
            (23, 255, 127)
        } else {
            (52, 2047, 1023)
        };
        let sign = if single {
            (bits >> 16) as u16
        } else {
            (bits >> 48) as u16
        } & 0x8000;
        let exp = (bits >> fraction) as i32 & max_exp;
        let sig = (bits << (64 - fraction)) >> 1;
        match exp {
            0 => (
                Self::normalized(sign, sig, 1 - bias),
                if sig != 0 { 2 } else { 0 },
            ),
            n if n == max_exp => (
                Self {
                    significand: INTEGER | sig,
                    sign_exp: sign | 0x7fff,
                },
                u16::from(sig != 0 && sig & (1 << 62) == 0),
            ),
            _ => (
                Self {
                    significand: INTEGER | sig,
                    sign_exp: sign | (exp - bias + BIAS) as u16,
                },
                0,
            ),
        }
    }
    pub fn to_f64(self) -> f64 {
        let sign = ((self.sign_exp & 0x8000) as u64) << 48;
        let exp = i32::from(self.sign_exp & 0x7fff);
        let mantissa = self.significand;
        let bits = if exp == 0 {
            0 // Even the largest extended subnormal underflows in binary64.
        } else if mantissa & INTEGER == 0 {
            f64::NAN.to_bits() // unsupported unnormal
        } else if exp == 0x7fff {
            let fraction = mantissa & !INTEGER;
            f64::INFINITY.to_bits() | (fraction >> 11) | u64::from(fraction != 0 && fraction < 2048)
        } else {
            let biased = exp - BIAS + 1023;
            if biased >= 2047 {
                f64::INFINITY.to_bits()
            } else if biased <= 0 {
                round_shift(mantissa, 12 - biased)
            } else {
                // Adding the rounded explicit integer bit also propagates a carry.
                (((biased - 1) as u64) << 52) + round_shift(mantissa, 11)
            }
        };
        f64::from_bits(sign | bits)
    }
    pub fn integer(self, bits: u32, mode: u32) -> i64 {
        let min = i64::MIN >> (64 - bits);
        let exp = i32::from(self.sign_exp & 0x7fff);
        let shift = BIAS + 63 - exp.max(1);
        let negative = self.sign_exp & 0x8000 != 0;
        if shift < 0 || (exp != 0 && self.significand & INTEGER == 0) {
            return min;
        }
        let value = self.significand;
        let magnitude = if mode & 3 == 0 {
            round_shift(value, shift)
        } else {
            let whole = value.checked_shr(shift as u32).unwrap_or(0);
            let remainder = whole.checked_shl(shift as u32).unwrap_or(0) != value;
            let away = matches!((mode & 3, negative), (1, true) | (2, false));
            whole + u64::from(remainder && away)
        };
        if magnitude >= min.unsigned_abs() {
            min // also covers the valid most negative integer
        } else if negative {
            -(magnitude as i64)
        } else {
            magnitude as i64
        }
    }
}

fn round_shift(value: u64, shift: i32) -> u64 {
    match shift {
        0 => value,
        64 => u64::from(value > INTEGER),
        1..=63 => {
            let result = value >> shift;
            let tail = value << (64 - shift);
            result + u64::from(tail > INTEGER || (tail == INTEGER && result & 1 == 1))
        }
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn binary64_roundtrip_across_all_exponents_and_signs() {
        for sign_exp in 0u64..4096 {
            for fraction in [0, 1, 0x0008_1234_5678_9abc, (1 << 52) - 1] {
                let bits = (sign_exp << 52) | fraction;
                let value = Extended::from_f64(f64::from_bits(bits));
                assert_eq!(value.to_f64().to_bits(), bits);
                assert_eq!(Extended::from_bytes(value.bytes()).bytes(), value.bytes());
            }
        }
    }
    #[test]
    fn ties_and_carry_into_exponent() {
        let narrow = |mantissa| {
            Extended {
                significand: mantissa,
                sign_exp: 0x3fff,
            }
            .to_f64()
            .to_bits()
        };
        let one = 1f64.to_bits();
        assert_eq!(narrow(INTEGER + 1024), one);
        assert_eq!(narrow(INTEGER + 3072), one + 2);
        assert_eq!(narrow(u64::MAX), 2f64.to_bits());
        for x in [0, 1, -1, i64::MAX, i64::MIN, i64::MIN + 1] {
            assert_eq!(Extended::from_i64(x).integer(64, 0), x);
        }
    }
}
