//! Deterministic transcendental approximations built out of the integer
//! extended arithmetic primitives. No host math functions are involved.
//! Final rounding can differ from Pentium hardware.
use super::*;

const EXT: u16 = 0x037f;
const ONE: Extended = Extended {
    sign_exp: 0x3fff,
    significand: INT,
};
const TWO: Extended = Extended {
    sign_exp: 0x4000,
    significand: INT,
};

// Evaluate polynomials with 64-bit mantissas, independent of the precision
// selector used by the basic arithmetic instructions.
fn add(a: Extended, b: Extended) -> Extended {
    a.arithmetic(0, b, EXT).0
}
fn mul(a: Extended, b: Extended) -> Extended {
    a.arithmetic(1, b, EXT).0
}
fn sub(a: Extended, b: Extended) -> Extended {
    a.arithmetic(4, b, EXT).0
}
fn div(a: Extended, b: Extended) -> Extended {
    a.arithmetic(6, b, EXT).0
}
fn neg(mut a: Extended) -> Extended {
    a.sign_exp ^= SIGN;
    a
}
fn abs(mut a: Extended) -> Extended {
    a.sign_exp &= !SIGN;
    a
}

// For |x| <= 1/3 the tail after x^45 is smaller than 2^-78.
// Use alternating signs for atan and positive signs for atanh.
fn odd_series(x: Extended, hyperbolic: bool) -> Extended {
    let xx = mul(x, x);
    let step = if hyperbolic { xx } else { neg(xx) };
    let mut p = Extended::default();
    for i in (1..=22).rev() {
        p = add(div(ONE, Extended::from_i64(2 * i + 1)), mul(step, p));
    }
    mul(x, add(ONE, mul(step, p)))
}

// Intel-style argument reduction with the high 66 bits of pi/2. Values
// below 2^63 fit in a u128 scaled by 2^65, including every input bit lost
// by a conversion to binary64.
fn reduce(a: Extended) -> (u8, Extended) {
    const HALF_PI: u128 = 0x3_243f_6a88_85a3_08d3;
    let (e, m) = a.normalized_parts();
    if e < -1 {
        return (0, a);
    }
    let scaled = u128::from(m) << (e + 2);
    let q = scaled / HALF_PI;
    let r = scaled % HALF_PI;
    let up = r * 2 > HALF_PI;
    let distance = if up { HALF_PI - r } else { r };
    let x = pack(if up { SIGN } else { 0 }, -2, distance << 63, EXT).0;
    (((q + u128::from(up)) & 3) as u8, x)
}

impl Extended {
    // None signals C2=1. Do not push or modify ST(0) in this case.
    pub(in crate::numeric) fn sin_cos(self) -> Option<(Self, Self, u16)> {
        if let Some((x, f)) = self.exceptional(self) {
            return Some((x, x, f));
        }
        if self.infinite() {
            return Some((INDEFINITE, INDEFINITE, INVALID));
        }
        if self.exponent() >= BIAS as u16 + 63 {
            return None;
        }
        if self.is_zero() {
            return Some((self, ONE, 0));
        }
        let (q, x) = reduce(abs(self));
        let xx = mul(x, x);
        let mut s = ONE;
        let mut c = ONE;
        for k in (1..=12).rev() {
            s = sub(ONE, div(mul(xx, s), Self::from_i64(2 * k * (2 * k + 1))));
            c = sub(ONE, div(mul(xx, c), Self::from_i64(2 * k * (2 * k - 1))));
        }
        s = mul(x, s);
        let (s, c) = match q {
            0 => (s, c),
            1 => (c, neg(s)),
            2 => (neg(s), neg(c)),
            _ => (neg(c), s),
        };
        Some((
            if self.sign() != 0 { neg(s) } else { s },
            c,
            self.denormal_flag() | INEXACT,
        ))
    }

    // FPATAN uses ST(1) as the signed numerator, including +/-0 and infinity.
    pub(in crate::numeric) fn atan2(self, x: Self) -> Result80 {
        if let Some(r) = self.exceptional(x) {
            return r;
        }
        let pi = Self::constant(3, EXT);
        let half = div(pi, TWO);
        let y = abs(self);
        let d = abs(x);
        let mut angle = if y.is_zero() || (d.infinite() && !y.infinite()) {
            Self::zero(0)
        } else if d.is_zero() || (y.infinite() && !d.infinite()) {
            half
        } else if y.compare(d) == Some(Ordering::Equal) {
            div(half, TWO)
        } else {
            let invert = y.compare(d) == Some(Ordering::Greater);
            let t = if invert { div(d, y) } else { div(y, d) };
            let small = if t.exponent() < BIAS as u16 - 34 {
                t
            } else {
                // Twice halve the angle so the series argument is <=tan(pi/16).
                let halve = |v| div(v, add(ONE, add(ONE, mul(v, v)).sqrt(EXT).0));
                let a = odd_series(halve(halve(t)), false);
                mul(Self::from_i64(4), a)
            };
            if invert { sub(half, small) } else { small }
        };
        if x.sign() != 0 {
            angle = sub(pi, angle);
        }
        let flags =
            self.denormal_flag() | x.denormal_flag() | if angle.is_zero() { 0 } else { INEXACT };
        (if self.sign() != 0 { neg(angle) } else { angle }, flags)
    }
    pub(in crate::numeric) fn exp2_m1(self) -> Result80 {
        if let Some(r) = self.exceptional(self) {
            return r;
        }
        if self.is_zero() {
            return (self, 0);
        }
        if self.infinite() {
            return (if self.sign() == 0 { self } else { neg(ONE) }, 0);
        }
        // F2XM1 is only specified on [-1,1].
        match abs(self).compare(ONE) {
            Some(Ordering::Greater) => return (self, INEXACT),
            Some(Ordering::Equal) => {
                return (
                    if self.sign() == 0 {
                        ONE
                    } else {
                        neg(div(ONE, TWO))
                    },
                    INEXACT,
                );
            }
            _ => (),
        }
        let (x, f) = self.arithmetic(1, Self::constant(5, EXT), EXT);
        let mut p = ONE;
        for k in (2..=24).rev() {
            p = add(ONE, div(mul(x, p), Self::from_i64(k)));
        }
        (mul(x, p), INEXACT | f & (DENORMAL | UNDERFLOW))
    }

    pub(in crate::numeric) fn log_product(self, y: Self, plus: bool, cw: u16) -> Result80 {
        if let Some(r) = self.exceptional(y) {
            return r;
        }
        let x = if plus { add(ONE, self) } else { self };
        let flags = self.denormal_flag() | y.denormal_flag();
        if x.is_zero() {
            if y.is_zero() {
                return (INDEFINITE, INVALID);
            }
            return (
                Self::infinity(y.sign() ^ SIGN),
                if y.infinite() { 0 } else { DIV_ZERO },
            );
        }
        if x.sign() != 0 {
            return (INDEFINITE, INVALID);
        }
        if x.infinite() {
            return x.arithmetic(1, y, cw | 0x0300);
        }
        let (e, m) = x.normalized_parts();
        // Use the original operand directly near zero so FYL2XP1 works even
        // when the rounded sum 1+x would equal 1.
        let (ratio, power) = if plus && self.exponent() < BIAS as u16 {
            (div(self, add(TWO, self)), 0)
        } else {
            let high = m >= 0xc000_0000_0000_0000;
            let v = Self {
                sign_exp: BIAS as u16 - u16::from(high),
                significand: m,
            };
            (div(sub(v, ONE), add(v, ONE)), e + i32::from(high))
        };
        let fraction = mul(odd_series(ratio, true), mul(TWO, Self::constant(2, EXT)));
        let logarithm = if power == 0 {
            fraction
        } else {
            add(Self::from_i64(power.into()), fraction)
        };
        let (v, f) = logarithm.arithmetic(1, y, cw | 0x300);
        if f & INVALID != 0 {
            return (v, f);
        }
        (
            v,
            f | flags
                | if logarithm.is_zero() || y.is_zero() || y.infinite() {
                    0
                } else {
                    INEXACT
                },
        )
    }
}
