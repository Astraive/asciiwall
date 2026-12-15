//! Typed values: parsing, dimensional analysis, constant folding and lowering to the style
//! tables' leaves and bounded postfix expressions.
//!
//! Values parse into an [`Expr`] tree first. Once every custom property has a type
//! ([`crate::css::cascade`] infers them), [`typecheck`] assigns dimensions bottom-up: length
//! plus length, length times number and length divided by number are accepted; length times
//! length, number plus length and division by a length are `SDK-CSS011`. [`lower`] then folds
//! every subtree whose leaves are viewport-independent (numbers, integers, `px`, angles, times,
//! colours) with [`ascii_program::style_math::apply`], the function the engine evaluates
//! runtime expressions with, so folded and runtime results agree bit for bit. What remains is
//! emitted as a postfix expression of at most 64 tokens and stack depth 16.

use std::collections::BTreeMap;

use ascii_program::color::{MixSpace, Rgba8};
use ascii_program::fixed::{self, ONE};
use ascii_program::ir::{CustomName, Ident};
use ascii_program::limits::{MAX_EXPR_STACK, MAX_EXPR_TOKENS, MAX_GLYPHS};
use ascii_program::style::{
    Call, ExprOp, ExprToken, Keyword, Leaf, StyleFn, Syntax, Term, Unit, Value, ValueClass,
};
use ascii_program::style_math::{Dimension, Scalar, apply};

use crate::css::color;
use crate::css::parser::{Cv, Function, span_of, trim};
use crate::css::tokenizer::{Number, TokenKind};
use crate::diagnostics::{Code, Diagnostic, Span};

/// `180 / pi` scaled by 10^18, for radians to degrees.
const DEGREES_PER_RADIAN_E18: i128 = 57_295_779_513_082_320_877;
const E18: i128 = 1_000_000_000_000_000_000;

/// The kind of a dimension's unit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UnitKind {
    Length(Unit),
    /// Degrees per unit as `numerator / denominator`.
    Angle(i128, i128),
    /// Milliseconds per unit.
    Time(i128),
    /// Dots per pixel per unit as `numerator / denominator`.
    Resolution(i128, i128),
}

/// Classifies a unit (ASCII case-insensitive).
#[must_use]
pub fn unit_kind(text: &str) -> Option<UnitKind> {
    let unit = text.to_ascii_lowercase();
    Some(match unit.as_str() {
        "px" => UnitKind::Length(Unit::Px),
        "vw" => UnitKind::Length(Unit::Vw),
        "vh" => UnitKind::Length(Unit::Vh),
        "vmin" => UnitKind::Length(Unit::Vmin),
        "vmax" => UnitKind::Length(Unit::Vmax),
        "rem" => UnitKind::Length(Unit::Rem),
        "em" => UnitKind::Length(Unit::Em),
        "ch" => UnitKind::Length(Unit::Ch),
        "lh" => UnitKind::Length(Unit::Lh),
        "cqw" => UnitKind::Length(Unit::Cqw),
        "cqh" => UnitKind::Length(Unit::Cqh),
        "cqmin" => UnitKind::Length(Unit::Cqmin),
        "cqmax" => UnitKind::Length(Unit::Cqmax),
        "deg" => UnitKind::Angle(1, 1),
        "rad" => UnitKind::Angle(DEGREES_PER_RADIAN_E18, E18),
        "turn" => UnitKind::Angle(360, 1),
        "s" => UnitKind::Time(1_000),
        "ms" => UnitKind::Time(1),
        "dppx" | "x" => UnitKind::Resolution(1, 1),
        "dpi" => UnitKind::Resolution(1, 96),
        _ => return None,
    })
}

fn unknown_unit(text: &str, span: Span) -> Diagnostic {
    Diagnostic::error(
        Code::Css007,
        span,
        format!("unit `{text}` is not supported"),
    )
    .with_help(
        "lengths: px vw vh vmin vmax rem em ch lh % cqw cqh cqmin cqmax; angles: deg rad turn; \
         times: s ms; resolutions (media only): dppx x dpi",
    )
}

/// Math functions.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MathFn {
    Min,
    Max,
    Clamp,
}

/// A parsed, untyped value.
#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    Number(Number, Span),
    Percentage(Number, Span),
    Dimension(Number, UnitKind, Span),
    Color(Rgba8, Span),
    /// A keyword, lowercased.
    Keyword(String, Span),
    Str(String, Span),
    Var {
        name: String,
        name_span: Span,
        fallback: Option<Box<Expr>>,
        span: Span,
    },
    Binary {
        op: ExprOp,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
        span: Span,
    },
    Math {
        function: MathFn,
        args: Vec<Expr>,
        span: Span,
    },
    Mix {
        space: MixSpace,
        a: Box<Expr>,
        a_percent: Option<(Number, Span)>,
        b: Box<Expr>,
        b_percent: Option<(Number, Span)>,
        span: Span,
    },
    Gradient {
        function: StyleFn,
        /// Comma-separated groups of space-separated terms.
        groups: Vec<Vec<Expr>>,
        span: Span,
    },
}

impl Expr {
    #[must_use]
    pub fn span(&self) -> Span {
        match self {
            Self::Number(_, span)
            | Self::Percentage(_, span)
            | Self::Dimension(_, _, span)
            | Self::Color(_, span)
            | Self::Keyword(_, span)
            | Self::Str(_, span)
            | Self::Var { span, .. }
            | Self::Binary { span, .. }
            | Self::Math { span, .. }
            | Self::Mix { span, .. }
            | Self::Gradient { span, .. } => *span,
        }
    }

    /// Custom property names referenced through `var()` (including inside fallbacks).
    pub fn var_refs<'a>(&'a self, out: &mut Vec<(&'a str, Span)>) {
        match self {
            Self::Var {
                name,
                name_span,
                fallback,
                ..
            } => {
                out.push((name, *name_span));
                if let Some(fallback) = fallback {
                    fallback.var_refs(out);
                }
            }
            Self::Binary { lhs, rhs, .. } => {
                lhs.var_refs(out);
                rhs.var_refs(out);
            }
            Self::Math { args, .. } => args.iter().for_each(|arg| arg.var_refs(out)),
            Self::Mix { a, b, .. } => {
                a.var_refs(out);
                b.var_refs(out);
            }
            Self::Gradient { groups, .. } => {
                groups.iter().flatten().for_each(|term| term.var_refs(out))
            }
            _ => {}
        }
    }

    /// Whether the value uses the given length unit anywhere.
    #[must_use]
    pub fn uses_unit(&self, unit: Unit) -> bool {
        match self {
            Self::Dimension(_, UnitKind::Length(found), _) => *found == unit,
            Self::Var { fallback, .. } => fallback.as_ref().is_some_and(|f| f.uses_unit(unit)),
            Self::Binary { lhs, rhs, .. } => lhs.uses_unit(unit) || rhs.uses_unit(unit),
            Self::Math { args, .. } => args.iter().any(|arg| arg.uses_unit(unit)),
            Self::Mix { a, b, .. } => a.uses_unit(unit) || b.uses_unit(unit),
            Self::Gradient { groups, .. } => groups.iter().flatten().any(|t| t.uses_unit(unit)),
            _ => false,
        }
    }
}

fn invalid(span: Span, message: impl Into<String>) -> Diagnostic {
    Diagnostic::error(Code::Css010, span, message)
}

// --- parsing ----------------------------------------------------------------------------------

/// Parses a declaration value into space-separated terms.
///
/// # Errors
///
/// Unsupported functions (`SDK-CSS008`), units (`SDK-CSS007`), later-stage functions
/// (`SDK-CSS021`), malformed colours and `calc()` syntax.
pub fn parse_terms(values: &[Cv]) -> Result<Vec<Expr>, Diagnostic> {
    let mut terms = Vec::new();
    for value in trim(values) {
        if value.is_whitespace() {
            continue;
        }
        if value.kind() == Some(&TokenKind::Comma) {
            return Err(invalid(value.span(), "unexpected `,` in this value"));
        }
        terms.push(parse_term(value)?);
    }
    Ok(terms)
}

fn parse_term(value: &Cv) -> Result<Expr, Diagnostic> {
    let span = value.span();
    match value {
        Cv::Token(token) => match &token.kind {
            TokenKind::Number(number) => Ok(Expr::Number(*number, span)),
            TokenKind::Percentage(number) => Ok(Expr::Percentage(*number, span)),
            TokenKind::Dimension(number, unit) => unit_kind(unit)
                .map(|kind| Expr::Dimension(*number, kind, span))
                .ok_or_else(|| unknown_unit(unit, span)),
            TokenKind::Ident(word) => Ok(Expr::Keyword(word.to_ascii_lowercase(), span)),
            TokenKind::String(text) => Ok(Expr::Str(text.clone(), span)),
            TokenKind::Hash { value, .. } => color::hex(value)
                .map(|rgba| Expr::Color(rgba, span))
                .ok_or_else(|| {
                    Diagnostic::error(
                        Code::Css018,
                        span,
                        format!("`#{value}` is not a hex colour"),
                    )
                    .with_help("hex colours have 3, 4, 6 or 8 digits")
                }),
            TokenKind::Url(_) => Err(Diagnostic::error(
                Code::Css008,
                span,
                "url() is not supported: packages never load resources from style values",
            )),
            _ => Err(invalid(span, "unexpected token in a value")),
        },
        Cv::Function(function) => parse_function(function),
        Cv::Block(_) => Err(invalid(span, "unexpected block in a value")),
    }
}

fn parse_function(function: &Function) -> Result<Expr, Diagnostic> {
    let name = function.name.to_ascii_lowercase();
    let span = function.span;
    match name.as_str() {
        "calc" => parse_sum(trim(&function.args), span),
        "min" | "max" | "clamp" => {
            let args = function
                .args
                .split(|value| value.kind() == Some(&TokenKind::Comma))
                .map(|part| {
                    let part = trim(part);
                    if part.is_empty() {
                        return Err(Diagnostic::error(Code::Css003, span, "empty argument"));
                    }
                    parse_sum(part, span_of(part, span))
                })
                .collect::<Result<Vec<_>, _>>()?;
            let (function, ok) = match name.as_str() {
                "min" => (MathFn::Min, !args.is_empty()),
                "max" => (MathFn::Max, !args.is_empty()),
                _ => (MathFn::Clamp, args.len() == 3),
            };
            if !ok {
                return Err(Diagnostic::error(
                    Code::Css003,
                    span,
                    format!("wrong number of arguments to {name}()"),
                ));
            }
            Ok(Expr::Math {
                function,
                args,
                span,
            })
        }
        "var" => parse_var(function),
        "color-mix" => parse_mix(function),
        "linear-gradient" | "radial-gradient" | "conic-gradient" => {
            let function_kind = StyleFn::parse(&name).unwrap_or(StyleFn::LinearGradient);
            let groups = function
                .args
                .split(|value| value.kind() == Some(&TokenKind::Comma))
                .map(|part| {
                    let part = trim(part);
                    if part.is_empty() {
                        return Err(Diagnostic::error(
                            Code::Css019,
                            span,
                            "empty gradient argument",
                        ));
                    }
                    parse_terms(part)
                })
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Expr::Gradient {
                function: function_kind,
                groups,
                span,
            })
        }
        "translate" | "translatex" | "translatey" | "scale" | "scalex" | "scaley" | "rotate"
        | "cubic-bezier" | "steps" | "linear" => Err(Diagnostic::error(
            Code::Css010,
            span,
            format!("{name}() is only valid in `transform` or as an easing function"),
        )),
        _ => match color::function(function)? {
            Some(rgba) => Ok(Expr::Color(rgba, span)),
            None => Err(Diagnostic::error(
                Code::Css008,
                function.name_span,
                format!("function `{}()` is not supported", function.name),
            )
            .with_help(match name.as_str() {
                "url" | "image" | "image-set" | "element" | "cross-fade" => {
                    "packages never load resources from style values"
                }
                "env" | "attr" => "style values cannot read the environment or attributes",
                _ => "see the supported functions in docs/engine/ts-css-authoring.md",
            })),
        },
    }
}

fn parse_var(function: &Function) -> Result<Expr, Diagnostic> {
    let args = trim(&function.args);
    let Some(first) = args.first() else {
        return Err(invalid(function.span, "var() needs a custom property name"));
    };
    let Some(name) = first.ident().filter(|name| name.starts_with("--")) else {
        return Err(invalid(
            first.span(),
            "var() takes a custom property name (--name)",
        ));
    };
    let rest = trim(&args[1..]);
    let fallback = if rest.is_empty() {
        None
    } else {
        if rest[0].kind() != Some(&TokenKind::Comma) {
            return Err(invalid(
                span_of(rest, function.span),
                "expected `,` before the fallback",
            ));
        }
        let terms = parse_terms(trim(&rest[1..]))?;
        match <[Expr; 1]>::try_from(terms) {
            Ok([term]) => Some(Box::new(term)),
            Err(_) => {
                return Err(invalid(
                    span_of(&rest[1..], function.span),
                    "a var() fallback is one value",
                ));
            }
        }
    };
    Ok(Expr::Var {
        name: name.to_owned(),
        name_span: first.span(),
        fallback,
        span: function.span,
    })
}

fn parse_mix(function: &Function) -> Result<Expr, Diagnostic> {
    let span = function.span;
    let parts: Vec<&[Cv]> = function
        .args
        .split(|value| value.kind() == Some(&TokenKind::Comma))
        .map(trim)
        .collect();
    if parts.len() != 3 {
        return Err(Diagnostic::error(
            Code::Css018,
            span,
            "color-mix() takes a colour space and two colours",
        ));
    }
    let space = color::mix_space(parts[0], span_of(parts[0], span))?;
    let operand = |part: &[Cv]| -> Result<(Expr, Option<(Number, Span)>), Diagnostic> {
        let terms = parse_terms(part)?;
        let mut colour = None;
        let mut percent = None;
        for term in terms {
            match term {
                Expr::Percentage(number, at) if percent.is_none() => percent = Some((number, at)),
                other if colour.is_none() => colour = Some(other),
                other => {
                    return Err(Diagnostic::error(
                        Code::Css018,
                        other.span(),
                        "a color-mix() operand is a colour and an optional percentage",
                    ));
                }
            }
        }
        let colour = colour.ok_or_else(|| {
            Diagnostic::error(Code::Css018, span_of(part, span), "missing colour")
        })?;
        Ok((colour, percent))
    };
    let (a, a_percent) = operand(parts[1])?;
    let (b, b_percent) = operand(parts[2])?;
    Ok(Expr::Mix {
        space,
        a: Box::new(a),
        a_percent,
        b: Box::new(b),
        b_percent,
        span,
    })
}

/// `calc()` sum: products joined by `+`/`-`.
fn parse_sum(values: &[Cv], span: Span) -> Result<Expr, Diagnostic> {
    let items: Vec<&Cv> = values
        .iter()
        .filter(|value| !value.is_whitespace())
        .collect();
    if items.is_empty() {
        return Err(Diagnostic::error(Code::Css003, span, "empty calculation"));
    }
    let mut position = 0;
    let mut expr = parse_product(&items, &mut position, span)?;
    while position < items.len() {
        let op = match items[position] {
            value if value.is_delim('+') => ExprOp::Add,
            value if value.is_delim('-') => ExprOp::Sub,
            value => {
                return Err(Diagnostic::error(
                    Code::Css003,
                    value.span(),
                    "expected an operator; `+` and `-` need whitespace on both sides",
                ));
            }
        };
        position += 1;
        let rhs = parse_product(&items, &mut position, span)?;
        let joined = expr.span().to(rhs.span());
        expr = Expr::Binary {
            op,
            lhs: Box::new(expr),
            rhs: Box::new(rhs),
            span: joined,
        };
    }
    Ok(expr)
}

fn parse_product(items: &[&Cv], position: &mut usize, span: Span) -> Result<Expr, Diagnostic> {
    let mut expr = parse_operand(items, position, span)?;
    while let Some(value) = items.get(*position) {
        let op = if value.is_delim('*') {
            ExprOp::Mul
        } else if value.is_delim('/') {
            ExprOp::Div
        } else {
            break;
        };
        *position += 1;
        let rhs = parse_operand(items, position, span)?;
        let joined = expr.span().to(rhs.span());
        expr = Expr::Binary {
            op,
            lhs: Box::new(expr),
            rhs: Box::new(rhs),
            span: joined,
        };
    }
    Ok(expr)
}

fn parse_operand(items: &[&Cv], position: &mut usize, span: Span) -> Result<Expr, Diagnostic> {
    let Some(value) = items.get(*position) else {
        return Err(Diagnostic::error(
            Code::Css003,
            span,
            "calculation ends with an operator",
        ));
    };
    *position += 1;
    match value {
        Cv::Block(block) if block.open == '(' => parse_sum(trim(&block.contents), block.span),
        Cv::Token(token) if matches!(token.kind, TokenKind::Ident(_)) => Err(invalid(
            token.span,
            "keywords are not allowed in calculations",
        )),
        other => parse_term(other),
    }
}

// --- types ------------------------------------------------------------------------------------

/// Author parameter types visible to CSS as `var(--param-<id>)`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ParamType {
    Number,
    Int,
    Bool,
    Color,
    Choice,
}

/// One author parameter.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ParamInfo {
    pub id: Ident,
    pub ty: ParamType,
}

impl From<&ascii_program::ParamDecl> for ParamInfo {
    fn from(decl: &ascii_program::ParamDecl) -> Self {
        use ascii_program::ParamKind;
        Self {
            id: decl.id.clone(),
            ty: match decl.kind {
                ParamKind::Number { .. } => ParamType::Number,
                ParamKind::Int { .. } => ParamType::Int,
                ParamKind::Bool { .. } => ParamType::Bool,
                ParamKind::Color { .. } => ParamType::Color,
                ParamKind::Choice { .. } => ParamType::Choice,
            },
        }
    }
}

/// A custom property's type, as known to the type checker.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CustomType {
    pub syntax: Syntax,
    /// Declared with `@property` (its `var()` fallbacks are never used and are dropped).
    pub registered: bool,
}

/// What the type checker knows.
pub struct TypeCx<'a> {
    pub customs: &'a BTreeMap<CustomName, CustomType>,
    pub params: &'a [ParamInfo],
}

/// The dimension of a custom property syntax (`None` for glyphs).
#[must_use]
pub const fn syntax_dimension(syntax: Syntax) -> Option<Dimension> {
    match syntax {
        Syntax::Number => Some(Dimension::Number),
        Syntax::Integer => Some(Dimension::Integer),
        Syntax::Length | Syntax::Percentage | Syntax::LengthPercentage => Some(Dimension::Length),
        Syntax::Color => Some(Dimension::Color),
        Syntax::Angle => Some(Dimension::Angle),
        Syntax::Time => Some(Dimension::Time),
        Syntax::Glyphs => None,
    }
}

const fn dimension_name(dimension: Dimension) -> &'static str {
    match dimension {
        Dimension::Number => "a number",
        Dimension::Integer => "an integer",
        Dimension::Length => "a length",
        Dimension::Angle => "an angle",
        Dimension::Time => "a time",
        Dimension::Color => "a colour",
    }
}

/// A typed expression tree.
#[derive(Clone, Debug, PartialEq)]
pub enum Typed {
    Leaf(Leaf),
    Op(ExprOp, Vec<Typed>),
}

fn number_q16(number: Number, span: Span) -> Result<i32, Diagnostic> {
    number
        .to_q16()
        .ok_or_else(|| invalid(span, "number is outside the Q16.16 range (about +/-32768)"))
}

/// Resolves a custom property reference: a parameter leaf, a typed custom property, or the
/// fallback of a property that is never declared.
fn resolve_var(
    name: &str,
    name_span: Span,
    fallback: Option<&Expr>,
    want: Dimension,
    cx: &TypeCx<'_>,
) -> Result<(Typed, Dimension), Diagnostic> {
    if let Some(id) = name.strip_prefix("--param-") {
        let param = Ident::new(id)
            .and_then(|id| cx.params.iter().find(|param| param.id == id))
            .ok_or_else(|| {
                Diagnostic::error(
                    Code::Css013,
                    name_span,
                    format!("`{name}` names no author parameter"),
                )
            })?;
        let dimension = match param.ty {
            ParamType::Number => Dimension::Number,
            ParamType::Int => Dimension::Integer,
            ParamType::Color => Dimension::Color,
            ParamType::Bool | ParamType::Choice => {
                return Err(invalid(
                    name_span,
                    "boolean and choice parameters cannot be read from CSS",
                ));
            }
        };
        return Ok((Typed::Leaf(Leaf::Param(param.id.clone())), dimension));
    }
    let custom = CustomName::new(name).ok_or_else(|| {
        Diagnostic::error(
            Code::Css014,
            name_span,
            format!("`{name}` is not a valid custom property name"),
        )
        .with_help("custom properties match --[a-z][a-z0-9-]*")
    })?;
    let Some(info) = cx.customs.get(&custom) else {
        // Never declared anywhere: the reference is invalid, so CSS uses the fallback.
        return match fallback {
            Some(fallback) => typecheck(fallback, want, cx),
            None => Err(Diagnostic::error(
                Code::Css013,
                name_span,
                format!("custom property `{name}` is never declared"),
            )
            .with_help("declare it in a rule or with @property, or give var() a fallback")),
        };
    };
    let Some(dimension) = syntax_dimension(info.syntax) else {
        return Err(invalid(
            name_span,
            format!("`{name}` holds glyphs and cannot be used in this value"),
        ));
    };
    let fallback = match fallback {
        Some(fallback) if !info.registered => {
            let (typed, found) = typecheck(fallback, dimension, cx)?;
            if found != dimension {
                return Err(invalid(
                    fallback.span(),
                    format!("the fallback must be {}", dimension_name(dimension)),
                ));
            }
            match lower(&typed, fallback.span())? {
                Lowered::Const(scalar) => Some(Box::new(scalar_leaf(scalar))),
                Lowered::Leaf(Leaf::Var { .. } | Leaf::Param(_)) | Lowered::Tokens(_) => {
                    return Err(invalid(
                        fallback.span(),
                        "a var() fallback must be a single value without var()",
                    ));
                }
                Lowered::Leaf(leaf) => Some(Box::new(leaf)),
            }
        }
        _ => None,
    };
    Ok((
        Typed::Leaf(Leaf::Var {
            name: custom,
            fallback,
        }),
        dimension,
    ))
}

/// Assigns dimensions bottom-up. Number literals are integers when `want` is
/// [`Dimension::Integer`] and Q16.16 numbers otherwise.
///
/// # Errors
///
/// `SDK-CSS011` for dimension errors, `SDK-CSS010` for values of the wrong kind, and the
/// reference errors of [`resolve_var`].
pub fn typecheck(
    expr: &Expr,
    want: Dimension,
    cx: &TypeCx<'_>,
) -> Result<(Typed, Dimension), Diagnostic> {
    let leaf = |leaf: Leaf, dimension: Dimension| Ok((Typed::Leaf(leaf), dimension));
    match expr {
        Expr::Number(number, span) => {
            if want == Dimension::Integer {
                let value = number
                    .to_integer()
                    .ok_or_else(|| invalid(*span, "expected an integer"))?;
                leaf(Leaf::Int(value), Dimension::Integer)
            } else {
                leaf(Leaf::Num(number_q16(*number, *span)?), Dimension::Number)
            }
        }
        Expr::Percentage(number, span) => {
            if want != Dimension::Length {
                return Err(invalid(
                    *span,
                    format!("a percentage is not {}", dimension_name(want)),
                ));
            }
            leaf(
                Leaf::Len {
                    value: number_q16(*number, *span)?,
                    unit: Unit::Percent,
                },
                Dimension::Length,
            )
        }
        Expr::Dimension(number, kind, span) => match *kind {
            UnitKind::Length(unit) => leaf(
                Leaf::Len {
                    value: number_q16(*number, *span)?,
                    unit,
                },
                Dimension::Length,
            ),
            UnitKind::Angle(numerator, denominator) => {
                let degrees = number
                    .scaled(numerator, denominator, 16)
                    .and_then(|value| i32::try_from(value).ok())
                    .ok_or_else(|| invalid(*span, "angle is out of range"))?;
                leaf(Leaf::Angle(degrees), Dimension::Angle)
            }
            UnitKind::Time(ms_per_unit) => {
                let ms = number
                    .scaled(ms_per_unit, 1, 0)
                    .and_then(|value| i32::try_from(value).ok())
                    .ok_or_else(|| invalid(*span, "time is out of range"))?;
                leaf(Leaf::Ms(ms), Dimension::Time)
            }
            UnitKind::Resolution(..) => Err(Diagnostic::error(
                Code::Css007,
                *span,
                "resolution units are valid in media queries only",
            )),
        },
        Expr::Color(rgba, _) => leaf(Leaf::Color(*rgba), Dimension::Color),
        Expr::Keyword(word, span) => match color::named(word) {
            Some(rgba) if want == Dimension::Color => leaf(Leaf::Color(rgba), Dimension::Color),
            _ if word == "currentcolor" => Err(invalid(
                *span,
                "currentColor cannot be used inside calculations or color-mix()",
            )),
            _ => Err(invalid(*span, format!("unexpected keyword `{word}`"))),
        },
        Expr::Str(_, span) => Err(invalid(*span, "a string is not valid here")),
        Expr::Var {
            name,
            name_span,
            fallback,
            ..
        } => resolve_var(name, *name_span, fallback.as_deref(), want, cx),
        Expr::Binary { op, lhs, rhs, span } => {
            let (a, da) = typecheck(lhs, want, cx)?;
            let (b, db) = typecheck(rhs, want, cx)?;
            let result = binary_dimension(*op, da, db).ok_or_else(|| {
                Diagnostic::error(
                    Code::Css011,
                    *span,
                    match op {
                        ExprOp::Mul => format!(
                            "cannot multiply {} by {}",
                            dimension_name(da),
                            dimension_name(db)
                        ),
                        ExprOp::Div => format!(
                            "cannot divide {} by {}; divide by a number",
                            dimension_name(da),
                            dimension_name(db)
                        ),
                        _ => format!(
                            "cannot combine {} and {}",
                            dimension_name(da),
                            dimension_name(db)
                        ),
                    },
                )
            })?;
            Ok((Typed::Op(*op, vec![a, b]), result))
        }
        Expr::Math {
            function,
            args,
            span,
        } => {
            let mut typed = Vec::with_capacity(args.len());
            let mut dimension = None;
            for arg in args {
                let (t, d) = typecheck(arg, want, cx)?;
                if dimension.is_some_and(|found| found != d) || d == Dimension::Color {
                    return Err(Diagnostic::error(
                        Code::Css011,
                        *span,
                        "min(), max() and clamp() take arguments of one numeric dimension",
                    ));
                }
                dimension = Some(d);
                typed.push(t);
            }
            let dimension = dimension.unwrap_or(Dimension::Number);
            let tree = match function {
                MathFn::Clamp => Typed::Op(ExprOp::Clamp, typed),
                MathFn::Min | MathFn::Max => {
                    let op = if *function == MathFn::Min {
                        ExprOp::Min
                    } else {
                        ExprOp::Max
                    };
                    let mut iter = typed.into_iter();
                    let first = iter
                        .next()
                        .ok_or_else(|| invalid(*span, "empty argument list"))?;
                    iter.fold(first, |acc, next| Typed::Op(op, vec![acc, next]))
                }
            };
            Ok((tree, dimension))
        }
        Expr::Mix {
            space,
            a,
            a_percent,
            b,
            b_percent,
            span,
        } => typecheck_mix(*space, a, *a_percent, b, *b_percent, *span, cx),
        Expr::Gradient { span, .. } => Err(invalid(
            *span,
            "a gradient is valid only in background-image",
        )),
    }
}

fn binary_dimension(op: ExprOp, a: Dimension, b: Dimension) -> Option<Dimension> {
    use Dimension::{Color, Integer, Number};
    match op {
        ExprOp::Add | ExprOp::Sub => (a == b && a != Color).then_some(a),
        ExprOp::Mul => match (a, b) {
            (Integer, Integer) => Some(Integer),
            (Number, other) | (other, Number) if other != Color && other != Integer => Some(other),
            _ => None,
        },
        ExprOp::Div => match (a, b) {
            (Integer, Integer) => Some(Integer),
            (other, Number) if other != Color && other != Integer => Some(other),
            _ => None,
        },
        _ => None,
    }
}

fn percent_q16(percent: Option<(Number, Span)>) -> Result<Option<(i32, Span)>, Diagnostic> {
    percent
        .map(|(number, span)| {
            let value = number_q16(number, span)?;
            if !(0..=100 * ONE).contains(&value) {
                return Err(Diagnostic::error(
                    Code::Css018,
                    span,
                    "color-mix() percentages are between 0% and 100%",
                ));
            }
            Ok((value, span))
        })
        .transpose()
}

fn typecheck_mix(
    space: MixSpace,
    a: &Expr,
    a_percent: Option<(Number, Span)>,
    b: &Expr,
    b_percent: Option<(Number, Span)>,
    span: Span,
    cx: &TypeCx<'_>,
) -> Result<(Typed, Dimension), Diagnostic> {
    let operand = |expr: &Expr| -> Result<Typed, Diagnostic> {
        let (typed, dimension) = typecheck(expr, Dimension::Color, cx)?;
        if dimension != Dimension::Color {
            return Err(Diagnostic::error(
                Code::Css018,
                expr.span(),
                "color-mix() mixes colours",
            ));
        }
        Ok(typed)
    };
    let (ta, tb) = (operand(a)?, operand(b)?);
    let hundred = 100 * ONE;
    let (pa, pb) = match (percent_q16(a_percent)?, percent_q16(b_percent)?) {
        (None, None) => (hundred / 2, hundred / 2),
        (Some((pa, _)), None) => (pa, hundred - pa),
        (None, Some((pb, _))) => (hundred - pb, pb),
        (Some((pa, _)), Some((pb, _))) => (pa, pb),
    };
    let sum = pa + pb;
    if sum == 0 {
        return Err(Diagnostic::error(
            Code::Css018,
            span,
            "color-mix() percentages sum to zero",
        ));
    }
    let weight = fixed::from_ratio(i64::from(pb), i64::from(sum));
    let op = match space {
        MixSpace::Srgb => ExprOp::MixSrgb,
        MixSpace::Oklab => ExprOp::MixOklab,
        MixSpace::Oklch => ExprOp::MixOklch,
    };
    let tree = Typed::Op(op, vec![ta, tb, Typed::Leaf(Leaf::Num(weight))]);
    if sum < hundred {
        // CSS scales the result's alpha by the percentage sum; that needs constant operands.
        let Lowered::Const(Scalar::Color(mut rgba)) = lower(&tree, span)? else {
            return Err(Diagnostic::error(
                Code::Css018,
                span,
                "color-mix() percentages that sum below 100% need constant colours",
            ));
        };
        let alpha = fixed::div_round(i128::from(rgba[3]) * i128::from(sum), i128::from(hundred));
        rgba[3] = alpha.clamp(0, 255) as u8;
        return Ok((Typed::Leaf(Leaf::Color(rgba)), Dimension::Color));
    }
    Ok((tree, Dimension::Color))
}

// --- lowering ---------------------------------------------------------------------------------

/// A lowered expression.
#[derive(Clone, Debug, PartialEq)]
pub enum Lowered {
    /// A viewport-independent constant.
    Const(Scalar),
    /// One runtime leaf (a viewport-relative length, `var()` or parameter).
    Leaf(Leaf),
    /// A runtime postfix expression.
    Tokens(Vec<ExprToken>),
}

/// The scalar of a viewport-independent leaf.
#[must_use]
pub fn leaf_scalar(leaf: &Leaf) -> Option<Scalar> {
    Some(match leaf {
        Leaf::Num(value) => Scalar::Num(*value),
        Leaf::Int(value) => Scalar::Int(*value),
        Leaf::Len {
            value,
            unit: Unit::Px,
        } => Scalar::Px(*value),
        Leaf::Angle(value) => Scalar::Deg(*value),
        Leaf::Ms(value) => Scalar::Ms(*value),
        Leaf::Color(rgba) => Scalar::Color(*rgba),
        _ => return None,
    })
}

/// The leaf of a constant scalar.
#[must_use]
pub fn scalar_leaf(scalar: Scalar) -> Leaf {
    match scalar {
        Scalar::Num(value) => Leaf::Num(value),
        Scalar::Int(value) => Leaf::Int(value),
        Scalar::Px(value) => Leaf::Len {
            value,
            unit: Unit::Px,
        },
        Scalar::Deg(value) => Leaf::Angle(value),
        Scalar::Ms(value) => Leaf::Ms(value),
        Scalar::Color(rgba) => Leaf::Color(rgba),
    }
}

/// Folds constant subtrees and flattens the rest to postfix.
///
/// # Errors
///
/// `SDK-CSS011` when a folded operation is ill-typed (unreachable after [`typecheck`]).
pub fn lower(typed: &Typed, span: Span) -> Result<Lowered, Diagnostic> {
    match typed {
        Typed::Leaf(leaf) => Ok(match leaf_scalar(leaf) {
            Some(scalar) => Lowered::Const(scalar),
            None => Lowered::Leaf(leaf.clone()),
        }),
        Typed::Op(op, args) => {
            let lowered = args
                .iter()
                .map(|arg| lower(arg, span))
                .collect::<Result<Vec<_>, _>>()?;
            if let Some(scalars) = lowered
                .iter()
                .map(|item| match item {
                    Lowered::Const(scalar) => Some(*scalar),
                    _ => None,
                })
                .collect::<Option<Vec<_>>>()
            {
                return apply(*op, &scalars)
                    .map(Lowered::Const)
                    .ok_or_else(|| Diagnostic::error(Code::Css011, span, "ill-typed calculation"));
            }
            let mut tokens = Vec::new();
            for item in lowered {
                match item {
                    Lowered::Const(scalar) => tokens.push(ExprToken::Leaf(scalar_leaf(scalar))),
                    Lowered::Leaf(leaf) => tokens.push(ExprToken::Leaf(leaf)),
                    Lowered::Tokens(inner) => tokens.extend(inner),
                }
            }
            tokens.push(ExprToken::Op(*op));
            Ok(Lowered::Tokens(tokens))
        }
    }
}

/// The table term of a lowered expression, checked against the expression limits.
///
/// # Errors
///
/// `SDK-CSS020` beyond 64 tokens or stack depth 16.
pub fn to_term(lowered: Lowered, span: Span) -> Result<Term, Diagnostic> {
    match lowered {
        Lowered::Const(scalar) => Ok(Term::Leaf(scalar_leaf(scalar))),
        Lowered::Leaf(leaf) => Ok(Term::Leaf(leaf)),
        Lowered::Tokens(tokens) => {
            if tokens.len() > MAX_EXPR_TOKENS {
                return Err(Diagnostic::error(
                    Code::Css020,
                    span,
                    format!(
                        "calculation lowers to {} tokens; the limit is {MAX_EXPR_TOKENS}",
                        tokens.len()
                    ),
                ));
            }
            let mut depth = 0usize;
            for token in &tokens {
                match token {
                    ExprToken::Leaf(_) => {
                        depth += 1;
                        if depth > MAX_EXPR_STACK {
                            return Err(Diagnostic::error(
                                Code::Css020,
                                span,
                                format!(
                                    "calculation nests deeper than the evaluation stack ({MAX_EXPR_STACK})"
                                ),
                            ));
                        }
                    }
                    ExprToken::Op(op) => depth = depth + 1 - op.arity(),
                }
            }
            Ok(Term::Expr(tokens))
        }
    }
}

/// Typechecks, lowers and limits one scalar value of dimension `want`.
///
/// # Errors
///
/// The errors of [`typecheck`], [`lower`] and [`to_term`], and `SDK-CSS010` when the result is
/// not of dimension `want`.
pub fn scalar_term(expr: &Expr, want: Dimension, cx: &TypeCx<'_>) -> Result<Term, Diagnostic> {
    // A bare `0` is a valid length or angle.
    if let Expr::Number(number, _) = expr
        && number.is_zero()
    {
        match want {
            Dimension::Length => {
                return Ok(Term::Leaf(Leaf::Len {
                    value: 0,
                    unit: Unit::Px,
                }));
            }
            Dimension::Angle => return Ok(Term::Leaf(Leaf::Angle(0))),
            _ => {}
        }
    }
    let (typed, found) = typecheck(expr, want, cx)?;
    if found != want {
        return Err(invalid(
            expr.span(),
            format!(
                "expected {}, found {}",
                dimension_name(want),
                dimension_name(found)
            ),
        ));
    }
    to_term(lower(&typed, expr.span())?, expr.span())
}

// --- property values --------------------------------------------------------------------------

fn keyword(word: &str, span: Span, allowed: &[&str]) -> Result<Leaf, Diagnostic> {
    if allowed.contains(&word)
        && let Some(keyword) = Keyword::parse(word)
    {
        return Ok(Leaf::Kw(keyword));
    }
    Err(invalid(span, format!("`{word}` is not valid here"))
        .with_help(format!("expected one of: {}", allowed.join(", "))))
}

fn single<'a>(terms: &'a [Expr], span: Span, what: &str) -> Result<&'a Expr, Diagnostic> {
    match terms {
        [term] => Ok(term),
        [] => Err(invalid(span, format!("missing {what}"))),
        [_, extra, ..] => Err(invalid(extra.span(), format!("expected one {what}"))),
    }
}

/// Glyph sequences: strings of at most 64 printable Unicode scalar values.
fn glyphs(text: &str, span: Span) -> Result<Vec<char>, Diagnostic> {
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() || chars.len() > MAX_GLYPHS {
        return Err(invalid(
            span,
            format!("a glyph sequence has 1 to {MAX_GLYPHS} glyphs"),
        ));
    }
    if !chars.iter().all(|c| ascii_program::ir::is_display_char(*c)) {
        return Err(invalid(span, "glyphs must be printable characters"));
    }
    Ok(chars)
}

/// Lowers the value of a property of class `class` (`keywords` are the property's keywords).
///
/// # Errors
///
/// `SDK-CSS010` for values that do not fit, `SDK-CSS021` for later-stage classes, and the
/// errors of the typed lowering.
pub fn property_value(
    name: &str,
    class: ValueClass,
    keywords: &[&str],
    terms: &[Expr],
    span: Span,
    cx: &TypeCx<'_>,
) -> Result<Value, Diagnostic> {
    let one_scalar = |want: Dimension| -> Result<Value, Diagnostic> {
        let term = single(terms, span, "value")?;
        if let Expr::Keyword(word, at) = term
            && (want != Dimension::Color || color::named(word).is_none())
        {
            if want == Dimension::Color && !keywords.contains(&word.as_str()) {
                return Err(Diagnostic::error(
                    Code::Css018,
                    *at,
                    format!("`{word}` is not a colour"),
                )
                .with_help("use a named colour, a hex colour or a colour function"));
            }
            return Ok(Value::Term(Term::Leaf(keyword(word, *at, keywords)?)));
        }
        if want == Dimension::Number
            && name == "opacity"
            && let Expr::Percentage(number, at) = term
        {
            let value = number
                .scaled(1, 100, 16)
                .and_then(|v| i32::try_from(v).ok())
                .ok_or_else(|| invalid(*at, "percentage is out of range"))?;
            return Ok(Value::Term(Term::Leaf(Leaf::Num(value))));
        }
        Ok(Value::Term(scalar_term(term, want, cx)?))
    };
    match class {
        ValueClass::Color => one_scalar(Dimension::Color),
        ValueClass::Length => one_scalar(Dimension::Length),
        ValueClass::Number => one_scalar(Dimension::Number),
        ValueClass::Integer => one_scalar(Dimension::Integer),
        ValueClass::Angle => one_scalar(Dimension::Angle),
        ValueClass::Time => one_scalar(Dimension::Time),
        ValueClass::Keyword => {
            let term = single(terms, span, "keyword")?;
            match term {
                Expr::Keyword(word, at) => {
                    if name == "object-fit" && word == "fill" {
                        return Err(invalid(*at, "object-fit: fill is not supported").with_help(
                            "the engine never stretches a layer; use contain or cover",
                        ));
                    }
                    Ok(Value::Term(Term::Leaf(keyword(word, *at, keywords)?)))
                }
                other => Err(invalid(other.span(), "expected a keyword")
                    .with_help(format!("expected one of: {}", keywords.join(", ")))),
            }
        }
        ValueClass::LengthList(max) => {
            if terms.is_empty() || terms.len() > usize::from(max) {
                return Err(invalid(span, format!("expected 1 to {max} lengths")));
            }
            if name == "object-position" {
                return object_position(terms, span, cx);
            }
            let lowered = terms
                .iter()
                .map(|term| match term {
                    Expr::Keyword(word, at) => keyword(word, *at, keywords).map(Term::Leaf),
                    other => scalar_term(other, Dimension::Length, cx),
                })
                .collect::<Result<Vec<_>, _>>()?;
            Ok(match <[Term; 1]>::try_from(lowered) {
                Ok([term]) => Value::Term(term),
                Err(list) => Value::List(list),
            })
        }
        ValueClass::Image => {
            let term = single(terms, span, "image")?;
            match term {
                Expr::Keyword(word, at) => {
                    Ok(Value::Term(Term::Leaf(keyword(word, *at, keywords)?)))
                }
                Expr::Gradient {
                    function,
                    groups,
                    span,
                } => gradient(*function, groups, *span, cx).map(Value::Call),
                other => Err(invalid(
                    other.span(),
                    "background-image takes none or a gradient",
                )),
            }
        }
        ValueClass::Glyphs => {
            let term = single(terms, span, "glyph sequence")?;
            match term {
                Expr::Str(text, at) => glyphs(text, *at).map(Value::Glyphs),
                Expr::Var {
                    name: var,
                    name_span,
                    fallback: None,
                    ..
                } => {
                    let custom = CustomName::new(var)
                        .filter(|custom| {
                            cx.customs
                                .get(custom)
                                .is_some_and(|info| info.syntax == Syntax::Glyphs)
                        })
                        .ok_or_else(|| {
                            Diagnostic::error(
                                Code::Css013,
                                *name_span,
                                format!("`{var}` is not a declared glyph custom property"),
                            )
                        })?;
                    Ok(Value::Term(Term::Leaf(Leaf::Var {
                        name: custom,
                        fallback: None,
                    })))
                }
                other => Err(invalid(other.span(), "expected a string of glyphs")),
            }
        }
        ValueClass::Transform
        | ValueClass::Animations
        | ValueClass::Transitions
        | ValueClass::Easing => Err(Diagnostic::error(
            Code::Css010,
            span,
            format!("`{name}` takes a transform, animation or easing list"),
        )),
        ValueClass::Tracks | ValueClass::Placement => Err(Diagnostic::error(
            Code::Css021,
            span,
            format!("`{name}` is not supported by this compiler stage yet"),
        )
        .with_help("transforms and animations arrive with SDK-004, grid tracks with SDK-005")),
    }
}

/// `object-position`: one or two positions normalized to `[x, y]` with keywords `start`,
/// `center` and `end` (`left`/`top` are `start`, `right`/`bottom` are `end`).
fn object_position(terms: &[Expr], span: Span, cx: &TypeCx<'_>) -> Result<Value, Diagnostic> {
    #[derive(Clone, Copy, PartialEq)]
    enum Axis {
        X,
        Y,
        Either,
    }
    let classify = |term: &Expr| -> Result<(Axis, Term), Diagnostic> {
        let kw = |text: &str| Term::Leaf(Leaf::Kw(closed_keyword(text)));
        match term {
            Expr::Keyword(word, at) => Ok(match word.as_str() {
                "left" => (Axis::X, kw("start")),
                "right" => (Axis::X, kw("end")),
                "top" => (Axis::Y, kw("start")),
                "bottom" => (Axis::Y, kw("end")),
                "center" => (Axis::Either, kw("center")),
                _ => return Err(invalid(*at, format!("`{word}` is not a position"))),
            }),
            other => Ok((Axis::Either, scalar_term(other, Dimension::Length, cx)?)),
        }
    };
    let center = || Term::Leaf(Leaf::Kw(closed_keyword("center")));
    let (x, y) = match terms {
        [one] => {
            let (axis, term) = classify(one)?;
            match axis {
                Axis::Y => (center(), term),
                _ => (term, center()),
            }
        }
        [first, second] => {
            let (a, ta) = classify(first)?;
            let (b, tb) = classify(second)?;
            match (a, b) {
                (Axis::Y, Axis::X | Axis::Either) | (Axis::Either, Axis::X) => (tb, ta),
                (Axis::X, Axis::X) | (Axis::Y, Axis::Y) => {
                    return Err(invalid(span, "both positions name the same axis"));
                }
                _ => (ta, tb),
            }
        }
        _ => return Err(invalid(span, "object-position takes one or two positions")),
    };
    Ok(Value::List(vec![x, y]))
}

/// A keyword this module uses itself; every one is in the closed table.
fn closed_keyword(text: &str) -> Keyword {
    Keyword::parse(text).expect("the closed keyword table contains every position keyword")
}

/// A gradient's lead angle: the table tells it apart from stops only as a constant angle.
fn constant_angle(expr: &Expr, cx: &TypeCx<'_>) -> Result<Term, Diagnostic> {
    match scalar_term(expr, Dimension::Angle, cx)? {
        term @ Term::Leaf(Leaf::Angle(_)) => Ok(term),
        _ => Err(Diagnostic::error(
            Code::Css019,
            expr.span(),
            "a gradient angle must be a constant",
        )
        .with_help("use deg, rad or turn without var() or viewport units")),
    }
}

/// Lowers a gradient to the table's call shape: an optional lead (angle, or `circle` /
/// `ellipse`), then 2 to 16 colour stops, each with up to two positions.
fn gradient(
    function: StyleFn,
    groups: &[Vec<Expr>],
    span: Span,
    cx: &TypeCx<'_>,
) -> Result<Call, Diagnostic> {
    let bad = |at: Span, message: &str| Diagnostic::error(Code::Css019, at, message.to_owned());
    let mut args = Vec::new();
    let mut groups = groups.iter().peekable();
    // Lead group: anything that does not start with a colour.
    if let Some(first) = groups.peek() {
        let is_stop = matches!(
            first.first(),
            Some(Expr::Color(..) | Expr::Var { .. } | Expr::Mix { .. })
        ) || matches!(first.first(), Some(Expr::Keyword(word, _)) if color::named(word).is_some() || word == "currentcolor");
        if !is_stop {
            let lead = groups.next().map(Vec::as_slice).unwrap_or_default();
            let lead_span = lead.first().map_or(span, Expr::span);
            match function {
                StyleFn::LinearGradient => match lead {
                    [angle @ Expr::Dimension(_, UnitKind::Angle(..), _)]
                    | [angle @ Expr::Number(..)] => {
                        args.push(constant_angle(angle, cx)?);
                    }
                    [Expr::Keyword(to, _), Expr::Keyword(side, at)] if to == "to" => {
                        let degrees = match side.as_str() {
                            "top" => 0,
                            "right" => 90,
                            "bottom" => 180,
                            "left" => 270,
                            _ => return Err(bad(*at, "unknown gradient side")),
                        };
                        args.push(Term::Leaf(Leaf::Angle(degrees * ONE)));
                    }
                    [Expr::Keyword(to, _), _, corner, ..] if to == "to" => {
                        return Err(bad(
                            corner.span(),
                            "corner directions depend on the box aspect and are not supported",
                        )
                        .with_help("use an angle, for example 45deg"));
                    }
                    _ => return Err(bad(lead_span, "expected an angle or `to <side>`")),
                },
                StyleFn::ConicGradient => match lead {
                    [Expr::Keyword(from, _), angle] if from == "from" => {
                        args.push(constant_angle(angle, cx)?);
                    }
                    _ => {
                        return Err(bad(lead_span, "expected `from <angle>`").with_help(
                            "conic gradients are centred on the layer; `at` is not supported",
                        ));
                    }
                },
                _ => match lead {
                    [Expr::Keyword(shape, at)] if shape == "circle" || shape == "ellipse" => {
                        args.push(Term::Leaf(keyword(shape, *at, &["circle", "ellipse"])?));
                    }
                    _ => {
                        return Err(bad(lead_span, "expected `circle` or `ellipse`").with_help(
                            "radial gradients use the farthest corner and are centred on the layer",
                        ));
                    }
                },
            }
        }
    }
    let mut stops = 0usize;
    for group in groups {
        let Some((colour, positions)) = group.split_first() else {
            continue;
        };
        if positions.len() > 2 {
            return Err(bad(
                positions[2].span(),
                "a colour stop has at most two positions",
            ));
        }
        let colour_term = match colour {
            Expr::Keyword(word, at) if word == "currentcolor" => {
                Term::Leaf(keyword(word, *at, &["currentcolor"])?)
            }
            other => scalar_term(other, Dimension::Color, cx).map_err(|error| {
                if error.code == Code::Css010 {
                    bad(other.span(), "expected a colour stop")
                } else {
                    error
                }
            })?,
        };
        args.push(colour_term);
        stops += 1;
        for position in positions {
            let term = match position {
                Expr::Dimension(_, UnitKind::Angle(..), _)
                    if function == StyleFn::ConicGradient =>
                {
                    scalar_term(position, Dimension::Angle, cx)?
                }
                other => scalar_term(other, Dimension::Length, cx)?,
            };
            if !matches!(term, Term::Leaf(Leaf::Len { .. } | Leaf::Angle(_))) {
                return Err(bad(
                    position.span(),
                    "stop positions are constant lengths, percentages or angles",
                ));
            }
            args.push(term);
        }
    }
    if !(2..=ascii_program::limits::MAX_GRADIENT_STOPS).contains(&stops) {
        return Err(bad(span, "a gradient needs 2 to 16 colour stops"));
    }
    if args.len() > ascii_program::limits::MAX_CALL_ARGS {
        return Err(Diagnostic::error(
            Code::Css020,
            span,
            "gradient has too many arguments",
        ));
    }
    Ok(Call { function, args })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::css::parser::component_values;
    use crate::css::tokenizer::tokenize;

    fn terms(text: &str) -> Vec<Expr> {
        parse_terms(&component_values(&tokenize(text).unwrap()).unwrap()).unwrap()
    }

    fn term_of(text: &str, want: Dimension) -> Result<Term, Diagnostic> {
        let customs = BTreeMap::from([
            (
                CustomName::new("--w").unwrap(),
                CustomType {
                    syntax: Syntax::Length,
                    registered: false,
                },
            ),
            (
                CustomName::new("--n").unwrap(),
                CustomType {
                    syntax: Syntax::Number,
                    registered: true,
                },
            ),
            (
                CustomName::new("--c").unwrap(),
                CustomType {
                    syntax: Syntax::Color,
                    registered: false,
                },
            ),
        ]);
        let params = [ParamInfo {
            id: Ident::new("tint").unwrap(),
            ty: ParamType::Color,
        }];
        let cx = TypeCx {
            customs: &customs,
            params: &params,
        };
        let parsed = parse_terms(&component_values(&tokenize(text)?)?)?;
        scalar_term(&parsed[0], want, &cx)
    }

    fn px(value: i32) -> Leaf {
        Leaf::Len {
            value: value * ONE,
            unit: Unit::Px,
        }
    }

    #[test]
    fn constant_subtrees_fold_with_the_engine_arithmetic() {
        assert_eq!(
            term_of("calc(10px + 2px * 3)", Dimension::Length).unwrap(),
            Term::Leaf(px(16))
        );
        assert_eq!(
            term_of("calc((1px + 1px) / 4)", Dimension::Length).unwrap(),
            Term::Leaf(Leaf::Len {
                value: ONE / 2,
                unit: Unit::Px
            })
        );
        assert_eq!(
            term_of("min(4px, 2px, 3px)", Dimension::Length).unwrap(),
            Term::Leaf(px(2))
        );
        assert_eq!(
            term_of("clamp(5px, 1px, 3px)", Dimension::Length).unwrap(),
            Term::Leaf(px(5))
        );
        assert_eq!(
            term_of("calc(1s / 4)", Dimension::Time).unwrap(),
            Term::Leaf(Leaf::Ms(250))
        );
        assert_eq!(
            term_of("0.5turn", Dimension::Angle).unwrap(),
            Term::Leaf(Leaf::Angle(180 * ONE))
        );
        assert_eq!(
            term_of("calc(2 + 3)", Dimension::Integer).unwrap(),
            Term::Leaf(Leaf::Int(5))
        );
        assert_eq!(term_of("0", Dimension::Length).unwrap(), Term::Leaf(px(0)));
        // Viewport-relative leaves stay runtime: folding them would round differently.
        assert_eq!(
            term_of("calc(10vw + 2px * 3)", Dimension::Length).unwrap(),
            Term::Expr(vec![
                ExprToken::Leaf(Leaf::Len {
                    value: 10 * ONE,
                    unit: Unit::Vw
                }),
                ExprToken::Leaf(px(6)),
                ExprToken::Op(ExprOp::Add),
            ])
        );
        assert_eq!(
            term_of("clamp(200px, 40vw, 1200px)", Dimension::Length).unwrap(),
            Term::Expr(vec![
                ExprToken::Leaf(px(200)),
                ExprToken::Leaf(Leaf::Len {
                    value: 40 * ONE,
                    unit: Unit::Vw
                }),
                ExprToken::Leaf(px(1200)),
                ExprToken::Op(ExprOp::Clamp),
            ])
        );
        let red_blue = term_of("color-mix(in srgb, red, blue)", Dimension::Color).unwrap();
        assert_eq!(red_blue, Term::Leaf(Leaf::Color([128, 0, 128, 255])));
        let faded = term_of("color-mix(in srgb, red 30%, blue 20%)", Dimension::Color).unwrap();
        assert_eq!(faded, Term::Leaf(Leaf::Color([153, 0, 102, 128])));
        assert!(matches!(
            term_of("color-mix(in oklab, var(--param-tint), white 15%)", Dimension::Color).unwrap(),
            Term::Expr(tokens) if tokens.len() == 4
        ));
        assert_eq!(
            term_of("var(--n, 3)", Dimension::Number).unwrap(),
            Term::Leaf(Leaf::Var {
                name: CustomName::new("--n").unwrap(),
                fallback: None
            }),
            "fallbacks of registered properties are never used"
        );
        assert_eq!(
            term_of("var(--w, 4px)", Dimension::Length).unwrap(),
            Term::Leaf(Leaf::Var {
                name: CustomName::new("--w").unwrap(),
                fallback: Some(Box::new(px(4)))
            }),
        );
        assert_eq!(
            term_of("var(--never, 7px)", Dimension::Length).unwrap(),
            Term::Leaf(px(7))
        );
    }

    #[test]
    fn dimension_errors_are_coded() {
        for (text, want) in [
            ("calc(10px * 2vw)", Dimension::Length),
            ("calc(1px + 1)", Dimension::Length),
            ("calc(1px / 1px)", Dimension::Length),
            ("min(1px, 1deg)", Dimension::Length),
            ("calc(red * 2)", Dimension::Color),
        ] {
            let error = term_of(text, want).unwrap_err();
            assert!(
                matches!(error.code, Code::Css011 | Code::Css010),
                "{text}: {error:?}"
            );
        }
        assert_eq!(
            term_of("calc(10px * 2vw)", Dimension::Length)
                .unwrap_err()
                .code,
            Code::Css011
        );
        assert_eq!(
            term_of("calc(1px +1px)", Dimension::Length)
                .unwrap_err()
                .code,
            Code::Css003
        );
        assert_eq!(
            term_of("var(--nope)", Dimension::Length).unwrap_err().code,
            Code::Css013
        );
        assert_eq!(
            term_of("var(--param-nope)", Dimension::Color)
                .unwrap_err()
                .code,
            Code::Css013
        );
        assert_eq!(
            term_of("var(--Bad)", Dimension::Color).unwrap_err().code,
            Code::Css014
        );
        assert_eq!(
            term_of("10furlongs", Dimension::Length).unwrap_err().code,
            Code::Css007
        );
        assert_eq!(
            term_of("2dppx", Dimension::Length).unwrap_err().code,
            Code::Css007
        );
        assert_eq!(
            term_of("url(a.png)", Dimension::Length).unwrap_err().code,
            Code::Css008
        );
        assert_eq!(
            term_of("env(safe-area-inset-top)", Dimension::Length)
                .unwrap_err()
                .code,
            Code::Css008
        );
        assert_eq!(
            term_of("attr(x)", Dimension::Length).unwrap_err().code,
            Code::Css008
        );
        assert_eq!(
            term_of("rotate(1deg)", Dimension::Angle).unwrap_err().code,
            Code::Css010
        );
        assert_eq!(
            term_of("40000px", Dimension::Length).unwrap_err().code,
            Code::Css010
        );
        assert_eq!(
            term_of(
                "color-mix(in srgb, var(--c) 10%, red 10%)",
                Dimension::Color
            )
            .unwrap_err()
            .code,
            Code::Css018
        );
        assert_eq!(
            term_of("color-mix(in lab, red, blue)", Dimension::Color)
                .unwrap_err()
                .code,
            Code::Css018
        );
        let deep = format!("{}1px{}", "calc(1px + ".repeat(20), ")".repeat(20));
        assert!(
            term_of(&deep, Dimension::Length).is_ok(),
            "constant folding removes the depth"
        );
    }

    #[test]
    fn expression_limits_are_enforced() {
        let wide = format!("calc({})", vec!["1vw"; 40].join(" + "));
        assert_eq!(
            term_of(&wide, Dimension::Length).unwrap_err().code,
            Code::Css020
        );
        let nested = format!("{}1vw{}", "calc(1vw + ".repeat(20), ")".repeat(20));
        assert_eq!(
            term_of(&nested, Dimension::Length).unwrap_err().code,
            Code::Css020
        );
        assert_eq!(terms("a 'b' #fff").len(), 3);
    }
}
