//! Colour values: hex, the CSS named colours, `transparent`, `rgb()`/`rgba()`, `hsl()`/`hsla()`,
//! `hwb()`, `oklab()`, `oklch()`, and the colour-space parsing of `color-mix()`.
//!
//! Colour functions take constant arguments and fold to sRGBA8 at compile time through
//! [`ascii_program::color`], the same fixed-point code the engine uses for runtime mixes.

use ascii_program::color::{
    self as engine, MixSpace, Oklab, Oklch, Rgba8, UNIT, UNIT_BITS, hsl_to_srgb8, hwb_to_srgb8,
};

use crate::css::parser::{Cv, Function, span_of, trim};
use crate::css::tokenizer::{Number, TokenKind};
use crate::diagnostics::{Code, Diagnostic, Span};

/// `180 / pi` scaled by 10^18, for radians to degrees.
const DEGREES_PER_RADIAN_E18: i128 = 57_295_779_513_082_320_877;
const E18: i128 = 1_000_000_000_000_000_000;

/// The CSS Color Level 4 named colours (sorted; `transparent` is separate).
pub const NAMED_COLORS: [(&str, [u8; 3]); 148] = [
    ("aliceblue", [0xf0, 0xf8, 0xff]),
    ("antiquewhite", [0xfa, 0xeb, 0xd7]),
    ("aqua", [0x00, 0xff, 0xff]),
    ("aquamarine", [0x7f, 0xff, 0xd4]),
    ("azure", [0xf0, 0xff, 0xff]),
    ("beige", [0xf5, 0xf5, 0xdc]),
    ("bisque", [0xff, 0xe4, 0xc4]),
    ("black", [0x00, 0x00, 0x00]),
    ("blanchedalmond", [0xff, 0xeb, 0xcd]),
    ("blue", [0x00, 0x00, 0xff]),
    ("blueviolet", [0x8a, 0x2b, 0xe2]),
    ("brown", [0xa5, 0x2a, 0x2a]),
    ("burlywood", [0xde, 0xb8, 0x87]),
    ("cadetblue", [0x5f, 0x9e, 0xa0]),
    ("chartreuse", [0x7f, 0xff, 0x00]),
    ("chocolate", [0xd2, 0x69, 0x1e]),
    ("coral", [0xff, 0x7f, 0x50]),
    ("cornflowerblue", [0x64, 0x95, 0xed]),
    ("cornsilk", [0xff, 0xf8, 0xdc]),
    ("crimson", [0xdc, 0x14, 0x3c]),
    ("cyan", [0x00, 0xff, 0xff]),
    ("darkblue", [0x00, 0x00, 0x8b]),
    ("darkcyan", [0x00, 0x8b, 0x8b]),
    ("darkgoldenrod", [0xb8, 0x86, 0x0b]),
    ("darkgray", [0xa9, 0xa9, 0xa9]),
    ("darkgreen", [0x00, 0x64, 0x00]),
    ("darkgrey", [0xa9, 0xa9, 0xa9]),
    ("darkkhaki", [0xbd, 0xb7, 0x6b]),
    ("darkmagenta", [0x8b, 0x00, 0x8b]),
    ("darkolivegreen", [0x55, 0x6b, 0x2f]),
    ("darkorange", [0xff, 0x8c, 0x00]),
    ("darkorchid", [0x99, 0x32, 0xcc]),
    ("darkred", [0x8b, 0x00, 0x00]),
    ("darksalmon", [0xe9, 0x96, 0x7a]),
    ("darkseagreen", [0x8f, 0xbc, 0x8f]),
    ("darkslateblue", [0x48, 0x3d, 0x8b]),
    ("darkslategray", [0x2f, 0x4f, 0x4f]),
    ("darkslategrey", [0x2f, 0x4f, 0x4f]),
    ("darkturquoise", [0x00, 0xce, 0xd1]),
    ("darkviolet", [0x94, 0x00, 0xd3]),
    ("deeppink", [0xff, 0x14, 0x93]),
    ("deepskyblue", [0x00, 0xbf, 0xff]),
    ("dimgray", [0x69, 0x69, 0x69]),
    ("dimgrey", [0x69, 0x69, 0x69]),
    ("dodgerblue", [0x1e, 0x90, 0xff]),
    ("firebrick", [0xb2, 0x22, 0x22]),
    ("floralwhite", [0xff, 0xfa, 0xf0]),
    ("forestgreen", [0x22, 0x8b, 0x22]),
    ("fuchsia", [0xff, 0x00, 0xff]),
    ("gainsboro", [0xdc, 0xdc, 0xdc]),
    ("ghostwhite", [0xf8, 0xf8, 0xff]),
    ("gold", [0xff, 0xd7, 0x00]),
    ("goldenrod", [0xda, 0xa5, 0x20]),
    ("gray", [0x80, 0x80, 0x80]),
    ("green", [0x00, 0x80, 0x00]),
    ("greenyellow", [0xad, 0xff, 0x2f]),
    ("grey", [0x80, 0x80, 0x80]),
    ("honeydew", [0xf0, 0xff, 0xf0]),
    ("hotpink", [0xff, 0x69, 0xb4]),
    ("indianred", [0xcd, 0x5c, 0x5c]),
    ("indigo", [0x4b, 0x00, 0x82]),
    ("ivory", [0xff, 0xff, 0xf0]),
    ("khaki", [0xf0, 0xe6, 0x8c]),
    ("lavender", [0xe6, 0xe6, 0xfa]),
    ("lavenderblush", [0xff, 0xf0, 0xf5]),
    ("lawngreen", [0x7c, 0xfc, 0x00]),
    ("lemonchiffon", [0xff, 0xfa, 0xcd]),
    ("lightblue", [0xad, 0xd8, 0xe6]),
    ("lightcoral", [0xf0, 0x80, 0x80]),
    ("lightcyan", [0xe0, 0xff, 0xff]),
    ("lightgoldenrodyellow", [0xfa, 0xfa, 0xd2]),
    ("lightgray", [0xd3, 0xd3, 0xd3]),
    ("lightgreen", [0x90, 0xee, 0x90]),
    ("lightgrey", [0xd3, 0xd3, 0xd3]),
    ("lightpink", [0xff, 0xb6, 0xc1]),
    ("lightsalmon", [0xff, 0xa0, 0x7a]),
    ("lightseagreen", [0x20, 0xb2, 0xaa]),
    ("lightskyblue", [0x87, 0xce, 0xfa]),
    ("lightslategray", [0x77, 0x88, 0x99]),
    ("lightslategrey", [0x77, 0x88, 0x99]),
    ("lightsteelblue", [0xb0, 0xc4, 0xde]),
    ("lightyellow", [0xff, 0xff, 0xe0]),
    ("lime", [0x00, 0xff, 0x00]),
    ("limegreen", [0x32, 0xcd, 0x32]),
    ("linen", [0xfa, 0xf0, 0xe6]),
    ("magenta", [0xff, 0x00, 0xff]),
    ("maroon", [0x80, 0x00, 0x00]),
    ("mediumaquamarine", [0x66, 0xcd, 0xaa]),
    ("mediumblue", [0x00, 0x00, 0xcd]),
    ("mediumorchid", [0xba, 0x55, 0xd3]),
    ("mediumpurple", [0x93, 0x70, 0xdb]),
    ("mediumseagreen", [0x3c, 0xb3, 0x71]),
    ("mediumslateblue", [0x7b, 0x68, 0xee]),
    ("mediumspringgreen", [0x00, 0xfa, 0x9a]),
    ("mediumturquoise", [0x48, 0xd1, 0xcc]),
    ("mediumvioletred", [0xc7, 0x15, 0x85]),
    ("midnightblue", [0x19, 0x19, 0x70]),
    ("mintcream", [0xf5, 0xff, 0xfa]),
    ("mistyrose", [0xff, 0xe4, 0xe1]),
    ("moccasin", [0xff, 0xe4, 0xb5]),
    ("navajowhite", [0xff, 0xde, 0xad]),
    ("navy", [0x00, 0x00, 0x80]),
    ("oldlace", [0xfd, 0xf5, 0xe6]),
    ("olive", [0x80, 0x80, 0x00]),
    ("olivedrab", [0x6b, 0x8e, 0x23]),
    ("orange", [0xff, 0xa5, 0x00]),
    ("orangered", [0xff, 0x45, 0x00]),
    ("orchid", [0xda, 0x70, 0xd6]),
    ("palegoldenrod", [0xee, 0xe8, 0xaa]),
    ("palegreen", [0x98, 0xfb, 0x98]),
    ("paleturquoise", [0xaf, 0xee, 0xee]),
    ("palevioletred", [0xdb, 0x70, 0x93]),
    ("papayawhip", [0xff, 0xef, 0xd5]),
    ("peachpuff", [0xff, 0xda, 0xb9]),
    ("peru", [0xcd, 0x85, 0x3f]),
    ("pink", [0xff, 0xc0, 0xcb]),
    ("plum", [0xdd, 0xa0, 0xdd]),
    ("powderblue", [0xb0, 0xe0, 0xe6]),
    ("purple", [0x80, 0x00, 0x80]),
    ("rebeccapurple", [0x66, 0x33, 0x99]),
    ("red", [0xff, 0x00, 0x00]),
    ("rosybrown", [0xbc, 0x8f, 0x8f]),
    ("royalblue", [0x41, 0x69, 0xe1]),
    ("saddlebrown", [0x8b, 0x45, 0x13]),
    ("salmon", [0xfa, 0x80, 0x72]),
    ("sandybrown", [0xf4, 0xa4, 0x60]),
    ("seagreen", [0x2e, 0x8b, 0x57]),
    ("seashell", [0xff, 0xf5, 0xee]),
    ("sienna", [0xa0, 0x52, 0x2d]),
    ("silver", [0xc0, 0xc0, 0xc0]),
    ("skyblue", [0x87, 0xce, 0xeb]),
    ("slateblue", [0x6a, 0x5a, 0xcd]),
    ("slategray", [0x70, 0x80, 0x90]),
    ("slategrey", [0x70, 0x80, 0x90]),
    ("snow", [0xff, 0xfa, 0xfa]),
    ("springgreen", [0x00, 0xff, 0x7f]),
    ("steelblue", [0x46, 0x82, 0xb4]),
    ("tan", [0xd2, 0xb4, 0x8c]),
    ("teal", [0x00, 0x80, 0x80]),
    ("thistle", [0xd8, 0xbf, 0xd8]),
    ("tomato", [0xff, 0x63, 0x47]),
    ("turquoise", [0x40, 0xe0, 0xd0]),
    ("violet", [0xee, 0x82, 0xee]),
    ("wheat", [0xf5, 0xde, 0xb3]),
    ("white", [0xff, 0xff, 0xff]),
    ("whitesmoke", [0xf5, 0xf5, 0xf5]),
    ("yellow", [0xff, 0xff, 0x00]),
    ("yellowgreen", [0x9a, 0xcd, 0x32]),
];

/// A named colour or `transparent` (ASCII case-insensitive).
#[must_use]
pub fn named(name: &str) -> Option<Rgba8> {
    let lower = name.to_ascii_lowercase();
    if lower == "transparent" {
        return Some([0, 0, 0, 0]);
    }
    NAMED_COLORS
        .binary_search_by(|(candidate, _)| (*candidate).cmp(lower.as_str()))
        .ok()
        .map(|index| {
            let [r, g, b] = NAMED_COLORS[index].1;
            [r, g, b, 255]
        })
}

/// A hex colour (`#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`).
#[must_use]
pub fn hex(text: &str) -> Option<Rgba8> {
    let digits: Vec<u8> = text
        .chars()
        .map(|c| c.to_digit(16).map(|d| d as u8))
        .collect::<Option<_>>()?;
    let pair = |i: usize| digits[i] * 16 + digits[i + 1];
    match digits.len() {
        3 | 4 => {
            let alpha = if digits.len() == 4 {
                digits[3] * 17
            } else {
                255
            };
            Some([digits[0] * 17, digits[1] * 17, digits[2] * 17, alpha])
        }
        6 | 8 => {
            let alpha = if digits.len() == 8 { pair(6) } else { 255 };
            Some([pair(0), pair(2), pair(4), alpha])
        }
        _ => None,
    }
}

fn invalid(span: Span, message: impl Into<String>) -> Diagnostic {
    Diagnostic::error(Code::Css018, span, message)
}

/// One argument of a colour function.
#[derive(Clone, Copy, Debug)]
enum Arg {
    Number(Number),
    Percent(Number),
    Angle(Number, AngleUnit),
    None,
}

#[derive(Clone, Copy, Debug)]
enum AngleUnit {
    Deg,
    Rad,
    Turn,
}

struct Args {
    values: Vec<(Arg, Span)>,
    alpha: Option<(Arg, Span)>,
}

fn arg(value: &Cv) -> Result<Arg, Diagnostic> {
    let span = value.span();
    match value {
        Cv::Token(token) => match &token.kind {
            TokenKind::Number(number) => Ok(Arg::Number(*number)),
            TokenKind::Percentage(number) => Ok(Arg::Percent(*number)),
            TokenKind::Dimension(number, unit) => match unit.to_ascii_lowercase().as_str() {
                "deg" => Ok(Arg::Angle(*number, AngleUnit::Deg)),
                "rad" => Ok(Arg::Angle(*number, AngleUnit::Rad)),
                "turn" => Ok(Arg::Angle(*number, AngleUnit::Turn)),
                other => Err(Diagnostic::error(
                    Code::Css007,
                    span,
                    format!("`{other}` is not a colour component unit"),
                )),
            },
            TokenKind::Ident(word) if word.eq_ignore_ascii_case("none") => Ok(Arg::None),
            _ => Err(invalid(
                span,
                "colour components are numbers, percentages or angles",
            )),
        },
        Cv::Function(function) => Err(invalid(
            span,
            format!(
                "colour function arguments must be constant, not `{}()`",
                function.name
            ),
        )
        .with_help("mix runtime colours with color-mix(in srgb | oklab | oklch, ...)")),
        Cv::Block(_) => Err(invalid(span, "unexpected block in a colour function")),
    }
}

/// Splits modern (`a b c / alpha`) and legacy (`a, b, c, alpha`) argument syntax.
fn args(function: &Function, legacy_allowed: bool) -> Result<Args, Diagnostic> {
    let items = trim(&function.args);
    let commas = items
        .iter()
        .filter(|value| value.kind() == Some(&TokenKind::Comma))
        .count();
    let mut values = Vec::new();
    let mut alpha = None;
    if commas > 0 {
        if !legacy_allowed {
            return Err(invalid(
                function.span,
                "this colour function takes space-separated arguments",
            ));
        }
        for part in items.split(|value| value.kind() == Some(&TokenKind::Comma)) {
            let part = trim(part);
            if part.len() != 1 {
                return Err(invalid(
                    span_of(part, function.span),
                    "expected one value per argument",
                ));
            }
            values.push((arg(&part[0])?, part[0].span()));
        }
        if values.len() == 4 {
            alpha = values.pop();
        }
        if values
            .iter()
            .chain(alpha.iter())
            .any(|(arg, _)| matches!(arg, Arg::None))
        {
            return Err(invalid(
                function.span,
                "`none` is not allowed in the legacy comma syntax",
            ));
        }
    } else {
        let mut after_slash = false;
        for value in items.iter().filter(|value| !value.is_whitespace()) {
            if value.is_delim('/') {
                if after_slash {
                    return Err(invalid(
                        value.span(),
                        "more than one `/` in a colour function",
                    ));
                }
                after_slash = true;
                continue;
            }
            let parsed = (arg(value)?, value.span());
            if after_slash {
                if alpha.is_some() {
                    return Err(invalid(value.span(), "expected one alpha value after `/`"));
                }
                alpha = Some(parsed);
            } else {
                values.push(parsed);
            }
        }
        if after_slash && alpha.is_none() {
            return Err(invalid(function.span, "missing alpha value after `/`"));
        }
    }
    if values.len() != 3 {
        return Err(invalid(
            function.span,
            format!(
                "`{}()` takes three components and an optional alpha",
                function.name
            ),
        ));
    }
    Ok(Args { values, alpha })
}

fn out_of_range(span: Span) -> Diagnostic {
    invalid(span, "colour component is out of range")
}

/// A number or percentage as a Q8.24 unit fraction ([`UNIT`]), where 100% equals
/// `percent_full.0 / percent_full.1`.
fn unit_fraction(arg: Arg, span: Span, percent_full: (i128, i128)) -> Result<i64, Diagnostic> {
    match arg {
        Arg::Number(number) => number
            .scaled(1, 1, UNIT_BITS)
            .ok_or_else(|| out_of_range(span)),
        Arg::Percent(number) => number
            .scaled(percent_full.0, percent_full.1 * 100, UNIT_BITS)
            .ok_or_else(|| out_of_range(span)),
        Arg::None => Ok(0),
        Arg::Angle(..) => Err(invalid(span, "an angle is not valid here")),
    }
}

/// A hue in Q16.16 degrees.
fn hue(arg: Arg, span: Span) -> Result<i64, Diagnostic> {
    let scaled = match arg {
        Arg::Number(number) | Arg::Angle(number, AngleUnit::Deg) => number.scaled(1, 1, 16),
        Arg::Angle(number, AngleUnit::Rad) => number.scaled(DEGREES_PER_RADIAN_E18, E18, 16),
        Arg::Angle(number, AngleUnit::Turn) => number.scaled(360, 1, 16),
        Arg::None => Some(0),
        Arg::Percent(_) => return Err(invalid(span, "a hue is a number or an angle")),
    };
    scaled
        .map(engine::normalize_degrees)
        .ok_or_else(|| out_of_range(span))
}

fn alpha(args: &Args) -> Result<u8, Diagnostic> {
    match args.alpha {
        None => Ok(255),
        Some((arg, span)) => {
            let unit = unit_fraction(arg, span, (1, 1))?;
            Ok(engine::unit_to_u8(unit))
        }
    }
}

fn rgb_channel(arg: Arg, span: Span) -> Result<u8, Diagnostic> {
    let q16 = match arg {
        Arg::Number(number) => number.scaled(1, 1, 16),
        Arg::Percent(number) => number.scaled(255, 100, 16),
        Arg::None => Some(0),
        Arg::Angle(..) => return Err(invalid(span, "an angle is not an rgb() channel")),
    }
    .ok_or_else(|| out_of_range(span))?;
    let rounded = ascii_program::fixed::div_round(i128::from(q16), 1 << 16);
    Ok(rounded.clamp(0, 255) as u8)
}

/// Folds a constant colour function. `Ok(None)` when `function` is not a colour function.
///
/// # Errors
///
/// `SDK-CSS018` for malformed or non-constant arguments.
pub fn function(function: &Function) -> Result<Option<Rgba8>, Diagnostic> {
    let name = function.name.to_ascii_lowercase();
    let color = match name.as_str() {
        "rgb" | "rgba" => {
            let args = args(function, true)?;
            let mut out = [0u8; 4];
            for (index, (arg, span)) in args.values.iter().enumerate() {
                out[index] = rgb_channel(*arg, *span)?;
            }
            out[3] = alpha(&args)?;
            out
        }
        "hsl" | "hsla" => {
            let args = args(function, true)?;
            let [(h, hs), (s, ss), (l, ls)] = [args.values[0], args.values[1], args.values[2]];
            // Modern syntax also accepts plain numbers as percentages (0..=100).
            hsl_to_srgb8(
                hue(h, hs)?,
                unit_fraction(numbers_as_percent(s), ss, (1, 1))?,
                unit_fraction(numbers_as_percent(l), ls, (1, 1))?,
                alpha(&args)?,
            )
        }
        "hwb" => {
            let args = args(function, false)?;
            let [(h, hs), (w, ws), (b, bs)] = [args.values[0], args.values[1], args.values[2]];
            hwb_to_srgb8(
                hue(h, hs)?,
                unit_fraction(numbers_as_percent(w), ws, (1, 1))?,
                unit_fraction(numbers_as_percent(b), bs, (1, 1))?,
                alpha(&args)?,
            )
        }
        "oklab" => {
            let args = args(function, false)?;
            let [(l, ls), (a, as_), (b, bs)] = [args.values[0], args.values[1], args.values[2]];
            let lab = Oklab {
                l: unit_fraction(l, ls, (1, 1))?.clamp(0, UNIT),
                a: unit_fraction(a, as_, (4, 10))?,
                b: unit_fraction(b, bs, (4, 10))?,
            };
            engine::oklab_to_srgb8(lab, alpha(&args)?)
        }
        "oklch" => {
            let args = args(function, false)?;
            let [(l, ls), (c, cs), (h, hs)] = [args.values[0], args.values[1], args.values[2]];
            let lch = Oklch {
                l: unit_fraction(l, ls, (1, 1))?.clamp(0, UNIT),
                c: unit_fraction(c, cs, (4, 10))?.max(0),
                h: hue(h, hs)?,
            };
            engine::oklab_to_srgb8(engine::oklch_to_oklab(lch), alpha(&args)?)
        }
        _ => return Ok(None),
    };
    Ok(Some(color))
}

fn numbers_as_percent(arg: Arg) -> Arg {
    match arg {
        Arg::Number(number) => {
            // A bare number n means n%: rescale through the exact Q48 value.
            Arg::Percent(number)
        }
        other => other,
    }
}

/// The interpolation space of `color-mix(in <space> [shorter hue], ...)`.
///
/// # Errors
///
/// `SDK-CSS018` for an unsupported space or hue method.
pub fn mix_space(prelude: &[Cv], span: Span) -> Result<MixSpace, Diagnostic> {
    let words: Vec<&Cv> = prelude
        .iter()
        .filter(|value| !value.is_whitespace())
        .collect();
    let word = |index: usize| {
        words
            .get(index)
            .and_then(|value| value.ident())
            .map(str::to_ascii_lowercase)
    };
    if word(0).as_deref() != Some("in") {
        return Err(invalid(span, "color-mix() starts with `in <colour space>`"));
    }
    let space = match word(1).as_deref() {
        Some("srgb") => MixSpace::Srgb,
        Some("oklab") => MixSpace::Oklab,
        Some("oklch") => MixSpace::Oklch,
        Some(other) => {
            return Err(
                invalid(span, format!("colour space `{other}` is not supported"))
                    .with_help("mix in srgb, oklab or oklch"),
            );
        }
        None => return Err(invalid(span, "color-mix() needs a colour space")),
    };
    match (words.len(), word(2).as_deref(), word(3).as_deref()) {
        (2, _, _) => Ok(space),
        (4, Some("shorter"), Some("hue")) if space == MixSpace::Oklch => Ok(space),
        _ => Err(invalid(
            span,
            "only the default `shorter hue` interpolation is supported",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::css::parser::component_values;
    use crate::css::tokenizer::tokenize;

    fn fold(text: &str) -> Result<Option<Rgba8>, Diagnostic> {
        let values = component_values(&tokenize(text).unwrap()).unwrap();
        let Cv::Function(f) = &values[0] else {
            panic!()
        };
        function(f)
    }

    #[test]
    fn constant_colours_fold_like_css() {
        assert_eq!(named("RebeccaPurple"), Some([0x66, 0x33, 0x99, 255]));
        assert_eq!(named("transparent"), Some([0, 0, 0, 0]));
        assert_eq!(named("nope"), None);
        assert!(NAMED_COLORS.windows(2).all(|pair| pair[0].0 < pair[1].0));
        assert_eq!(hex("f80"), Some([255, 136, 0, 255]));
        assert_eq!(hex("ff880080"), Some([255, 136, 0, 128]));
        assert_eq!(hex("12345"), None);
        assert_eq!(fold("rgb(255 128 0)").unwrap(), Some([255, 128, 0, 255]));
        assert_eq!(
            fold("rgba(255, 0, 0, 0.5)").unwrap(),
            Some([255, 0, 0, 128])
        );
        assert_eq!(
            fold("rgb(100% 50% 0% / 25%)").unwrap(),
            Some([255, 128, 0, 64])
        );
        assert_eq!(fold("rgb(300 -5 none)").unwrap(), Some([255, 0, 0, 255]));
        assert_eq!(
            fold("hsl(120deg 100% 25%)").unwrap(),
            Some([0, 128, 0, 255])
        );
        assert_eq!(
            fold("hsl(0.5turn, 100%, 50%)").unwrap(),
            Some([0, 255, 255, 255])
        );
        assert_eq!(
            fold("hsl(3.14159265rad 100 50)").unwrap(),
            Some([0, 255, 255, 255])
        );
        assert_eq!(fold("hwb(0 0% 0%)").unwrap(), Some([255, 0, 0, 255]));
        assert_eq!(fold("oklab(100% 0 0)").unwrap(), Some([255, 255, 255, 255]));
        assert_eq!(
            fold("oklab(0.627955 0.224863 0.125846)").unwrap(),
            Some([255, 0, 0, 255])
        );
        assert_eq!(
            fold("oklch(0.627955 0.257683 29.2339)").unwrap(),
            Some([255, 0, 0, 255])
        );
        assert_eq!(fold("oklch(0 0 0 / 0)").unwrap(), Some([0, 0, 0, 0]));
        assert_eq!(fold("calc(1)").unwrap(), None);
    }

    #[test]
    fn malformed_colours_are_coded() {
        for text in [
            "rgb(1 2)",
            "rgb(1, 2 3)",
            "rgb(var(--x) 0 0)",
            "hsl(10% 1% 1%)",
            "hwb(0, 0%, 0%)",
            "rgb(1 2 3 / 4 / 5)",
            "rgb(1 2 3 /)",
            "rgb(none, 0, 0)",
            "oklch(0.5 0.1 10deg / 1 2)",
        ] {
            assert_eq!(fold(text).unwrap_err().code, Code::Css018, "{text}");
        }
        assert_eq!(fold("hsl(1px 0% 0%)").unwrap_err().code, Code::Css007);
    }
}
