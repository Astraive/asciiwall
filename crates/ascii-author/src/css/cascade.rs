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
    MAX_ANIMATED_BINDINGS, MAX_ANIMATIONS, MAX_CONDITION_CHILDREN, MAX_CONDITIONS,
    MAX_CUSTOM_PROPERTIES, MAX_DECLARATIONS, MAX_KEYFRAME_STOPS, MAX_KEYFRAMES,
    MAX_LIST_REFERENCES, MAX_STYLE_RULES, MAX_TRANSITIONS,
};
use ascii_program::style::{
    Animation, Applies, Condition, ContainerRef, Decl, KeyframeStop, Keyframes, Keyword, Leaf,
    PropertyDecl, PropertyName, PropertySpec, Rule as TableRule, StyleTables, Syntax, Term,
    Transition, Unit, Value, property_spec,
};
use ascii_program::style_math::Dimension;

use crate::css::animation::{
    self, AnimationLists, ResolvedAnimation, ResolvedTransition, TransitionLists, TransitionTarget,
    is_motion,
};
use crate::css::layout::{self, LAYOUT_PROPERTIES};
use crate::css::media::{Cond, ContainerQuery, Scope, parse_container, parse_media};
use crate::css::parser::{self, Rule, StyleRule, component_values, declarations, rule_list, trim};
use crate::css::selectors::{Specificity, Target, matches, parse_list};
use crate::css::tokenizer::{TokenKind, tokenize};
use crate::css::tree::{ElementKind, LayerTree};
use crate::css::values::{
    CustomType, Expr, ParamInfo, ParamType, TypeCx, UnitKind, parse_terms, property_value,
    syntax_dimension,
};
use crate::diagnostics::{Code, Diagnostic, Span};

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
    /// `animation`, `transition` and their longhands (SDK-004).
    Motion,
}

#[derive(Clone, Debug)]
struct ParsedDecl {
    name: DeclName,
    /// Lowercased name of a supported property, or the custom property name.
    text: String,
    custom: Option<CustomName>,
    terms: Vec<Expr>,
    /// The unparsed value of motion declarations and `transform` (comma lists and transform
    /// functions are lowered by [`crate::css::animation`]).
    raw: Vec<parser::Cv>,
    span: Span,
    value_span: Span,
}

/// One `@keyframes` block as written: groups of offsets with their declarations.
#[derive(Clone, Debug)]
struct SourceKeyframes {
    name: Ident,
    span: Span,
    stops: Vec<(Vec<i32>, Vec<ParsedDecl>)>,
}

/// The motion declarations of one source rule, applied in source order.
#[derive(Clone, Debug, Default)]
struct RuleMotion {
    animation: AnimationLists,
    transition: TransitionLists,
    /// Indices of the rule's motion declarations.
    sources: Vec<usize>,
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
                Diagnostic::error(
                    Code::Css014,
                    decl.name_span,
                    format!("`{raw}` is not a valid custom property name"),
                )
                .with_help("custom properties match --[a-z][a-z0-9-]*"),
            );
            return None;
        };
        if custom.is_reserved() {
            out.push(
                Diagnostic::error(
                    Code::Css014,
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
    if is_motion(&name) {
        return Some((DeclName::Motion, name, None));
    }
    match property_spec(&name) {
        Some(spec) => Some((DeclName::Supported(spec), name, None)),
        None => {
            let mut diagnostic = Diagnostic::error(
                Code::Css006,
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
        let unparsed = matches!(name, DeclName::Motion)
            || matches!(name, DeclName::Supported(spec)
                if spec.name == "transform" || LAYOUT_PROPERTIES.contains(&spec.name));
        if unparsed {
            parsed.push(ParsedDecl {
                name,
                text,
                custom,
                terms: Vec::new(),
                raw: decl.value.clone(),
                span: decl.span,
                value_span: decl.value_span,
            });
            continue;
        }
        match parse_terms(&decl.value) {
            Ok(terms) => parsed.push(ParsedDecl {
                name,
                text,
                custom,
                terms,
                raw: Vec::new(),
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
    keyframes: Vec<SourceKeyframes>,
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
                                self.out.push(Diagnostic::error(
                                    Code::Css016,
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
                                self.out.push(Diagnostic::error(
                                    Code::Css017,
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
                                self.out.push(Diagnostic::error(
                                    Code::Css015,
                                    at.name_span,
                                    "@property must be at the top level",
                                ));
                                continue;
                            }
                            self.property_rule(at);
                        }
                        "keyframes" => {
                            if !top_level {
                                self.out.push(Diagnostic::error(
                                    Code::Css004,
                                    at.name_span,
                                    "@keyframes must be at the top level",
                                ));
                                continue;
                            }
                            self.keyframes_rule(at);
                        }
                        other => {
                            let help = UNSUPPORTED_AT_RULES
                                .iter()
                                .find(|(rule, _)| *rule == other)
                                .map_or(
                                    "supported at-rules are @media, @container and @property",
                                    |(_, help)| help,
                                );
                            self.out.push(
                                Diagnostic::error(
                                    Code::Css004,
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
            self.out.push(Diagnostic::error(
                Code::Css020,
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

    fn keyframes_rule(&mut self, at: &parser::AtRule) {
        let invalid = |span: Span, message: &str| Diagnostic::error(Code::Css010, span, message);
        let name = match trim(&at.prelude) {
            [value] => value.ident().or_else(|| match value.kind() {
                Some(TokenKind::String(text)) => Some(text.as_str()),
                _ => None,
            }),
            _ => None,
        };
        let Some(name) = name else {
            self.out
                .push(invalid(at.span, "@keyframes names one animation"));
            return;
        };
        let Some(ident) = Ident::new(name) else {
            self.out.push(
                invalid(
                    at.span,
                    "keyframes names follow the scene identifier pattern",
                )
                .with_help("use lowercase letters, digits and hyphens, starting with a letter"),
            );
            return;
        };
        if matches!(name, "none" | "initial" | "inherit" | "unset") {
            self.out
                .push(invalid(at.span, "this keyframes name is reserved"));
            return;
        }
        let Some(block) = &at.block else {
            self.out.push(invalid(at.span, "@keyframes needs a block"));
            return;
        };
        let rules = match rule_list(&block.contents) {
            Ok(rules) => rules,
            Err(error) => {
                self.out.push(error);
                return;
            }
        };
        let mut stops = Vec::new();
        for rule in rules {
            match rule {
                Rule::Style(style) => {
                    match animation::keyframe_offsets(&style.prelude, style.prelude_span) {
                        Ok(offsets) => {
                            let decls = parse_declarations(&style.block, self.out);
                            stops.push((offsets, decls));
                        }
                        Err(error) => self.out.push(error),
                    }
                }
                Rule::At(inner) => self.out.push(Diagnostic::error(
                    Code::Css004,
                    inner.name_span,
                    "at-rules are not allowed inside @keyframes",
                )),
            }
        }
        self.keyframes.push(SourceKeyframes {
            name: ident,
            span: at.name_span,
            stops,
        });
    }

    fn property_rule(&mut self, at: &parser::AtRule) {
        let invalid = |span: Span, message: String| Diagnostic::error(Code::Css015, span, message);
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
        let custom_error =
            |span: Span, message: &str| Diagnostic::error(Code::Css014, span, message.to_owned());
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
                    return Err(Diagnostic::error(
                        Code::Css007,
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
                            Diagnostic::error(
                                Code::Css013,
                                *name_span,
                                format!("`{name}` names no author parameter"),
                            )
                        })?;
                    match param.ty {
                        ParamType::Number => Exact(Syntax::Number),
                        ParamType::Int => Exact(Syntax::Integer),
                        ParamType::Color => Exact(Syntax::Color),
                        ParamType::Bool | ParamType::Choice => {
                            return Err(Diagnostic::error(
                                Code::Css010,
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
                        return Err(Diagnostic::error(
                            Code::Css013,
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
                    Diagnostic::error(
                        Code::Css011,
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
                            Diagnostic::error(
                                Code::Css011,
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
                Scope::Node(node, widget) => Condition::Container {
                    container: ContainerRef {
                        node: node.clone(),
                        widget: widget.clone(),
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
                return Err(Diagnostic::error(
                    Code::Css020,
                    span,
                    "internal: constant condition reached the table",
                ));
            }
        };
        if self.conditions.len() >= MAX_CONDITIONS {
            return Err(Diagnostic::error(
                Code::Css020,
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
fn bind(cond: &Cond, container: Option<&(Ident, Option<Ident>)>) -> Cond {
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
            scope: container.map_or(Scope::Viewport, |(node, widget)| {
                Scope::Node(node.clone(), widget.clone())
            }),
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
        keyframes: Vec::new(),
        out: &mut out,
    };
    walker.walk(&top, &Cond::True, &[], true);
    let rules = std::mem::take(&mut walker.rules);
    let registered = std::mem::take(&mut walker.registered);
    let source_keyframes = std::mem::take(&mut walker.keyframes);
    if cancel() {
        return Err(CompileFailure::Cancelled);
    }

    // Custom properties: registered ones are typed; the rest are inferred from their values.
    let mut declared: BTreeMap<CustomName, Vec<(&ParsedDecl, &Expr)>> = BTreeMap::new();
    let keyframe_decls = source_keyframes
        .iter()
        .flat_map(|block| block.stops.iter().flat_map(|(_, decls)| decls));
    for rule in &rules {
        for decl in rule.decls.iter().chain(keyframe_decls.clone()) {
            if let Some(custom) = &decl.custom {
                match decl.terms.as_slice() {
                    [term] => declared
                        .entry(custom.clone())
                        .or_default()
                        .push((decl, term)),
                    _ => out.push(Diagnostic::error(
                        Code::Css014,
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
                            Diagnostic::error(Code::Css012, *span, format!("var() reference cycle: {}", path.join(" -> ")))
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
                                    Diagnostic::error(
                                        Code::Css014,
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
        return Err(fail(vec![Diagnostic::error(
            Code::Css020,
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

    // Lower every declaration once; motion declarations fold into per-rule lists.
    let mut lowered_rules: Vec<Vec<Lowered>> = Vec::with_capacity(rules.len());
    let mut rule_motion: Vec<RuleMotion> = Vec::with_capacity(rules.len());
    for rule in &rules {
        let mut lowered = Vec::new();
        let mut motion = RuleMotion::default();
        for (source, decl) in rule.decls.iter().enumerate() {
            if matches!(decl.name, DeclName::Motion) {
                let applied = if decl.text.starts_with("animation") {
                    motion
                        .animation
                        .apply(&decl.text, &decl.raw, decl.value_span, &cx)
                } else {
                    motion
                        .transition
                        .apply(&decl.text, &decl.raw, decl.value_span, &cx)
                };
                match applied {
                    Ok(()) => motion.sources.push(source),
                    Err(error) => out.push(error),
                }
                continue;
            }
            lower_decl(decl, source, &known, &cx, &mut lowered, &mut out);
        }
        lowered_rules.push(lowered);
        rule_motion.push(motion);
    }
    // Lower every @keyframes block (the last block of a name wins, as in CSS).
    let mut keyframe_blocks: BTreeMap<Ident, (Span, Vec<KeyframeStop>)> = BTreeMap::new();
    for block in &source_keyframes {
        let mut stops: BTreeMap<i32, KeyframeStop> = BTreeMap::new();
        for (offsets, decls) in &block.stops {
            let mut lowered = Vec::new();
            let mut easing = None;
            for (source, decl) in decls.iter().enumerate() {
                match decl.name {
                    DeclName::Motion if decl.text == "animation-timing-function" => {
                        match crate::css::parser::trim(&decl.raw) {
                            [value] => match animation::easing(value) {
                                Ok(value) => easing = Some(value),
                                Err(error) => out.push(error),
                            },
                            _ => out.push(Diagnostic::error(
                                Code::Css010,
                                decl.value_span,
                                "a keyframe takes one easing function",
                            )),
                        }
                    }
                    DeclName::Motion => out.push(Diagnostic::error(
                        Code::Css010,
                        decl.span,
                        format!("`{}` is not animatable", decl.text),
                    )),
                    DeclName::Supported(spec) if !spec.animatable => {
                        out.push(
                            Diagnostic::error(
                                Code::Css010,
                                decl.span,
                                format!("`{}` is not animatable", decl.text),
                            )
                            .with_help("keyframes animate numbers, lengths, angles, colours and transforms"),
                        );
                    }
                    _ => lower_decl(decl, source, &known, &cx, &mut lowered, &mut out),
                }
            }
            for offset in offsets {
                let stop = stops.entry(*offset).or_insert_with(|| KeyframeStop {
                    at: *offset,
                    easing: None,
                    decls: Vec::new(),
                });
                for item in &lowered {
                    stop.decls.retain(|existing| existing.prop != item.prop);
                    stop.decls.push(Decl {
                        prop: item.prop.clone(),
                        value: item.value.clone(),
                    });
                }
                if easing.is_some() {
                    stop.easing.clone_from(&easing);
                }
            }
        }
        let stops: Vec<KeyframeStop> = stops
            .into_values()
            .filter(|stop| !stop.decls.is_empty())
            .collect();
        if stops.len() > MAX_KEYFRAME_STOPS {
            out.push(Diagnostic::error(
                Code::Css020,
                block.span,
                format!(
                    "@keyframes {} has {} stops; the limit is {MAX_KEYFRAME_STOPS}",
                    block.name,
                    stops.len()
                ),
            ));
        }
        if stops.iter().any(|stop| stop.decls.len() > MAX_DECLARATIONS) {
            out.push(Diagnostic::error(
                Code::Css020,
                block.span,
                format!("a keyframe has more than {MAX_DECLARATIONS} declarations"),
            ));
        }
        keyframe_blocks.insert(block.name.clone(), (block.span, stops));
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
    let animation_spec = property_spec("animation").expect("animation is a supported property");
    let transition_spec = property_spec("transition").expect("transition is a supported property");
    let mut motion_state: Vec<(Target, Option<Cond>, (AnimationLists, TransitionLists))> =
        Vec::new();
    let mut motion_tables = MotionTables::default();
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
        // Resolve the enclosing container queries for this element: a named ancestor layer or
        // box widget, or the nearest ancestor (a widget's parent box or overlay).
        let container_ref = |found: usize| -> Option<(Ident, Option<Ident>)> {
            let element = tree.get(found)?;
            if element.kind.is_widget() {
                let overlay = tree.overlay_of(found).and_then(|o| tree.get(o))?;
                Some((overlay.id.clone(), Some(element.id.clone())))
            } else {
                Some((element.id.clone(), None))
            }
        };
        let mut parts = vec![rule.media.clone()];
        let mut container_error = None;
        for query in &rule.containers {
            let container = match (&query.name, target) {
                (Some((name, span)), Target::Element(element)) => {
                    match tree.ancestors(*element).find(|ancestor| {
                        tree.get(*ancestor).is_some_and(|a| {
                            a.id == *name && (!a.kind.is_widget() || a.kind == ElementKind::Box)
                        })
                    }) {
                        Some(found) => container_ref(found),
                        None => {
                            container_error = Some(Diagnostic::error(
                                Code::Css017,
                                *span,
                                format!(
                                    "container `{name}` is not an ancestor layer or box of every element this rule matches"
                                ),
                            ));
                            None
                        }
                    }
                }
                (Some((name, span)), Target::Root) => {
                    container_error = Some(Diagnostic::error(
                        Code::Css017,
                        *span,
                        format!("`:root` has no container `{name}`"),
                    ));
                    None
                }
                (None, Target::Element(element)) => {
                    tree.ancestors(*element).next().and_then(container_ref)
                }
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
        let when = (cond != Cond::True).then_some(cond);
        let mut decls: Vec<Decl> = Vec::new();
        let motion = &rule_motion[*index];
        let motion_applies = applies(class, &PropertyName::Supported(animation_spec), &inherits);
        if !motion.sources.is_empty() && motion_applies {
            for source in &motion.sources {
                applied[*index][*source] = true;
            }
            // Longhands layer over the element's lists under the same condition, else its
            // unconditional lists.
            let base = motion_state
                .iter()
                .rev()
                .find(|(t, w, _)| t == target && *w == when)
                .or_else(|| {
                    motion_state
                        .iter()
                        .rev()
                        .find(|(t, w, _)| t == target && w.is_none())
                })
                .map(|(_, _, lists)| lists.clone())
                .unwrap_or_default();
            let layered = (
                motion.animation.over(&base.0),
                motion.transition.over(&base.1),
            );
            motion_state.push((*target, when.clone(), layered.clone()));
            if motion.animation.is_set()
                && let Some(resolved) = layered.0.resolve()
            {
                match motion_tables.animations(&resolved, &keyframe_blocks) {
                    Ok(list) => decls.push(Decl {
                        prop: PropertyName::Supported(animation_spec),
                        value: motion_list(list, Value::Animations),
                    }),
                    Err(error) => out.push(error),
                }
            }
            if motion.transition.is_set() {
                let declared =
                    declared_animatable(*target, &entries, &lowered_rules, class, &inherits);
                match motion_tables.transitions(&layered.1.resolve(), &declared, &known) {
                    Ok(list) => decls.push(Decl {
                        prop: PropertyName::Supported(transition_spec),
                        value: motion_list(list, Value::Transitions),
                    }),
                    Err(error) => out.push(error),
                }
            }
        }
        for item in &lowered_rules[*index] {
            if !applies(class, &item.prop, &inherits) {
                continue;
            }
            applied[*index][item.source] = true;
            if item.uses_em && class != TargetClass::Widget {
                if em_reported.insert((*index, item.source)) {
                    out.push(
                        Diagnostic::error(
                            Code::Css007,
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
                    Diagnostic::error(Code::Css022, decl.span, format!("`{}` does not apply to any element this rule matches", decl.text))
                        .with_secondary(rule.span, "matched by this selector")
                        .with_help(match decl.name {
                            DeclName::Supported(spec) if spec.applies == Applies::Widgets => "this property styles overlay widgets (box, text, clock)",
                            DeclName::Supported(spec) if spec.applies == Applies::Layers => "this property styles layers, not overlay widgets",
                            _ => ":root takes inherited properties only (custom properties, color, font-size, text and glyph properties)",
                        }),
                );
            }
        }
    }
    motion_tables.check(&mut out);
    if table.len() > MAX_STYLE_RULES {
        out.push(Diagnostic::error(
            Code::Css020,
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
            keyframes: motion_tables.keyframes,
            animations: motion_tables.animation_list,
            transitions: motion_tables.transition_list,
        },
    })
}

/// Lowers one non-motion declaration (expanding `inset` to its four sides).
fn lower_decl(
    decl: &ParsedDecl,
    source: usize,
    known: &BTreeMap<CustomName, CustomType>,
    cx: &TypeCx<'_>,
    lowered: &mut Vec<Lowered>,
    out: &mut Collector,
) {
    let uses_em = decl.terms.iter().any(|term| term.uses_unit(Unit::Em));
    match decl.name {
        DeclName::Motion => {}
        DeclName::Supported(spec) if spec.name == "transform" => {
            match animation::transform(&decl.raw, decl.value_span, cx) {
                Ok(value) => lowered.push(Lowered {
                    prop: PropertyName::Supported(spec),
                    uses_em: value_uses_em(&value),
                    value,
                    span: decl.span,
                    source,
                }),
                Err(error) => out.push(error),
            }
        }
        DeclName::Supported(spec) if LAYOUT_PROPERTIES.contains(&spec.name) => {
            let value = if spec.name.starts_with("grid-template") {
                layout::tracks(&decl.raw, decl.value_span, cx)
            } else {
                layout::placement(&decl.raw, decl.value_span)
            };
            match value {
                Ok(value) => lowered.push(Lowered {
                    prop: PropertyName::Supported(spec),
                    uses_em: value_uses_em(&value),
                    value,
                    span: decl.span,
                    source,
                }),
                Err(error) => out.push(error),
            }
        }
        DeclName::Supported(spec) if spec.name == "inset" => {
            let terms = &decl.terms;
            let pick: [usize; 4] = match terms.len() {
                1 => [0, 0, 0, 0],
                2 => [0, 1, 0, 1],
                3 => [0, 1, 2, 1],
                4 => [0, 1, 2, 3],
                _ => {
                    out.push(Diagnostic::error(
                        Code::Css010,
                        decl.value_span,
                        "inset takes 1 to 4 values",
                    ));
                    return;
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
                    cx,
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
            cx,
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
                return;
            };
            let Some(info) = known.get(custom) else {
                return;
            };
            if info.syntax == Syntax::Length && decl.terms.iter().any(contains_percentage) {
                out.push(Diagnostic::error(
                    Code::Css010,
                    decl.value_span,
                    format!("`{custom}` is a <length>; percentages are not allowed"),
                ));
                return;
            }
            match property_value(
                custom.as_str(),
                info.syntax.class(),
                &[],
                &decl.terms,
                decl.value_span,
                cx,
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

fn value_uses_em(value: &Value) -> bool {
    let term = |term: &Term| match term {
        Term::Leaf(Leaf::Len { unit, .. }) => *unit == Unit::Em,
        Term::Expr(tokens) => tokens.iter().any(|token| {
            matches!(
                token,
                ascii_program::style::ExprToken::Leaf(Leaf::Len { unit: Unit::Em, .. })
            )
        }),
        Term::Leaf(_) => false,
    };
    match value {
        Value::Call(call) => call.args.iter().any(term),
        Value::Calls(calls) => calls.iter().flat_map(|c| &c.args).any(term),
        Value::Term(t) => term(t),
        Value::List(terms) => terms.iter().any(term),
        _ => false,
    }
}

/// The animatable properties the element's rules declare (the expansion of
/// `transition-property: all`), in name order.
fn declared_animatable(
    target: Target,
    entries: &[(Specificity, usize, Target)],
    lowered_rules: &[Vec<Lowered>],
    class: TargetClass,
    inherits: &BTreeMap<CustomName, bool>,
) -> Vec<PropertyName> {
    let mut names: Vec<PropertyName> = entries
        .iter()
        .filter(|(_, _, t)| *t == target)
        .flat_map(|(_, index, _)| &lowered_rules[*index])
        .filter(|item| applies(class, &item.prop, inherits))
        .filter(|item| match &item.prop {
            PropertyName::Supported(spec) => spec.animatable,
            PropertyName::Custom(_) => true,
        })
        .map(|item| item.prop.clone())
        .collect();
    names.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    names.dedup();
    names
}

/// The keyframes, animations and transitions tables, interned as rules reference them.
#[derive(Default)]
struct MotionTables {
    keyframes: Vec<Keyframes>,
    animation_list: Vec<Animation>,
    transition_list: Vec<Transition>,
    /// The first error span of each table overflow.
    overflow: Option<Span>,
}

/// A resolved animation or transition list as a declaration value: an empty list (`none`, or
/// only `none` entries) is the keyword `none`, since the scene format requires lists to name at
/// least one entry.
fn motion_list(list: Vec<u16>, make: fn(Vec<u16>) -> Value) -> Value {
    if list.is_empty() {
        match Keyword::parse("none") {
            Some(none) => Value::Term(Term::Leaf(Leaf::Kw(none))),
            None => make(list),
        }
    } else {
        make(list)
    }
}

impl MotionTables {
    fn keyframes_index(
        &mut self,
        name: &str,
        span: Span,
        blocks: &BTreeMap<Ident, (Span, Vec<KeyframeStop>)>,
    ) -> Result<Option<u16>, Diagnostic> {
        if let Some(at) = self.keyframes.iter().position(|k| k.name.as_str() == name) {
            return Ok(u16::try_from(at).ok());
        }
        let Some((ident, (_, stops))) = blocks.iter().find(|(ident, _)| ident.as_str() == name)
        else {
            return Err(Diagnostic::error(
                Code::Css010,
                span,
                format!("no @keyframes named `{name}`"),
            ));
        };
        if stops.is_empty() {
            // An empty @keyframes animates nothing.
            return Ok(None);
        }
        self.keyframes.push(Keyframes {
            name: ident.clone(),
            stops: stops.clone(),
        });
        if self.keyframes.len() > MAX_KEYFRAMES {
            return Err(Diagnostic::error(
                Code::Css020,
                span,
                format!("more than {MAX_KEYFRAMES} @keyframes blocks are referenced"),
            ));
        }
        Ok(u16::try_from(self.keyframes.len() - 1).ok())
    }

    fn animations(
        &mut self,
        resolved: &[ResolvedAnimation],
        blocks: &BTreeMap<Ident, (Span, Vec<KeyframeStop>)>,
    ) -> Result<Vec<u16>, Diagnostic> {
        let mut list = Vec::with_capacity(resolved.len());
        for item in resolved {
            let Some((name, span)) = &item.name else {
                continue;
            };
            let Some(keyframes) = self.keyframes_index(name, *span, blocks)? else {
                continue;
            };
            let animation = Animation {
                keyframes,
                duration_ms: item.duration_ms,
                delay_ms: item.delay_ms,
                iterations: item.iterations,
                direction: item.direction,
                fill_mode: item.fill_mode,
                play_state: item.play_state,
                easing: item.easing.clone(),
            };
            let at = match self.animation_list.iter().position(|a| *a == animation) {
                Some(at) => at,
                None => {
                    self.animation_list.push(animation);
                    if self.animation_list.len() > MAX_ANIMATIONS {
                        self.overflow.get_or_insert(*span);
                    }
                    self.animation_list.len() - 1
                }
            };
            list.push(u16::try_from(at).unwrap_or(u16::MAX));
        }
        Ok(list)
    }

    fn transitions(
        &mut self,
        resolved: &[ResolvedTransition],
        declared: &[PropertyName],
        known: &BTreeMap<CustomName, CustomType>,
    ) -> Result<Vec<u16>, Diagnostic> {
        let mut list = Vec::new();
        for item in resolved {
            let props: Vec<(PropertyName, Span)> = match &item.target {
                TransitionTarget::None => continue,
                TransitionTarget::All => declared
                    .iter()
                    .map(|prop| (prop.clone(), Span::default()))
                    .collect(),
                TransitionTarget::Property(name, span) => {
                    let prop = if let Some(spec) = property_spec(name) {
                        if !spec.animatable {
                            return Err(Diagnostic::error(
                                Code::Css010,
                                *span,
                                format!("`{name}` is not animatable"),
                            ));
                        }
                        PropertyName::Supported(spec)
                    } else if let Some(custom) =
                        CustomName::new(name).filter(|custom| known.contains_key(custom))
                    {
                        PropertyName::Custom(custom)
                    } else {
                        return Err(Diagnostic::error(
                            Code::Css006,
                            *span,
                            format!("`{name}` is not a supported or declared property"),
                        ));
                    };
                    vec![(prop, *span)]
                }
            };
            for (prop, span) in props {
                // `inset` transitions its four sides.
                let expanded: Vec<PropertyName> = match &prop {
                    PropertyName::Supported(spec) if spec.name == "inset" => {
                        ["top", "right", "bottom", "left"]
                            .iter()
                            .filter_map(|side| property_spec(side).map(PropertyName::Supported))
                            .collect()
                    }
                    _ => vec![prop],
                };
                for prop in expanded {
                    let transition = Transition {
                        prop,
                        duration_ms: item.duration_ms,
                        delay_ms: item.delay_ms,
                        easing: item.easing.clone(),
                    };
                    let at = match self.transition_list.iter().position(|t| *t == transition) {
                        Some(at) => at,
                        None => {
                            self.transition_list.push(transition);
                            if self.transition_list.len() > MAX_TRANSITIONS {
                                self.overflow.get_or_insert(span);
                            }
                            self.transition_list.len() - 1
                        }
                    };
                    let at = u16::try_from(at).unwrap_or(u16::MAX);
                    // A later entry for the same property replaces an earlier one (CSS).
                    list.retain(|i: &u16| {
                        self.transition_list[usize::from(*i)].prop
                            != self.transition_list[usize::from(at)].prop
                    });
                    list.push(at);
                }
            }
        }
        if list.len() > MAX_LIST_REFERENCES {
            return Err(Diagnostic::error(
                Code::Css020,
                resolved
                    .iter()
                    .find_map(|item| match &item.target {
                        TransitionTarget::Property(_, span) => Some(*span),
                        _ => None,
                    })
                    .unwrap_or_default(),
                format!("an element transitions more than {MAX_LIST_REFERENCES} properties"),
            ));
        }
        Ok(list)
    }

    /// Table limits, reported once.
    fn check(&self, out: &mut Collector) {
        if self.animation_list.len() > MAX_ANIMATIONS {
            out.push(Diagnostic::error(
                Code::Css020,
                self.overflow.unwrap_or_default(),
                format!(
                    "the stylesheet compiles to {} distinct animations; the limit is {MAX_ANIMATIONS}",
                    self.animation_list.len()
                ),
            ));
        }
        if self.transition_list.len() > MAX_TRANSITIONS {
            out.push(Diagnostic::error(
                Code::Css020,
                self.overflow.unwrap_or_default(),
                format!(
                    "the stylesheet compiles to {} distinct transitions; the limit is {MAX_TRANSITIONS}",
                    self.transition_list.len()
                ),
            ));
        }
        let bindings = ascii_program::style::animated_bindings(
            &self.keyframes,
            &self.animation_list,
            self.transition_list.len(),
        );
        if bindings > MAX_ANIMATED_BINDINGS {
            out.push(
                Diagnostic::error(
                    Code::Css020,
                    self.overflow.unwrap_or_default(),
                    format!(
                        "animations and transitions bind {bindings} animated properties; the limit is {MAX_ANIMATED_BINDINGS}"
                    ),
                )
                .with_help("each animation counts the distinct properties of its keyframes, each transition one property"),
            );
        }
    }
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
