//! Integer reference arithmetic for the x87 extended format. Finite
//! intermediates put the implicit radix point after bit 126. Bit 127
//! holds an addition carry. Any discarded nonzero tail sets bit zero.
mod special;
mod transcendental;
use super::Extended;
use std::cmp::Ordering;

const BIAS: i32 = 16383;
const INT: u64 = 1 << 63;
const QUIET: u64 = 1 << 62;
const SIGN: u16 = 0x8000;
const INVALID: u16 = 1;
const DENORMAL: u16 = 2;
const DIV_ZERO: u16 = 4;
const OVERFLOW: u16 = 8;
const UNDERFLOW: u16 = 16;
const INEXACT: u16 = 32;
const ROUND_UP: u16 = 1 << 9;
pub(super) const INDEFINITE: Extended = Extended {
    sign_exp: 0xffff,
    significand: INT | QUIET,
};

type Result80 = (Extended, u16);

fn sticky(x: u128, n: u32) -> u128 {
    match n {
        0 => x,
        1..128 => (x >> n) | u128::from(x << (128 - n) != 0),
        _ => u128::from(x != 0),
    }
}
fn precision(cw: u16) -> u32 {
    match cw >> 8 & 3 {
        0 => 24,
        2 => 53,
        _ => 64,
    }
}
fn away(sign: u16, cw: u16) -> bool {
    matches!((sign, cw >> 10 & 3), (SIGN, 1) | (0, 2))
}
/// Return the retained integer, precision flag and magnitude increment.
fn round(bits: u128, cut: u32, sign: u16, cw: u16) -> (u128, u16) {
    let n = bits.checked_shr(cut).unwrap_or(0);
    let remainder = bits - n.checked_shl(cut).unwrap_or(0);
    if remainder == 0 {
        return (n, 0);
    }
    let inc = if cw & 0xc00 == 0 {
        (1u128)
            .checked_shl(cut - 1)
            .is_some_and(|half| remainder > half || remainder == half && n & 1 != 0)
    } else {
        away(sign, cw)
    };
    (
        n + u128::from(inc),
        INEXACT | if inc { ROUND_UP } else { 0 },
    )
}
fn pack(sign: u16, mut exponent: i32, mut value: u128, cw: u16) -> Result80 {
    if value == 0 {
        return (Extended::zero(sign), 0);
    }
    let shift = 127 - value.leading_zeros() as i32 - 126;
    exponent += shift;
    if shift > 0 {
        value = sticky(value, 1);
    } else {
        value <<= -shift;
    }
    let p = precision(cw);
    let tiny = (1 - BIAS - exponent).max(0) as u32;
    // With an unmasked range exception the x87 delivers a normalized
    // register result, rounded at the requested precision and scaled by
    // 2^24576 in the opposite direction. Even an exact tiny value traps.
    if (tiny != 0 && cw & UNDERFLOW == 0) || (exponent >= BIAS && cw & OVERFLOW == 0) {
        let (mut mantissa, flags) = round(value, 127 - p, sign, cw);
        let mut e = exponent;
        if mantissa == 1u128 << p {
            mantissa >>= 1;
            e += 1;
        }
        let fault = if e > BIAS {
            OVERFLOW
        } else if e < 1 - BIAS {
            UNDERFLOW
        } else {
            0
        };
        if fault != 0 {
            let shift = if fault == OVERFLOW { -24576 } else { 24576 };
            let scaled = e + shift + BIAS;
            if (1..0x7fff).contains(&scaled) {
                return (
                    Extended {
                        sign_exp: sign | scaled as u16,
                        significand: (mantissa << (64 - p)) as u64,
                    },
                    fault | flags,
                );
            }
        }
    }
    let (n, mut status) = round(value, 127 - p + tiny, sign, cw);
    let mut sig = n << (64 - p);
    exponent = exponent.max(1 - BIAS);
    if sig >= 1 << 64 {
        sig >>= 1;
        exponent += 1;
    }
    if exponent > BIAS {
        let to_inf = cw & 0xc00 == 0 || away(sign, cw);
        return if to_inf {
            (Extended::infinity(sign), OVERFLOW | INEXACT | ROUND_UP)
        } else {
            (
                Extended {
                    sign_exp: sign | 0x7ffe,
                    significand: u64::MAX << (64 - p),
                },
                OVERFLOW | INEXACT,
            )
        };
    }
    // Detect tininess after precision rounding with an unbounded exponent,
    // before the loss of an additional bit in the subnormal interval.
    if tiny != 0
        && status & INEXACT != 0
        && (tiny > 1 || round(value, 127 - p, sign, cw).0 < (1u128 << p))
    {
        status |= UNDERFLOW;
    }
    let exp = if sig < INT as u128 {
        0
    } else {
        (exponent + BIAS) as u16
    };
    (
        Extended {
            sign_exp: sign | exp,
            significand: sig as u64,
        },
        status,
    )
}
/// Division and square root expose one extra bit plus a sticky remainder.
fn tail(half: Ordering, nonzero: bool) -> u128 {
    if !nonzero {
        0
    } else {
        match half {
            Ordering::Less => 1,
            Ordering::Equal => 1 << 62,
            Ordering::Greater => (1 << 62) | 1,
        }
    }
}
impl Extended {
    fn sign(self) -> u16 {
        self.sign_exp & SIGN
    }
    fn exponent(self) -> u16 {
        self.sign_exp & 0x7fff
    }
    fn zero(sign: u16) -> Self {
        Self {
            sign_exp: sign,
            significand: 0,
        }
    }
    fn infinity(sign: u16) -> Self {
        Self {
            sign_exp: sign | 0x7fff,
            significand: INT,
        }
    }
    fn unsupported(self) -> bool {
        self.exponent() != 0 && self.significand & INT == 0
    }
    fn is_nan(self) -> bool {
        self.exponent() == 0x7fff && self.significand != INT
    }
    fn is_zero(self) -> bool {
        self.exponent() == 0 && self.significand == 0
    }
    fn infinite(self) -> bool {
        self.exponent() == 0x7fff && self.significand == INT
    }
    fn denormal_flag(self) -> u16 {
        if self.exponent() == 0 && self.significand != 0 {
            DENORMAL
        } else {
            0
        }
    }
    fn normalized_parts(self) -> (i32, u64) {
        let n = self.significand.leading_zeros();
        (
            i32::from(self.exponent().max(1)) - BIAS - n as i32,
            self.significand.checked_shl(n).unwrap_or(0),
        )
    }
    fn exceptional(self, rhs: Self) -> Option<Result80> {
        if self.unsupported() || rhs.unsupported() {
            return Some((INDEFINITE, INVALID));
        }
        if !self.is_nan() && !rhs.is_nan() {
            return None;
        }
        let signaling = |v: Self| v.is_nan() && v.significand & QUIET == 0;
        let mut result = if !self.is_nan()
            || rhs.is_nan()
                && (rhs.significand > self.significand
                    || rhs.significand == self.significand && rhs.sign() < self.sign())
        {
            rhs
        } else {
            self
        };
        result.significand |= QUIET;
        Some((
            result,
            if signaling(self) || signaling(rhs) {
                INVALID
            } else {
                0
            },
        ))
    }
    pub(super) fn compare(self, rhs: Self) -> Option<Ordering> {
        if self.exceptional(rhs).is_some() {
            return None;
        }
        if self.is_zero() && rhs.is_zero() {
            return Some(Ordering::Equal);
        }
        if self.sign() != rhs.sign() {
            return Some(rhs.sign().cmp(&self.sign()));
        }
        let order = self.normalized_parts().cmp(&rhs.normalized_parts());
        Some(if self.sign() == 0 {
            order
        } else {
            order.reverse()
        })
    }

    pub(super) fn arithmetic(self, ext: u8, rhs: Self, cw: u16) -> Result80 {
        if let Some(result) = self.exceptional(rhs) {
            return result;
        }
        let (a, mut b) = if matches!(ext, 5 | 7) {
            (rhs, self)
        } else {
            (self, rhs)
        };
        let sign = a.sign() ^ b.sign();
        let denorm = a.denormal_flag() | b.denormal_flag();
        let ((ea, ma), (eb, mb)) = (a.normalized_parts(), b.normalized_parts());
        let mut result = match ext {
            0 | 4 | 5 => {
                if ext != 0 {
                    b.sign_exp ^= SIGN;
                }
                let zero = if a.sign() == b.sign() {
                    a.sign()
                } else if cw & 0xc00 == 0x400 {
                    SIGN
                } else {
                    0
                };
                if a.infinite() && b.infinite() && a.sign() != b.sign() {
                    return (INDEFINITE, INVALID);
                }
                if a.infinite() || b.infinite() {
                    return (if a.infinite() { a } else { b }, denorm);
                }
                let (x, y, ex, ey, sign) = if (ea, ma) >= (eb, mb) {
                    (ma, mb, ea, eb, a.sign())
                } else {
                    (mb, ma, eb, ea, b.sign())
                };
                let left = u128::from(x) << 63;
                let right = sticky(u128::from(y) << 63, (ex - ey) as u32);
                let sum = if a.sign() == b.sign() {
                    left + right
                } else {
                    left - right
                };
                pack(if sum == 0 { zero } else { sign }, ex, sum, cw)
            }
            1 => {
                if a.infinite() || b.infinite() {
                    return if a.is_zero() || b.is_zero() {
                        (INDEFINITE, INVALID)
                    } else {
                        (Self::infinity(sign), denorm)
                    };
                }
                pack(sign, ea + eb, u128::from(ma) * u128::from(mb), cw)
            }
            _ => {
                if a.infinite() && b.infinite() || a.is_zero() && b.is_zero() {
                    return (INDEFINITE, INVALID);
                }
                if a.infinite() {
                    return (Self::infinity(sign), denorm);
                }
                if b.is_zero() {
                    return (Self::infinity(sign), DIV_ZERO);
                }
                if b.infinite() || a.is_zero() {
                    (Self::zero(sign), 0)
                } else {
                    let less = i32::from(ma < mb);
                    let numerator = u128::from(ma) << (63 + less);
                    let divisor = u128::from(mb);
                    let frac = numerator % divisor;
                    pack(
                        sign,
                        ea - eb - less,
                        (numerator / divisor) << 63 | tail((2 * frac).cmp(&divisor), frac != 0),
                        cw,
                    )
                }
            }
        };
        result.1 |= a.denormal_flag() | b.denormal_flag();
        result
    }
    pub(super) fn sqrt(self, cw: u16) -> Result80 {
        if let Some(result) = self.exceptional(self) {
            return result;
        }
        if self.is_zero() {
            return (self, 0);
        }
        if self.sign() != 0 {
            return (INDEFINITE, INVALID);
        }
        if self.infinite() {
            return (self, 0);
        }
        let (exp, m) = self.normalized_parts();
        let radicand = u128::from(m) << (63 + (exp & 1));
        let root = radicand.isqrt();
        let rem = radicand - root * root;
        // sqrt(N) > r+1/2 iff N-r*r > r for integers N,r.
        let round = if rem > root {
            Ordering::Greater
        } else {
            Ordering::Less
        };
        let (x, flags) = pack(0, exp >> 1, (root << 63) | tail(round, rem != 0), cw);
        (x, flags | self.denormal_flag())
    }
    pub(super) fn integral(self, cw: u16) -> Result80 {
        if let Some(result) = self.exceptional(self) {
            return result;
        }
        let (exp, m) = self.normalized_parts();
        if self.is_zero() || exp >= 63 {
            return (self, 0);
        }
        let (whole, flags) = round(u128::from(m), (63 - exp) as u32, self.sign(), cw);
        let value = pack(self.sign(), 63, whole << 63, 0x37f).0;
        (value, flags | self.denormal_flag())
    }
}

impl Extended {
    pub(super) fn constant(i: u8, cw: u16) -> Self {
        let (sign_exp, low) = match i {
            0 => return Self::from_i64(1),
            1 => (0x4000, 0xd49a784bcd1b8afeu64),
            2 => (0x3fff, 0xb8aa3b295c17f0bb),
            3 => (0x4000, 0xc90fdaa22168c234),
            4 => (0x3ffd, 0x9a209a84fbcff798),
            5 => (0x3ffe, 0xb17217f7d1cf79ab),
            _ => return Self::zero(0),
        };
        let mode = cw >> 10 & 3;
        Self {
            sign_exp,
            significand: low + u64::from(mode == 2 || mode == 0 && i != 1),
        }
    }
    /// Store directly to binary32 or binary64, without a second rounding
    /// through the host float type. Register precision control does not
    /// constrain an explicit memory destination.
    pub(super) fn narrow(self, single: bool, cw: u16) -> (u64, u16) {
        let (p, max, sign_bit) = if single {
            (24u32, 127, 31)
        } else {
            (53, 1023, 63)
        };
        let sign = u64::from(self.sign() != 0) << sign_bit;
        let infinity = ((2 * max + 1) as u64) << (p - 1);
        if let Some((nan, flags)) = self.exceptional(self) {
            let s = u64::from(nan.sign() != 0) << sign_bit;
            return (s | infinity | ((nan.significand & !INT) >> (64 - p)), flags);
        }
        if self.infinite() {
            return (sign | infinity, 0);
        }
        if self.is_zero() {
            return (sign, 0);
        }
        let (exp, m) = self.normalized_parts();
        let tiny = (1 - max - exp).max(0) as u32;
        let (sig, mut flags) = round(u128::from(m), 64 - p + tiny, self.sign(), cw);
        let magnitude = (((exp + max - 1).clamp(0, 2 * max) as u64) << (p - 1)) + sig as u64;
        if exp > max || magnitude >= infinity {
            if cw & OVERFLOW == 0 {
                return (0, OVERFLOW);
            }
            let up = cw & 0xc00 == 0 || away(self.sign(), cw);
            return (
                sign | if up { infinity } else { infinity - 1 },
                OVERFLOW | INEXACT | if up { ROUND_UP } else { 0 },
            );
        }
        if tiny != 0 && (tiny > 1 || round(u128::from(m), 64 - p, self.sign(), cw).0 < 1 << p) {
            if cw & UNDERFLOW == 0 {
                return (0, UNDERFLOW);
            }
            if flags & INEXACT != 0 {
                flags |= UNDERFLOW;
            }
        }
        (sign | magnitude, flags)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hardware_exponent_range_fingerprint() {
        // EPYC 7763. FNINIT, FLDCW, two extended loads, FMULP or
        // FDIVP, FNSTSW, FNCLEX and FSTP to an extended destination.
        let mut state = 0xabcu64;
        let mut next = || {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            state
        };
        let mut hash = 0xcbf29ce484222325u64;
        for pc in [0, 2, 3] {
            for rc in 0..4 {
                for mask in [8, 16, 32, 56] {
                    let cw = (0x7fu16 ^ mask) | (pc << 8) | (rc << 10);
                    for i in 0..2000 {
                        let exp = if i & 1 == 0 {
                            0x7ffe - (next() % 5) as u16
                        } else {
                            1 + (next() % 5) as u16
                        };
                        let a = Extended {
                            sign_exp: (next() as u16 & SIGN) | exp,
                            significand: next() | INT,
                        };
                        let b = Extended {
                            sign_exp: (next() as u16 & SIGN) | (0x3ff8 + (next() % 15) as u16),
                            significand: next() | INT,
                        };
                        for ext in [1, 6] {
                            let (r, s) = a.arithmetic(ext, b, cw);
                            for byte in r.bytes().into_iter().chain((s & 0x23f).to_le_bytes()) {
                                hash = (hash ^ byte as u64).wrapping_mul(0x100000001b3);
                            }
                        }
                    }
                }
            }
        }
        assert_eq!(hash, 0x21b816e49058f469);
    }
    #[test]
    fn hardware_arithmetic_fingerprint() {
        // x86-64 EPYC 7763, fresh FNINIT + FLDCW per operation. Store the
        // 10 result bytes followed by the little-endian masked status word.
        // The digest is independent of host FP instructions in CI.
        let mut seed = 47u64;
        let mut next = || {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            seed
        };
        let mut hash = 0xcbf29ce484222325u64;
        let mut count = 0;
        for pc in [0, 2, 3] {
            for rc in 0..4 {
                let cw = 0x7f | (pc << 8) | (rc << 10);
                for k in 0..10000 {
                    let mut a = Extended {
                        sign_exp: next() as u16,
                        significand: next() | INT,
                    };
                    let mut b = Extended {
                        sign_exp: next() as u16,
                        significand: next() | INT,
                    };
                    if k % 2 == 0 {
                        a.sign_exp = 0x3fff;
                        b.sign_exp = (0x3fc0 + (next() % 128)) as u16;
                    }
                    if k % 7 == 0 {
                        a.sign_exp = 0;
                        a.significand >>= 1;
                    }
                    if k % 13 == 0 {
                        b.sign_exp = 0;
                        b.significand >>= 1;
                    }
                    if a.exponent() == 0x7fff || b.exponent() == 0x7fff {
                        continue;
                    }
                    for (r, flags) in [
                        a.arithmetic(0, b, cw),
                        a.arithmetic(4, b, cw),
                        a.arithmetic(1, b, cw),
                        a.arithmetic(6, b, cw),
                        a.sqrt(cw),
                        a.integral(cw),
                    ] {
                        for byte in r.bytes().into_iter().chain((flags & 0x23f).to_le_bytes()) {
                            hash = (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3);
                        }
                        count += 1;
                    }
                }
            }
        }
        assert_eq!(count, 719988);
        assert_eq!(hash, 0x5a89bd2a52cabe59);
    }
    #[test]
    fn explicit_stores_do_not_double_round() {
        // Just above a binary32 midpoint. Narrowing through f64 loses the
        // deciding bit, leaving a tie that rounds down.
        let x = Extended {
            sign_exp: 0x3fff,
            significand: INT + (1 << 39) + 1,
        };
        assert_eq!(x.to_f64() as f32, 1.);
        assert_eq!(x.narrow(true, 0x37f), (0x3f800001, INEXACT | ROUND_UP));
        assert_eq!(x.narrow(true, 0xf7f), (0x3f800000, INEXACT));
        let y = Extended {
            sign_exp: 0x3fff - 1075,
            significand: INT,
        };
        assert_eq!(y.narrow(false, 0x37f), (0, UNDERFLOW | INEXACT));
        assert_eq!(y.narrow(false, 0xb7f), (1, UNDERFLOW | INEXACT | ROUND_UP));
    }
    #[test]
    fn infinite_denormal_and_nan_classification() {
        let infinity = Extended::infinity(0);
        let d = Extended {
            sign_exp: 0,
            significand: 1,
        };
        assert_eq!(infinity.arithmetic(0, d, 0x37f).1, DENORMAL);
        assert_eq!(d.arithmetic(6, Extended::default(), 0x37f).1, DIV_ZERO);
        assert_eq!(infinity.arithmetic(4, infinity, 0x37f).1, INVALID);
        let snan = Extended {
            sign_exp: 0xffff,
            significand: INT + 1,
        };
        let (nan, flags) = snan.arithmetic(
            1,
            Extended {
                sign_exp: 0x7fff,
                ..snan
            },
            0x37f,
        );
        assert_eq!(
            (nan.sign_exp, nan.significand, flags),
            (0x7fff, INT | QUIET | 1, INVALID)
        );
    }
}
