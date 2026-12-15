//! Q16.16 fixed-point arithmetic of IR version 1 (SDK-002).
//!
//! Every function here is total: it returns a value for every input and never panics, never
//! traps and never touches floating point. Fixed-point values are `i32` with 16 fractional bits
//! (range about +/-32,768, resolution 1/65,536). The rules, shared by the compiler's constant
//! folder and the engine VM, are:
//!
//! - addition, subtraction and multiplication saturate at the `i32` limits;
//! - every rounding step rounds half to even;
//! - division by zero and `x mod 0` yield 0, and `mod` and `fract` are Euclidean;
//! - transcendentals use the pinned tables of [`crate::tables`] with integer interpolation, and
//!   out-of-domain inputs return a documented clamp value (`sqrt(x < 0) = 0`,
//!   `log(x <= 0) = i32::MIN`, `atan2(0, 0) = 0`).
//!
//! The tables and constants are hashed into [`TABLES_FINGERPRINT`], which the scene cache key
//! includes, so a table change can never silently alter cached output.

use crate::tables::{ATAN_Q30, EXP2_Q30, LOG2_Q30, SIN_Q30};

/// Q16.16 one.
pub const ONE: i32 = 1 << 16;
/// Largest Q16.16 value (just below 32,768).
pub const MAX: i32 = i32::MAX;
/// Smallest Q16.16 value (-32,768). Also the documented result of `log(x <= 0)`.
pub const MIN: i32 = i32::MIN;

/// `2^32 / (2 pi)`: radians in Q16.16 to binary angle (one turn is `2^32`).
const INV_TAU_Q32: i64 = 683_565_276;
/// `log2(e)` in Q2.30.
const LOG2E_Q30: i64 = 1_549_082_005;
/// `ln(2)` in Q2.30.
const LN2_Q30: i64 = 744_261_118;
/// `pi` in Q2.30.
pub(crate) const PI_Q30: i64 = 3_373_259_426;
/// `pi / 2` in Q2.30.
const HALF_PI_Q30: i64 = PI_Q30 / 2;

/// Saturates an `i64` to the `i32` range.
#[inline]
#[must_use]
pub const fn sat(value: i64) -> i32 {
    if value > i32::MAX as i64 {
        i32::MAX
    } else if value < i32::MIN as i64 {
        i32::MIN
    } else {
        value as i32
    }
}

/// Saturates an `i128` to the `i32` range.
#[inline]
#[must_use]
pub const fn sat128(value: i128) -> i32 {
    if value > i32::MAX as i128 {
        i32::MAX
    } else if value < i32::MIN as i128 {
        i32::MIN
    } else {
        value as i32
    }
}

/// Arithmetic shift right by `shift` bits, rounding half to even. `shift` must be below 63.
#[inline]
#[must_use]
pub const fn round_shift(value: i64, shift: u32) -> i64 {
    if shift == 0 {
        return value;
    }
    let quotient = value >> shift;
    let remainder = value & ((1_i64 << shift) - 1);
    let half = 1_i64 << (shift - 1);
    if remainder > half || (remainder == half && quotient & 1 == 1) {
        quotient + 1
    } else {
        quotient
    }
}

/// [`round_shift`] for `i128` values. `shift` must be below 127.
#[inline]
#[must_use]
pub const fn round_shift128(value: i128, shift: u32) -> i128 {
    if shift == 0 {
        return value;
    }
    let quotient = value >> shift;
    let remainder = value & ((1_i128 << shift) - 1);
    let half = 1_i128 << (shift - 1);
    if remainder > half || (remainder == half && quotient & 1 == 1) {
        quotient + 1
    } else {
        quotient
    }
}

/// `numerator / denominator` rounded half to even; 0 when the denominator is 0.
#[inline]
#[must_use]
pub const fn div_round(numerator: i128, denominator: i128) -> i128 {
    if denominator == 0 {
        return 0;
    }
    let negative = (numerator < 0) != (denominator < 0);
    let n = numerator.unsigned_abs();
    let d = denominator.unsigned_abs();
    let mut quotient = n / d;
    let remainder = n % d;
    let rest = d - remainder;
    if remainder > rest || (remainder == rest && quotient & 1 == 1) {
        quotient += 1;
    }
    // `quotient <= n`, and `n <= 2^127`, so the conversion only saturates for i128::MIN / 1.
    let magnitude = if quotient > i128::MAX as u128 {
        i128::MAX
    } else {
        quotient as i128
    };
    if negative { -magnitude } else { magnitude }
}

// ---------------------------------------------------------------------------------------------
// Q16.16 arithmetic.

#[inline]
#[must_use]
pub const fn add(a: i32, b: i32) -> i32 {
    a.saturating_add(b)
}

#[inline]
#[must_use]
pub const fn sub(a: i32, b: i32) -> i32 {
    a.saturating_sub(b)
}

/// Saturating product, rounded half to even.
#[inline]
#[must_use]
pub const fn mul(a: i32, b: i32) -> i32 {
    sat(round_shift(a as i64 * b as i64, 16))
}

/// Saturating quotient, rounded half to even; `x / 0 = 0`.
#[inline]
#[must_use]
pub const fn div(a: i32, b: i32) -> i32 {
    sat128(div_round((a as i128) << 16, b as i128))
}

/// Euclidean remainder in `[0, |b|)`; `x mod 0 = 0`.
#[inline]
#[must_use]
pub const fn rem(a: i32, b: i32) -> i32 {
    match a.checked_rem_euclid(b) {
        Some(value) => value,
        None => 0,
    }
}

#[inline]
#[must_use]
pub const fn neg(a: i32) -> i32 {
    a.saturating_neg()
}

#[inline]
#[must_use]
pub const fn abs(a: i32) -> i32 {
    a.saturating_abs()
}

#[inline]
#[must_use]
pub const fn min(a: i32, b: i32) -> i32 {
    if a < b { a } else { b }
}

#[inline]
#[must_use]
pub const fn max(a: i32, b: i32) -> i32 {
    if a > b { a } else { b }
}

/// `min(max(x, lo), hi)`: total even when `lo > hi` (the result is then `hi`).
#[inline]
#[must_use]
pub const fn clamp(x: i32, lo: i32, hi: i32) -> i32 {
    min(max(x, lo), hi)
}

/// Largest integer value not above `x`.
#[inline]
#[must_use]
pub const fn floor(x: i32) -> i32 {
    x & !(ONE - 1)
}

/// Smallest integer value not below `x`, saturating at the largest integer value.
#[inline]
#[must_use]
pub const fn ceil(x: i32) -> i32 {
    let up = (x as i64 + (ONE as i64 - 1)) & !(ONE as i64 - 1);
    if up > i32::MAX as i64 {
        i32::MAX & !(ONE - 1)
    } else {
        up as i32
    }
}

/// Nearest integer value, ties to even, saturating at the largest integer value.
#[inline]
#[must_use]
pub const fn round(x: i32) -> i32 {
    let whole = round_shift(x as i64, 16) << 16;
    if whole > i32::MAX as i64 {
        i32::MAX & !(ONE - 1)
    } else {
        whole as i32
    }
}

/// Euclidean fractional part in `[0, 1)`.
#[inline]
#[must_use]
pub const fn fract(x: i32) -> i32 {
    x & (ONE - 1)
}

/// `-1`, `0` or `1`.
#[inline]
#[must_use]
pub const fn sign(x: i32) -> i32 {
    if x > 0 {
        ONE
    } else if x < 0 {
        -ONE
    } else {
        0
    }
}

/// `a + (b - a) * t`, saturating, rounded half to even. `t` is not clamped.
#[inline]
#[must_use]
pub const fn mix(a: i32, b: i32, t: i32) -> i32 {
    let delta = b as i128 - a as i128;
    sat128(a as i128 + round_shift128(delta * t as i128, 16))
}

/// `0` when `x < edge`, else `1`.
#[inline]
#[must_use]
pub const fn step(edge: i32, x: i32) -> i32 {
    if x < edge { 0 } else { ONE }
}

/// Hermite smoothstep `t^2 (3 - 2t)` with `t = clamp((x - e0) / (e1 - e0), 0, 1)`. Equal edges
/// degrade to [`step`].
#[inline]
#[must_use]
pub const fn smoothstep(e0: i32, e1: i32, x: i32) -> i32 {
    if e0 == e1 {
        return step(e0, x);
    }
    let numerator = x as i128 - e0 as i128;
    let denominator = e1 as i128 - e0 as i128;
    let t = div_round(numerator << 16, denominator);
    let t = if t < 0 {
        0
    } else if t > ONE as i128 {
        ONE as i64
    } else {
        t as i64
    };
    let t2 = round_shift(t * t, 16);
    sat(round_shift(t2 * (3 * ONE as i64 - 2 * t), 16))
}

/// Integer to Q16.16, saturating.
#[inline]
#[must_use]
pub const fn from_int(value: i32) -> i32 {
    sat((value as i64) << 16)
}

/// Q16.16 to integer, rounding half to even.
#[inline]
#[must_use]
pub const fn to_int(value: i32) -> i32 {
    round_shift(value as i64, 16) as i32
}

/// `numerator / denominator` rounded towards negative infinity; 0 when the denominator is 0.
#[inline]
#[must_use]
pub const fn div_floor(numerator: i128, denominator: i128) -> i128 {
    if denominator == 0 {
        return 0;
    }
    let (numerator, denominator) = if denominator < 0 {
        (numerator.saturating_neg(), denominator.saturating_neg())
    } else {
        (numerator, denominator)
    };
    numerator.div_euclid(denominator)
}

/// The Q16.16 value of `numerator / denominator`, rounded half to even and saturated; 0 when
/// the denominator is 0. Used to fold CSS ratios and percentages (SDK-003).
#[inline]
#[must_use]
pub const fn from_ratio(numerator: i64, denominator: i64) -> i32 {
    sat128(div_round((numerator as i128) << 16, denominator as i128))
}

// ---------------------------------------------------------------------------------------------
// Exact integer arithmetic (`i32` registers).

pub mod int {
    //! Total `i32` arithmetic: saturating, Euclidean division and remainder, `x / 0 = 0`.

    #[inline]
    #[must_use]
    pub const fn add(a: i32, b: i32) -> i32 {
        a.saturating_add(b)
    }

    #[inline]
    #[must_use]
    pub const fn sub(a: i32, b: i32) -> i32 {
        a.saturating_sub(b)
    }

    #[inline]
    #[must_use]
    pub const fn mul(a: i32, b: i32) -> i32 {
        a.saturating_mul(b)
    }

    /// Euclidean quotient (pairs with [`rem`]); `x / 0 = 0`; `i32::MIN / -1` saturates.
    #[inline]
    #[must_use]
    pub const fn div(a: i32, b: i32) -> i32 {
        if b == 0 {
            return 0;
        }
        match a.checked_div_euclid(b) {
            Some(value) => value,
            None => i32::MAX,
        }
    }

    /// Euclidean remainder in `[0, |b|)`; `x mod 0 = 0`.
    #[inline]
    #[must_use]
    pub const fn rem(a: i32, b: i32) -> i32 {
        match a.checked_rem_euclid(b) {
            Some(value) => value,
            None => 0,
        }
    }

    #[inline]
    #[must_use]
    pub const fn neg(a: i32) -> i32 {
        a.saturating_neg()
    }

    #[inline]
    #[must_use]
    pub const fn abs(a: i32) -> i32 {
        a.saturating_abs()
    }

    #[inline]
    #[must_use]
    pub const fn sign(a: i32) -> i32 {
        a.signum()
    }

    #[inline]
    #[must_use]
    pub const fn clamp(x: i32, lo: i32, hi: i32) -> i32 {
        let x = if x < lo { lo } else { x };
        if x > hi { hi } else { x }
    }
}

// ---------------------------------------------------------------------------------------------
// Square root and transcendentals.

/// `sqrt(x)` rounded to nearest; `sqrt(x < 0) = 0`.
#[must_use]
pub const fn sqrt(x: i32) -> i32 {
    if x <= 0 {
        return 0;
    }
    sqrt_q32(((x as u64) << 16) as u128)
}

/// Rounded square root of a Q32.32 magnitude, as Q16.16, saturating.
#[must_use]
pub(crate) const fn sqrt_q32(value: u128) -> i32 {
    let root = value.isqrt();
    // (r + 1/2)^2 = r^2 + r + 1/4: round up when the remainder exceeds r (ties are impossible).
    let rounded = if value - root * root > root {
        root + 1
    } else {
        root
    };
    if rounded > i32::MAX as u128 {
        i32::MAX
    } else {
        rounded as i32
    }
}

/// Linear interpolation in a 257-entry Q2.30 table over a 30-bit position.
#[inline]
const fn interp_q30(table: &[i32; 257], position: u32) -> i64 {
    let index = (position >> 22) as usize;
    let frac = (position & ((1 << 22) - 1)) as i64;
    let a = table[if index > 256 { 256 } else { index }] as i64;
    if frac == 0 || index >= 256 {
        return a;
    }
    let b = table[index + 1] as i64;
    a + round_shift((b - a) * frac, 22)
}

/// `sin` of a binary angle (one turn is `2^32`), Q2.30.
const fn sin_bam(angle: u32) -> i64 {
    let quadrant = angle >> 30;
    let within = angle & ((1 << 30) - 1);
    let position = if quadrant & 1 == 0 {
        within
    } else {
        (1 << 30) - within
    };
    let value = interp_q30(&SIN_Q30, position);
    if quadrant >= 2 { -value } else { value }
}

/// Radians in Q16.16 to a binary angle (wrapping, rounded half to even).
const fn binary_angle(radians: i32) -> u32 {
    round_shift(radians as i64 * INV_TAU_Q32, 16) as u32
}

/// `sin(x)` for `x` in radians.
#[must_use]
pub const fn sin(x: i32) -> i32 {
    round_shift(sin_bam(binary_angle(x)), 14) as i32
}

/// `cos(x)` for `x` in radians.
#[must_use]
pub const fn cos(x: i32) -> i32 {
    round_shift(sin_bam(binary_angle(x).wrapping_add(1 << 30)), 14) as i32
}

/// `(sin, cos)` of `x` in radians, in Q2.30 (for rotations).
#[must_use]
pub(crate) const fn sin_cos_q30(x: i32) -> (i64, i64) {
    let angle = binary_angle(x);
    (sin_bam(angle), sin_bam(angle.wrapping_add(1 << 30)))
}

/// `atan2(y, x)` in radians in `(-pi, pi]`; `atan2(0, 0) = 0`.
#[must_use]
pub const fn atan2(y: i32, x: i32) -> i32 {
    round_shift(atan2_q30(y as i64, x as i64), 14) as i32
}

/// `atan2(y, x)` of any two `i64` coordinates at the same scale, in radians in `(-pi, pi]` as
/// Q2.30; `atan2_q30(0, 0) = 0`. [`atan2`] rounds this to Q16.16; the style evaluator uses the
/// wider form for OKLCh hues and gradient angles (SDK-003).
#[must_use]
pub const fn atan2_q30(y: i64, x: i64) -> i64 {
    if x == 0 && y == 0 {
        return 0;
    }
    let ax = x.unsigned_abs() as i128;
    let ay = y.unsigned_abs() as i128;
    let octant = if ay <= ax {
        let ratio = div_round(ay << 30, ax) as u32;
        interp_q30(&ATAN_Q30, ratio)
    } else {
        let ratio = div_round(ax << 30, ay) as u32;
        HALF_PI_Q30 - interp_q30(&ATAN_Q30, ratio)
    };
    let half_plane = if x < 0 { PI_Q30 - octant } else { octant };
    if y < 0 { -half_plane } else { half_plane }
}

/// `(sin, cos)` of a binary angle (one turn is `2^32`) in Q2.30. Degrees and turns convert to a
/// binary angle exactly, so the style evaluator uses this rather than radians (SDK-003).
#[must_use]
pub const fn sin_cos_turn_q30(angle: u32) -> (i64, i64) {
    (sin_bam(angle), sin_bam(angle.wrapping_add(1 << 30)))
}

/// `2^t` for `t` in Q18.46, as Q16.16, saturating at [`MAX`] and flushing to 0.
const fn exp2_q46(t: i64) -> i32 {
    let whole = t >> 46;
    let frac = (t & ((1_i64 << 46) - 1)) as u64;
    let index = (frac >> 38) as usize;
    let rest = (frac & ((1 << 38) - 1)) as i64;
    let a = EXP2_Q30[index] as i64;
    let mantissa = if rest == 0 {
        a
    } else {
        let b = EXP2_Q30[index + 1] as i64;
        a + round_shift((b - a) * rest, 38)
    };
    // mantissa is 2^frac in Q2.30, within [2^30, 2^31]; the result is mantissa * 2^(whole - 14).
    let shift = whole - 14;
    if shift >= 0 {
        if shift >= 2 {
            return MAX;
        }
        sat(mantissa << shift)
    } else if shift < -62 {
        0
    } else {
        sat(round_shift(mantissa, (-shift) as u32))
    }
}

/// `e^x`, saturating at [`MAX`] (above about 10.4) and flushing to 0 (below about -11.1).
#[must_use]
pub const fn exp(x: i32) -> i32 {
    exp2_q46(x as i64 * LOG2E_Q30)
}

/// `log2(x)` of a positive Q16.16 value, in Q2.30.
const fn log2_q30(x: i32) -> i64 {
    let msb = 31 - (x as u32).leading_zeros() as i64;
    let mantissa = ((x as u64) << (30 - msb)) as u32;
    let frac = mantissa - (1 << 30);
    ((msb - 16) << 30) + interp_q30(&LOG2_Q30, frac)
}

/// Natural logarithm; `log(x <= 0) = i32::MIN` (the documented minimum value).
#[must_use]
pub const fn log(x: i32) -> i32 {
    if x <= 0 {
        return MIN;
    }
    sat128(round_shift128(log2_q30(x) as i128 * LN2_Q30 as i128, 44))
}

/// `x^y` for `x > 0`. `pow(0, y)` is 0 for `y > 0`, 1 for `y = 0` and [`MAX`] for `y < 0`;
/// a negative base yields 0.
#[must_use]
pub const fn pow(x: i32, y: i32) -> i32 {
    if y == 0 {
        return ONE;
    }
    if x < 0 {
        return 0;
    }
    if x == 0 {
        return if y > 0 { 0 } else { MAX };
    }
    let t = log2_q30(x) as i128 * y as i128;
    if t > (1_i128 << 62) {
        return MAX;
    }
    if t < -(1_i128 << 62) {
        return 0;
    }
    exp2_q46(t as i64)
}

// ---------------------------------------------------------------------------------------------
// Fingerprint of every pinned table and constant.

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

const fn fnv_u64(mut hash: u64, value: u64) -> u64 {
    let mut byte = 0;
    while byte < 8 {
        hash ^= (value >> (byte * 8)) & 0xff;
        hash = hash.wrapping_mul(FNV_PRIME);
        byte += 1;
    }
    hash
}

const fn fnv_i32s(mut hash: u64, values: &[i32]) -> u64 {
    let mut index = 0;
    while index < values.len() {
        hash = fnv_u64(hash, values[index] as u32 as u64);
        index += 1;
    }
    hash
}

const fn fnv_u32s(mut hash: u64, values: &[u32]) -> u64 {
    let mut index = 0;
    while index < values.len() {
        hash = fnv_u64(hash, values[index] as u64);
        index += 1;
    }
    hash
}

const fn fnv_matrix(mut hash: u64, matrix: &[[i64; 3]; 3]) -> u64 {
    let mut row = 0;
    while row < 3 {
        let mut column = 0;
        while column < 3 {
            hash = fnv_u64(hash, matrix[row][column] as u64);
            column += 1;
        }
        row += 1;
    }
    hash
}

const fn tables_fingerprint() -> u64 {
    use crate::tables::*;
    let mut hash = fnv_u64(FNV_OFFSET, crate::opcodes::IR_VERSION as u64);
    hash = fnv_i32s(hash, &SIN_Q30);
    hash = fnv_i32s(hash, &ATAN_Q30);
    hash = fnv_u32s(hash, &EXP2_Q30);
    hash = fnv_i32s(hash, &LOG2_Q30);
    hash = fnv_u32s(hash, &SRGB_TO_LINEAR_Q24);
    hash = fnv_matrix(hash, &OKLAB_M1_Q30);
    hash = fnv_matrix(hash, &OKLAB_M2_Q30);
    hash = fnv_matrix(hash, &OKLAB_M2_INV_Q30);
    hash = fnv_matrix(hash, &OKLAB_M1_INV_Q30);
    hash = fnv_i32s(hash, &crate::noise::GRAD2_FLAT);
    hash = fnv_i32s(hash, &crate::noise::GRAD3_FLAT);
    hash = fnv_u64(hash, INV_TAU_Q32 as u64);
    hash = fnv_u64(hash, LOG2E_Q30 as u64);
    hash = fnv_u64(hash, LN2_Q30 as u64);
    hash = fnv_u64(hash, PI_Q30 as u64);
    hash = fnv_u64(hash, crate::noise::F2_Q16 as u64);
    hash = fnv_u64(hash, crate::noise::G2_Q16 as u64);
    hash = fnv_u64(hash, crate::noise::F3_Q16 as u64);
    hash = fnv_u64(hash, crate::noise::G3_Q16 as u64);
    hash
}

/// FNV-1a-64 over every pinned table and constant of IR version 1. It is part of the scene
/// cache key: a table change is a versioned output change, never a silent one.
pub const TABLES_FINGERPRINT: u64 = tables_fingerprint();

#[cfg(test)]
mod tests {
    use super::*;

    fn fx(value: f64) -> i32 {
        (value * 65_536.0).round() as i32
    }

    fn real(value: i32) -> f64 {
        f64::from(value) / 65_536.0
    }

    #[test]
    fn rounding_is_half_to_even() {
        assert_eq!(round_shift(3, 1), 2); // 1.5 -> 2
        assert_eq!(round_shift(5, 1), 2); // 2.5 -> 2
        assert_eq!(round_shift(-3, 1), -2); // -1.5 -> -2
        assert_eq!(round_shift(-5, 1), -2); // -2.5 -> -2
        assert_eq!(div_round(5, 2), 2);
        assert_eq!(div_round(7, 2), 4);
        assert_eq!(div_round(-5, 2), -2);
        assert_eq!(div_round(5, -2), -2);
        assert_eq!(div_round(1, 0), 0);
        assert_eq!(round(fx(2.5)), fx(2.0));
        assert_eq!(round(fx(3.5)), fx(4.0));
        assert_eq!(round(fx(-2.5)), fx(-2.0));
        assert_eq!(to_int(fx(2.5)), 2);
        assert_eq!(to_int(fx(-0.5)), 0);
    }

    #[test]
    fn arithmetic_saturates_and_divides_totally() {
        assert_eq!(add(MAX, 1), MAX);
        assert_eq!(sub(MIN, 1), MIN);
        assert_eq!(mul(MAX, MAX), MAX);
        assert_eq!(mul(MIN, MAX), MIN);
        assert_eq!(mul(fx(1.5), fx(-2.0)), fx(-3.0));
        assert_eq!(div(ONE, 0), 0);
        assert_eq!(div(MIN, -ONE), MAX);
        assert_eq!(div(MIN, -1), MAX);
        assert_eq!(div(fx(1.0), fx(3.0)), 21_845);
        assert_eq!(rem(fx(-0.25), ONE), fx(0.75));
        assert_eq!(rem(ONE, 0), 0);
        assert_eq!(rem(MIN, -1), 0);
        assert_eq!(fract(fx(-0.25)), fx(0.75));
        assert_eq!(floor(fx(-0.25)), -ONE);
        assert_eq!(ceil(fx(-0.25)), 0);
        assert_eq!(ceil(MAX), MAX & !(ONE - 1));
        assert_eq!(round(MAX), MAX & !(ONE - 1));
        assert_eq!(neg(MIN), MAX);
        assert_eq!(abs(MIN), MAX);
        assert_eq!(int::div(i32::MIN, -1), i32::MAX);
        assert_eq!(int::div(7, 0), 0);
        assert_eq!(int::div(-7, 2), -4);
        assert_eq!(int::rem(-7, 2), 1);
        assert_eq!(int::rem(i32::MIN, -1), 0);
        assert_eq!(int::mul(i32::MAX, 2), i32::MAX);
        assert_eq!(from_int(40_000), MAX);
        assert_eq!(from_int(-40_000), MIN);
        assert_eq!(clamp(5, 10, 0), 0);
    }

    #[test]
    fn mix_step_and_smoothstep_match_their_definitions() {
        assert_eq!(mix(0, ONE, ONE / 2), ONE / 2);
        assert_eq!(mix(MIN, MAX, ONE), MAX);
        assert_eq!(mix(MAX, MIN, 2 * ONE), MIN);
        assert_eq!(step(ONE, ONE), ONE);
        assert_eq!(step(ONE, ONE - 1), 0);
        assert_eq!(smoothstep(0, ONE, ONE / 2), ONE / 2);
        assert_eq!(smoothstep(0, ONE, -ONE), 0);
        assert_eq!(smoothstep(0, ONE, 2 * ONE), ONE);
        assert_eq!(smoothstep(ONE, ONE, ONE), ONE);
        assert_eq!(smoothstep(ONE, 0, ONE / 4), smoothstep(0, ONE, 3 * ONE / 4));
        assert_eq!(smoothstep(MIN, MAX, 0), ONE / 2);
    }

    #[test]
    fn square_root_is_exactly_rounded() {
        assert_eq!(sqrt(-ONE), 0);
        assert_eq!(sqrt(0), 0);
        assert_eq!(sqrt(4 * ONE), 2 * ONE);
        assert_eq!(sqrt(ONE / 4), ONE / 2);
        assert_eq!(sqrt(MAX), 11_863_283);
        for raw in (1..MAX).step_by(9_973_013) {
            let exact = (f64::from(raw) * 65_536.0).sqrt();
            assert!((f64::from(sqrt(raw)) - exact).abs() <= 0.5, "{raw}");
        }
    }

    #[test]
    fn trigonometry_tracks_f64_within_two_ulps() {
        for step in -4_000..=4_000 {
            let x = step * 53;
            for (got, want) in [(sin(x), real(x).sin()), (cos(x), real(x).cos())] {
                assert!(
                    (real(got) - want).abs() <= 2.0 / 65_536.0,
                    "x={x} got={} want={want}",
                    real(got)
                );
            }
        }
        assert_eq!(sin(0), 0);
        assert_eq!(cos(0), ONE);
        // Large arguments reduce exactly modulo the pinned binary angle.
        assert!((real(sin(fx(30_000.0))) - 30_000_f64.sin()).abs() < 1e-3);
    }

    #[test]
    fn atan2_covers_every_quadrant_and_the_origin() {
        assert_eq!(atan2(0, 0), 0);
        assert_eq!(atan2(0, -ONE), round_shift(PI_Q30, 14) as i32);
        assert_eq!(atan2(-ONE, 0), -(round_shift(HALF_PI_Q30, 14) as i32));
        for (y, x) in [
            (1.0, 2.0),
            (2.0, 1.0),
            (-1.0, 2.0),
            (1.0, -2.0),
            (-3.0, -0.5),
            (0.001, 1000.0),
            (32_000.0, -0.0001),
        ] {
            let got = real(atan2(fx(y), fx(x)));
            let want = f64::atan2(f64::from(fx(y)), f64::from(fx(x)));
            assert!(
                (got - want).abs() <= 2.0 / 65_536.0,
                "{y},{x}: {got} vs {want}"
            );
        }
        assert_eq!(atan2(MIN, MIN), -(round_shift(3 * PI_Q30 / 4, 14) as i32));
    }

    #[test]
    fn exp_log_and_pow_track_f64_and_clamp_out_of_domain() {
        assert_eq!(exp(0), ONE);
        assert_eq!(exp(fx(11.0)), MAX);
        assert_eq!(exp(MIN), 0);
        assert_eq!(log(0), MIN);
        assert_eq!(log(-ONE), MIN);
        assert_eq!(log(ONE), 0);
        for value in [0.01, 0.5, 1.0, 2.0, 2.5, 10.0, 100.0, 1000.0, 32_000.0] {
            let got = real(log(fx(value)));
            let want = real(fx(value)).ln();
            assert!(
                (got - want).abs() <= 2.0 / 65_536.0,
                "log {value}: {got} vs {want}"
            );
        }
        for value in [-11.0, -5.0, -1.0, -0.25, 0.25, 1.0, 3.0, 6.0, 10.0] {
            let got = real(exp(fx(value)));
            let want = value.exp();
            assert!(
                (got - want).abs() <= want * 1e-5 + 2.0 / 65_536.0,
                "exp {value}: {got} vs {want}"
            );
        }
        assert_eq!(pow(0, ONE), 0);
        assert_eq!(pow(0, 0), ONE);
        assert_eq!(pow(0, -ONE), MAX);
        assert_eq!(pow(-ONE, ONE), 0);
        assert_eq!(pow(fx(1000.0), fx(1000.0)), MAX);
        assert_eq!(pow(fx(0.001), fx(1000.0)), 0);
        let got = real(pow(fx(2.0), fx(10.0)));
        assert!((got - 1024.0).abs() < 0.05, "{got}");
        let got = real(pow(fx(9.0), fx(0.5)));
        assert!((got - 3.0).abs() < 1e-4, "{got}");
    }

    #[test]
    fn pinned_tables_match_their_defining_functions() {
        use crate::tables::*;
        let q30 = f64::from(1_u32 << 30);
        for (index, value) in SIN_Q30.iter().enumerate() {
            let want = (index as f64 / 256.0 * std::f64::consts::FRAC_PI_2).sin() * q30;
            assert!((f64::from(*value) - want).abs() <= 0.5, "sin {index}");
        }
        for (index, value) in ATAN_Q30.iter().enumerate() {
            let want = (index as f64 / 256.0).atan() * q30;
            assert!((f64::from(*value) - want).abs() <= 0.5, "atan {index}");
        }
        for (index, value) in EXP2_Q30.iter().enumerate() {
            let want = (index as f64 / 256.0).exp2() * q30;
            assert!((f64::from(*value) - want).abs() <= 0.5, "exp2 {index}");
        }
        for (index, value) in LOG2_Q30.iter().enumerate() {
            let want = (1.0 + index as f64 / 256.0).log2() * q30;
            assert!((f64::from(*value) - want).abs() <= 0.5, "log2 {index}");
        }
        for pair in SRGB_TO_LINEAR_Q24.windows(2) {
            assert!(pair[0] < pair[1]);
        }
        assert_eq!(SRGB_TO_LINEAR_Q24[255], 1 << 24);
    }

    #[test]
    fn table_fingerprint_is_pinned() {
        // A change here is an IR semantics change: bump the IR version and the feature.
        assert_eq!(TABLES_FINGERPRINT, TABLES_FINGERPRINT_V1);
    }

    /// Recorded fingerprint of the IR version 1 tables.
    const TABLES_FINGERPRINT_V1: u64 = 0x54b1_c359_e198_67f0;
}
