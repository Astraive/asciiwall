//! Q16.16 fixed-point helpers shared by the compiler (constant folding), the style evaluator and
//! the program VM, so a value folded at compile time equals the value computed at runtime.
//!
//! Every operation is total: results saturate at the `i32` range, products and quotients round
//! half to even, and division by zero yields 0 (the numeric model of
//! `docs/engine/ts-css-authoring.md`).

/// Q16.16 one.
pub const ONE: i32 = 1 << 16;

/// Saturates an `i64` to the `i32` range.
#[must_use]
pub const fn saturate(value: i64) -> i32 {
    if value > i32::MAX as i64 {
        i32::MAX
    } else if value < i32::MIN as i64 {
        i32::MIN
    } else {
        value as i32
    }
}

/// Saturates an `i128` to the `i64` range.
#[must_use]
pub const fn saturate_i64(value: i128) -> i64 {
    if value > i64::MAX as i128 {
        i64::MAX
    } else if value < i64::MIN as i128 {
        i64::MIN
    } else {
        value as i64
    }
}

/// `numerator / denominator` rounded half to even; 0 when `denominator` is 0.
#[must_use]
pub const fn div_round_half_even(numerator: i128, denominator: i128) -> i128 {
    if denominator == 0 {
        return 0;
    }
    let (numerator, denominator) = if denominator < 0 {
        (-numerator, -denominator)
    } else {
        (numerator, denominator)
    };
    let quotient = numerator.div_euclid(denominator);
    let remainder = numerator.rem_euclid(denominator);
    let twice = remainder * 2;
    if twice > denominator || (twice == denominator && quotient % 2 != 0) {
        quotient + 1
    } else {
        quotient
    }
}

/// `numerator / denominator` rounded towards negative infinity; 0 when `denominator` is 0.
#[must_use]
pub const fn div_floor(numerator: i128, denominator: i128) -> i128 {
    if denominator == 0 {
        return 0;
    }
    let (numerator, denominator) = if denominator < 0 {
        (-numerator, -denominator)
    } else {
        (numerator, denominator)
    };
    numerator.div_euclid(denominator)
}

/// The Q16.16 value of `numerator / denominator`, rounded half to even and saturated.
#[must_use]
pub const fn from_ratio(numerator: i64, denominator: i64) -> i32 {
    saturate_i128(div_round_half_even(
        (numerator as i128) << 16,
        denominator as i128,
    ))
}

const fn saturate_i128(value: i128) -> i32 {
    if value > i32::MAX as i128 {
        i32::MAX
    } else if value < i32::MIN as i128 {
        i32::MIN
    } else {
        value as i32
    }
}

/// The Q16.16 value of an integer, saturated.
#[must_use]
pub const fn from_int(value: i64) -> i32 {
    saturate_i128((value as i128) << 16)
}

/// Saturating addition.
#[must_use]
pub const fn add(a: i32, b: i32) -> i32 {
    a.saturating_add(b)
}

/// Saturating subtraction.
#[must_use]
pub const fn sub(a: i32, b: i32) -> i32 {
    a.saturating_sub(b)
}

/// Saturating negation.
#[must_use]
pub const fn neg(a: i32) -> i32 {
    a.saturating_neg()
}

/// Q16.16 product, rounded half to even and saturated.
#[must_use]
pub const fn mul(a: i32, b: i32) -> i32 {
    saturate_i128(div_round_half_even(a as i128 * b as i128, ONE as i128))
}

/// Q16.16 quotient, rounded half to even and saturated; 0 when `b` is 0.
#[must_use]
pub const fn div(a: i32, b: i32) -> i32 {
    saturate_i128(div_round_half_even((a as i128) << 16, b as i128))
}

/// Product of a Q16.16 value and an integer, saturated.
#[must_use]
pub const fn mul_int(a: i32, b: i32) -> i32 {
    saturate_i128(a as i128 * b as i128)
}

/// Linear interpolation `a + (b - a) * t` with `t` in Q16.16, rounded half to even.
#[must_use]
pub const fn lerp(a: i32, b: i32, t: i32) -> i32 {
    let delta = b as i128 - a as i128;
    saturate_i128(a as i128 + div_round_half_even(delta * t as i128, ONE as i128))
}

/// Rounds a Q16.16 value half to even to an integer.
#[must_use]
pub const fn round(value: i32) -> i32 {
    div_round_half_even(value as i128, ONE as i128) as i32
}

/// Floors a Q16.16 value to an integer.
#[must_use]
pub const fn floor(value: i32) -> i32 {
    value >> 16
}

/// Integer square root: the largest `r` with `r * r <= value` (0 for negative input).
#[must_use]
pub const fn isqrt(value: u128) -> u128 {
    if value < 2 {
        return value;
    }
    // Bit-by-bit method: exact, branch-bounded and platform independent.
    let mut remainder = value;
    let mut root = 0u128;
    let mut bit = 1u128 << ((127 - value.leading_zeros()) & !1);
    while bit != 0 {
        if remainder >= root + bit {
            remainder -= root + bit;
            root = (root >> 1) + bit;
        } else {
            root >>= 1;
        }
        bit >>= 2;
    }
    root
}

/// Square root of a non-negative Q16.16 value, rounded half to even (0 for negative input).
#[must_use]
pub const fn sqrt(value: i32) -> i32 {
    if value <= 0 {
        return 0;
    }
    // sqrt(v / 2^16) * 2^16 = sqrt(v * 2^16). Round to nearest: compare with (r + 0.5)^2.
    let scaled = (value as u128) << 16;
    let root = isqrt(scaled);
    let rounded = if (2 * root + 1) * (2 * root + 1) <= 4 * scaled {
        root + 1
    } else {
        root
    };
    rounded as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounding_is_half_even_and_total() {
        assert_eq!(div_round_half_even(5, 2), 2);
        assert_eq!(div_round_half_even(7, 2), 4);
        assert_eq!(div_round_half_even(-5, 2), -2);
        assert_eq!(div_round_half_even(-7, 2), -4);
        assert_eq!(div_round_half_even(5, -2), -2);
        assert_eq!(div_round_half_even(1, 0), 0);
        assert_eq!(div_floor(-1, 2), -1);
        assert_eq!(from_ratio(1, 3), 21_845);
        assert_eq!(from_ratio(2, 3), 43_691);
        assert_eq!(mul(ONE * 3, ONE / 2), ONE * 3 / 2);
        assert_eq!(mul(i32::MAX, 2 * ONE), i32::MAX);
        assert_eq!(mul(i32::MIN, 2 * ONE), i32::MIN);
        assert_eq!(div(ONE, 0), 0);
        assert_eq!(div(ONE, 3 * ONE), 21_845);
        assert_eq!(round(ONE / 2), 0);
        assert_eq!(round(3 * ONE / 2), 2);
        assert_eq!(round(-ONE / 2), 0);
        assert_eq!(floor(-1), -1);
        assert_eq!(lerp(0, ONE, ONE / 4), ONE / 4);
        assert_eq!(add(i32::MAX, 1), i32::MAX);
        assert_eq!(neg(i32::MIN), i32::MAX);
        assert_eq!(from_int(1 << 20), i32::MAX);
    }

    #[test]
    fn square_roots_are_exact_integers() {
        assert_eq!(isqrt(0), 0);
        assert_eq!(isqrt(15), 3);
        assert_eq!(isqrt(16), 4);
        assert_eq!(isqrt(u128::MAX), u64::MAX as u128);
        assert_eq!(sqrt(4 * ONE), 2 * ONE);
        assert_eq!(sqrt(2 * ONE), 92_682);
        assert_eq!(sqrt(-ONE), 0);
    }
}
