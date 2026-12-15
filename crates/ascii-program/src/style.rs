//! Style tables: the compiled, cascaded form of the scene's CSS subset.
//!
//! The compiler (SDK-003/SDK-007) resolves selectors, specificity and source order; the tables
//! keep only what must be evaluated at re-layout on the MON-004 responsive layout layer:
//! typed custom properties, flat condition trees (`@media`/`@container`), rules in cascade
//! order (later wins) with their declarations, `@keyframes`, and resolved animations and
//! transitions. Every value is a closed, typed JSON shape with integer numbers (Q16.16 raw,
//! `i32` or indices); no CSS text is ever shipped or parsed by the engine.

use crate::ir::{CustomName, Ident};

/// Length units. The MON-004 `Length` keys (`px`, `dp`, `vw`, `vh`, `vmin`, `vmax`, `rem`,
/// `cells`, `%`) are reused verbatim; `ch`/`lh` (one cell width/height), `em` (overlay
/// widgets) and the container units are the design's additions evaluated by SDK-003.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Unit {
    Px,
    Dp,
    Vw,
    Vh,
    Vmin,
    Vmax,
    Rem,
    Cells,
    Ch,
    Lh,
    Em,
    Percent,
    Cqw,
    Cqh,
    Cqmin,
    Cqmax,
}

impl Unit {
    pub const ALL: [Self; 16] = [
        Self::Px,
        Self::Dp,
        Self::Vw,
        Self::Vh,
        Self::Vmin,
        Self::Vmax,
        Self::Rem,
        Self::Cells,
        Self::Ch,
        Self::Lh,
        Self::Em,
        Self::Percent,
        Self::Cqw,
        Self::Cqh,
        Self::Cqmin,
        Self::Cqmax,
    ];

    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Px => "px",
            Self::Dp => "dp",
            Self::Vw => "vw",
            Self::Vh => "vh",
            Self::Vmin => "vmin",
            Self::Vmax => "vmax",
            Self::Rem => "rem",
            Self::Cells => "cells",
            Self::Ch => "ch",
            Self::Lh => "lh",
            Self::Em => "em",
            Self::Percent => "%",
            Self::Cqw => "cqw",
            Self::Cqh => "cqh",
            Self::Cqmin => "cqmin",
            Self::Cqmax => "cqmax",
        }
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|unit| unit.key() == text)
    }

    /// Units that have no meaning in a media or container condition (relative to a box or a
    /// parent font size rather than to the queried viewport or container).
    #[must_use]
    pub const fn valid_in_condition(self) -> bool {
        !matches!(
            self,
            Self::Percent | Self::Em | Self::Cqw | Self::Cqh | Self::Cqmin | Self::Cqmax
        )
    }
}

/// The closed keyword vocabulary of style values. Each property admits a subset.
pub const KEYWORDS: &[&str] = &[
    "alternate",
    "alternate-reverse",
    "ascii",
    "auto",
    "background",
    "backwards",
    "baseline",
    "blocks",
    "both",
    "braille",
    "center",
    "circle",
    "column",
    "column-reverse",
    "contain",
    "cover",
    "currentcolor",
    "ease",
    "ease-in",
    "ease-in-out",
    "ease-out",
    "ellipse",
    "end",
    "flex",
    "flex-end",
    "flex-start",
    "forwards",
    "grid",
    "hidden",
    "infinite",
    "intensity",
    "jump-both",
    "jump-end",
    "jump-none",
    "jump-start",
    "landscape",
    "left",
    "less",
    "linear",
    "more",
    "multiply",
    "no-preference",
    "none",
    "normal",
    "nowrap",
    "paused",
    "plus-lighter",
    "portrait",
    "pre",
    "reduce",
    "reverse",
    "right",
    "row",
    "row-reverse",
    "running",
    "scale-down",
    "space-around",
    "space-between",
    "space-evenly",
    "start",
    "step-end",
    "step-start",
    "stretch",
    "visible",
    "wrap",
    "wrap-reverse",
];

/// A keyword from [`KEYWORDS`].
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Keyword(&'static str);

impl Keyword {
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        KEYWORDS
            .iter()
            .find(|keyword| **keyword == text)
            .map(|keyword| Self(keyword))
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        self.0
    }
}

/// A single typed value. Numbers are Q16.16 raw (`num`, `len`, `angle` in degrees, `fr`) or
/// exact integers (`int`, `ms`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Leaf {
    Num(i32),
    Int(i32),
    Len {
        value: i32,
        unit: Unit,
    },
    /// Degrees, Q16.16.
    Angle(i32),
    /// Milliseconds.
    Ms(i32),
    /// Grid `fr`, Q16.16.
    Fr(i32),
    /// sRGBA8.
    Color([u8; 4]),
    Kw(Keyword),
    /// An author parameter (CSS `var(--param-<id>)`).
    Param(Ident),
    /// A declared custom property, with an optional fallback leaf that is not itself a `var`.
    Var {
        name: CustomName,
        fallback: Option<Box<Leaf>>,
    },
}

/// Operators of a bounded postfix expression.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ExprOp {
    Add,
    Sub,
    Mul,
    Div,
    Neg,
    Min,
    Max,
    Clamp,
    MixSrgb,
    MixOklab,
    MixOklch,
}

impl ExprOp {
    pub const ALL: [Self; 11] = [
        Self::Add,
        Self::Sub,
        Self::Mul,
        Self::Div,
        Self::Neg,
        Self::Min,
        Self::Max,
        Self::Clamp,
        Self::MixSrgb,
        Self::MixOklab,
        Self::MixOklch,
    ];

    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Add => "add",
            Self::Sub => "sub",
            Self::Mul => "mul",
            Self::Div => "div",
            Self::Neg => "neg",
            Self::Min => "min",
            Self::Max => "max",
            Self::Clamp => "clamp",
            Self::MixSrgb => "mix-srgb",
            Self::MixOklab => "mix-oklab",
            Self::MixOklch => "mix-oklch",
        }
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|op| op.key() == text)
    }

    /// Operands popped from the evaluation stack (one result is pushed).
    #[must_use]
    pub const fn arity(self) -> usize {
        match self {
            Self::Neg => 1,
            Self::Add | Self::Sub | Self::Mul | Self::Div | Self::Min | Self::Max => 2,
            Self::Clamp | Self::MixSrgb | Self::MixOklab | Self::MixOklch => 3,
        }
    }
}

/// One token of a postfix expression.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ExprToken {
    Leaf(Leaf),
    Op(ExprOp),
}

/// A leaf or a bounded postfix expression (`calc()`, `min()`, `max()`, `clamp()`,
/// `color-mix()` over runtime values). Constant subtrees are folded by the compiler.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Term {
    Leaf(Leaf),
    Expr(Vec<ExprToken>),
}

/// Value functions.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum StyleFn {
    Translate,
    Scale,
    Rotate,
    LinearGradient,
    RadialGradient,
    ConicGradient,
    CubicBezier,
    Steps,
    Linear,
}

impl StyleFn {
    pub const ALL: [Self; 9] = [
        Self::Translate,
        Self::Scale,
        Self::Rotate,
        Self::LinearGradient,
        Self::RadialGradient,
        Self::ConicGradient,
        Self::CubicBezier,
        Self::Steps,
        Self::Linear,
    ];

    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Translate => "translate",
            Self::Scale => "scale",
            Self::Rotate => "rotate",
            Self::LinearGradient => "linear-gradient",
            Self::RadialGradient => "radial-gradient",
            Self::ConicGradient => "conic-gradient",
            Self::CubicBezier => "cubic-bezier",
            Self::Steps => "steps",
            Self::Linear => "linear",
        }
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|function| function.key() == text)
    }

    pub const fn is_transform(self) -> bool {
        matches!(self, Self::Translate | Self::Scale | Self::Rotate)
    }

    pub const fn is_gradient(self) -> bool {
        matches!(
            self,
            Self::LinearGradient | Self::RadialGradient | Self::ConicGradient
        )
    }

    pub const fn is_easing(self) -> bool {
        matches!(self, Self::CubicBezier | Self::Steps | Self::Linear)
    }
}

/// A value function and its arguments.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Call {
    pub function: StyleFn,
    pub args: Vec<Term>,
}

/// A declared or table value.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Value {
    Term(Term),
    /// Space-separated terms (for example `inset`, `padding`, grid tracks).
    List(Vec<Term>),
    Call(Call),
    /// A function list (for example `transform: translate(..) rotate(..)`).
    Calls(Vec<Call>),
    /// Unicode scalar values of a glyph ramp or glyph set, in order.
    Glyphs(Vec<char>),
    /// Indices into the animations table.
    Animations(Vec<u16>),
    /// Indices into the transitions table.
    Transitions(Vec<u16>),
}

/// The value shape a property accepts. `var`, `param` and expressions are accepted for every
/// scalar class; their computed types are checked by the SDK-003 evaluator.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ValueClass {
    Color,
    Length,
    /// One to `n` length terms.
    LengthList(u8),
    Number,
    Integer,
    Angle,
    Time,
    Keyword,
    Transform,
    Image,
    Animations,
    Transitions,
    Glyphs,
    Tracks,
    Placement,
    Easing,
}

/// Where a property may be declared.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Applies {
    /// Layers (scene nodes), overlay widgets and, if inherited, `:root`.
    Any,
    /// Scene nodes only.
    Layers,
    /// Overlay widgets only (flex/grid and text layout).
    Widgets,
}

/// One row of the supported-property table.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PropertySpec {
    pub name: &'static str,
    pub class: ValueClass,
    pub applies: Applies,
    pub inherited: bool,
    pub animatable: bool,
    pub keywords: &'static [&'static str],
}

const fn prop(
    name: &'static str,
    class: ValueClass,
    applies: Applies,
    inherited: bool,
    animatable: bool,
    keywords: &'static [&'static str],
) -> PropertySpec {
    PropertySpec {
        name,
        class,
        applies,
        inherited,
        animatable,
        keywords,
    }
}

const ALIGN: &[&str] = &[
    "flex-start",
    "flex-end",
    "start",
    "end",
    "center",
    "stretch",
    "baseline",
    "space-between",
    "space-around",
    "space-evenly",
    "normal",
];

/// Supported properties (the design's "Supported properties" table). Anything else, other than
/// a declared custom property, is rejected.
pub const PROPERTIES: &[PropertySpec] = &[
    prop(
        "color",
        ValueClass::Color,
        Applies::Any,
        true,
        true,
        &["currentcolor"],
    ),
    prop(
        "background-color",
        ValueClass::Color,
        Applies::Any,
        false,
        true,
        &["currentcolor"],
    ),
    prop(
        "background-image",
        ValueClass::Image,
        Applies::Layers,
        false,
        false,
        &["none"],
    ),
    prop(
        "opacity",
        ValueClass::Number,
        Applies::Layers,
        false,
        true,
        &[],
    ),
    prop(
        "mix-blend-mode",
        ValueClass::Keyword,
        Applies::Layers,
        false,
        false,
        &["normal", "plus-lighter", "multiply"],
    ),
    prop(
        "transform",
        ValueClass::Transform,
        Applies::Any,
        false,
        true,
        &["none"],
    ),
    prop(
        "transform-origin",
        ValueClass::LengthList(2),
        Applies::Any,
        false,
        true,
        &["left", "center", "right", "start", "end"],
    ),
    prop(
        "z-index",
        ValueClass::Integer,
        Applies::Layers,
        false,
        false,
        &["auto"],
    ),
    prop(
        "display",
        ValueClass::Keyword,
        Applies::Any,
        false,
        false,
        &["none", "flex", "grid", "normal"],
    ),
    prop(
        "visibility",
        ValueClass::Keyword,
        Applies::Layers,
        false,
        false,
        &["visible", "hidden"],
    ),
    prop(
        "inset",
        ValueClass::LengthList(4),
        Applies::Layers,
        false,
        true,
        &["auto"],
    ),
    prop(
        "top",
        ValueClass::Length,
        Applies::Layers,
        false,
        true,
        &["auto"],
    ),
    prop(
        "right",
        ValueClass::Length,
        Applies::Layers,
        false,
        true,
        &["auto"],
    ),
    prop(
        "bottom",
        ValueClass::Length,
        Applies::Layers,
        false,
        true,
        &["auto"],
    ),
    prop(
        "left",
        ValueClass::Length,
        Applies::Layers,
        false,
        true,
        &["auto"],
    ),
    prop(
        "width",
        ValueClass::Length,
        Applies::Any,
        false,
        true,
        &["auto"],
    ),
    prop(
        "height",
        ValueClass::Length,
        Applies::Any,
        false,
        true,
        &["auto"],
    ),
    // `fill` is deliberately absent: the engine never stretches a layer's world.
    prop(
        "object-fit",
        ValueClass::Keyword,
        Applies::Layers,
        false,
        false,
        &["contain", "cover", "none", "scale-down"],
    ),
    prop(
        "object-position",
        ValueClass::LengthList(2),
        Applies::Layers,
        false,
        true,
        &["start", "center", "end", "left", "right"],
    ),
    prop(
        "overflow",
        ValueClass::Keyword,
        Applies::Any,
        false,
        false,
        &["visible", "hidden"],
    ),
    prop(
        "animation",
        ValueClass::Animations,
        Applies::Any,
        false,
        false,
        &["none"],
    ),
    prop(
        "transition",
        ValueClass::Transitions,
        Applies::Any,
        false,
        false,
        &["none"],
    ),
    prop(
        "flex-direction",
        ValueClass::Keyword,
        Applies::Widgets,
        false,
        false,
        &["row", "row-reverse", "column", "column-reverse"],
    ),
    prop(
        "flex-wrap",
        ValueClass::Keyword,
        Applies::Widgets,
        false,
        false,
        &["nowrap", "wrap", "wrap-reverse"],
    ),
    prop(
        "justify-content",
        ValueClass::Keyword,
        Applies::Widgets,
        false,
        false,
        ALIGN,
    ),
    prop(
        "align-items",
        ValueClass::Keyword,
        Applies::Widgets,
        false,
        false,
        ALIGN,
    ),
    prop(
        "gap",
        ValueClass::LengthList(2),
        Applies::Widgets,
        false,
        true,
        &[],
    ),
    prop(
        "row-gap",
        ValueClass::Length,
        Applies::Widgets,
        false,
        true,
        &[],
    ),
    prop(
        "column-gap",
        ValueClass::Length,
        Applies::Widgets,
        false,
        true,
        &[],
    ),
    prop(
        "flex-grow",
        ValueClass::Number,
        Applies::Widgets,
        false,
        true,
        &[],
    ),
    prop(
        "flex-shrink",
        ValueClass::Number,
        Applies::Widgets,
        false,
        true,
        &[],
    ),
    prop(
        "flex-basis",
        ValueClass::Length,
        Applies::Widgets,
        false,
        true,
        &["auto"],
    ),
    prop(
        "grid-template-columns",
        ValueClass::Tracks,
        Applies::Widgets,
        false,
        false,
        &["none", "auto"],
    ),
    prop(
        "grid-template-rows",
        ValueClass::Tracks,
        Applies::Widgets,
        false,
        false,
        &["none", "auto"],
    ),
    prop(
        "grid-column",
        ValueClass::Placement,
        Applies::Widgets,
        false,
        false,
        &["auto"],
    ),
    prop(
        "grid-row",
        ValueClass::Placement,
        Applies::Widgets,
        false,
        false,
        &["auto"],
    ),
    prop(
        "padding",
        ValueClass::LengthList(4),
        Applies::Widgets,
        false,
        true,
        &[],
    ),
    prop(
        "margin",
        ValueClass::LengthList(4),
        Applies::Widgets,
        false,
        true,
        &["auto"],
    ),
    prop(
        "font-size",
        ValueClass::Length,
        Applies::Any,
        true,
        true,
        &[],
    ),
    prop(
        "text-align",
        ValueClass::Keyword,
        Applies::Any,
        true,
        false,
        &["left", "right", "center", "start", "end"],
    ),
    prop(
        "letter-spacing",
        ValueClass::Length,
        Applies::Any,
        true,
        true,
        &["normal"],
    ),
    prop(
        "white-space",
        ValueClass::Keyword,
        Applies::Any,
        true,
        false,
        &["normal", "pre", "nowrap"],
    ),
    // SDK-registered glyph mapping properties.
    prop(
        "--glyph-ramp",
        ValueClass::Glyphs,
        Applies::Any,
        true,
        false,
        &[],
    ),
    prop(
        "--glyph-set",
        ValueClass::Keyword,
        Applies::Any,
        true,
        false,
        &["ascii", "blocks", "braille"],
    ),
    prop(
        "--glyph-source",
        ValueClass::Keyword,
        Applies::Any,
        true,
        false,
        &["intensity", "background"],
    ),
    prop(
        "--intensity-gamma",
        ValueClass::Number,
        Applies::Any,
        true,
        true,
        &[],
    ),
];

/// Keywords accepted by easing values.
pub const EASING_KEYWORDS: &[&str] = &[
    "linear",
    "ease",
    "ease-in",
    "ease-out",
    "ease-in-out",
    "step-start",
    "step-end",
];

/// Keywords accepted as the position of `steps()`.
pub const STEP_POSITIONS: &[&str] = &[
    "jump-start",
    "jump-end",
    "jump-none",
    "jump-both",
    "start",
    "end",
];

/// Looks up a supported property.
#[must_use]
pub fn property_spec(name: &str) -> Option<&'static PropertySpec> {
    PROPERTIES.iter().find(|spec| spec.name == name)
}

/// A declaration target property: a supported property or a declared custom property.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PropertyName {
    Supported(&'static PropertySpec),
    Custom(CustomName),
}

impl PropertyName {
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Supported(spec) => spec.name,
            Self::Custom(name) => name.as_str(),
        }
    }
}

/// `@property` syntax of a custom property.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Syntax {
    Number,
    Integer,
    Length,
    Percentage,
    LengthPercentage,
    Color,
    Angle,
    Time,
    /// A glyph sequence (SDK extension, for ramps read with `css.ramp`).
    Glyphs,
}

impl Syntax {
    pub const ALL: [Self; 9] = [
        Self::Number,
        Self::Integer,
        Self::Length,
        Self::Percentage,
        Self::LengthPercentage,
        Self::Color,
        Self::Angle,
        Self::Time,
        Self::Glyphs,
    ];

    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Number => "number",
            Self::Integer => "integer",
            Self::Length => "length",
            Self::Percentage => "percentage",
            Self::LengthPercentage => "length-percentage",
            Self::Color => "color",
            Self::Angle => "angle",
            Self::Time => "time",
            Self::Glyphs => "glyphs",
        }
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|syntax| syntax.key() == text)
    }

    #[must_use]
    pub const fn class(self) -> ValueClass {
        match self {
            Self::Number => ValueClass::Number,
            Self::Integer => ValueClass::Integer,
            Self::Length | Self::Percentage | Self::LengthPercentage => ValueClass::Length,
            Self::Color => ValueClass::Color,
            Self::Angle => ValueClass::Angle,
            Self::Time => ValueClass::Time,
            Self::Glyphs => ValueClass::Glyphs,
        }
    }
}

/// A typed custom property (`@property`, or a compiler-typed custom property).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PropertyDecl {
    pub name: CustomName,
    pub syntax: Syntax,
    pub inherits: bool,
    pub initial: Value,
}

/// Media features of `@media` (and the size features of `@container`).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum MediaFeature {
    Width,
    Height,
    AspectRatio,
    Orientation,
    Resolution,
    PrefersReducedMotion,
    PrefersContrast,
}

impl MediaFeature {
    pub const ALL: [Self; 7] = [
        Self::Width,
        Self::Height,
        Self::AspectRatio,
        Self::Orientation,
        Self::Resolution,
        Self::PrefersReducedMotion,
        Self::PrefersContrast,
    ];

    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Width => "width",
            Self::Height => "height",
            Self::AspectRatio => "aspect-ratio",
            Self::Orientation => "orientation",
            Self::Resolution => "resolution",
            Self::PrefersReducedMotion => "prefers-reduced-motion",
            Self::PrefersContrast => "prefers-contrast",
        }
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|feature| feature.key() == text)
    }

    /// Size features that `@container` may query.
    #[must_use]
    pub const fn container_feature(self) -> bool {
        matches!(
            self,
            Self::Width | Self::Height | Self::AspectRatio | Self::Orientation
        )
    }

    /// Keyword features compare only with `eq`, against these keywords.
    #[must_use]
    pub const fn keywords(self) -> Option<&'static [&'static str]> {
        match self {
            Self::Orientation => Some(&["portrait", "landscape"]),
            Self::PrefersReducedMotion => Some(&["no-preference", "reduce"]),
            Self::PrefersContrast => Some(&["no-preference", "more", "less"]),
            Self::Width | Self::Height | Self::AspectRatio | Self::Resolution => None,
        }
    }
}

/// Comparison of a range condition.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Cmp {
    Eq,
    Lt,
    Le,
    Gt,
    Ge,
}

impl Cmp {
    pub const ALL: [Self; 5] = [Self::Eq, Self::Lt, Self::Le, Self::Gt, Self::Ge];

    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Eq => "eq",
            Self::Lt => "lt",
            Self::Le => "le",
            Self::Gt => "gt",
            Self::Ge => "ge",
        }
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|cmp| cmp.key() == text)
    }
}

/// The box a container condition queries: a layer, or a widget of an overlay layer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContainerRef {
    pub node: Ident,
    pub widget: Option<Ident>,
}

/// One node of a flat condition tree. `all`/`any`/`not` reference earlier entries only, so
/// the tree is acyclic by construction and needs no recursion to decode.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Condition {
    Media {
        feature: MediaFeature,
        cmp: Cmp,
        value: Leaf,
    },
    Container {
        container: ContainerRef,
        feature: MediaFeature,
        cmp: Cmp,
        value: Leaf,
    },
    All(Vec<u16>),
    Any(Vec<u16>),
    Not(u16),
}

/// One declaration.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Decl {
    pub prop: PropertyName,
    pub value: Value,
}

/// A rule in cascade order. Without `node` it targets `:root`; with `widget` it targets a
/// widget of the overlay-layout node `node`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Rule {
    pub node: Option<Ident>,
    pub widget: Option<Ident>,
    pub when: Option<u16>,
    pub decls: Vec<Decl>,
}

/// One `@keyframes` stop; `at` is the offset in Q16.16 (`0..=65536`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct KeyframeStop {
    pub at: i32,
    pub easing: Option<Value>,
    pub decls: Vec<Decl>,
}

/// One `@keyframes` block.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Keyframes {
    pub name: Ident,
    pub stops: Vec<KeyframeStop>,
}

/// `animation-iteration-count`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Iterations {
    /// Q16.16 count, `>= 0`.
    Finite(i32),
    Infinite,
}

/// `animation-direction`.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Direction {
    Normal,
    Reverse,
    Alternate,
    AlternateReverse,
}

/// `animation-fill-mode`.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum FillMode {
    None,
    Forwards,
    Backwards,
    Both,
}

/// `animation-play-state`.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum PlayState {
    Running,
    Paused,
}

macro_rules! keyed {
    ($name:ident { $($variant:ident = $key:literal),+ $(,)? }) => {
        impl $name {
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];

            #[must_use]
            pub const fn key(self) -> &'static str {
                match self { $(Self::$variant => $key),+ }
            }

            #[must_use]
            pub fn parse(text: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|value| value.key() == text)
            }
        }
    };
}

keyed!(Direction {
    Normal = "normal",
    Reverse = "reverse",
    Alternate = "alternate",
    AlternateReverse = "alternate-reverse",
});
keyed!(FillMode {
    None = "none",
    Forwards = "forwards",
    Backwards = "backwards",
    Both = "both",
});
keyed!(PlayState {
    Running = "running",
    Paused = "paused",
});

/// A resolved animation (all longhands filled in by the compiler).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Animation {
    pub keyframes: u16,
    pub duration_ms: i32,
    pub delay_ms: i32,
    pub iterations: Iterations,
    pub direction: Direction,
    pub fill_mode: FillMode,
    pub play_state: PlayState,
    pub easing: Value,
}

/// A resolved transition of one animatable property.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Transition {
    pub prop: PropertyName,
    pub duration_ms: i32,
    pub delay_ms: i32,
    pub easing: Value,
}

/// Animated property bindings: the distinct properties of each animation's keyframes
/// (counted once per animation that uses them), plus one per transition. At most
/// [`crate::limits::MAX_ANIMATED_BINDINGS`] in a valid scene.
#[must_use]
pub fn animated_bindings(
    keyframes: &[Keyframes],
    animations: &[Animation],
    transitions: usize,
) -> usize {
    let per_animation: usize = animations
        .iter()
        .filter_map(|animation| keyframes.get(usize::from(animation.keyframes)))
        .map(|block| {
            let mut names: Vec<&str> = block
                .stops
                .iter()
                .flat_map(|stop| stop.decls.iter().map(|decl| decl.prop.as_str()))
                .collect();
            names.sort_unstable();
            names.dedup();
            names.len()
        })
        .sum();
    per_animation.saturating_add(transitions)
}

/// The six style tables.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct StyleTables {
    pub properties: Vec<PropertyDecl>,
    pub conditions: Vec<Condition>,
    pub rules: Vec<Rule>,
    pub keyframes: Vec<Keyframes>,
    pub animations: Vec<Animation>,
    pub transitions: Vec<Transition>,
}

impl StyleTables {
    /// Animated property bindings (see [`animated_bindings`]).
    #[must_use]
    pub fn animated_bindings(&self) -> usize {
        animated_bindings(&self.keyframes, &self.animations, self.transitions.len())
    }

    /// Looks up a declared custom property.
    #[must_use]
    pub fn property(&self, name: &str) -> Option<&PropertyDecl> {
        self.properties
            .iter()
            .find(|decl| decl.name.as_str() == name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn keyword_and_property_tables_are_closed_and_consistent() {
        let keywords: BTreeSet<_> = KEYWORDS.iter().collect();
        assert_eq!(keywords.len(), KEYWORDS.len(), "keywords are unique");
        let mut sorted = KEYWORDS.to_vec();
        sorted.sort_unstable();
        assert_eq!(sorted, KEYWORDS, "keywords are sorted");
        let mut names = BTreeSet::new();
        for spec in PROPERTIES {
            assert!(names.insert(spec.name), "{} is unique", spec.name);
            for keyword in spec.keywords {
                assert!(Keyword::parse(keyword).is_some(), "{keyword}");
            }
            if spec.applies == Applies::Widgets {
                assert!(!spec.name.starts_with("--"));
            }
        }
        for keyword in EASING_KEYWORDS.iter().chain(STEP_POSITIONS) {
            assert!(Keyword::parse(keyword).is_some(), "{keyword}");
        }
        for feature in MediaFeature::ALL {
            for keyword in feature.keywords().unwrap_or_default() {
                assert!(Keyword::parse(keyword).is_some(), "{keyword}");
            }
        }
        assert!(
            property_spec("object-fit")
                .unwrap()
                .keywords
                .iter()
                .all(|k| *k != "fill")
        );
        for unit in Unit::ALL {
            assert_eq!(Unit::parse(unit.key()), Some(unit));
        }
        for op in ExprOp::ALL {
            assert_eq!(ExprOp::parse(op.key()), Some(op));
        }
        for function in StyleFn::ALL {
            assert_eq!(StyleFn::parse(function.key()), Some(function));
        }
    }

    #[test]
    fn mon_004_length_and_fit_keys_are_reused_verbatim() {
        for key in ["px", "dp", "vw", "vh", "vmin", "vmax", "rem", "cells", "%"] {
            assert!(Unit::parse(key).is_some(), "{key}");
        }
        let fits = property_spec("object-fit").unwrap().keywords;
        for key in ["contain", "cover", "none", "scale-down"] {
            assert!(fits.contains(&key), "{key}");
        }
    }
}
