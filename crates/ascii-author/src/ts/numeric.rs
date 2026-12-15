//! Exact conversion of TypeScript numeric literal text to Q16.16 and `int`.
//!
//! The conversion works on the literal's source text, never on the parser's `f64`, so `0.1`
//! becomes exactly `round_half_even(0.1 * 65536) = 6554` on every machine. Values are returned
//! unsigned and wide (`i64`) so the caller can apply a unary minus before the range check:
//! `-32768` is representable in Q16.16 even though `32768` is not.

/// Q16.16 scale.
pub const Q16_SCALE: i64 = 1 << 16;

/// Largest magnitude kept exactly; anything above is reported as out of range.
const MAX_MAGNITUDE: u64 = 1 << 40;

/// Fraction digits used exactly; later digits only act as a sticky bit for rounding.
const MAX_FRACTION_DIGITS: usize = 30;

/// A parsed, non-negative numeric literal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NumLit {
    /// Round-half-even Q16.16 raw value, if its magnitude is below `2^40`.
    pub q16: Option<i64>,
    /// Integer value, if the literal is integral and below `2^40`.
    pub int: Option<i64>,
    /// Whether the exact value is an integer (`3`, `3.0`, `3e2`).
    pub integral: bool,
}

/// Why literal text could not be converted.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NumError {
    /// Not a numeric literal this converter understands (for example a BigInt).
    Malformed,
}

/// Parses literal text such as `42`, `0.5`, `.5`, `1e-3`, `1_000`, `0x1F`, `0o17`, `0b101`.
pub fn parse_literal(raw: &str) -> Result<NumLit, NumError> {
    let text: String = raw.chars().filter(|&c| c != '_').collect();
    let lower = text.to_ascii_lowercase();
    for (prefix, radix) in [("0x", 16u32), ("0o", 8), ("0b", 2)] {
        if let Some(digits) = lower.strip_prefix(prefix) {
            return parse_radix(digits, radix);
        }
    }
    // Legacy octal (`017`) is rejected by strict-mode parsing; treat leading zeros as decimal.
    parse_decimal(&lower)
}

fn parse_radix(digits: &str, radix: u32) -> Result<NumLit, NumError> {
    if digits.is_empty() {
        return Err(NumError::Malformed);
    }
    let mut value: u64 = 0;
    let mut overflow = false;
    for c in digits.chars() {
        let digit = c.to_digit(radix).ok_or(NumError::Malformed)?;
        if !overflow {
            value = value * u64::from(radix) + u64::from(digit);
            if value > MAX_MAGNITUDE {
                overflow = true;
            }
        }
    }
    Ok(integral_value(value, overflow))
}

fn integral_value(value: u64, overflow: bool) -> NumLit {
    if overflow {
        return NumLit {
            q16: None,
            int: None,
            integral: true,
        };
    }
    let value = value as i64;
    NumLit {
        q16: (value <= (MAX_MAGNITUDE as i64 >> 16)).then_some(value * Q16_SCALE),
        int: Some(value),
        integral: true,
    }
}

fn parse_decimal(text: &str) -> Result<NumLit, NumError> {
    let (mantissa, exponent) = match text.split_once('e') {
        Some((mantissa, exponent)) => (mantissa, parse_exponent(exponent)?),
        None => (text, 0i64),
    };
    let (int_part, frac_part) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    if int_part.is_empty() && frac_part.is_empty() {
        return Err(NumError::Malformed);
    }
    if !int_part.bytes().all(|b| b.is_ascii_digit())
        || !frac_part.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(NumError::Malformed);
    }
    // value = 0.DIGITS * 10^point
    let mut digits: Vec<u8> = int_part
        .bytes()
        .chain(frac_part.bytes())
        .map(|b| b - b'0')
        .collect();
    let mut point = int_part.len() as i64 + exponent;
    let leading = digits.iter().take_while(|&&d| d == 0).count();
    digits.drain(..leading);
    point -= leading as i64;
    while digits.last() == Some(&0) {
        digits.pop();
    }
    if digits.is_empty() {
        return Ok(NumLit {
            q16: Some(0),
            int: Some(0),
            integral: true,
        });
    }
    // 10^13 > 2^40: anything with more integer digits is out of every range.
    if point > 13 {
        return Ok(integral_value(0, true));
    }
    let int_digits = point.max(0) as usize;
    let mut integer: u64 = 0;
    for index in 0..int_digits {
        integer = integer * 10 + u64::from(digits.get(index).copied().unwrap_or(0));
    }
    let fraction: Vec<u8> = if point >= 0 {
        digits.get(int_digits..).unwrap_or_default().to_vec()
    } else {
        let zeros = (-point).min(MAX_FRACTION_DIGITS as i64 + 1) as usize;
        std::iter::repeat_n(0u8, zeros)
            .chain(digits.iter().copied())
            .collect()
    };
    let integral = fraction.iter().all(|&d| d == 0);
    if integer > MAX_MAGNITUDE {
        return Ok(integral_value(0, true));
    }
    let exact = &fraction[..fraction.len().min(MAX_FRACTION_DIGITS)];
    let sticky = fraction.iter().skip(MAX_FRACTION_DIGITS).any(|&d| d != 0);
    let mut numerator: u128 = 0;
    let mut denominator: u128 = 1;
    for &digit in exact {
        numerator = numerator * 10 + u128::from(digit);
        denominator *= 10;
    }
    let scaled = numerator * Q16_SCALE as u128;
    let mut quotient = scaled / denominator;
    let twice_remainder = (scaled % denominator) * 2;
    if twice_remainder > denominator
        || (twice_remainder == denominator && (sticky || quotient % 2 == 1))
    {
        quotient += 1;
    }
    let q16 = (integer as i64)
        .checked_mul(Q16_SCALE)
        .and_then(|whole| whole.checked_add(quotient as i64));
    Ok(NumLit {
        q16,
        int: integral.then_some(integer as i64),
        integral,
    })
}

fn parse_exponent(text: &str) -> Result<i64, NumError> {
    let (negative, digits) = match text.as_bytes().first() {
        Some(b'-') => (true, &text[1..]),
        Some(b'+') => (false, &text[1..]),
        _ => (false, text),
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(NumError::Malformed);
    }
    // Saturate: exponents beyond a few hundred already decide the result.
    let mut value: i64 = 0;
    for b in digits.bytes() {
        value = (value * 10 + i64::from(b - b'0')).min(100_000);
    }
    Ok(if negative { -value } else { value })
}

/// Whether a signed Q16.16 raw value fits the `i32` storage.
#[must_use]
pub fn q16_in_range(raw: i64) -> Option<i32> {
    i32::try_from(raw).ok()
}

/// Formats a Q16.16 raw value as a short decimal for diagnostics and HIR dumps.
#[must_use]
pub fn format_q16(raw: i32) -> String {
    let negative = raw < 0;
    let magnitude = i64::from(raw).unsigned_abs();
    let whole = magnitude >> 16;
    let frac = magnitude & 0xffff;
    if frac == 0 {
        return format!("{}{whole}", if negative { "-" } else { "" });
    }
    // The shortest decimal that reads back as the same Q16.16 value; five decimals always do
    // (1/65536 ~ 0.0000153).
    let sign = if negative { "-" } else { "" };
    for digits in 1..=5u32 {
        let scale = 10u64.pow(digits);
        let decimals = (frac * scale + (1 << 15)) >> 16;
        let back = (decimals * 65_536 + scale / 2) / scale;
        if back == frac {
            if decimals >= scale {
                return format!("{sign}{}", whole + 1);
            }
            let text = format!("{decimals:0width$}", width = digits as usize);
            return format!("{sign}{whole}.{}", text.trim_end_matches('0'));
        }
    }
    let decimals = (frac * 100_000 + (1 << 15)) >> 16;
    format!("{sign}{whole}.{decimals:05}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(raw: &str) -> Option<i64> {
        parse_literal(raw).unwrap().q16
    }

    #[test]
    fn decimal_literals_round_half_even_exactly() {
        assert_eq!(q("0"), Some(0));
        assert_eq!(q("1"), Some(65_536));
        assert_eq!(q("0.5"), Some(32_768));
        assert_eq!(q(".5"), Some(32_768));
        assert_eq!(q("5."), Some(5 * 65_536));
        assert_eq!(q("0.1"), Some(6_554));
        assert_eq!(q("1e-1"), Some(6_554));
        assert_eq!(q("2.5e1"), Some(25 * 65_536));
        assert_eq!(q("1_000"), Some(1_000 * 65_536));
        // 1/131072 is exactly half a Q16 step: ties go to even (0), 3/131072 goes to 2.
        assert_eq!(q("0.00000762939453125"), Some(0));
        assert_eq!(q("0.00002288818359375"), Some(2));
        // A tie broken by a digit beyond the exact window rounds up.
        assert_eq!(q("0.000007629394531250000000000000000001"), Some(1));
        assert_eq!(q("32767.99998474121"), Some(i64::from(i32::MAX)));
        assert_eq!(q("32768"), Some(1i64 << 31));
        assert_eq!(q("1e400"), None);
        assert_eq!(q("1e-400"), Some(0));
        assert_eq!(q("0.0000000000000000000000000000000000000001"), Some(0));
    }

    #[test]
    fn integral_flag_and_int_value() {
        let lit = parse_literal("3.0").unwrap();
        assert!(lit.integral);
        assert_eq!(lit.int, Some(3));
        let lit = parse_literal("3e2").unwrap();
        assert_eq!(lit.int, Some(300));
        let lit = parse_literal("2147483647").unwrap();
        assert_eq!(lit.int, Some(i64::from(i32::MAX)));
        assert!(!parse_literal("0.25").unwrap().integral);
        assert_eq!(parse_literal("0x1F").unwrap().int, Some(31));
        assert_eq!(parse_literal("0b101").unwrap().int, Some(5));
        assert_eq!(parse_literal("0o17").unwrap().int, Some(15));
        assert_eq!(parse_literal("0xFFFFFFFFFFFFFFFFFFFF").unwrap().int, None);
        assert_eq!(parse_literal("99999999999999999999").unwrap().int, None);
        assert!(parse_literal("1n").is_err());
        assert!(parse_literal("0x").is_err());
    }

    #[test]
    fn range_and_formatting() {
        assert_eq!(q16_in_range(-(1i64 << 31)), Some(i32::MIN));
        assert_eq!(q16_in_range(1i64 << 31), None);
        assert_eq!(format_q16(65_536), "1");
        assert_eq!(format_q16(6_554), "0.1");
        assert_eq!(format_q16(-32_768), "-0.5");
        assert_eq!(format_q16(1), "0.00002");
    }
}
