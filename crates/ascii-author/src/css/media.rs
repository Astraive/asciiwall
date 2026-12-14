//! `@media` and `@container` preludes compiled to condition trees.
//!
//! Media Queries Level 4 subset: media types `all` and `screen` (true) and `print` and `speech`
//! (false), `only`, `not`, `and`, `or`, comma lists, nested parentheses, plain features with
//! `min-`/`max-` prefixes, boolean features and range syntax (`(600px <= width < 1200px)`).
//! Features: `width`, `height`, `aspect-ratio`, `orientation`, `resolution`,
//! `prefers-reduced-motion` and `prefers-contrast`; `@container` takes the size features only.
//! Lengths in conditions use units relative to the viewport or the cell (`%`, `em` and the
//! container units are rejected). The engine evaluates these trees on the MON-004 breakpoint
//! evaluator at every re-layout, never per frame.

use ascii_program::fixed;
use ascii_program::ir::Ident;
use ascii_program::style::{Cmp, Keyword, Leaf, MediaFeature, Unit};

use crate::css::parser::{Cv, span_of, trim};
use crate::css::tokenizer::{Number, TokenKind};
use crate::css::values::{UnitKind, unit_kind};
use crate::diag::{Code, Diagnostic, Span};

/// What a condition leaf queries.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum Scope {
    /// The viewport (`@media`).
    Viewport,
    /// The container of the styled element, resolved per element (`@container`).
    Container,
    /// A resolved container: the box of this layer.
    Node(Ident),
}

/// A compile-time condition tree.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Cond {
    True,
    False,
    Feature {
        feature: MediaFeature,
        cmp: Cmp,
        value: Leaf,
        scope: Scope,
    },
    All(Vec<Cond>),
    Any(Vec<Cond>),
    Not(Box<Cond>),
}

impl Cond {
    /// Constant-folds `true`/`false` and flattens nested `all`/`any`.
    #[must_use]
    pub fn simplify(self) -> Self {
        match self {
            Self::All(items) => {
                let mut out = Vec::new();
                for item in items.into_iter().map(Self::simplify) {
                    match item {
                        Self::True => {}
                        Self::False => return Self::False,
                        Self::All(inner) => out.extend(inner),
                        other => out.push(other),
                    }
                }
                match out.len() {
                    0 => Self::True,
                    1 => out.pop().unwrap_or(Self::True),
                    _ => Self::All(out),
                }
            }
            Self::Any(items) => {
                let mut out = Vec::new();
                for item in items.into_iter().map(Self::simplify) {
                    match item {
                        Self::False => {}
                        Self::True => return Self::True,
                        Self::Any(inner) => out.extend(inner),
                        other => out.push(other),
                    }
                }
                match out.len() {
                    0 => Self::False,
                    1 => out.pop().unwrap_or(Self::False),
                    _ => Self::Any(out),
                }
            }
            Self::Not(inner) => match inner.simplify() {
                Self::True => Self::False,
                Self::False => Self::True,
                Self::Not(again) => *again,
                other => Self::Not(Box::new(other)),
            },
            other => other,
        }
    }

    /// Whether any leaf queries a container.
    #[must_use]
    pub fn has_container(&self) -> bool {
        match self {
            Self::Feature { scope, .. } => *scope == Scope::Container,
            Self::All(items) | Self::Any(items) => items.iter().any(Self::has_container),
            Self::Not(inner) => inner.has_container(),
            Self::True | Self::False => false,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Media,
    Container,
}

impl Mode {
    fn code(self) -> Code {
        match self {
            Self::Media => Code::InvalidMediaQuery,
            Self::Container => Code::InvalidContainerQuery,
        }
    }
}

fn error(mode: Mode, span: Span, message: impl Into<String>) -> Diagnostic {
    Diagnostic::new(mode.code(), span, message)
}

/// Parses an `@media` prelude.
///
/// # Errors
///
/// `SDK-CSS016` for anything outside the subset.
pub fn parse_media(prelude: &[Cv], span: Span) -> Result<Cond, Diagnostic> {
    let prelude = trim(prelude);
    if prelude.is_empty() {
        return Err(error(Mode::Media, span, "@media needs a query"));
    }
    let mut queries = Vec::new();
    for part in prelude.split(|value| value.kind() == Some(&TokenKind::Comma)) {
        let part: Vec<&Cv> = part.iter().filter(|value| !value.is_whitespace()).collect();
        if part.is_empty() {
            return Err(error(Mode::Media, span, "empty media query"));
        }
        queries.push(media_query(&part, span)?);
    }
    Ok(Cond::Any(queries).simplify())
}

fn media_query(items: &[&Cv], span: Span) -> Result<Cond, Diagnostic> {
    let word = |index: usize| {
        items
            .get(index)
            .and_then(|value| value.ident())
            .map(str::to_ascii_lowercase)
    };
    // `[not | only]? <type> [and <condition-without-or>]?` or `<condition>`.
    let mut index = 0;
    let mut negate = false;
    match word(0).as_deref() {
        Some("only") => index = 1,
        Some("not") if items.get(1).is_some_and(|value| value.ident().is_some()) => {
            negate = true;
            index = 1;
        }
        _ => {}
    }
    if let Some(media_type) = word(index) {
        if media_type == "not" {
            return condition(&items[index..], Mode::Media, span);
        }
        let matched = match media_type.as_str() {
            "all" | "screen" => Cond::True,
            "print" | "speech" => Cond::False,
            other => {
                return Err(error(
                    Mode::Media,
                    items[index].span(),
                    format!("unknown media type `{other}`"),
                )
                .with_help("media types are all, screen, print and speech"));
            }
        };
        let rest = &items[index + 1..];
        let tail = if rest.is_empty() {
            Cond::True
        } else {
            if rest[0].ident().map(str::to_ascii_lowercase).as_deref() != Some("and")
                || rest.len() < 2
            {
                return Err(error(
                    Mode::Media,
                    rest[0].span(),
                    "expected `and` after the media type",
                ));
            }
            let tail = condition(&rest[1..], Mode::Media, span)?;
            if matches!(tail, Cond::Any(_)) && rest[1..].iter().any(|value| is_word(value, "or")) {
                return Err(error(
                    Mode::Media,
                    span,
                    "`or` needs parentheses after a media type",
                ));
            }
            tail
        };
        let query = Cond::All(vec![matched, tail]);
        return Ok(if negate {
            Cond::Not(Box::new(query))
        } else {
            query
        });
    }
    condition(items, Mode::Media, span)
}

fn is_word(value: &Cv, word: &str) -> bool {
    value
        .ident()
        .is_some_and(|text| text.eq_ignore_ascii_case(word))
}

/// `not <in-parens>` | `<in-parens> [and <in-parens>]*` | `<in-parens> [or <in-parens>]*`.
fn condition(items: &[&Cv], mode: Mode, span: Span) -> Result<Cond, Diagnostic> {
    if items.first().is_some_and(|value| is_word(value, "not")) {
        if items.len() != 2 {
            return Err(error(
                mode,
                span,
                "`not` applies to one parenthesised condition",
            ));
        }
        return Ok(Cond::Not(Box::new(in_parens(items[1], mode)?)));
    }
    let mut operands = Vec::new();
    let mut joiner: Option<&str> = None;
    for (position, value) in items.iter().enumerate() {
        if position % 2 == 1 {
            let found = if is_word(value, "and") {
                "and"
            } else if is_word(value, "or") {
                "or"
            } else {
                return Err(error(mode, value.span(), "expected `and` or `or`"));
            };
            if joiner.is_some_and(|previous| previous != found) {
                return Err(error(
                    mode,
                    value.span(),
                    "mixing `and` and `or` needs parentheses",
                ));
            }
            joiner = Some(found);
        } else {
            operands.push(in_parens(value, mode)?);
        }
    }
    if items.len().is_multiple_of(2) {
        return Err(error(mode, span, "condition ends with `and`/`or`"));
    }
    Ok(match joiner {
        Some("or") => Cond::Any(operands),
        _ => Cond::All(operands),
    })
}

fn in_parens(value: &Cv, mode: Mode) -> Result<Cond, Diagnostic> {
    let Cv::Block(block) = value else {
        if let Cv::Function(function) = value {
            return Err(error(
                mode,
                value.span(),
                format!("`{}()` queries are not supported", function.name),
            ));
        }
        return Err(error(
            mode,
            value.span(),
            "expected a parenthesised condition",
        ));
    };
    if block.open != '(' {
        return Err(error(mode, value.span(), "expected `(`"));
    }
    let inner: Vec<&Cv> = trim(&block.contents)
        .iter()
        .filter(|value| !value.is_whitespace())
        .collect();
    if inner.is_empty() {
        return Err(error(mode, block.span, "empty condition"));
    }
    let nested = matches!(inner[0], Cv::Block(_)) || (is_word(inner[0], "not") && inner.len() == 2);
    if nested {
        return condition(&inner, mode, block.span);
    }
    feature(&block.contents, mode, block.span)
}

fn feature_named(name: &str, mode: Mode, span: Span) -> Result<MediaFeature, Diagnostic> {
    let feature = MediaFeature::parse(name).ok_or_else(|| {
        error(mode, span, format!("unknown feature `{name}`")).with_help(match mode {
            Mode::Media => "features are width, height, aspect-ratio, orientation, resolution, prefers-reduced-motion and prefers-contrast",
            Mode::Container => "container queries take width, height, aspect-ratio and orientation",
        })
    })?;
    if mode == Mode::Container && !feature.container_feature() {
        return Err(error(
            mode,
            span,
            format!("`{name}` is not a container size feature"),
        ));
    }
    Ok(feature)
}

#[derive(Clone, Copy)]
enum Op {
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
}

impl Op {
    fn cmp(self) -> Cmp {
        match self {
            Self::Lt => Cmp::Lt,
            Self::Le => Cmp::Le,
            Self::Gt => Cmp::Gt,
            Self::Ge => Cmp::Ge,
            Self::Eq => Cmp::Eq,
        }
    }

    /// The comparison with operands swapped (`a < f` is `f > a`).
    fn flipped(self) -> Self {
        match self {
            Self::Lt => Self::Gt,
            Self::Le => Self::Ge,
            Self::Gt => Self::Lt,
            Self::Ge => Self::Le,
            Self::Eq => Self::Eq,
        }
    }

    fn ascending(self) -> Option<bool> {
        match self {
            Self::Lt | Self::Le => Some(true),
            Self::Gt | Self::Ge => Some(false),
            Self::Eq => None,
        }
    }
}

/// One element of a feature: a name, a value run or an operator.
enum Piece<'a> {
    Op(Op, Span),
    Run(Vec<&'a Cv>),
}

fn pieces<'a>(values: &'a [Cv], mode: Mode) -> Result<Vec<Piece<'a>>, Diagnostic> {
    let mut out: Vec<Piece<'a>> = Vec::new();
    let mut index = 0;
    while index < values.len() {
        let value = &values[index];
        let op = match value.kind() {
            Some(TokenKind::Delim('<')) => Some(Op::Lt),
            Some(TokenKind::Delim('>')) => Some(Op::Gt),
            Some(TokenKind::Delim('=')) => Some(Op::Eq),
            _ => None,
        };
        if let Some(mut op) = op {
            let mut span = value.span();
            if let Some(next) = values.get(index + 1)
                && next.is_delim('=')
                && next.span().start == span.end
                && !matches!(op, Op::Eq)
            {
                op = if matches!(op, Op::Lt) { Op::Le } else { Op::Ge };
                span = span.to(next.span());
                index += 1;
            }
            out.push(Piece::Op(op, span));
        } else if !value.is_whitespace() {
            match out.last_mut() {
                Some(Piece::Run(run)) => run.push(value),
                _ => out.push(Piece::Run(vec![value])),
            }
        }
        index += 1;
    }
    if out.is_empty() {
        return Err(error(mode, Span::default(), "empty feature"));
    }
    Ok(out)
}

fn feature(values: &[Cv], mode: Mode, span: Span) -> Result<Cond, Diagnostic> {
    let values = trim(values);
    // Plain `name: value`.
    if let Some(colon) = values
        .iter()
        .position(|value| value.kind() == Some(&TokenKind::Colon))
    {
        let name_part = trim(&values[..colon]);
        let [name_value] = name_part else {
            return Err(error(mode, span, "expected `<feature>: <value>`"));
        };
        let Some(name) = name_value.ident().map(str::to_ascii_lowercase) else {
            return Err(error(mode, name_value.span(), "expected a feature name"));
        };
        let value: Vec<&Cv> = trim(&values[colon + 1..])
            .iter()
            .filter(|v| !v.is_whitespace())
            .collect();
        let (base, cmp) = if let Some(rest) = name.strip_prefix("min-") {
            (rest.to_owned(), Cmp::Ge)
        } else if let Some(rest) = name.strip_prefix("max-") {
            (rest.to_owned(), Cmp::Le)
        } else {
            (name.clone(), Cmp::Eq)
        };
        let feature = feature_named(&base, mode, name_value.span())?;
        if cmp != Cmp::Eq && feature.keywords().is_some() {
            return Err(error(
                mode,
                name_value.span(),
                format!("`{name}` is not a range feature"),
            ));
        }
        let leaf = feature_value(feature, &value, mode, span_of(&values[colon + 1..], span))?;
        return Ok(leaf_cond(feature, cmp, leaf, mode));
    }
    let pieces = pieces(values, mode)?;
    match pieces.as_slice() {
        // Boolean context.
        [Piece::Run(run)] => {
            let [name_value] = run.as_slice() else {
                return Err(error(mode, span, "expected a feature"));
            };
            let name = name_value
                .ident()
                .map(str::to_ascii_lowercase)
                .ok_or_else(|| error(mode, span, "expected a feature name"))?;
            let feature = feature_named(&name, mode, name_value.span())?;
            Ok(match feature {
                MediaFeature::PrefersReducedMotion | MediaFeature::PrefersContrast => {
                    Cond::Not(Box::new(leaf_cond(
                        feature,
                        Cmp::Eq,
                        Leaf::Kw(keyword("no-preference")),
                        mode,
                    )))
                }
                // Every viewport and container has a nonzero size, ratio, resolution and an
                // orientation.
                _ => Cond::True,
            })
        }
        [Piece::Run(left), Piece::Op(op, _), Piece::Run(right)] => {
            if let Some(feature) = run_feature(left, mode)? {
                let leaf = feature_value(feature, right, mode, span)?;
                range_cond(feature, *op, leaf, mode, span)
            } else if let Some(feature) = run_feature(right, mode)? {
                let leaf = feature_value(feature, left, mode, span)?;
                range_cond(feature, op.flipped(), leaf, mode, span)
            } else {
                Err(error(mode, span, "a range compares a feature with a value"))
            }
        }
        [
            Piece::Run(low),
            Piece::Op(first, first_span),
            Piece::Run(name),
            Piece::Op(second, _),
            Piece::Run(high),
        ] => {
            let feature = run_feature(name, mode)?
                .ok_or_else(|| error(mode, span, "expected a feature between the comparisons"))?;
            if first.ascending().is_none() || first.ascending() != second.ascending() {
                return Err(error(
                    mode,
                    *first_span,
                    "both comparisons of a range must point the same way",
                ));
            }
            let low_leaf = feature_value(feature, low, mode, span)?;
            let high_leaf = feature_value(feature, high, mode, span)?;
            Ok(Cond::All(vec![
                range_cond(feature, first.flipped(), low_leaf, mode, span)?,
                range_cond(feature, *second, high_leaf, mode, span)?,
            ]))
        }
        _ => Err(error(mode, span, "malformed feature")),
    }
}

fn run_feature(run: &[&Cv], mode: Mode) -> Result<Option<MediaFeature>, Diagnostic> {
    match run {
        [single] => match single.ident() {
            Some(name) => feature_named(&name.to_ascii_lowercase(), mode, single.span()).map(Some),
            None => Ok(None),
        },
        _ => Ok(None),
    }
}

fn range_cond(
    feature: MediaFeature,
    op: Op,
    leaf: Leaf,
    mode: Mode,
    span: Span,
) -> Result<Cond, Diagnostic> {
    if feature.keywords().is_some() {
        return Err(error(
            mode,
            span,
            format!("`{}` is not a range feature", feature.key()),
        ));
    }
    Ok(leaf_cond(feature, op.cmp(), leaf, mode))
}

fn leaf_cond(feature: MediaFeature, cmp: Cmp, value: Leaf, mode: Mode) -> Cond {
    Cond::Feature {
        feature,
        cmp,
        value,
        scope: if mode == Mode::Container {
            Scope::Container
        } else {
            Scope::Viewport
        },
    }
}

fn keyword(text: &str) -> Keyword {
    Keyword::parse(text).expect("media keywords are in the closed keyword table")
}

fn positive_q16(number: Number, span: Span, mode: Mode) -> Result<i32, Diagnostic> {
    let value = number
        .to_q16()
        .ok_or_else(|| error(mode, span, "value is out of range"))?;
    if value <= 0 {
        return Err(error(mode, span, "value must be positive"));
    }
    Ok(value)
}

fn feature_value(
    feature: MediaFeature,
    value: &[&Cv],
    mode: Mode,
    span: Span,
) -> Result<Leaf, Diagnostic> {
    let span = match (value.first(), value.last()) {
        (Some(first), Some(last)) => first.span().to(last.span()),
        _ => span,
    };
    if let Some(allowed) = feature.keywords() {
        let word = match value {
            [single] => single.ident().map(str::to_ascii_lowercase),
            _ => None,
        };
        return match word {
            Some(word) if allowed.contains(&word.as_str()) => Ok(Leaf::Kw(keyword(&word))),
            _ => Err(error(
                mode,
                span,
                format!("`{}` takes one of: {}", feature.key(), allowed.join(", ")),
            )),
        };
    }
    let kind = |index: usize| value.get(index).and_then(|cv| cv.kind());
    match feature {
        MediaFeature::Width | MediaFeature::Height => match value {
            [single] => match single.kind() {
                Some(TokenKind::Number(number)) if number.is_zero() => Ok(Leaf::Len {
                    value: 0,
                    unit: Unit::Px,
                }),
                Some(TokenKind::Dimension(number, unit_text)) => match unit_kind(unit_text) {
                    Some(UnitKind::Length(unit)) if unit.valid_in_condition() => Ok(Leaf::Len {
                        value: number
                            .to_q16()
                            .ok_or_else(|| error(mode, span, "length is out of range"))?,
                        unit,
                    }),
                    Some(UnitKind::Length(_)) => Err(Diagnostic::new(
                        Code::UnsupportedUnit,
                        span,
                        format!("`{unit_text}` is not valid in a condition"),
                    )
                    .with_help("conditions use px, vw, vh, vmin, vmax, rem, ch or lh")),
                    Some(_) => Err(error(mode, span, "expected a length")),
                    None => Err(Diagnostic::new(
                        Code::UnsupportedUnit,
                        span,
                        format!("unit `{unit_text}` is not supported"),
                    )),
                },
                Some(TokenKind::Percentage(_)) => Err(Diagnostic::new(
                    Code::UnsupportedUnit,
                    span,
                    "`%` is not valid in a condition",
                )),
                _ => Err(error(mode, span, "expected a length")),
            },
            _ => Err(error(mode, span, "expected one length")),
        },
        MediaFeature::AspectRatio => {
            let ratio = match (kind(0), kind(1), kind(2), value.len()) {
                (Some(TokenKind::Number(n)), None, None, 1) => positive_q16(*n, span, mode)?,
                (
                    Some(TokenKind::Number(n)),
                    Some(TokenKind::Delim('/')),
                    Some(TokenKind::Number(d)),
                    3,
                ) => {
                    let (Some(n), Some(d)) = (n.q48, d.q48) else {
                        return Err(error(mode, span, "ratio is out of range"));
                    };
                    if n <= 0 || d <= 0 {
                        return Err(error(mode, span, "ratio terms must be positive"));
                    }
                    i32::try_from(fixed::div_round_half_even(n << 16, d))
                        .map_err(|_| error(mode, span, "ratio is out of range"))?
                }
                _ => return Err(error(mode, span, "expected a ratio such as 16/9")),
            };
            if ratio <= 0 {
                return Err(error(mode, span, "ratio must be positive"));
            }
            Ok(Leaf::Num(ratio))
        }
        MediaFeature::Resolution => match value {
            [single] => match single.kind() {
                Some(TokenKind::Dimension(number, unit_text)) => match unit_kind(unit_text) {
                    Some(UnitKind::Resolution(numerator, denominator)) => {
                        let value = number
                            .scaled(numerator, denominator, 16)
                            .and_then(|v| i32::try_from(v).ok())
                            .filter(|v| *v > 0)
                            .ok_or_else(|| {
                                error(mode, span, "resolution must be positive and in range")
                            })?;
                        Ok(Leaf::Num(value))
                    }
                    _ => Err(error(mode, span, "resolution takes dppx, x or dpi")),
                },
                _ => Err(error(mode, span, "expected a resolution such as 1.5dppx")),
            },
            _ => Err(error(mode, span, "expected one resolution")),
        },
        _ => Err(error(mode, span, "unsupported feature value")),
    }
}

/// A parsed `@container` prelude: an optional container (a layer id) and the condition.
#[derive(Clone, Debug, PartialEq)]
pub struct ContainerQuery {
    pub name: Option<(Ident, Span)>,
    pub condition: Cond,
}

/// Parses an `@container` prelude.
///
/// # Errors
///
/// `SDK-CSS017` for anything outside the subset.
pub fn parse_container(prelude: &[Cv], span: Span) -> Result<ContainerQuery, Diagnostic> {
    let items: Vec<&Cv> = trim(prelude)
        .iter()
        .filter(|value| !value.is_whitespace())
        .collect();
    if items.is_empty() {
        return Err(error(Mode::Container, span, "@container needs a condition"));
    }
    if items
        .iter()
        .any(|value| value.kind() == Some(&TokenKind::Comma))
    {
        return Err(error(
            Mode::Container,
            span,
            "container query lists are not supported",
        ));
    }
    let (name, rest) = match items[0].ident() {
        Some(word) if !word.eq_ignore_ascii_case("not") => {
            let id = Ident::new(word).ok_or_else(|| {
                error(
                    Mode::Container,
                    items[0].span(),
                    format!("container name `{word}` is not a layer id"),
                )
            })?;
            (Some((id, items[0].span())), &items[1..])
        }
        _ => (None, &items[..]),
    };
    if rest.is_empty() {
        return Err(error(Mode::Container, span, "@container needs a condition"));
    }
    let condition = condition(rest, Mode::Container, span)?.simplify();
    Ok(ContainerQuery { name, condition })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::css::parser::component_values;
    use crate::css::tokenizer::tokenize;
    use ascii_program::fixed::ONE;

    fn media(text: &str) -> Result<Cond, Diagnostic> {
        parse_media(
            &component_values(&tokenize(text).unwrap()).unwrap(),
            Span::default(),
        )
    }

    fn width(cmp: Cmp, px: i32) -> Cond {
        Cond::Feature {
            feature: MediaFeature::Width,
            cmp,
            value: Leaf::Len {
                value: px * ONE,
                unit: Unit::Px,
            },
            scope: Scope::Viewport,
        }
    }

    #[test]
    fn queries_compile_to_condition_trees() {
        assert_eq!(media("(min-width: 600px)").unwrap(), width(Cmp::Ge, 600));
        assert_eq!(
            media("screen and (max-width: 600px)").unwrap(),
            width(Cmp::Le, 600)
        );
        assert_eq!(media("(width < 600px)").unwrap(), width(Cmp::Lt, 600));
        assert_eq!(media("(600px <= width)").unwrap(), width(Cmp::Ge, 600));
        assert_eq!(
            media("(600px <= width < 1200px)").unwrap(),
            Cond::All(vec![width(Cmp::Ge, 600), width(Cmp::Lt, 1200)])
        );
        assert_eq!(
            media("(width > 1px) or (width < 0px), print").unwrap(),
            Cond::Any(vec![width(Cmp::Gt, 1), width(Cmp::Lt, 0)])
        );
        assert_eq!(media("print").unwrap(), Cond::False);
        assert_eq!(media("all").unwrap(), Cond::True);
        assert_eq!(media("not print").unwrap(), Cond::True);
        assert_eq!(
            media("not (width: 5px)").unwrap(),
            Cond::Not(Box::new(width(Cmp::Eq, 5)))
        );
        assert_eq!(
            media("((width >= 1px) and (width <= 2px))").unwrap(),
            Cond::All(vec![width(Cmp::Ge, 1), width(Cmp::Le, 2)])
        );
        assert_eq!(
            media("(aspect-ratio: 16/9)").unwrap(),
            Cond::Feature {
                feature: MediaFeature::AspectRatio,
                cmp: Cmp::Eq,
                value: Leaf::Num(116_508),
                scope: Scope::Viewport
            }
        );
        assert_eq!(
            media("(min-resolution: 144dpi)").unwrap(),
            Cond::Feature {
                feature: MediaFeature::Resolution,
                cmp: Cmp::Ge,
                value: Leaf::Num(3 * ONE / 2),
                scope: Scope::Viewport
            }
        );
        assert!(matches!(
            media("(prefers-reduced-motion)").unwrap(),
            Cond::Not(_)
        ));
        assert!(matches!(
            media("(orientation: portrait)").unwrap(),
            Cond::Feature { .. }
        ));
        assert_eq!(media("(orientation)").unwrap(), Cond::True);
    }

    #[test]
    fn invalid_queries_are_coded() {
        for text in [
            "(min-orientation: portrait)",
            "(device-width: 1px)",
            "tv",
            "(width: 10px) and (height: 1px) or (width: 2px)",
            "(orientation: sideways)",
            "(1px < width > 2px)",
            "(aspect-ratio: 0/1)",
            "(resolution: 2px)",
            "screen or (width: 1px)",
            "(width: 10px 20px)",
            "selector(a)",
            "(orientation < portrait)",
        ] {
            let error = media(text).unwrap_err();
            assert_eq!(error.code, Code::InvalidMediaQuery, "{text}: {error:?}");
        }
        for text in [
            "(width: 10%)",
            "(width: 2em)",
            "(width: 5cqw)",
            "(width: 3furlong)",
        ] {
            assert_eq!(
                media(text).unwrap_err().code,
                Code::UnsupportedUnit,
                "{text}"
            );
        }
    }

    #[test]
    fn container_queries_name_layers_and_take_size_features() {
        let parse = |text: &str| {
            parse_container(
                &component_values(&tokenize(text).unwrap()).unwrap(),
                Span::default(),
            )
        };
        let query = parse("hud (width > 30ch)").unwrap();
        assert_eq!(query.name.unwrap().0.as_str(), "hud");
        assert!(query.condition.has_container());
        assert!(parse("(min-height: 10rem)").unwrap().name.is_none());
        assert!(parse("not (orientation: portrait)").unwrap().name.is_none());
        for text in [
            "hud",
            "(resolution: 2dppx)",
            "(prefers-contrast: more)",
            "Bad (width > 1px)",
            "a (width > 1px), b (width > 1px)",
            "style(--x: 1)",
        ] {
            assert_eq!(
                parse(text).unwrap_err().code,
                Code::InvalidContainerQuery,
                "{text}"
            );
        }
    }
}
