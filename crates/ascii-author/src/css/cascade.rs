//! The cascade: rules, `@property`, custom property typing, `var()` cycle detection, selector
//! matching, specificity and source order, and assembly of the style tables.
//!
//! The compiled `rules` table is in cascade order (later wins). Each source rule becomes one
//! table rule per matched element, ordered by specificity and then source order, so the engine
//! only applies rules whose condition holds, in table order. SDK defaults come first (they are
//! the engine's initial values), author rules follow, and user parameter overrides apply
//! through `--param-*` leaves when the engine resolves them.

use std::collections::{BTreeMap, BTreeSet};

use ascii_program::ir::{CustomName, Ident};
use ascii_program::limits::{
    MAX_CONDITION_CHILDREN, MAX_CONDITIONS, MAX_CUSTOM_PROPERTIES, MAX_DECLARATIONS,
    MAX_STYLE_RULES,
};
use ascii_program::style::{
    Applies, Condition, ContainerRef, Decl, Leaf, PropertyDecl, PropertyName, PropertySpec,
    Rule as TableRule, StyleTables, Syntax, Term, Unit, Value, property_spec,
};
use ascii_program::style_math::Dimension;

use crate::css::media::{Cond, ContainerQuery, Scope, parse_container, parse_media};
use crate::css::parser::{self, Rule, StyleRule, component_values, declarations, rule_list, trim};
use crate::css::selectors::{Specificity, Target, matches, parse_list};
use crate::css::tokenizer::{TokenKind, tokenize};
use crate::css::tree::LayerTree;
use crate::css::values::{
    CustomType, Expr, ParamInfo, ParamType, TypeCx, UnitKind, parse_terms, property_value,
    syntax_dimension,
};
use crate::diag::{Code, Diagnostic, Span};

/// Diagnostics reported before compilation stops.
pub const MAX_DIAGNOSTICS: usize = 64;

/// The inputs of a stylesheet compilation besides its text.
#[derive(Clone, Copy, Debug)]
pub struct StyleInput<'a> {
    pub tree: &'a LayerTree,
    pub params: &'a [ParamInfo],
}

/// A compiled stylesheet.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CompiledStyle {
    pub tables: StyleTables,
}

/// Why a compilation did not produce tables.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CompileFailure {
    Diagnostics(Vec<Diagnostic>),
    Cancelled,
}

#[derive(Clone, Copy, Debug)]
enum DeclName {
    Supported(&'static PropertySpec),
    Custom,
}

#[derive(Clone, Debug)]
struct ParsedDecl {
    name: DeclName,
    /// Lowercased name of a supported property, or the custom property name.
    text: String,
    custom: Option<CustomName>,
    terms: Vec<Expr>,
    span: Span,
    value_span: Span,
}

#[derive(Clone, Debug)]
struct SourceRule {
    selectors: Vec<crate::css::selectors::Selector>,
    decls: Vec<ParsedDecl>,
    media: Cond,
    containers: Vec<ContainerQuery>,
    span: Span,
}

#[derive(Clone, Debug)]
struct Registered {
    syntax: Syntax,
    inherits: bool,
    initial: Value,
}

#[derive(Clone, Debug)]
struct Lowered {
    prop: PropertyName,
    value: Value,
    span: Span,
    uses_em: bool,
    /// Index of the source declaration (for applicability reports).
    source: usize,
}

struct Collector {
    errors: Vec<Diagnostic>,
}

impl Collector {
    fn push(&mut self, diagnostic: Diagnostic) {
        if self.errors.len() < MAX_DIAGNOSTICS {
            self.errors.push(diagnostic);
        }
    }

    fn full(&self) -> bool {
        self.errors.len() >= MAX_DIAGNOSTICS
    }
}

const LATER_STAGE_PROPERTIES: &[&str] =
    &["transform", "transform-origin", "animation", "transition"];

fn later_stage_property(name: &str) -> bool {
    LATER_STAGE_PROPERTIES.contains(&name)
        || name.starts_with("animation-")
        || name.starts_with("transition-")
}

fn suggestion(name: &str) -> Option<&'static str> {
    Some(match name {
        "background" => "use background-color or background-image",
        "font" | "font-family" | "font-weight" | "font-style" => {
            "glyphs come from the measured glyph table; use --glyph-set or --glyph-ramp"
        }
        "position" => "layers are positioned with inset, top, right, bottom and left",
        "border" | "border-radius" | "box-shadow" | "outline" => {
            "cells have no borders; draw with glyphs in a program"
        }
        "filter" | "backdrop-filter" => "use the scene graph's effect nodes",
        "cursor" | "pointer-events" => "pointer effects go through consent-gated programs",
        _ => return None,
    })
}

fn classify(
    decl: &parser::Declaration,
    out: &mut Collector,
) -> Option<(DeclName, String, Option<CustomName>)> {
    let raw = decl.name.as_str();
    if raw.starts_with("--") {
        if let Some(spec) = property_spec(raw) {
            return Some((DeclName::Supported(spec), raw.to_owned(), None));
        }
        let Some(custom) = CustomName::new(raw) else {
            out.push(
                Diagnostic::new(
                    Code::CustomProperty,
                    decl.name_span,
                    format!("`{raw}` is not a valid custom property name"),
                )
                .with_help("custom properties match --[a-z][a-z0-9-]*"),
            );
            return None;
        };
        if custom.is_reserved() {
            out.push(
                Diagnostic::new(
                    Code::CustomProperty,
                    decl.name_span,
                    format!("`{raw}` is reserved for author parameters"),
                )
                .with_help("parameters are read-only; read them with var(--param-<id>)"),
            );
            return None;
        }
        return Some((DeclName::Custom, raw.to_owned(), Some(custom)));
    }
    let name = raw.to_ascii_lowercase();
    if later_stage_property(&name) {
        out.push(
            Diagnostic::new(
                Code::LaterStage,
                decl.name_span,
                format!("`{name}` is not supported by this compiler stage yet"),
            )
            .with_help("transforms, keyframes and transitions arrive with SDK-004"),
        );
        return None;
    }
    match property_spec(&name) {
        Some(spec) => Some((DeclName::Supported(spec), name, None)),
        None => {
            let mut diagnostic = Diagnostic::new(
                Code::UnsupportedProperty,
                decl.name_span,
                format!("property `{name}` is not supported"),
            );
            if let Some(help) = suggestion(&name) {
                diagnostic = diagnostic.with_help(help);
            }
            out.push(diagnostic);
            None
        }
    }
}

fn parse_declarations(block: &parser::Block, out: &mut Collector) -> Vec<ParsedDecl> {
    let decls = match declarations(block) {
        Ok(decls) => decls,
        Err(error) => {
            out.push(error);
            return Vec::new();
        }
    };
    let mut parsed = Vec::new();
    for decl in &decls {
        let Some((name, text, custom)) = classify(decl, out) else {
            continue;
        };
        match parse_terms(&decl.value) {
            Ok(terms) => parsed.push(ParsedDecl {
                name,
                text,
                custom,
                terms,
                span: decl.span,
                value_span: decl.value_span,
            }),
            Err(error) => out.push(error),
        }
    }
    parsed
}

const UNSUPPORTED_AT_RULES: &[(&str, &str)] = &[
    (
        "import",
        "packages are single-file: put every rule in the one stylesheet",
    ),
    (
        "font-face",
        "glyphs come from the measured glyph table; fonts cannot be loaded",
    ),
    (
        "layer",
        "order rules by specificity and source order instead",
    ),
    (
        "supports",
        "the supported subset is fixed; unsupported syntax is always an error",
    ),
    ("page", "scenes are not paged media"),
    ("namespace", "selectors have no namespaces"),
    ("charset", "stylesheets are always UTF-8"),
];

struct Walker<'a> {
    rules: Vec<SourceRule>,
    registered: BTreeMap<CustomName, (Registered, Span)>,
    out: &'a mut Collector,
}

impl Walker<'_> {
    fn walk(
        &mut self,
        rules: &[Rule],
        media: &Cond,
        containers: &[ContainerQuery],
        top_level: bool,
    ) {
        for rule in rules {
            if self.out.full() {
                return;
            }
            match rule {
                Rule::Style(style) => self.style_rule(style, media, containers),
                Rule::At(at) => {
                    let name = at.name.to_ascii_lowercase();
                    let block = || at.block.as_ref().map(|block| block.contents.as_slice());
                    match name.as_str() {
                        "media" => {
                            let Some(contents) = block() else {
                                self.out.push(Diagnostic::new(
                                    Code::InvalidMediaQuery,
                                    at.span,
                                    "@media needs a block",
                                ));
                                continue;
                            };
                            match (parse_media(&at.prelude, at.name_span), rule_list(contents)) {
                                (Ok(cond), Ok(inner)) => {
                                    let combined = Cond::All(vec![media.clone(), cond]).simplify();
                                    self.walk(&inner, &combined, containers, false);
                                }
                                (Err(error), _) | (_, Err(error)) => self.out.push(error),
                            }
                        }
                        "container" => {
                            let Some(contents) = block() else {
                                self.out.push(Diagnostic::new(
                                    Code::InvalidContainerQuery,
                                    at.span,
                                    "@container needs a block",
                                ));
                                continue;
                            };
                            match (
                                parse_container(&at.prelude, at.name_span),
                                rule_list(contents),
                            ) {
                                (Ok(query), Ok(inner)) => {
                                    let mut nested = containers.to_vec();
                                    nested.push(query);
                                    self.walk(&inner, media, &nested, false);
                                }
                                (Err(error), _) | (_, Err(error)) => self.out.push(error),
                            }
                        }
                        "property" => {
                            if !top_level {
                                self.out.push(Diagnostic::new(
                                    Code::InvalidPropertyRule,
                                    at.name_span,
                                    "@property must be at the top level",
                                ));
                                continue;
                            }
                            self.property_rule(at);
                        }
                        "keyframes" => self.out.push(
                            Diagnostic::new(
                                Code::LaterStage,
                                at.name_span,
                                "@keyframes is not supported by this compiler stage yet",
                            )
                            .with_help("keyframes and animations arrive with SDK-004"),
                        ),
                        other => {
                            let help = UNSUPPORTED_AT_RULES
                                .iter()
                                .find(|(rule, _)| *rule == other)
                                .map_or(
                                    "supported at-rules are @media, @container and @property",
                                    |(_, help)| help,
                                );
                            self.out.push(
                                Diagnostic::new(
                                    Code::UnsupportedAtRule,
                                    at.name_span,
                                    format!("@{other} is not supported"),
                                )
                                .with_help(help),
                            );
                        }
                    }
                }
            }
        }
    }

    fn style_rule(&mut self, style: &StyleRule, media: &Cond, containers: &[ContainerQuery]) {
        let selectors = match parse_list(&style.prelude, style.prelude_span) {
            Ok(selectors) => selectors,
            Err(error) => {
                self.out.push(error);
                // Still check the declarations so every error is reported in one pass.
                parse_declarations(&style.block, self.out);
                return;
            }
        };
        let decls = parse_declarations(&style.block, self.out);
        if decls.len() > MAX_DECLARATIONS {
            self.out.push(Diagnostic::new(
                Code::LimitExceeded,
                style.block.span,
                format!("a rule has more than {MAX_DECLARATIONS} declarations"),
            ));
            return;
        }
        self.rules.push(SourceRule {
            selectors,
            decls,
            media: media.clone(),
            containers: containers.to_vec(),
            span: style.prelude_span,
        });
    }

    fn property_rule(&mut self, at: &parser::AtRule) {
        let invalid =
            |span: Span, message: String| Diagnostic::new(Code::InvalidPropertyRule, span, message);
        let name = match at.prelude.as_slice() {
            [value] => value.ident().map(str::to_owned),
            _ => None,
        };
        let Some(name) = name.filter(|name| name.starts_with("--")) else {
            self.out.push(invalid(
                at.span,
                "@property names one custom property".into(),
            ));
            return;
        };
        let Some(custom) = CustomName::new(&name)
            .filter(|custom| !custom.is_reserved() && property_spec(custom.as_str()).is_none())
        else {
            self.out.push(invalid(at.span, format!("`{name}` cannot be registered")).with_help(
                "custom properties match --[a-z][a-z0-9-]*; --param-* and the SDK glyph properties are reserved",
            ));
            return;
        };
        let Some(block) = &at.block else {
            self.out.push(invalid(
                at.span,
                "@property needs a descriptor block".into(),
            ));
            return;
        };
        let decls = match declarations(block) {
            Ok(decls) => decls,
            Err(error) => {
                self.out.push(error);
                return;
            }
        };
        let mut syntax = None;
        let mut inherits = None;
        let mut initial = None;
        for decl in &decls {
            let value = trim(&decl.value);
            match decl.name.to_ascii_lowercase().as_str() {
                "syntax" => {
                    let text = match value {
                        [single] => match single.kind() {
                            Some(TokenKind::String(text)) => Some(text.trim().to_owned()),
                            _ => None,
                        },
                        _ => None,
                    };
                    let parsed = text.as_deref().and_then(|text| {
                        Some(match text {
                            "<number>" => Syntax::Number,
                            "<integer>" => Syntax::Integer,
                            "<length>" => Syntax::Length,
                            "<percentage>" => Syntax::Percentage,
                            "<length-percentage>" => Syntax::LengthPercentage,
                            "<color>" => Syntax::Color,
                            "<angle>" => Syntax::Angle,
                            "<time>" => Syntax::Time,
                            "<string>" => Syntax::Glyphs,
                            _ => return None,
                        })
                    });
                    match parsed {
                        Some(found) => syntax = Some(found),
                        None => {
                            self.out.push(invalid(decl.value_span, "unsupported @property syntax".into()).with_help(
                                "syntax is one of \"<number>\", \"<integer>\", \"<length>\", \"<percentage>\", \"<length-percentage>\", \"<color>\", \"<angle>\", \"<time>\" or \"<string>\"",
                            ));
                            return;
                        }
                    }
                }
                "inherits" => match value
                    .first()
                    .and_then(parser::Cv::ident)
                    .map(str::to_ascii_lowercase)
                    .as_deref()
                {
                    Some("true") if value.len() == 1 => inherits = Some(true),
                    Some("false") if value.len() == 1 => inherits = Some(false),
                    _ => {
                        self.out
                            .push(invalid(decl.value_span, "inherits is true or false".into()));
                        return;
                    }
                },
                "initial-value" => initial = Some((decl.value.clone(), decl.value_span)),
                other => {
                    self.out.push(invalid(
                        decl.name_span,
                        format!("unknown @property descriptor `{other}`"),
                    ));
                    return;
                }
            }
        }
        let (Some(syntax), Some(inherits), Some((initial_values, initial_span))) =
            (syntax, inherits, initial)
        else {
            self.out.push(invalid(
                at.span,
                "@property needs syntax, inherits and initial-value".into(),
            ));
            return;
        };
        let terms = match parse_terms(&initial_values) {
            Ok(terms) => terms,
            Err(error) => {
                self.out.push(error);
                return;
            }
        };
        let empty = BTreeMap::new();
        let cx = TypeCx {
            customs: &empty,
            params: &[],
        };
        let mut refs = Vec::new();
        terms.iter().for_each(|term| term.var_refs(&mut refs));
        if !refs.is_empty() {
            self.out.push(invalid(
                initial_span,
                "initial-value must be a constant".into(),
            ));
            return;
        }
        let value = match property_value(
            custom.as_str(),
            syntax.class(),
            &[],
            &terms,
            initial_span,
            &cx,
        ) {
            Ok(value) => value,
            Err(error) => {
                self.out.push(error);
                return;
            }
        };
        if !computationally_independent(&value, syntax) {
            self.out.push(
                invalid(initial_span, "initial-value must be computationally independent".into())
                    .with_help("use px, numbers, angles, times or colours; viewport, cell and container units depend on the layout"),
            );
            return;
        }
        if self.registered.contains_key(&custom) {
            self.out
                .push(invalid(at.span, format!("`{name}` is registered twice")));
            return;
        }
        self.registered.insert(
            custom,
            (
                Registered {
                    syntax,
                    inherits,
                    initial: value,
                },
                at.span,
            ),
        );
    }
}

fn computationally_independent(value: &Value, syntax: Syntax) -> bool {
    match value {
        Value::Glyphs(_) => true,
        Value::Term(Term::Leaf(leaf)) => match leaf {
            Leaf::Len { unit: Unit::Px, .. } => syntax != Syntax::Percentage,
            Leaf::Len {
                unit: Unit::Percent,
                ..
            } => matches!(syntax, Syntax::Percentage | Syntax::LengthPercentage),
            Leaf::Len { .. } | Leaf::Var { .. } | Leaf::Param(_) | Leaf::Kw(_) | Leaf::Fr(_) => {
                false
            }
            Leaf::Num(_) | Leaf::Int(_) | Leaf::Angle(_) | Leaf::Ms(_) | Leaf::Color(_) => true,
        },
        _ => false,
    }
}

// --- custom property typing -------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Infer {
    Exact(Syntax),
    /// An integer literal: an integer or a number, a number unless something says otherwise.
    Flex,
}

fn is_lengthish(syntax: Syntax) -> bool {
    matches!(
        syntax,
        Syntax::Length | Syntax::Percentage | Syntax::LengthPercentage
    )
}

fn merge(a: Infer, b: Infer) -> Option<Infer> {
    use Infer::{Exact, Flex};
    Some(match (a, b) {
        (Flex, Flex) => Flex,
        (Flex, Exact(s)) | (Exact(s), Flex) if matches!(s, Syntax::Number | Syntax::Integer) => {
            Exact(s)
        }
        (Exact(x), Exact(y)) if x == y => Exact(x),
        (Exact(x), Exact(y)) if is_lengthish(x) && is_lengthish(y) => {
            Exact(Syntax::LengthPercentage)
        }
        _ => return None,
    })
}

fn syntax_name(infer: Infer) -> &'static str {
    match infer {
        Infer::Flex => "<number>",
        Infer::Exact(syntax) => match syntax {
            Syntax::Number => "<number>",
            Syntax::Integer => "<integer>",
            Syntax::Length => "<length>",
            Syntax::Percentage => "<percentage>",
            Syntax::LengthPercentage => "<length-percentage>",
            Syntax::Color => "<color>",
            Syntax::Angle => "<angle>",
            Syntax::Time => "<time>",
            Syntax::Glyphs => "<string>",
        },
    }
}

struct Inference<'a> {
    known: &'a BTreeMap<CustomName, CustomType>,
    inferred: &'a BTreeMap<CustomName, Infer>,
    params: &'a [ParamInfo],
}

impl Inference<'_> {
    fn infer(&self, expr: &Expr) -> Result<Infer, Diagnostic> {
        use Infer::Exact;
        let custom_error = |span: Span, message: &str| {
            Diagnostic::new(Code::CustomProperty, span, message.to_owned())
        };
        Ok(match expr {
            Expr::Number(number, _) => {
                if number.integer {
                    Infer::Flex
                } else {
                    Exact(Syntax::Number)
                }
            }
            Expr::Percentage(..) => Exact(Syntax::Percentage),
            Expr::Dimension(_, kind, span) => match kind {
                UnitKind::Length(_) => Exact(Syntax::Length),
                UnitKind::Angle(..) => Exact(Syntax::Angle),
                UnitKind::Time(_) => Exact(Syntax::Time),
                UnitKind::Resolution(..) => {
                    return Err(Diagnostic::new(
                        Code::UnsupportedUnit,
                        *span,
                        "resolution units are valid in media queries only",
                    ));
                }
            },
            Expr::Color(..) | Expr::Mix { .. } => Exact(Syntax::Color),
            Expr::Keyword(word, span) => {
                if crate::css::color::named(word).is_some() {
                    Exact(Syntax::Color)
                } else {
                    return Err(custom_error(
                        *span,
                        "custom properties hold typed values (numbers, lengths, percentages, colours, angles, times or strings), not keywords",
                    ));
                }
            }
            Expr::Str(..) => Exact(Syntax::Glyphs),
            Expr::Var {
                name,
                name_span,
                fallback,
                ..
            } => {
                if let Some(id) = name.strip_prefix("--param-") {
                    let param = Ident::new(id)
                        .and_then(|id| self.params.iter().find(|param| param.id == id))
                        .ok_or_else(|| {
                            Diagnostic::new(
                                Code::UndeclaredReference,
                                *name_span,
                                format!("`{name}` names no author parameter"),
                            )
                        })?;
                    match param.ty {
                        ParamType::Number => Exact(Syntax::Number),
                        ParamType::Int => Exact(Syntax::Integer),
                        ParamType::Color => Exact(Syntax::Color),
                        ParamType::Bool | ParamType::Choice => {
                            return Err(Diagnostic::new(
                                Code::InvalidValue,
                                *name_span,
                                "boolean and choice parameters cannot be read from CSS",
                            ));
                        }
                    }
                } else {
                    let custom = CustomName::new(name)
                        .ok_or_else(|| custom_error(*name_span, "invalid custom property name"))?;
                    if let Some(known) = self.known.get(&custom) {
                        Exact(known.syntax)
                    } else if let Some(found) = self.inferred.get(&custom) {
                        *found
                    } else if let Some(fallback) = fallback {
                        self.infer(fallback)?
                    } else {
                        return Err(Diagnostic::new(
                            Code::UndeclaredReference,
                            *name_span,
                            format!("custom property `{name}` is never declared"),
                        ));
                    }
                }
            }
            Expr::Binary { op, lhs, rhs, span } => {
                let (a, b) = (self.infer(lhs)?, self.infer(rhs)?);
                let dim = |infer: Infer| match infer {
                    Infer::Flex => Some(Dimension::Number),
                    Infer::Exact(syntax) => syntax_dimension(syntax),
                };
                let mismatch = || {
                    Diagnostic::new(
                        Code::Dimension,
                        *span,
                        "operands of this calculation do not combine",
                    )
                };
                use ascii_program::style::ExprOp;
                match op {
                    ExprOp::Add | ExprOp::Sub => merge(a, b).ok_or_else(mismatch)?,
                    _ => match (a, b) {
                        (Infer::Flex, Infer::Flex) => Infer::Flex,
                        (
                            Infer::Exact(Syntax::Integer),
                            Infer::Exact(Syntax::Integer) | Infer::Flex,
                        )
                        | (Infer::Flex, Infer::Exact(Syntax::Integer)) => Exact(Syntax::Integer),
                        (x, y)
                            if dim(y) == Some(Dimension::Number)
                                && dim(x) != Some(Dimension::Color) =>
                        {
                            match x {
                                Infer::Flex => Exact(Syntax::Number),
                                other => other,
                            }
                        }
                        (x, y)
                            if *op == ExprOp::Mul
                                && dim(x) == Some(Dimension::Number)
                                && dim(y) != Some(Dimension::Color) =>
                        {
                            y
                        }
                        _ => return Err(mismatch()),
                    },
                }
            }
            Expr::Math { args, span, .. } => {
                let mut found = None;
                for arg in args {
                    let next = self.infer(arg)?;
                    found = Some(match found {
                        None => next,
                        Some(previous) => merge(previous, next).ok_or_else(|| {
                            Diagnostic::new(
                                Code::Dimension,
                                *span,
                                "arguments of different dimensions",
                            )
                        })?,
                    });
                }
                found.unwrap_or(Infer::Flex)
            }
            Expr::Gradient { span, .. } => {
                return Err(custom_error(
                    *span,
                    "custom properties cannot hold gradients",
                ));
            }
        })
    }
}

// --- assembly ---------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TargetClass {
    Root,
    Layer,
    Widget,
}

fn applies(class: TargetClass, prop: &PropertyName, inherits: &BTreeMap<CustomName, bool>) -> bool {
    match prop {
        PropertyName::Supported(spec) => match class {
            TargetClass::Root => spec.inherited,
            TargetClass::Layer => spec.applies != Applies::Widgets,
            TargetClass::Widget => spec.applies != Applies::Layers,
        },
        PropertyName::Custom(name) => {
            class != TargetClass::Root || inherits.get(name).copied().unwrap_or(true)
        }
    }
}

fn zero_initial(syntax: Syntax) -> Value {
    Value::Term(Term::Leaf(match syntax {
        Syntax::Number => Leaf::Num(0),
        Syntax::Integer => Leaf::Int(0),
        Syntax::Length | Syntax::LengthPercentage => Leaf::Len {
            value: 0,
            unit: Unit::Px,
        },
        Syntax::Percentage => Leaf::Len {
            value: 0,
            unit: Unit::Percent,
        },
        Syntax::Color => Leaf::Color([0, 0, 0, 0]),
        Syntax::Angle => Leaf::Angle(0),
        Syntax::Time => Leaf::Ms(0),
        Syntax::Glyphs => return Value::Glyphs(vec![' ']),
    }))
}

struct Interner {
    conditions: Vec<Condition>,
    /// Interned trees (at most 256, so a linear search is cheap).
    index: Vec<(Cond, u16)>,
}

impl Interner {
    fn intern(&mut self, cond: &Cond, span: Span) -> Result<u16, Diagnostic> {
        if let Some((_, index)) = self.index.iter().find(|(existing, _)| existing == cond) {
            return Ok(*index);
        }
        let condition = match cond {
            Cond::Feature {
                feature,
                cmp,
                value,
                scope,
            } => match scope {
                Scope::Node(node) => Condition::Container {
                    container: ContainerRef {
                        node: node.clone(),
                        widget: None,
                    },
                    feature: *feature,
                    cmp: *cmp,
                    value: value.clone(),
                },
                Scope::Viewport | Scope::Container => Condition::Media {
                    feature: *feature,
                    cmp: *cmp,
                    value: value.clone(),
                },
            },
            Cond::All(items) | Cond::Any(items) => {
                let all = matches!(cond, Cond::All(_));
                if items.len() > MAX_CONDITION_CHILDREN {
                    // Regroup wide lists into a tree of nodes of at most 16 children.
                    let grouped: Vec<Cond> = items
                        .chunks(MAX_CONDITION_CHILDREN)
                        .map(|chunk| match chunk {
                            [single] => single.clone(),
                            _ if all => Cond::All(chunk.to_vec()),
                            _ => Cond::Any(chunk.to_vec()),
                        })
                        .collect();
                    let regrouped = if all {
                        Cond::All(grouped)
                    } else {
                        Cond::Any(grouped)
                    };
                    let index = self.intern(&regrouped, span)?;
                    self.index.push((cond.clone(), index));
                    return Ok(index);
                }
                let mut children = Vec::with_capacity(items.len());
                for item in items {
                    let child = self.intern(item, span)?;
                    if !children.contains(&child) {
                        children.push(child);
                    }
                }
                if children.len() == 1 {
                    return Ok(children[0]);
                }
                if all {
                    Condition::All(children)
                } else {
                    Condition::Any(children)
                }
            }
            Cond::Not(inner) => Condition::Not(self.intern(inner, span)?),
            Cond::True | Cond::False => {
                return Err(Diagnostic::new(
                    Code::LimitExceeded,
                    span,
                    "internal: constant condition reached the table",
                ));
            }
        };
        if self.conditions.len() >= MAX_CONDITIONS {
            return Err(Diagnostic::new(
                Code::LimitExceeded,
                span,
                format!("more than {MAX_CONDITIONS} condition nodes"),
            ));
        }
        let index = self.conditions.len() as u16;
        self.conditions.push(condition);
        self.index.push((cond.clone(), index));
        Ok(index)
    }
}

/// Binds the container leaves of `cond` to the element's container (`None`: the viewport).
fn bind(cond: &Cond, container: Option<&Ident>) -> Cond {
    match cond {
        Cond::Feature {
            feature,
            cmp,
            value,
            scope: Scope::Container,
        } => Cond::Feature {
            feature: *feature,
            cmp: *cmp,
            value: value.clone(),
            scope: container.map_or(Scope::Viewport, |id| Scope::Node(id.clone())),
        },
        Cond::All(items) => Cond::All(items.iter().map(|item| bind(item, container)).collect()),
        Cond::Any(items) => Cond::Any(items.iter().map(|item| bind(item, container)).collect()),
        Cond::Not(inner) => Cond::Not(Box::new(bind(inner, container))),
        other => other.clone(),
    }
}

/// Compiles a stylesheet against a layer tree.
///
/// # Errors
///
/// Every diagnostic found, up to [`MAX_DIAGNOSTICS`].
pub fn compile(source: &str, input: &StyleInput<'_>) -> Result<CompiledStyle, Vec<Diagnostic>> {
    compile_with_cancel(source, input, &|| false).map_err(|failure| match failure {
        CompileFailure::Diagnostics(errors) => errors,
        CompileFailure::Cancelled => Vec::new(),
    })
}

/// [`compile`] with a cancellation poll between rules.
///
/// # Errors
///
/// [`CompileFailure::Cancelled`] when `cancel` returns true, otherwise the diagnostics.
pub fn compile_with_cancel(
    source: &str,
    input: &StyleInput<'_>,
    cancel: &dyn Fn() -> bool,
) -> Result<CompiledStyle, CompileFailure> {
    let fail = |errors: Vec<Diagnostic>| CompileFailure::Diagnostics(errors);
    let tokens = tokenize(source).map_err(|error| fail(vec![error]))?;
    let values = component_values(&tokens).map_err(|error| fail(vec![error]))?;
    let top = rule_list(&values).map_err(|error| fail(vec![error]))?;
    let mut out = Collector { errors: Vec::new() };
    let mut walker = Walker {
        rules: Vec::new(),
        registered: BTreeMap::new(),
        out: &mut out,
    };
    walker.walk(&top, &Cond::True, &[], true);
    let rules = std::mem::take(&mut walker.rules);
    let registered = std::mem::take(&mut walker.registered);
    if cancel() {
        return Err(CompileFailure::Cancelled);
    }

    // Custom properties: registered ones are typed; the rest are inferred from their values.
    let mut declared: BTreeMap<CustomName, Vec<(&ParsedDecl, &Expr)>> = BTreeMap::new();
    for rule in &rules {
        for decl in &rule.decls {
            if let Some(custom) = &decl.custom {
                match decl.terms.as_slice() {
                    [term] => declared
                        .entry(custom.clone())
                        .or_default()
                        .push((decl, term)),
                    _ => out.push(Diagnostic::new(
                        Code::CustomProperty,
                        decl.value_span,
                        "a custom property holds one typed value",
                    )),
                }
            }
        }
    }
    let mut known: BTreeMap<CustomName, CustomType> = registered
        .iter()
        .map(|(name, (registered, _))| {
            (
                name.clone(),
                CustomType {
                    syntax: registered.syntax,
                    registered: true,
                },
            )
        })
        .collect();
    let names: BTreeSet<CustomName> = declared.keys().chain(registered.keys()).cloned().collect();

    // var() cycles, over every declaration of every custom property.
    let mut edges: BTreeMap<&CustomName, Vec<(CustomName, Span)>> = BTreeMap::new();
    for (name, decls) in &declared {
        for (_, term) in decls {
            let mut refs = Vec::new();
            term.var_refs(&mut refs);
            for (target, span) in refs {
                if let Some(target) =
                    CustomName::new(target).filter(|target| names.contains(target))
                {
                    edges.entry(name).or_default().push((target, span));
                }
            }
        }
    }
    let mut order: Vec<CustomName> = Vec::new();
    let mut state: BTreeMap<CustomName, u8> = BTreeMap::new();
    let mut cyclic = false;
    for start in &names {
        if state.contains_key(start) {
            continue;
        }
        // Iterative DFS: (node, next edge index).
        let mut stack: Vec<(CustomName, usize)> = vec![(start.clone(), 0)];
        state.insert(start.clone(), 1);
        while let Some((node, next)) = stack.last().cloned() {
            let outgoing = edges.get(&node).map(Vec::as_slice).unwrap_or_default();
            if let Some((target, span)) = outgoing.get(next) {
                if let Some(top) = stack.last_mut() {
                    top.1 += 1;
                }
                match state.get(target).copied() {
                    None => {
                        state.insert(target.clone(), 1);
                        stack.push((target.clone(), 0));
                    }
                    Some(1) => {
                        let at = stack.iter().position(|(n, _)| n == target).unwrap_or(0);
                        let mut path: Vec<String> =
                            stack[at..].iter().map(|(n, _)| n.to_string()).collect();
                        path.push(target.to_string());
                        out.push(
                            Diagnostic::new(Code::VarCycle, *span, format!("var() reference cycle: {}", path.join(" -> ")))
                                .with_help("custom properties cannot depend on themselves, directly or through others"),
                        );
                        cyclic = true;
                    }
                    _ => {}
                }
            } else {
                state.insert(node.clone(), 2);
                order.push(node);
                stack.pop();
            }
        }
    }
    let mut inferred: BTreeMap<CustomName, Infer> = BTreeMap::new();
    if !cyclic {
        for name in &order {
            if known.contains_key(name) {
                continue;
            }
            let Some(decls) = declared.get(name) else {
                continue;
            };
            let mut found: Option<Infer> = None;
            for (decl, term) in decls {
                let inference = Inference {
                    known: &known,
                    inferred: &inferred,
                    params: input.params,
                };
                match inference.infer(term) {
                    Ok(next) => match found {
                        None => found = Some(next),
                        Some(previous) => match merge(previous, next) {
                            Some(merged) => found = Some(merged),
                            None => {
                                out.push(
                                    Diagnostic::new(
                                        Code::CustomProperty,
                                        decl.value_span,
                                        format!("`{name}` is declared as {} here and as {} elsewhere", syntax_name(next), syntax_name(previous)),
                                    )
                                    .with_help(format!("register it with @property {name} {{ syntax: ...; inherits: true; initial-value: ...; }}")),
                                );
                                found = None;
                                break;
                            }
                        },
                    },
                    Err(error) => {
                        out.push(error);
                        found = None;
                        break;
                    }
                }
            }
            if let Some(found) = found {
                inferred.insert(name.clone(), found);
            }
        }
    }
    for (name, infer) in &inferred {
        let syntax = match infer {
            Infer::Flex => Syntax::Number,
            Infer::Exact(syntax) => *syntax,
        };
        known.insert(
            name.clone(),
            CustomType {
                syntax,
                registered: false,
            },
        );
    }
    if !out.errors.is_empty() {
        return Err(fail(out.errors));
    }
    if known.len() > MAX_CUSTOM_PROPERTIES {
        return Err(fail(vec![Diagnostic::new(
            Code::LimitExceeded,
            Span::default(),
            format!("more than {MAX_CUSTOM_PROPERTIES} custom properties"),
        )]));
    }
    let inherits: BTreeMap<CustomName, bool> = known
        .keys()
        .map(|name| {
            (
                name.clone(),
                registered
                    .get(name)
                    .is_none_or(|(registered, _)| registered.inherits),
            )
        })
        .collect();
    let cx = TypeCx {
        customs: &known,
        params: input.params,
    };

    // Lower every declaration once.
    let mut lowered_rules: Vec<Vec<Lowered>> = Vec::with_capacity(rules.len());
    for rule in &rules {
        let mut lowered = Vec::new();
        for (source, decl) in rule.decls.iter().enumerate() {
            let uses_em = decl.terms.iter().any(|term| term.uses_unit(Unit::Em));
            match decl.name {
                DeclName::Supported(spec) if spec.name == "inset" => {
                    let terms = &decl.terms;
                    let pick: [usize; 4] = match terms.len() {
                        1 => [0, 0, 0, 0],
                        2 => [0, 1, 0, 1],
                        3 => [0, 1, 2, 1],
                        4 => [0, 1, 2, 3],
                        _ => {
                            out.push(Diagnostic::new(
                                Code::InvalidValue,
                                decl.value_span,
                                "inset takes 1 to 4 values",
                            ));
                            continue;
                        }
                    };
                    for (side, index) in ["top", "right", "bottom", "left"].into_iter().zip(pick) {
                        let Some(spec) = property_spec(side) else {
                            continue;
                        };
                        match property_value(
                            side,
                            spec.class,
                            spec.keywords,
                            std::slice::from_ref(&terms[index]),
                            decl.value_span,
                            &cx,
                        ) {
                            Ok(value) => lowered.push(Lowered {
                                prop: PropertyName::Supported(spec),
                                value,
                                span: decl.span,
                                uses_em,
                                source,
                            }),
                            Err(error) => out.push(error),
                        }
                    }
                }
                DeclName::Supported(spec) => match property_value(
                    &decl.text,
                    spec.class,
                    spec.keywords,
                    &decl.terms,
                    decl.value_span,
                    &cx,
                ) {
                    Ok(value) => lowered.push(Lowered {
                        prop: PropertyName::Supported(spec),
                        value,
                        span: decl.span,
                        uses_em,
                        source,
                    }),
                    Err(error) => out.push(error),
                },
                DeclName::Custom => {
                    let Some(custom) = &decl.custom else {
                        continue;
                    };
                    let Some(info) = known.get(custom) else {
                        continue;
                    };
                    if info.syntax == Syntax::Length && decl.terms.iter().any(contains_percentage) {
                        out.push(Diagnostic::new(
                            Code::InvalidValue,
                            decl.value_span,
                            format!("`{custom}` is a <length>; percentages are not allowed"),
                        ));
                        continue;
                    }
                    match property_value(
                        custom.as_str(),
                        info.syntax.class(),
                        &[],
                        &decl.terms,
                        decl.value_span,
                        &cx,
                    ) {
                        Ok(value) => lowered.push(Lowered {
                            prop: PropertyName::Custom(custom.clone()),
                            value,
                            span: decl.span,
                            uses_em,
                            source,
                        }),
                        Err(error) => out.push(error),
                    }
                }
            }
        }
        lowered_rules.push(lowered);
    }
    if !out.errors.is_empty() {
        return Err(fail(out.errors));
    }
    if cancel() {
        return Err(CompileFailure::Cancelled);
    }

    // Match selectors; order entries by specificity, then source order.
    let tree = input.tree;
    let mut entries: Vec<(Specificity, usize, Target)> = Vec::new();
    for (index, rule) in rules.iter().enumerate() {
        let mut best: BTreeMap<Target, Specificity> = BTreeMap::new();
        for selector in &rule.selectors {
            for target in matches(selector, tree) {
                let entry = best.entry(target).or_insert(selector.specificity);
                *entry = (*entry).max(selector.specificity);
            }
        }
        entries.extend(
            best.into_iter()
                .map(|(target, specificity)| (specificity, index, target)),
        );
    }
    entries.sort_by_key(|(specificity, index, target)| (*specificity, *index, *target));

    let mut applied: Vec<Vec<bool>> = rules
        .iter()
        .map(|rule| vec![false; rule.decls.len()])
        .collect();
    let mut matched_any = vec![false; rules.len()];
    let mut em_reported: BTreeSet<(usize, usize)> = BTreeSet::new();
    let mut interner = Interner {
        conditions: Vec::new(),
        index: Vec::new(),
    };
    let mut table: Vec<(TableRule, Option<Cond>)> = Vec::new();
    for (_, index, target) in &entries {
        if cancel() {
            return Err(CompileFailure::Cancelled);
        }
        let rule = &rules[*index];
        matched_any[*index] = true;
        let (class, node, widget) = match target {
            Target::Root => (TargetClass::Root, None, None),
            Target::Element(element) => {
                let Some(found) = tree.get(*element) else {
                    continue;
                };
                if found.kind.is_widget() {
                    let overlay = tree
                        .overlay_of(*element)
                        .and_then(|overlay| tree.get(overlay));
                    (
                        TargetClass::Widget,
                        overlay.map(|overlay| overlay.id.clone()),
                        Some(found.id.clone()),
                    )
                } else {
                    (TargetClass::Layer, Some(found.id.clone()), None)
                }
            }
        };
        // Resolve the enclosing container queries for this element.
        let mut parts = vec![rule.media.clone()];
        let mut container_error = None;
        for query in &rule.containers {
            let container = match (&query.name, target) {
                (Some((name, span)), Target::Element(element)) => {
                    match tree.ancestors(*element).find(|ancestor| {
                        tree.get(*ancestor)
                            .is_some_and(|a| !a.kind.is_widget() && a.id == *name)
                    }) {
                        Some(found) => tree.get(found).map(|a| a.id.clone()),
                        None => {
                            container_error = Some(Diagnostic::new(
                                Code::InvalidContainerQuery,
                                *span,
                                format!(
                                    "container `{name}` is not an ancestor layer of every element this rule matches"
                                ),
                            ));
                            None
                        }
                    }
                }
                (Some((name, span)), Target::Root) => {
                    container_error = Some(Diagnostic::new(
                        Code::InvalidContainerQuery,
                        *span,
                        format!("`:root` has no container `{name}`"),
                    ));
                    None
                }
                (None, Target::Element(element)) => tree
                    .ancestors(*element)
                    .find(|ancestor| tree.get(*ancestor).is_some_and(|a| !a.kind.is_widget()))
                    .and_then(|found| tree.get(found).map(|a| a.id.clone())),
                (None, Target::Root) => None,
            };
            parts.push(bind(&query.condition, container.as_ref()));
        }
        if let Some(error) = container_error {
            out.push(error);
            continue;
        }
        let cond = Cond::All(parts).simplify();
        if cond == Cond::False {
            continue;
        }
        let mut decls: Vec<Decl> = Vec::new();
        for item in &lowered_rules[*index] {
            if !applies(class, &item.prop, &inherits) {
                continue;
            }
            applied[*index][item.source] = true;
            if item.uses_em && class != TargetClass::Widget {
                if em_reported.insert((*index, item.source)) {
                    out.push(
                        Diagnostic::new(
                            Code::UnsupportedUnit,
                            item.span,
                            "`em` is valid on overlay widgets only",
                        )
                        .with_help("layers use rem, ch or lh (one cell)"),
                    );
                }
                continue;
            }
            decls.retain(|decl| decl.prop != item.prop);
            decls.push(Decl {
                prop: item.prop.clone(),
                value: item.value.clone(),
            });
        }
        if decls.is_empty() {
            continue;
        }
        let when = (cond != Cond::True).then_some(cond);
        // Merge with the previous table rule when target and condition are equal.
        if let Some((previous, previous_when)) = table.last_mut()
            && previous.node == node
            && previous.widget == widget
            && *previous_when == when
        {
            let mut merged = previous.decls.clone();
            for decl in &decls {
                merged.retain(|existing| existing.prop != decl.prop);
                merged.push(decl.clone());
            }
            if merged.len() <= MAX_DECLARATIONS {
                previous.decls = merged;
                continue;
            }
        }
        table.push((
            TableRule {
                node,
                widget,
                when: None,
                decls,
            },
            when,
        ));
    }
    for (index, rule) in rules.iter().enumerate() {
        if !matched_any[index] {
            continue;
        }
        for (position, decl) in rule.decls.iter().enumerate() {
            if !applied[index][position] {
                out.push(
                    Diagnostic::new(Code::NotApplicable, decl.span, format!("`{}` does not apply to any element this rule matches", decl.text))
                        .with_label(rule.span, "matched by this selector")
                        .with_help(match decl.name {
                            DeclName::Supported(spec) if spec.applies == Applies::Widgets => "this property styles overlay widgets (box, text, clock)",
                            DeclName::Supported(spec) if spec.applies == Applies::Layers => "this property styles layers, not overlay widgets",
                            _ => ":root takes inherited properties only (custom properties, color, font-size, text and glyph properties)",
                        }),
                );
            }
        }
    }
    if table.len() > MAX_STYLE_RULES {
        out.push(Diagnostic::new(
            Code::LimitExceeded,
            Span::default(),
            format!(
                "the stylesheet compiles to {} rules; the limit is {MAX_STYLE_RULES}",
                table.len()
            ),
        ));
    }
    let mut final_rules = Vec::with_capacity(table.len());
    for (mut rule, when) in table {
        if let Some(cond) = when {
            match interner.intern(&cond, Span::default()) {
                Ok(index) => rule.when = Some(index),
                Err(error) => {
                    out.push(error);
                    break;
                }
            }
        }
        final_rules.push(rule);
    }
    if !out.errors.is_empty() {
        return Err(fail(out.errors));
    }
    let properties = known
        .iter()
        .map(|(name, info)| {
            let (inherits, initial) = match registered.get(name) {
                Some((registered, _)) => (registered.inherits, registered.initial.clone()),
                None => (true, zero_initial(info.syntax)),
            };
            PropertyDecl {
                name: name.clone(),
                syntax: info.syntax,
                inherits,
                initial,
            }
        })
        .collect();
    Ok(CompiledStyle {
        tables: StyleTables {
            properties,
            conditions: interner.conditions,
            rules: final_rules,
            keyframes: Vec::new(),
            animations: Vec::new(),
            transitions: Vec::new(),
        },
    })
}

fn contains_percentage(expr: &Expr) -> bool {
    match expr {
        Expr::Percentage(..) => true,
        Expr::Binary { lhs, rhs, .. } => contains_percentage(lhs) || contains_percentage(rhs),
        Expr::Math { args, .. } => args.iter().any(contains_percentage),
        Expr::Var { fallback, .. } => fallback.as_deref().is_some_and(contains_percentage),
        _ => false,
    }
}
