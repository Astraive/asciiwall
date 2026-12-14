//! CSS Syntax Level 3 tokenizer (section 4) for the accepted subset.
//!
//! The tokenizer follows the specification's consume algorithms for identifiers, functions,
//! at-keywords, hashes, strings, URLs, numbers, percentages, dimensions, delimiters and
//! punctuation, including escapes and the `+`/`-`/`.` number-start rules. Where the
//! specification recovers from a parse error (unterminated comments and strings, newlines in
//! strings, bad URLs, invalid escapes), this tokenizer reports a coded diagnostic instead:
//! unsupported or malformed input is never silently repaired.
//!
//! Numbers keep their exact decimal value as a Q48 fixed-point `i128` (one rounding from the
//! source text), so later conversions to Q16.16 round once more at most and never depend on
//! floating point.

use crate::diag::{Code, Diagnostic, Span};

/// Largest accepted stylesheet, in bytes.
pub const MAX_SOURCE_BYTES: usize = 256 * 1024;

/// Fractional bits of a token number.
pub const NUMBER_FRACTION_BITS: u32 = 48;

/// Largest significant digit count of a numeric literal.
const MAX_SIGNIFICANT_DIGITS: u32 = 20;

/// A numeric literal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Number {
    /// The value in Q48, rounded half to even from the decimal text; `None` when its magnitude
    /// is 2^60 or more (no accepted value is that large).
    pub q48: Option<i128>,
    /// CSS "integer" type flag: no fraction and no exponent in the source.
    pub integer: bool,
}

impl Number {
    /// The value as Q16.16, rounded half to even; `None` out of range.
    #[must_use]
    pub fn to_q16(self) -> Option<i32> {
        let value = ascii_program::fixed::div_round_half_even(self.q48?, 1 << 32);
        i32::try_from(value).ok()
    }

    /// The exact integer value of an integer literal.
    #[must_use]
    pub fn to_integer(self) -> Option<i32> {
        if !self.integer {
            return None;
        }
        i32::try_from(self.q48? >> NUMBER_FRACTION_BITS).ok()
    }

    /// The value scaled by `numerator / denominator` into a fixed-point value with
    /// `fraction_bits` fractional bits, rounded half to even. `None` when out of `i64` range.
    #[must_use]
    pub fn scaled(self, numerator: i128, denominator: i128, fraction_bits: u32) -> Option<i64> {
        let q48 = self.q48?;
        let product = q48.checked_mul(numerator)?;
        let value = if fraction_bits >= NUMBER_FRACTION_BITS {
            ascii_program::fixed::div_round_half_even(
                product.checked_mul(1i128 << (fraction_bits - NUMBER_FRACTION_BITS))?,
                denominator,
            )
        } else {
            ascii_program::fixed::div_round_half_even(
                product,
                denominator.checked_mul(1i128 << (NUMBER_FRACTION_BITS - fraction_bits))?,
            )
        };
        i64::try_from(value).ok()
    }

    /// Whether the value is exactly zero.
    #[must_use]
    pub fn is_zero(self) -> bool {
        self.q48 == Some(0)
    }

    /// Whether the value is negative.
    #[must_use]
    pub fn is_negative(self) -> bool {
        self.q48.is_some_and(|value| value < 0)
    }
}

/// Token kinds of CSS Syntax Level 3.
#[derive(Clone, Debug, PartialEq)]
pub enum TokenKind {
    Ident(String),
    /// A function name; the `(` is part of the token.
    Function(String),
    AtKeyword(String),
    /// `#name`; `id` is the specification's "id" type flag.
    Hash {
        value: String,
        id: bool,
    },
    String(String),
    Url(String),
    Delim(char),
    Number(Number),
    Percentage(Number),
    Dimension(Number, String),
    Whitespace,
    Cdo,
    Cdc,
    Colon,
    Semicolon,
    Comma,
    LeftBracket,
    RightBracket,
    LeftParen,
    RightParen,
    LeftBrace,
    RightBrace,
}

/// A token and its source span.
#[derive(Clone, Debug, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
}

struct Cursor<'a> {
    source: &'a str,
    position: usize,
}

const REPLACEMENT: char = '\u{fffd}';

fn is_newline(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{c}')
}

fn is_whitespace(c: char) -> bool {
    matches!(c, ' ' | '\t') || is_newline(c)
}

fn is_name_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || !c.is_ascii()
}

fn is_name(c: char) -> bool {
    is_name_start(c) || c.is_ascii_digit() || c == '-'
}

impl<'a> Cursor<'a> {
    fn peek_at(&self, offset: usize) -> Option<char> {
        self.source[self.position..].chars().nth(offset)
    }

    fn peek(&self) -> Option<char> {
        self.peek_at(0)
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.position += c.len_utf8();
        Some(c)
    }

    fn span_from(&self, start: usize) -> Span {
        Span::new(start as u32, self.position as u32)
    }

    fn starts_with(&self, text: &str) -> bool {
        self.source[self.position..].starts_with(text)
    }

    /// Specification: "two code points are a valid escape".
    fn valid_escape_at(&self, offset: usize) -> bool {
        self.peek_at(offset) == Some('\\')
            && self.peek_at(offset + 1).is_some_and(|c| !is_newline(c))
    }

    /// Specification: "three code points would start an ident sequence".
    fn starts_ident_at(&self, offset: usize) -> bool {
        match self.peek_at(offset) {
            Some('-') => {
                self.peek_at(offset + 1)
                    .is_some_and(|c| is_name_start(c) || c == '-')
                    || self.valid_escape_at(offset + 1)
            }
            Some(c) if is_name_start(c) => true,
            Some('\\') => self.valid_escape_at(offset),
            _ => false,
        }
    }

    /// Specification: "three code points would start a number".
    fn starts_number_at(&self, offset: usize) -> bool {
        match self.peek_at(offset) {
            Some('+' | '-') => match self.peek_at(offset + 1) {
                Some(c) if c.is_ascii_digit() => true,
                Some('.') => self.peek_at(offset + 2).is_some_and(|c| c.is_ascii_digit()),
                _ => false,
            },
            Some('.') => self.peek_at(offset + 1).is_some_and(|c| c.is_ascii_digit()),
            Some(c) => c.is_ascii_digit(),
            None => false,
        }
    }
}

/// Tokenizes `source`. Comments are dropped; whitespace runs become one `Whitespace` token.
///
/// # Errors
///
/// `SDK-CSS001` when the source exceeds [`MAX_SOURCE_BYTES`]; `SDK-CSS003` for unterminated
/// comments, strings or URLs, newlines inside strings, invalid escapes and over-long numbers.
pub fn tokenize(source: &str) -> Result<Vec<Token>, Diagnostic> {
    if source.len() > MAX_SOURCE_BYTES {
        return Err(Diagnostic::new(
            Code::SourceTooLarge,
            Span::new(
                MAX_SOURCE_BYTES as u32,
                source.len().min(u32::MAX as usize) as u32,
            ),
            format!(
                "stylesheet is {} bytes; the limit is {MAX_SOURCE_BYTES} bytes (256 KiB)",
                source.len()
            ),
        ));
    }
    let mut cursor = Cursor {
        source,
        position: 0,
    };
    let mut tokens = Vec::new();
    while cursor.peek().is_some() {
        if let Some(token) = next_token(&mut cursor)? {
            tokens.push(token);
        }
    }
    Ok(tokens)
}

fn syntax(span: Span, message: &str) -> Diagnostic {
    Diagnostic::new(Code::Syntax, span, message)
}

fn next_token(cursor: &mut Cursor<'_>) -> Result<Option<Token>, Diagnostic> {
    let start = cursor.position;
    if cursor.starts_with("/*") {
        match cursor.source[start + 2..].find("*/") {
            Some(end) => {
                cursor.position = start + 2 + end + 2;
                return Ok(None);
            }
            None => {
                cursor.position = cursor.source.len();
                return Err(syntax(cursor.span_from(start), "unterminated comment"));
            }
        }
    }
    let Some(c) = cursor.peek() else {
        return Ok(None);
    };
    let kind = match c {
        c if is_whitespace(c) => {
            while cursor.peek().is_some_and(is_whitespace) {
                cursor.bump();
            }
            TokenKind::Whitespace
        }
        '"' | '\'' => {
            cursor.bump();
            TokenKind::String(consume_string(cursor, c, start)?)
        }
        '#' => {
            cursor.bump();
            if cursor.peek().is_some_and(is_name) || cursor.valid_escape_at(0) {
                let id = cursor.starts_ident_at(0);
                TokenKind::Hash {
                    value: consume_name(cursor)?,
                    id,
                }
            } else {
                TokenKind::Delim('#')
            }
        }
        '(' => single(cursor, TokenKind::LeftParen),
        ')' => single(cursor, TokenKind::RightParen),
        '[' => single(cursor, TokenKind::LeftBracket),
        ']' => single(cursor, TokenKind::RightBracket),
        '{' => single(cursor, TokenKind::LeftBrace),
        '}' => single(cursor, TokenKind::RightBrace),
        ',' => single(cursor, TokenKind::Comma),
        ':' => single(cursor, TokenKind::Colon),
        ';' => single(cursor, TokenKind::Semicolon),
        '+' | '.' if cursor.starts_number_at(0) => consume_numeric(cursor, start)?,
        '-' if cursor.starts_number_at(0) => consume_numeric(cursor, start)?,
        '-' if cursor.starts_with("-->") => {
            cursor.position += 3;
            TokenKind::Cdc
        }
        '-' if cursor.starts_ident_at(0) => consume_ident_like(cursor, start)?,
        '<' if cursor.starts_with("<!--") => {
            cursor.position += 4;
            TokenKind::Cdo
        }
        '@' => {
            cursor.bump();
            if cursor.starts_ident_at(0) {
                TokenKind::AtKeyword(consume_name(cursor)?)
            } else {
                TokenKind::Delim('@')
            }
        }
        '\\' => {
            if cursor.valid_escape_at(0) {
                consume_ident_like(cursor, start)?
            } else {
                cursor.bump();
                return Err(syntax(cursor.span_from(start), "invalid escape"));
            }
        }
        c if c.is_ascii_digit() => consume_numeric(cursor, start)?,
        c if is_name_start(c) => consume_ident_like(cursor, start)?,
        '\0' => {
            cursor.bump();
            TokenKind::Delim(REPLACEMENT)
        }
        other => {
            cursor.bump();
            TokenKind::Delim(other)
        }
    };
    Ok(Some(Token {
        kind,
        span: cursor.span_from(start),
    }))
}

fn single(cursor: &mut Cursor<'_>, kind: TokenKind) -> TokenKind {
    cursor.bump();
    kind
}

/// Specification 4.3.7: consume an escaped code point (after the backslash).
fn consume_escape(cursor: &mut Cursor<'_>) -> char {
    let Some(c) = cursor.bump() else {
        return REPLACEMENT;
    };
    if c.is_ascii_hexdigit() {
        let mut value = c.to_digit(16).unwrap_or(0);
        let mut count = 1;
        while count < 6 && cursor.peek().is_some_and(|c| c.is_ascii_hexdigit()) {
            value = value * 16 + cursor.bump().and_then(|c| c.to_digit(16)).unwrap_or(0);
            count += 1;
        }
        if cursor.peek().is_some_and(is_whitespace) {
            if cursor.starts_with("\r\n") {
                cursor.position += 2;
            } else {
                cursor.bump();
            }
        }
        match char::from_u32(value) {
            Some(c) if value != 0 => c,
            _ => REPLACEMENT,
        }
    } else {
        c
    }
}

fn consume_name(cursor: &mut Cursor<'_>) -> Result<String, Diagnostic> {
    let mut name = String::new();
    loop {
        match cursor.peek() {
            Some(c) if is_name(c) => {
                cursor.bump();
                name.push(c);
            }
            Some('\\') if cursor.valid_escape_at(0) => {
                cursor.bump();
                name.push(consume_escape(cursor));
            }
            Some('\0') => {
                cursor.bump();
                name.push(REPLACEMENT);
            }
            _ => return Ok(name),
        }
    }
}

fn consume_string(
    cursor: &mut Cursor<'_>,
    quote: char,
    start: usize,
) -> Result<String, Diagnostic> {
    let mut value = String::new();
    loop {
        match cursor.peek() {
            None => return Err(syntax(cursor.span_from(start), "unterminated string")),
            Some(c) if c == quote => {
                cursor.bump();
                return Ok(value);
            }
            Some(c) if is_newline(c) => {
                return Err(syntax(
                    cursor.span_from(start),
                    "newline in string; escape it with a backslash",
                ));
            }
            Some('\\') => {
                cursor.bump();
                match cursor.peek() {
                    None => {}
                    Some(c) if is_newline(c) => {
                        if cursor.starts_with("\r\n") {
                            cursor.position += 2;
                        } else {
                            cursor.bump();
                        }
                    }
                    Some(_) => value.push(consume_escape(cursor)),
                }
            }
            Some('\0') => {
                cursor.bump();
                value.push(REPLACEMENT);
            }
            Some(c) => {
                cursor.bump();
                value.push(c);
            }
        }
    }
}

fn consume_ident_like(cursor: &mut Cursor<'_>, start: usize) -> Result<TokenKind, Diagnostic> {
    let name = consume_name(cursor)?;
    if cursor.peek() != Some('(') {
        return Ok(TokenKind::Ident(name));
    }
    cursor.bump();
    if name.eq_ignore_ascii_case("url") {
        // A quoted URL is an ordinary function; an unquoted one is a URL token.
        let mut lookahead = 0;
        while cursor.peek_at(lookahead).is_some_and(is_whitespace) {
            lookahead += 1;
        }
        if !matches!(cursor.peek_at(lookahead), Some('"' | '\'')) {
            return consume_url(cursor, start);
        }
    }
    Ok(TokenKind::Function(name))
}

fn consume_url(cursor: &mut Cursor<'_>, start: usize) -> Result<TokenKind, Diagnostic> {
    while cursor.peek().is_some_and(is_whitespace) {
        cursor.bump();
    }
    let mut value = String::new();
    loop {
        match cursor.bump() {
            None => return Err(syntax(cursor.span_from(start), "unterminated url()")),
            Some(')') => return Ok(TokenKind::Url(value)),
            Some(c) if is_whitespace(c) => {
                while cursor.peek().is_some_and(is_whitespace) {
                    cursor.bump();
                }
                if cursor.bump() == Some(')') {
                    return Ok(TokenKind::Url(value));
                }
                return Err(syntax(cursor.span_from(start), "malformed url()"));
            }
            Some('"' | '\'' | '(') => {
                return Err(syntax(cursor.span_from(start), "malformed url()"));
            }
            Some('\\') => {
                if cursor.peek().is_some_and(|c| !is_newline(c)) {
                    value.push(consume_escape(cursor));
                } else {
                    return Err(syntax(cursor.span_from(start), "malformed url()"));
                }
            }
            Some(c) => value.push(c),
        }
    }
}

fn consume_numeric(cursor: &mut Cursor<'_>, start: usize) -> Result<TokenKind, Diagnostic> {
    let number = consume_number(cursor, start)?;
    if cursor.starts_ident_at(0) {
        let unit = consume_name(cursor)?;
        return Ok(TokenKind::Dimension(number, unit));
    }
    if cursor.peek() == Some('%') {
        cursor.bump();
        return Ok(TokenKind::Percentage(number));
    }
    Ok(TokenKind::Number(number))
}

/// Specification 4.3.12 and 4.3.13: consume a number and convert it exactly.
fn consume_number(cursor: &mut Cursor<'_>, start: usize) -> Result<Number, Diagnostic> {
    let mut negative = false;
    if let Some(sign @ ('+' | '-')) = cursor.peek() {
        negative = sign == '-';
        cursor.bump();
    }
    let mut digits: u128 = 0;
    let mut significant = 0u32;
    let mut exponent: i64 = 0;
    let mut integer = true;
    let mut push = |digit: u32, fraction: bool, exponent: &mut i64| -> bool {
        if digits == 0 && digit == 0 {
            if fraction {
                *exponent -= 1;
            }
            return true;
        }
        if significant >= MAX_SIGNIFICANT_DIGITS {
            return false;
        }
        digits = digits * 10 + u128::from(digit);
        significant += 1;
        if fraction {
            *exponent -= 1;
        }
        true
    };
    let mut too_long = false;
    while let Some(c) = cursor.peek().filter(char::is_ascii_digit) {
        cursor.bump();
        too_long |= !push(c.to_digit(10).unwrap_or(0), false, &mut exponent);
    }
    if cursor.peek() == Some('.') && cursor.peek_at(1).is_some_and(|c| c.is_ascii_digit()) {
        integer = false;
        cursor.bump();
        while let Some(c) = cursor.peek().filter(char::is_ascii_digit) {
            cursor.bump();
            too_long |= !push(c.to_digit(10).unwrap_or(0), true, &mut exponent);
        }
    }
    if matches!(cursor.peek(), Some('e' | 'E')) {
        let signed = matches!(cursor.peek_at(1), Some('+' | '-'));
        let digit_at = if signed { 2 } else { 1 };
        if cursor.peek_at(digit_at).is_some_and(|c| c.is_ascii_digit()) {
            integer = false;
            cursor.bump();
            let mut exponent_negative = false;
            if signed {
                exponent_negative = cursor.bump() == Some('-');
            }
            let mut value: i64 = 0;
            while let Some(c) = cursor.peek().filter(char::is_ascii_digit) {
                cursor.bump();
                value = (value * 10 + i64::from(c.to_digit(10).unwrap_or(0))).min(100_000);
            }
            exponent += if exponent_negative { -value } else { value };
        }
    }
    if too_long {
        return Err(syntax(
            cursor.span_from(start),
            "number has more than 20 significant digits",
        ));
    }
    Ok(Number {
        q48: decimal_to_q48(negative, digits, exponent),
        integer,
    })
}

/// `digits * 10^exponent` in Q48, rounded half to even; `None` at magnitudes of 2^60 or more.
fn decimal_to_q48(negative: bool, digits: u128, exponent: i64) -> Option<i128> {
    if digits == 0 {
        return Some(0);
    }
    let digits = i128::try_from(digits).ok()?;
    let value = if exponent >= 0 {
        if exponent > 20 {
            return None;
        }
        digits
            .checked_mul(10i128.pow(exponent as u32))?
            .checked_mul(1i128 << NUMBER_FRACTION_BITS)?
    } else {
        let places = exponent.unsigned_abs();
        // digits < 10^20 < 2^67, so digits * 2^48 < 2^115 always fits.
        let scaled = digits.checked_mul(1i128 << NUMBER_FRACTION_BITS)?;
        if places > 38 {
            0
        } else {
            ascii_program::fixed::div_round_half_even(scaled, 10i128.pow(places as u32))
        }
    };
    if value >= 1i128 << 108 {
        return None;
    }
    Some(if negative { -value } else { value })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(source: &str) -> Vec<TokenKind> {
        tokenize(source)
            .unwrap()
            .into_iter()
            .map(|token| token.kind)
            .collect()
    }

    fn num(source: &str) -> Number {
        match kinds(source).remove(0) {
            TokenKind::Number(number)
            | TokenKind::Percentage(number)
            | TokenKind::Dimension(number, _) => number,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn tokens_follow_css_syntax_level_3() {
        assert_eq!(
            kinds("#id .c:root{a:1px}"),
            vec![
                TokenKind::Hash {
                    value: "id".into(),
                    id: true
                },
                TokenKind::Whitespace,
                TokenKind::Delim('.'),
                TokenKind::Ident("c".into()),
                TokenKind::Colon,
                TokenKind::Ident("root".into()),
                TokenKind::LeftBrace,
                TokenKind::Ident("a".into()),
                TokenKind::Colon,
                TokenKind::Dimension(num("1"), "px".into()),
                TokenKind::RightBrace,
            ]
        );
        assert_eq!(
            kinds("--x calc( @media 50% #1a"),
            vec![
                TokenKind::Ident("--x".into()),
                TokenKind::Whitespace,
                TokenKind::Function("calc".into()),
                TokenKind::Whitespace,
                TokenKind::AtKeyword("media".into()),
                TokenKind::Whitespace,
                TokenKind::Percentage(num("50")),
                TokenKind::Whitespace,
                TokenKind::Hash {
                    value: "1a".into(),
                    id: false
                },
            ]
        );
        assert_eq!(kinds("<!-- -->")[0], TokenKind::Cdo);
        assert_eq!(kinds("a/* c */b").len(), 2);
        assert_eq!(kinds("url(x.png)"), vec![TokenKind::Url("x.png".into())]);
        assert_eq!(kinds("url( \"x\" )")[0], TokenKind::Function("url".into()));
        assert_eq!(kinds("\\61 b")[0], TokenKind::Ident("ab".into()));
        assert_eq!(kinds("'a\\\nb'")[0], TokenKind::String("ab".into()));
        assert_eq!(kinds("'\\2a'")[0], TokenKind::String("*".into()));
        assert_eq!(kinds("-moz")[0], TokenKind::Ident("-moz".into()));
        assert_eq!(kinds("- x")[0], TokenKind::Delim('-'));
        assert_eq!(kinds("+.5")[0], TokenKind::Number(num(".5")));
        assert_eq!(
            kinds("1e3px")[0],
            TokenKind::Dimension(num("1000.0"), "px".into()),
            "an exponent makes a number-type literal"
        );
    }

    #[test]
    fn numbers_convert_exactly() {
        assert_eq!(num("1.5").to_q16(), Some(98_304));
        assert_eq!(num("-0.25").to_q16(), Some(-16_384));
        assert_eq!(num("1e-1").to_q16(), Some(6_554));
        assert_eq!(num("32767").to_q16(), Some(32_767 << 16));
        assert_eq!(num("40000").to_q16(), None);
        assert_eq!(num("12").to_integer(), Some(12));
        assert_eq!(num("12.0").to_integer(), None);
        assert!(!num("1e2").integer);
        assert_eq!(num("1e30").q48, None);
        assert_eq!(num("1e-60").q48, Some(0));
        assert_eq!(num("0.000000000000000000000000001").q48, Some(0));
        assert_eq!(num("1.5").scaled(1, 1, 20), Some(3 << 19));
    }

    #[test]
    fn malformed_input_is_a_coded_error() {
        for (source, message) in [
            ("/* open", "unterminated comment"),
            ("'open", "unterminated string"),
            ("'a\nb'", "newline in string"),
            ("url(a b)", "malformed url()"),
            ("\\\n", "invalid escape"),
            ("123456789012345678901", "significant digits"),
        ] {
            let error = tokenize(source).unwrap_err();
            assert_eq!(error.code, Code::Syntax, "{source}");
            assert!(
                error.message.contains(message),
                "{source}: {}",
                error.message
            );
        }
        let large = "a".repeat(MAX_SOURCE_BYTES + 1);
        assert_eq!(tokenize(&large).unwrap_err().code, Code::SourceTooLarge);
        assert!(tokenize(&"a".repeat(MAX_SOURCE_BYTES)).is_ok());
    }
}
