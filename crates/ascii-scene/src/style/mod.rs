//! Style evaluation on the responsive layout layer (SDK-003).
//!
//! A [`StyleEngine`] evaluates compiled [`StyleTables`] (scene 1.4) over a [`StyleTree`] of
//! layers and overlay widgets. Evaluation happens only in [`StyleEngine::relayout`], which the
//! host calls on every re-layout (resize, DPI change, rotation, hotplug, motion or contrast
//! setting change) and after a parameter change; a relayout with an unchanged environment and
//! unchanged parameters does no work. There is no per-frame entry point.
//!
//! Cascade order: SDK defaults (the initial values below), then the table's rules in order
//! (the compiler emits them by specificity and source order), then user parameter overrides,
//! which reach values through `--param-*` leaves. Inherited properties and inheriting custom
//! properties flow from `:root` through groups, layers and overlay widgets.
//!
//! Units resolve to Q16.16 physical pixels through [`ViewportMetrics`] with round-half-even:
//! `px` as is, `dp` times the DPI scale, `vw`/`vh`/`vmin`/`vmax` as viewport percentages,
//! `rem` and `lh` one cell height, `ch` one cell width, `em` the parent's font size, `%` of the
//! containing box on the property's axis, and the container units of the nearest ancestor
//! layer box. Expressions evaluate with [`ascii_program::style_math`], the arithmetic of
//! compile-time folding. Layer boxes then snap to cells: positions round half to even, sizes
//! floor with a minimum of one cell for a positive size.

mod gradient;

use std::collections::BTreeMap;
use std::fmt;

use ascii_program::color::Rgba8;
use ascii_program::fixed::{self, ONE};
use ascii_program::style::{
    Cmp, Condition, ExprToken, Leaf, MediaFeature, PropertyName, StyleFn, StyleTables, Syntax,
    Term, Unit, Value,
};
use ascii_program::style_math::{self, Scalar, Token};
use ascii_program::{CustomName, Ident, ParamDecl, ParamKind};

pub use gradient::{Gradient, GradientShape, StopPosition};

use crate::viewport::{
    Anchor, AnchorPosition, Axis, ContrastPreference, FitPolicy, MediaPreferences, Orientation,
    RangeCmp, RectPx, ViewportMetrics, ViewportUnit,
};

/// Largest style tree (matches the compiler's element cap).
pub const MAX_STYLE_ELEMENTS: usize = 1_024;
/// Longest expression after `var()` substitution of percentage-bearing custom properties.
pub const MAX_SUBSTITUTED_TOKENS: usize = 256;

/// The default glyph ramp (`--glyph-ramp`), darkest to brightest.
pub const DEFAULT_GLYPH_RAMP: &str = " .:-=+*#%@";

/// One layer or overlay widget of a [`StyleTree`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StyleElement {
    pub id: Ident,
    /// The parent layer (for layers) or the parent widget or overlay (for widgets).
    pub parent: Option<usize>,
    pub widget: bool,
    /// For widgets: the overlay layer that holds them.
    pub overlay: Option<usize>,
}

/// The layer tree that style rules address: layers by id, widgets by overlay and id.
/// Parents are added before their children.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct StyleTree {
    elements: Vec<StyleElement>,
}

impl StyleTree {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a layer under `parent` (a layer) or at the top level.
    ///
    /// # Errors
    ///
    /// [`StyleError::TooManyElements`], [`StyleError::DuplicateId`] (layer ids are unique) and
    /// [`StyleError::InvalidParent`].
    pub fn add_layer(&mut self, id: Ident, parent: Option<usize>) -> Result<usize, StyleError> {
        if self.elements.len() >= MAX_STYLE_ELEMENTS {
            return Err(StyleError::TooManyElements);
        }
        if let Some(parent) = parent
            && self.elements.get(parent).is_none_or(|p| p.widget)
        {
            return Err(StyleError::InvalidParent);
        }
        if self.find_layer(&id).is_some() {
            return Err(StyleError::DuplicateId(id));
        }
        self.elements.push(StyleElement {
            id,
            parent,
            widget: false,
            overlay: None,
        });
        Ok(self.elements.len() - 1)
    }

    /// Adds a widget to `overlay`, inside `parent_widget` or at the overlay's top level.
    ///
    /// # Errors
    ///
    /// As [`Self::add_layer`]; widget ids are unique per overlay.
    pub fn add_widget(
        &mut self,
        overlay: usize,
        id: Ident,
        parent_widget: Option<usize>,
    ) -> Result<usize, StyleError> {
        if self.elements.len() >= MAX_STYLE_ELEMENTS {
            return Err(StyleError::TooManyElements);
        }
        if self.elements.get(overlay).is_none_or(|o| o.widget) {
            return Err(StyleError::InvalidParent);
        }
        if let Some(parent) = parent_widget
            && self
                .elements
                .get(parent)
                .is_none_or(|p| !p.widget || p.overlay != Some(overlay))
        {
            return Err(StyleError::InvalidParent);
        }
        if self.find_widget(overlay, &id).is_some() {
            return Err(StyleError::DuplicateId(id));
        }
        self.elements.push(StyleElement {
            id,
            parent: Some(parent_widget.unwrap_or(overlay)),
            widget: true,
            overlay: Some(overlay),
        });
        Ok(self.elements.len() - 1)
    }

    #[must_use]
    pub fn elements(&self) -> &[StyleElement] {
        &self.elements
    }

    #[must_use]
    pub fn find_layer(&self, id: &Ident) -> Option<usize> {
        self.elements.iter().position(|e| !e.widget && e.id == *id)
    }

    #[must_use]
    pub fn find_widget(&self, overlay: usize, id: &Ident) -> Option<usize> {
        self.elements
            .iter()
            .position(|e| e.widget && e.overlay == Some(overlay) && e.id == *id)
    }

    /// Strict ancestors of `element`, nearest first.
    pub fn ancestors(&self, element: usize) -> impl Iterator<Item = usize> + '_ {
        std::iter::successors(self.elements.get(element).and_then(|e| e.parent), |p| {
            self.elements.get(*p).and_then(|e| e.parent)
        })
    }

    /// The nearest strict ancestor layer (the container of `cq*` units and unnamed
    /// `@container` queries).
    #[must_use]
    pub fn container_of(&self, element: usize) -> Option<usize> {
        self.ancestors(element).find(|a| !self.elements[*a].widget)
    }
}

/// Why style tables cannot be evaluated on a tree, or a parameter cannot be set.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StyleError {
    TooManyElements,
    DuplicateId(Ident),
    InvalidParent,
    /// A rule names a layer or widget the tree does not have.
    UnknownTarget {
        rule: usize,
    },
    /// A container condition of a rule does not name a strict ancestor layer of its target.
    ContainerNotAncestor {
        rule: usize,
        condition: usize,
    },
    /// Custom properties reference each other in a cycle.
    VarCycle(CustomName),
    UnknownParam(Ident),
    ParamType(Ident),
    ParamOutOfRange(Ident),
}

impl fmt::Display for StyleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooManyElements => write!(f, "style tree exceeds {MAX_STYLE_ELEMENTS} elements"),
            Self::DuplicateId(id) => write!(f, "duplicate style element id `{id}`"),
            Self::InvalidParent => f.write_str("invalid style element parent"),
            Self::UnknownTarget { rule } => write!(f, "style rule {rule} names no element"),
            Self::ContainerNotAncestor { rule, condition } => write!(
                f,
                "condition {condition} of rule {rule} queries a container that is not an ancestor layer"
            ),
            Self::VarCycle(name) => write!(f, "custom property `{name}` is part of a var() cycle"),
            Self::UnknownParam(id) => write!(f, "unknown parameter `{id}`"),
            Self::ParamType(id) => write!(f, "wrong value type for parameter `{id}`"),
            Self::ParamOutOfRange(id) => write!(f, "value of parameter `{id}` is out of range"),
        }
    }
}

impl std::error::Error for StyleError {}

/// A user override of an author parameter.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ParamValue {
    /// Q16.16.
    Number(i32),
    Int(i32),
    Bool(bool),
    Color(Rgba8),
    Choice(Ident),
}

/// What a re-layout sees.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct StyleEnv {
    pub metrics: ViewportMetrics,
    pub preferences: MediaPreferences,
}

/// Work counters, for tests and diagnostics.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct StyleStats {
    /// Calls to [`StyleEngine::relayout`].
    pub relayouts: u64,
    /// Relayouts that recomputed styles.
    pub recomputes: u64,
    /// Rule applications (a rule whose condition held, applied to its target).
    pub rule_applications: u64,
    /// Condition nodes evaluated.
    pub condition_evaluations: u64,
}

/// A layer box in whole cells (origin at the grid's top-left; may extend past the grid).
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct CellBox {
    pub x: i64,
    pub y: i64,
    pub width: i64,
    pub height: i64,
}

/// One `object-position` coordinate.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum AnchorTerm {
    /// Q16.16 fraction of the free space (`start` 0, `center` 0.5, `end` 1, `p%` p/100).
    Fraction(i32),
    /// Q16.16 physical pixels from the start edge.
    OffsetPx(i32),
}

/// A computed property value.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Computed {
    Color(Rgba8),
    /// Q16.16 physical pixels.
    Px(i32),
    /// Q16.16.
    Num(i32),
    Int(i32),
    /// Q16.16 degrees.
    Deg(i32),
    Ms(i32),
    Keyword(&'static str),
    Glyphs(Vec<char>),
    List(Vec<Computed>),
    Gradient(Gradient),
}

/// The computed value of a custom property.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CustomValue {
    Scalar(Scalar),
    Glyphs(Vec<char>),
    /// A length-percentage whose `%` resolves where it is used: a postfix expression with every
    /// `var()` and parameter substituted.
    Deferred(Vec<ExprToken>),
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct CustomSlot {
    value: CustomValue,
    /// Set by a rule on this element or an ancestor (unset slots use `var()` fallbacks).
    set: bool,
}

/// The computed style of `:root`, a layer or a widget.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ComputedStyle {
    values: BTreeMap<&'static str, Computed>,
    customs: BTreeMap<CustomName, CustomSlot>,
    box_cells: CellBox,
    rendered: bool,
}

impl ComputedStyle {
    /// The computed value of a supported property.
    #[must_use]
    pub fn value(&self, property: &str) -> Option<&Computed> {
        self.values.get(property)
    }

    #[must_use]
    pub fn keyword(&self, property: &str) -> Option<&'static str> {
        match self.values.get(property) {
            Some(Computed::Keyword(keyword)) => Some(keyword),
            _ => None,
        }
    }

    /// A length property in Q16.16 physical pixels (`None` for `auto` and keywords).
    #[must_use]
    pub fn length_px(&self, property: &str) -> Option<i32> {
        match self.values.get(property) {
            Some(Computed::Px(px)) => Some(*px),
            _ => None,
        }
    }

    fn color_of(&self, property: &str) -> Rgba8 {
        match self.values.get(property) {
            Some(Computed::Color(rgba)) => *rgba,
            _ => [0, 0, 0, 0],
        }
    }

    #[must_use]
    pub fn color(&self) -> Rgba8 {
        self.color_of("color")
    }

    #[must_use]
    pub fn background_color(&self) -> Rgba8 {
        self.color_of("background-color")
    }

    #[must_use]
    pub fn background_image(&self) -> Option<&Gradient> {
        match self.values.get("background-image") {
            Some(Computed::Gradient(gradient)) => Some(gradient),
            _ => None,
        }
    }

    /// Q16.16 in `0..=1`.
    #[must_use]
    pub fn opacity(&self) -> i32 {
        match self.values.get("opacity") {
            Some(Computed::Num(value)) => (*value).clamp(0, ONE),
            _ => ONE,
        }
    }

    /// `None` for `auto`.
    #[must_use]
    pub fn z_index(&self) -> Option<i32> {
        match self.values.get("z-index") {
            Some(Computed::Int(value)) => Some(*value),
            _ => None,
        }
    }

    /// Whether this element and all its ancestors have a `display` other than `none`.
    #[must_use]
    pub const fn rendered(&self) -> bool {
        self.rendered
    }

    /// `visibility: visible`.
    #[must_use]
    pub fn visible(&self) -> bool {
        self.keyword("visibility") != Some("hidden")
    }

    /// Font size in Q16.16 physical pixels (initially one cell height).
    #[must_use]
    pub fn font_size_px(&self) -> i32 {
        self.length_px("font-size").unwrap_or(0)
    }

    #[must_use]
    pub fn glyph_ramp(&self) -> &[char] {
        match self.values.get("--glyph-ramp") {
            Some(Computed::Glyphs(glyphs)) => glyphs,
            _ => &[],
        }
    }

    /// Q16.16.
    #[must_use]
    pub fn intensity_gamma(&self) -> i32 {
        match self.values.get("--intensity-gamma") {
            Some(Computed::Num(value)) => *value,
            _ => ONE,
        }
    }

    /// The computed value of a custom property.
    #[must_use]
    pub fn custom(&self, name: &str) -> Option<&CustomValue> {
        CustomName::new(name)
            .and_then(|name| self.customs.get(&name))
            .map(|slot| &slot.value)
    }

    /// The layer box in cells (for widgets and `:root`: the containing box).
    #[must_use]
    pub const fn box_cells(&self) -> CellBox {
        self.box_cells
    }

    /// The layer box in physical pixels.
    #[must_use]
    pub fn box_px(&self, metrics: ViewportMetrics) -> RectPx {
        let q = |v: i32| f64::from(v) / f64::from(ONE);
        RectPx {
            x: q(metrics.cells_to_px_q16(self.box_cells.x, Axis::X)),
            y: q(metrics.cells_to_px_q16(self.box_cells.y, Axis::Y)),
            width: q(metrics.cells_to_px_q16(self.box_cells.width, Axis::X)),
            height: q(metrics.cells_to_px_q16(self.box_cells.height, Axis::Y)),
        }
    }

    /// The MON-004 fit policy from `object-fit` and `overflow`.
    #[must_use]
    pub fn fit(&self) -> FitPolicy {
        match (self.keyword("object-fit"), self.keyword("overflow")) {
            (Some("cover"), _) => FitPolicy::Cover,
            (Some("none"), _) => FitPolicy::None,
            (Some("scale-down"), _) => FitPolicy::ScaleDown,
            (_, Some("hidden")) => FitPolicy::Contain,
            _ => FitPolicy::FillSubjectCentred,
        }
    }

    /// `object-position` as `[x, y]`.
    #[must_use]
    pub fn object_position(&self) -> [AnchorTerm; 2] {
        let term = |value: Option<&Computed>| match value {
            Some(Computed::Keyword("start")) => AnchorTerm::Fraction(0),
            Some(Computed::Keyword("end")) => AnchorTerm::Fraction(ONE),
            Some(Computed::Num(fraction)) => AnchorTerm::Fraction(*fraction),
            Some(Computed::Px(px)) => AnchorTerm::OffsetPx(*px),
            _ => AnchorTerm::Fraction(ONE / 2),
        };
        match self.values.get("object-position") {
            Some(Computed::List(items)) => [term(items.first()), term(items.get(1))],
            _ => [AnchorTerm::Fraction(ONE / 2); 2],
        }
    }

    /// The MON-004 anchor for a subject with `free` pixels of free space per axis.
    #[must_use]
    pub fn anchor(&self, free: (f64, f64)) -> Anchor {
        let convert = |term: AnchorTerm, free: f64| match term {
            AnchorTerm::Fraction(0) => AnchorPosition::Start,
            AnchorTerm::Fraction(ONE) => AnchorPosition::End,
            AnchorTerm::Fraction(v) if v == ONE / 2 => AnchorPosition::Center,
            AnchorTerm::Fraction(v) => {
                AnchorPosition::Percent(f64::from(v) * 100.0 / f64::from(ONE))
            }
            AnchorTerm::OffsetPx(px) => {
                if free.abs() < f64::EPSILON {
                    AnchorPosition::Start
                } else {
                    AnchorPosition::Percent(f64::from(px) / f64::from(ONE) / free * 100.0)
                }
            }
        };
        let [x, y] = self.object_position();
        Anchor {
            x: convert(x, free.0),
            y: convert(y, free.1),
        }
    }
}

/// The SDK default (initial) values: the first level of the cascade.
fn initial_values(metrics: ViewportMetrics) -> BTreeMap<&'static str, Computed> {
    use Computed::{Color, Glyphs, Keyword, List, Num, Px};
    let px0 = || Px(0);
    BTreeMap::from([
        ("color", Color([255, 255, 255, 255])),
        ("background-color", Color([0, 0, 0, 0])),
        ("background-image", Keyword("none")),
        ("opacity", Num(ONE)),
        ("mix-blend-mode", Keyword("normal")),
        ("z-index", Keyword("auto")),
        ("display", Keyword("normal")),
        ("visibility", Keyword("visible")),
        ("top", Keyword("auto")),
        ("right", Keyword("auto")),
        ("bottom", Keyword("auto")),
        ("left", Keyword("auto")),
        ("width", Keyword("auto")),
        ("height", Keyword("auto")),
        ("object-fit", Keyword("contain")),
        (
            "object-position",
            List(vec![Keyword("center"), Keyword("center")]),
        ),
        ("overflow", Keyword("visible")),
        ("flex-direction", Keyword("row")),
        ("flex-wrap", Keyword("nowrap")),
        ("justify-content", Keyword("normal")),
        ("align-items", Keyword("normal")),
        ("gap", List(vec![px0(), px0()])),
        ("row-gap", px0()),
        ("column-gap", px0()),
        ("flex-grow", Num(0)),
        ("flex-shrink", Num(ONE)),
        ("flex-basis", Keyword("auto")),
        ("padding", List(vec![px0(), px0(), px0(), px0()])),
        ("margin", List(vec![px0(), px0(), px0(), px0()])),
        (
            "font-size",
            Px(metrics.resolve_q16(ONE, ViewportUnit::CellHeight)),
        ),
        ("text-align", Keyword("start")),
        ("letter-spacing", Keyword("normal")),
        ("white-space", Keyword("normal")),
        ("--glyph-ramp", Glyphs(DEFAULT_GLYPH_RAMP.chars().collect())),
        ("--glyph-set", Keyword("ascii")),
        ("--glyph-source", Keyword("intensity")),
        ("--intensity-gamma", Num(ONE)),
    ])
}

/// Inherited supported properties.
fn inherited(property: &str) -> bool {
    ascii_program::style::property_spec(property).is_some_and(|spec| spec.inherited)
}

/// What `%` of a property refers to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Basis {
    Width,
    Height,
    FontSize,
}

fn basis_of(property: &str) -> Basis {
    match property {
        "top" | "bottom" | "height" | "row-gap" => Basis::Height,
        "font-size" | "letter-spacing" => Basis::FontSize,
        _ => Basis::Width,
    }
}

/// Per-element resolution context.
#[derive(Clone, Copy)]
struct Cx<'a> {
    metrics: ViewportMetrics,
    containing: CellBox,
    container: CellBox,
    parent_font: i32,
    font: i32,
    current_color: Rgba8,
    customs: &'a BTreeMap<CustomName, CustomSlot>,
    params: &'a [(Ident, ParamValue)],
}

enum Resolved {
    Scalar(Scalar),
    Keyword(&'static str),
    Glyphs(Vec<char>),
}

impl Cx<'_> {
    fn percent(&self, value: i32, basis: Basis) -> i32 {
        match basis {
            Basis::Width => {
                self.metrics
                    .percent_of_cells_q16(value, self.containing.width, Axis::X)
            }
            Basis::Height => {
                self.metrics
                    .percent_of_cells_q16(value, self.containing.height, Axis::Y)
            }
            Basis::FontSize => fixed::div(fixed::mul(value, self.parent_font), 100 * ONE),
        }
    }

    fn container_percent(&self, value: i32, unit: Unit) -> i32 {
        let (m, c) = (self.metrics, self.container);
        let w = m.percent_of_cells_q16(value, c.width, Axis::X);
        let h = m.percent_of_cells_q16(value, c.height, Axis::Y);
        match unit {
            Unit::Cqw => w,
            Unit::Cqh => h,
            Unit::Cqmin => w.min(h),
            _ => w.max(h),
        }
    }

    fn length(&self, value: i32, unit: Unit, basis: Basis) -> i32 {
        let m = self.metrics;
        match unit {
            Unit::Px => value,
            Unit::Dp => m.resolve_q16(value, ViewportUnit::Dp),
            Unit::Vw => m.resolve_q16(value, ViewportUnit::Vw),
            Unit::Vh => m.resolve_q16(value, ViewportUnit::Vh),
            Unit::Vmin => m.resolve_q16(value, ViewportUnit::Vmin),
            Unit::Vmax => m.resolve_q16(value, ViewportUnit::Vmax),
            Unit::Rem | Unit::Lh => m.resolve_q16(value, ViewportUnit::CellHeight),
            Unit::Ch => m.resolve_q16(value, ViewportUnit::CellWidth),
            Unit::Cells => m.resolve_q16(
                value,
                if basis == Basis::Width {
                    ViewportUnit::CellWidth
                } else {
                    ViewportUnit::CellHeight
                },
            ),
            Unit::Em => fixed::mul(
                value,
                if basis == Basis::FontSize {
                    self.parent_font
                } else {
                    self.font
                },
            ),
            Unit::Percent => self.percent(value, basis),
            Unit::Cqw | Unit::Cqh | Unit::Cqmin | Unit::Cqmax => {
                self.container_percent(value, unit)
            }
        }
    }

    fn param(&self, id: &Ident) -> Option<Scalar> {
        match self.params.iter().find(|(p, _)| p == id).map(|(_, v)| v)? {
            ParamValue::Number(v) => Some(Scalar::Num(*v)),
            ParamValue::Int(v) => Some(Scalar::Int(*v)),
            ParamValue::Color(rgba) => Some(Scalar::Color(*rgba)),
            ParamValue::Bool(_) | ParamValue::Choice(_) => None,
        }
    }

    fn leaf(&self, leaf: &Leaf, basis: Basis) -> Option<Resolved> {
        Some(match leaf {
            Leaf::Num(v) => Resolved::Scalar(Scalar::Num(*v)),
            Leaf::Int(v) => Resolved::Scalar(Scalar::Int(*v)),
            Leaf::Len { value, unit } => {
                Resolved::Scalar(Scalar::Px(self.length(*value, *unit, basis)))
            }
            Leaf::Angle(v) => Resolved::Scalar(Scalar::Deg(*v)),
            Leaf::Ms(v) => Resolved::Scalar(Scalar::Ms(*v)),
            Leaf::Color(rgba) => Resolved::Scalar(Scalar::Color(*rgba)),
            Leaf::Fr(_) => return None,
            Leaf::Kw(keyword) if keyword.as_str() == "currentcolor" => {
                Resolved::Scalar(Scalar::Color(self.current_color))
            }
            Leaf::Kw(keyword) => Resolved::Keyword(keyword.as_str()),
            Leaf::Param(id) => Resolved::Scalar(self.param(id)?),
            Leaf::Var { name, fallback } => {
                let slot = self.customs.get(name)?;
                if !slot.set
                    && let Some(fallback) = fallback
                {
                    return self.leaf(fallback, basis);
                }
                match &slot.value {
                    CustomValue::Scalar(scalar) => Resolved::Scalar(*scalar),
                    CustomValue::Glyphs(glyphs) => Resolved::Glyphs(glyphs.clone()),
                    CustomValue::Deferred(tokens) => Resolved::Scalar(self.tokens(tokens, basis)?),
                }
            }
        })
    }

    fn tokens(&self, tokens: &[ExprToken], basis: Basis) -> Option<Scalar> {
        let mut resolved = Vec::with_capacity(tokens.len());
        for token in tokens {
            resolved.push(match token {
                ExprToken::Op(op) => Token::Op(*op),
                ExprToken::Leaf(leaf) => match self.leaf(leaf, basis)? {
                    Resolved::Scalar(scalar) => Token::Value(scalar),
                    _ => return None,
                },
            });
        }
        style_math::evaluate(resolved, MAX_SUBSTITUTED_TOKENS)
    }

    fn term(&self, term: &Term, basis: Basis) -> Option<Resolved> {
        match term {
            Term::Leaf(leaf) => self.leaf(leaf, basis),
            Term::Expr(tokens) => self.tokens(tokens, basis).map(Resolved::Scalar),
        }
    }

    /// Substitutes `var()` and parameter leaves of a percentage-bearing custom value.
    fn substitute(&self, term: &Term, out: &mut Vec<ExprToken>) -> Option<()> {
        let tokens: Vec<ExprToken> = match term {
            Term::Leaf(leaf) => vec![ExprToken::Leaf(leaf.clone())],
            Term::Expr(tokens) => tokens.clone(),
        };
        for token in tokens {
            match token {
                ExprToken::Leaf(Leaf::Var { name, fallback }) => {
                    let slot = self.customs.get(&name)?;
                    if !slot.set
                        && let Some(fallback) = fallback
                    {
                        self.substitute(&Term::Leaf(*fallback), out)?;
                        continue;
                    }
                    match &slot.value {
                        CustomValue::Scalar(scalar) => {
                            out.push(ExprToken::Leaf(scalar_leaf(*scalar)))
                        }
                        CustomValue::Deferred(inner) => out.extend(inner.iter().cloned()),
                        CustomValue::Glyphs(_) => return None,
                    }
                }
                ExprToken::Leaf(Leaf::Param(id)) => {
                    out.push(ExprToken::Leaf(scalar_leaf(self.param(&id)?)))
                }
                other => out.push(other),
            }
            if out.len() > MAX_SUBSTITUTED_TOKENS {
                return None;
            }
        }
        Some(())
    }
}

fn scalar_leaf(scalar: Scalar) -> Leaf {
    match scalar {
        Scalar::Num(v) => Leaf::Num(v),
        Scalar::Int(v) => Leaf::Int(v),
        Scalar::Px(v) => Leaf::Len {
            value: v,
            unit: Unit::Px,
        },
        Scalar::Deg(v) => Leaf::Angle(v),
        Scalar::Ms(v) => Leaf::Ms(v),
        Scalar::Color(rgba) => Leaf::Color(rgba),
    }
}

fn uses_percent(term: &Term, customs: &BTreeMap<CustomName, CustomSlot>) -> bool {
    let leaf_uses = |leaf: &Leaf| match leaf {
        Leaf::Len {
            unit: Unit::Percent,
            ..
        } => true,
        Leaf::Var { name, fallback } => {
            customs
                .get(name)
                .is_some_and(|slot| matches!(slot.value, CustomValue::Deferred(_)))
                || fallback.as_deref().is_some_and(|f| {
                    matches!(
                        f,
                        Leaf::Len {
                            unit: Unit::Percent,
                            ..
                        }
                    )
                })
        }
        _ => false,
    };
    match term {
        Term::Leaf(leaf) => leaf_uses(leaf),
        Term::Expr(tokens) => tokens.iter().any(|token| match token {
            ExprToken::Leaf(leaf) => leaf_uses(leaf),
            ExprToken::Op(_) => false,
        }),
    }
}

fn computed_of(resolved: Resolved) -> Computed {
    match resolved {
        Resolved::Scalar(Scalar::Num(v)) => Computed::Num(v),
        Resolved::Scalar(Scalar::Int(v)) => Computed::Int(v),
        Resolved::Scalar(Scalar::Px(v)) => Computed::Px(v),
        Resolved::Scalar(Scalar::Deg(v)) => Computed::Deg(v),
        Resolved::Scalar(Scalar::Ms(v)) => Computed::Ms(v),
        Resolved::Scalar(Scalar::Color(rgba)) => Computed::Color(rgba),
        Resolved::Keyword(keyword) => Computed::Keyword(keyword),
        Resolved::Glyphs(glyphs) => Computed::Glyphs(glyphs),
    }
}

/// Which element a rule styles.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Target {
    Root,
    Element(usize),
}

/// Evaluates compiled style tables over a style tree at re-layout.
#[derive(Clone, Debug)]
pub struct StyleEngine {
    tables: StyleTables,
    tree: StyleTree,
    params: Vec<ParamDecl>,
    values: Vec<(Ident, ParamValue)>,
    /// Rule indices per target: index 0 is `:root`, `i + 1` is element `i`.
    by_target: Vec<Vec<usize>>,
    /// Custom property indices in dependency order.
    custom_order: Vec<usize>,
    generation: u64,
    last: Option<(StyleEnv, u64)>,
    root: ComputedStyle,
    computed: Vec<ComputedStyle>,
    active: Vec<bool>,
    stats: StyleStats,
}

fn condition_nodes(conditions: &[Condition], index: usize, out: &mut Vec<(usize, Ident)>) {
    match conditions.get(index) {
        Some(Condition::Container { container, .. }) => out.push((index, container.node.clone())),
        Some(Condition::All(children) | Condition::Any(children)) => {
            for child in children {
                condition_nodes(conditions, usize::from(*child), out);
            }
        }
        Some(Condition::Not(child)) => condition_nodes(conditions, usize::from(*child), out),
        _ => {}
    }
}

fn leaf_vars(leaf: &Leaf, out: &mut Vec<CustomName>) {
    if let Leaf::Var { name, .. } = leaf {
        out.push(name.clone());
    }
}

fn value_vars(value: &Value, out: &mut Vec<CustomName>) {
    let term_vars = |term: &Term, out: &mut Vec<CustomName>| match term {
        Term::Leaf(leaf) => leaf_vars(leaf, out),
        Term::Expr(tokens) => {
            for token in tokens {
                if let ExprToken::Leaf(leaf) = token {
                    leaf_vars(leaf, out);
                }
            }
        }
    };
    match value {
        Value::Term(term) => term_vars(term, out),
        Value::List(terms) => terms.iter().for_each(|t| term_vars(t, out)),
        Value::Call(call) => call.args.iter().for_each(|t| term_vars(t, out)),
        Value::Calls(calls) => calls
            .iter()
            .flat_map(|c| &c.args)
            .for_each(|t| term_vars(t, out)),
        _ => {}
    }
}

impl StyleEngine {
    /// Binds `tables` to `tree` with the author parameters `params` at their defaults.
    ///
    /// # Errors
    ///
    /// [`StyleError::UnknownTarget`] for a rule naming a missing element,
    /// [`StyleError::ContainerNotAncestor`] for a container query whose container is not a
    /// strict ancestor layer of the rule's target, and [`StyleError::VarCycle`].
    pub fn new(
        tables: StyleTables,
        params: &[ParamDecl],
        tree: StyleTree,
    ) -> Result<Self, StyleError> {
        let mut by_target = vec![Vec::new(); tree.elements.len() + 1];
        for (index, rule) in tables.rules.iter().enumerate() {
            let target = match (&rule.node, &rule.widget) {
                (None, _) => Target::Root,
                (Some(node), None) => Target::Element(
                    tree.find_layer(node)
                        .ok_or(StyleError::UnknownTarget { rule: index })?,
                ),
                (Some(node), Some(widget)) => {
                    let overlay = tree
                        .find_layer(node)
                        .ok_or(StyleError::UnknownTarget { rule: index })?;
                    Target::Element(
                        tree.find_widget(overlay, widget)
                            .ok_or(StyleError::UnknownTarget { rule: index })?,
                    )
                }
            };
            if let Some(when) = rule.when {
                let mut nodes = Vec::new();
                condition_nodes(&tables.conditions, usize::from(when), &mut nodes);
                for (condition, node) in nodes {
                    let ok = match target {
                        Target::Root => false,
                        Target::Element(element) => tree
                            .ancestors(element)
                            .any(|a| !tree.elements[a].widget && tree.elements[a].id == node),
                    };
                    if !ok {
                        return Err(StyleError::ContainerNotAncestor {
                            rule: index,
                            condition,
                        });
                    }
                }
            }
            let slot = match target {
                Target::Root => 0,
                Target::Element(element) => element + 1,
            };
            by_target[slot].push(index);
        }
        // Custom property dependency order (Kahn), over every declaration and initial value.
        let names: Vec<CustomName> = tables.properties.iter().map(|p| p.name.clone()).collect();
        let index_of = |name: &CustomName| names.iter().position(|n| n == name);
        let mut deps: Vec<Vec<usize>> = vec![Vec::new(); names.len()];
        for rule in &tables.rules {
            for decl in &rule.decls {
                if let PropertyName::Custom(name) = &decl.prop
                    && let Some(at) = index_of(name)
                {
                    let mut refs = Vec::new();
                    value_vars(&decl.value, &mut refs);
                    deps[at].extend(refs.iter().filter_map(|r| index_of(r)));
                }
            }
        }
        let mut order = Vec::with_capacity(names.len());
        let mut done = vec![false; names.len()];
        while order.len() < names.len() {
            let ready = (0..names.len())
                .find(|i| !done[*i] && deps[*i].iter().all(|d| done[*d] && *d != *i));
            match ready {
                Some(i) => {
                    done[i] = true;
                    order.push(i);
                }
                None => {
                    let stuck = (0..names.len()).find(|i| !done[*i]).unwrap_or(0);
                    return Err(StyleError::VarCycle(names[stuck].clone()));
                }
            }
        }
        let values = params
            .iter()
            .map(|decl| {
                (
                    decl.id.clone(),
                    match &decl.kind {
                        ParamKind::Number { default, .. } => ParamValue::Number(*default),
                        ParamKind::Int { default, .. } => ParamValue::Int(*default),
                        ParamKind::Bool { default } => ParamValue::Bool(*default),
                        ParamKind::Color { default } => ParamValue::Color(*default),
                        ParamKind::Choice { default, .. } => ParamValue::Choice(default.clone()),
                    },
                )
            })
            .collect();
        let count = tree.elements.len();
        let rules = tables.rules.len();
        let empty = ComputedStyle {
            values: BTreeMap::new(),
            customs: BTreeMap::new(),
            box_cells: CellBox::default(),
            rendered: true,
        };
        Ok(Self {
            tables,
            tree,
            params: params.to_vec(),
            values,
            by_target,
            custom_order: order,
            generation: 0,
            last: None,
            root: empty.clone(),
            computed: vec![empty; count],
            active: vec![false; rules],
            stats: StyleStats::default(),
        })
    }

    /// Sets a user parameter override; the next relayout recomputes.
    ///
    /// # Errors
    ///
    /// Unknown parameters, values of the wrong type and values outside the declared bounds or
    /// options.
    pub fn set_param(&mut self, id: &Ident, value: ParamValue) -> Result<(), StyleError> {
        let decl = self
            .params
            .iter()
            .find(|decl| decl.id == *id)
            .ok_or_else(|| StyleError::UnknownParam(id.clone()))?;
        let in_range = match (&decl.kind, &value) {
            (ParamKind::Number { min, max, .. }, ParamValue::Number(v))
            | (ParamKind::Int { min, max, .. }, ParamValue::Int(v)) => (*min..=*max).contains(v),
            (ParamKind::Bool { .. }, ParamValue::Bool(_))
            | (ParamKind::Color { .. }, ParamValue::Color(_)) => true,
            (ParamKind::Choice { options, .. }, ParamValue::Choice(choice)) => {
                options.contains(choice)
            }
            _ => return Err(StyleError::ParamType(id.clone())),
        };
        if !in_range {
            return Err(StyleError::ParamOutOfRange(id.clone()));
        }
        if let Some(slot) = self.values.iter_mut().find(|(p, _)| p == id)
            && slot.1 != value
        {
            slot.1 = value;
            self.generation += 1;
        }
        Ok(())
    }

    #[must_use]
    pub const fn tree(&self) -> &StyleTree {
        &self.tree
    }

    #[must_use]
    pub const fn stats(&self) -> StyleStats {
        self.stats
    }

    /// The computed style of `:root`.
    #[must_use]
    pub const fn root(&self) -> &ComputedStyle {
        &self.root
    }

    /// The computed style of an element (meaningful after the first relayout).
    #[must_use]
    pub fn computed(&self, element: usize) -> Option<&ComputedStyle> {
        self.computed.get(element)
    }

    /// Whether table rule `rule` applied in the last recompute.
    #[must_use]
    pub fn rule_active(&self, rule: usize) -> bool {
        self.active.get(rule).copied().unwrap_or(false)
    }

    /// Indices of the table rules that applied in the last recompute.
    #[must_use]
    pub fn active_rules(&self) -> Vec<usize> {
        (0..self.active.len()).filter(|r| self.active[*r]).collect()
    }

    /// Re-evaluates conditions and computed styles for `env`. Returns `false`, doing no style
    /// work, when neither `env` nor any parameter changed since the last recompute.
    pub fn relayout(&mut self, env: StyleEnv) -> bool {
        self.stats.relayouts += 1;
        if self.last == Some((env, self.generation)) {
            return false;
        }
        self.last = Some((env, self.generation));
        self.stats.recomputes += 1;
        self.recompute(env);
        true
    }

    fn recompute(&mut self, env: StyleEnv) {
        let metrics = env.metrics;
        let viewport = CellBox {
            x: 0,
            y: 0,
            width: i64::from(metrics.columns()),
            height: i64::from(metrics.rows()),
        };
        let mut memo: Vec<Option<bool>> = vec![None; self.tables.conditions.len()];
        self.active.iter_mut().for_each(|a| *a = false);
        let initial = initial_values(metrics);
        // :root starts from the initial values of inherited properties and custom properties.
        let mut root = ComputedStyle {
            values: initial
                .iter()
                .filter(|(k, _)| inherited(k))
                .map(|(k, v)| (*k, v.clone()))
                .collect(),
            customs: BTreeMap::new(),
            box_cells: viewport,
            rendered: true,
        };
        let base_font = metrics.resolve_q16(ONE, ViewportUnit::CellHeight);
        self.style_element(
            Target::Root,
            &mut root,
            None,
            viewport,
            viewport,
            base_font,
            env,
            &mut memo,
        );
        self.root = root;
        for element in 0..self.tree.elements.len() {
            let info = self.tree.elements[element].clone();
            let parent_style = match info.parent {
                Some(parent) => self.computed[parent].clone(),
                None => self.root.clone(),
            };
            let containing = match (info.widget, info.parent) {
                (true, _) => info
                    .overlay
                    .map_or(viewport, |o| self.computed[o].box_cells),
                (false, Some(parent)) => self.computed[parent].box_cells,
                (false, None) => viewport,
            };
            let container = self
                .tree
                .container_of(element)
                .map_or(viewport, |c| self.computed[c].box_cells);
            let mut style = ComputedStyle {
                values: initial
                    .iter()
                    .map(|(k, v)| {
                        let inherited_value = if inherited(k) {
                            parent_style.values.get(k)
                        } else {
                            None
                        };
                        (*k, inherited_value.unwrap_or(v).clone())
                    })
                    .collect(),
                customs: BTreeMap::new(),
                box_cells: containing,
                rendered: parent_style.rendered,
            };
            self.style_element(
                Target::Element(element),
                &mut style,
                Some(&parent_style),
                containing,
                container,
                parent_style.font_size_px(),
                env,
                &mut memo,
            );
            if !info.widget {
                style.box_cells = layer_box(&style, metrics, containing);
            }
            style.rendered = parent_style.rendered && style.keyword("display") != Some("none");
            self.computed[element] = style;
        }
    }

    fn condition(&mut self, index: usize, env: StyleEnv, memo: &mut [Option<bool>]) -> bool {
        if let Some(value) = memo.get(index).copied().flatten() {
            return value;
        }
        self.stats.condition_evaluations += 1;
        let value = match self.tables.conditions.get(index).cloned() {
            Some(Condition::Media {
                feature,
                cmp,
                value,
            }) => media(env, feature, cmp, &value, None),
            Some(Condition::Container {
                container,
                feature,
                cmp,
                value,
            }) => {
                let boxed = self
                    .tree
                    .find_layer(&container.node)
                    .map(|n| self.computed[n].box_cells);
                boxed.is_some_and(|b| media(env, feature, cmp, &value, Some(b)))
            }
            Some(Condition::All(children)) => children
                .iter()
                .all(|c| self.condition(usize::from(*c), env, memo)),
            Some(Condition::Any(children)) => children
                .iter()
                .any(|c| self.condition(usize::from(*c), env, memo)),
            Some(Condition::Not(child)) => !self.condition(usize::from(child), env, memo),
            None => false,
        };
        if let Some(slot) = memo.get_mut(index) {
            *slot = Some(value);
        }
        value
    }

    #[allow(clippy::too_many_arguments)]
    fn style_element(
        &mut self,
        target: Target,
        style: &mut ComputedStyle,
        parent: Option<&ComputedStyle>,
        containing: CellBox,
        container: CellBox,
        parent_font: i32,
        env: StyleEnv,
        memo: &mut [Option<bool>],
    ) {
        let slot = match target {
            Target::Root => 0,
            Target::Element(element) => element + 1,
        };
        // Cascade: later applicable rules win per property.
        let mut winners: BTreeMap<String, Value> = BTreeMap::new();
        for rule_index in self.by_target[slot].clone() {
            let holds = self.tables.rules[rule_index]
                .when
                .is_none_or(|when| self.condition(usize::from(when), env, memo));
            if !holds {
                continue;
            }
            self.active[rule_index] = true;
            self.stats.rule_applications += 1;
            for decl in &self.tables.rules[rule_index].decls {
                if decl.prop.as_str() == "inset" {
                    expand_inset(&decl.value, &mut winners);
                } else {
                    winners.insert(decl.prop.as_str().to_owned(), decl.value.clone());
                }
            }
        }
        // Custom properties, in dependency order.
        let empty = BTreeMap::new();
        let parent_customs = parent.map_or(&empty, |p| &p.customs);
        let mut customs: BTreeMap<CustomName, CustomSlot> = BTreeMap::new();
        for index in self.custom_order.clone() {
            let decl = &self.tables.properties[index];
            let fallback_slot = || {
                parent_customs
                    .get(&decl.name)
                    .filter(|_| decl.inherits)
                    .cloned()
                    .unwrap_or_else(|| CustomSlot {
                        value: constant_custom(&decl.initial),
                        set: false,
                    })
            };
            let computed = winners.get(decl.name.as_str()).and_then(|value| {
                let cx = Cx {
                    metrics: env.metrics,
                    containing,
                    container,
                    parent_font,
                    font: parent_font,
                    current_color: parent.map_or([255, 255, 255, 255], ComputedStyle::color),
                    customs: &customs,
                    params: &self.values,
                };
                custom_value(&cx, value, decl.syntax).map(|value| CustomSlot { value, set: true })
            });
            customs.insert(decl.name.clone(), computed.unwrap_or_else(fallback_slot));
        }
        style.customs = customs;
        // font-size first (em of other properties), then colour (currentColor), then the rest.
        let parent_color = parent.map_or([255, 255, 255, 255], ComputedStyle::color);
        let mut cx = Cx {
            metrics: env.metrics,
            containing,
            container,
            parent_font,
            font: parent_font,
            current_color: parent_color,
            customs: &style.customs,
            params: &self.values,
        };
        let mut order: Vec<&String> = winners
            .keys()
            .filter(|k| !k.starts_with("--") || ascii_program::style::property_spec(k).is_some())
            .collect();
        order.sort_by_key(|name| match name.as_str() {
            "font-size" => 0,
            "color" => 1,
            _ => 2,
        });
        let mut updates: Vec<(&'static str, Option<Computed>)> = Vec::new();
        for name in order {
            let Some(spec) = ascii_program::style::property_spec(name) else {
                continue;
            };
            let value = &winners[name];
            let computed = compute_property(&cx, spec.name, value);
            match spec.name {
                "font-size" => {
                    if let Some(Computed::Px(px)) = &computed {
                        cx.font = *px;
                    }
                }
                "color" => {
                    if let Some(Computed::Color(rgba)) = &computed {
                        cx.current_color = *rgba;
                    }
                }
                _ => {}
            }
            updates.push((spec.name, computed));
        }
        for (name, computed) in updates {
            match computed {
                Some(value) => {
                    style.values.insert(name, value);
                }
                None => {
                    // Invalid at computed-value time: unset (inherit or initial).
                    let unset = parent
                        .filter(|_| inherited(name))
                        .and_then(|p| p.values.get(name).cloned())
                        .or_else(|| initial_values(env.metrics).get(name).cloned());
                    if let Some(value) = unset {
                        style.values.insert(name, value);
                    }
                }
            }
        }
    }
}

fn constant_custom(value: &Value) -> CustomValue {
    match value {
        Value::Glyphs(glyphs) => CustomValue::Glyphs(glyphs.clone()),
        Value::Term(Term::Leaf(leaf)) => match leaf {
            Leaf::Num(v) => CustomValue::Scalar(Scalar::Num(*v)),
            Leaf::Int(v) => CustomValue::Scalar(Scalar::Int(*v)),
            Leaf::Len {
                value,
                unit: Unit::Px,
            } => CustomValue::Scalar(Scalar::Px(*value)),
            Leaf::Len { .. } => CustomValue::Deferred(vec![ExprToken::Leaf(leaf.clone())]),
            Leaf::Angle(v) => CustomValue::Scalar(Scalar::Deg(*v)),
            Leaf::Ms(v) => CustomValue::Scalar(Scalar::Ms(*v)),
            Leaf::Color(rgba) => CustomValue::Scalar(Scalar::Color(*rgba)),
            _ => CustomValue::Scalar(Scalar::Num(0)),
        },
        _ => CustomValue::Scalar(Scalar::Num(0)),
    }
}

fn custom_value(cx: &Cx<'_>, value: &Value, syntax: Syntax) -> Option<CustomValue> {
    match value {
        Value::Glyphs(glyphs) => Some(CustomValue::Glyphs(glyphs.clone())),
        Value::Term(term) => {
            if matches!(syntax, Syntax::Percentage | Syntax::LengthPercentage)
                && uses_percent(term, cx.customs)
            {
                let mut tokens = Vec::new();
                cx.substitute(term, &mut tokens)?;
                return Some(CustomValue::Deferred(tokens));
            }
            match cx.term(term, Basis::FontSize)? {
                Resolved::Scalar(scalar) => Some(CustomValue::Scalar(scalar)),
                Resolved::Glyphs(glyphs) => Some(CustomValue::Glyphs(glyphs)),
                Resolved::Keyword(_) => None,
            }
        }
        _ => None,
    }
}

fn expand_inset(value: &Value, winners: &mut BTreeMap<String, Value>) {
    let terms: Vec<Term> = match value {
        Value::Term(term) => vec![term.clone()],
        Value::List(terms) => terms.clone(),
        _ => return,
    };
    let pick: [usize; 4] = match terms.len() {
        1 => [0, 0, 0, 0],
        2 => [0, 1, 0, 1],
        3 => [0, 1, 2, 1],
        _ => [0, 1, 2, 3],
    };
    for (side, index) in ["top", "right", "bottom", "left"].into_iter().zip(pick) {
        if let Some(term) = terms.get(index) {
            winners.insert(side.to_owned(), Value::Term(term.clone()));
        }
    }
}

/// Expands box shorthands (`padding`, `margin`: 1 to 4 values; `gap`: 1 or 2).
fn expand_list(property: &str, items: Vec<Computed>) -> Vec<Computed> {
    let pick: &[usize] = match (property, items.len()) {
        ("gap", 1) => &[0, 0],
        ("padding" | "margin", 1) => &[0, 0, 0, 0],
        ("padding" | "margin", 2) => &[0, 1, 0, 1],
        ("padding" | "margin", 3) => &[0, 1, 2, 1],
        _ => return items,
    };
    pick.iter().map(|i| items[*i].clone()).collect()
}

fn compute_property(cx: &Cx<'_>, property: &'static str, value: &Value) -> Option<Computed> {
    let basis = basis_of(property);
    match value {
        Value::Term(term) => {
            if property == "object-position" {
                return object_position(cx, std::slice::from_ref(term));
            }
            let resolved = computed_of(cx.term(term, basis)?);
            Some(match (property, resolved) {
                ("padding" | "margin" | "gap", single) => {
                    Computed::List(expand_list(property, vec![single]))
                }
                ("opacity", Computed::Num(v)) => Computed::Num(v.clamp(0, ONE)),
                (_, other) => other,
            })
        }
        Value::List(terms) => {
            if property == "object-position" {
                return object_position(cx, terms);
            }
            let items = terms
                .iter()
                .enumerate()
                .map(|(position, term)| {
                    // padding/margin/gap: `%` is of the containing width (CSS); gap's row is the height.
                    let basis = if property == "gap" && position == 0 {
                        Basis::Height
                    } else {
                        basis
                    };
                    cx.term(term, basis).map(computed_of)
                })
                .collect::<Option<Vec<_>>>()?;
            Some(Computed::List(expand_list(property, items)))
        }
        Value::Call(call) if call.function.is_gradient() => gradient(cx, call.function, &call.args),
        Value::Glyphs(glyphs) => Some(Computed::Glyphs(glyphs.clone())),
        // Transforms, animations, transitions and grid tracks are evaluated by later stages.
        _ => None,
    }
}

fn object_position(cx: &Cx<'_>, terms: &[Term]) -> Option<Computed> {
    let item = |term: &Term, basis: Basis| -> Option<Computed> {
        Some(match term {
            Term::Leaf(Leaf::Len {
                value,
                unit: Unit::Percent,
            }) => Computed::Num(fixed::div(*value, 100 * ONE)),
            other => computed_of(cx.term(other, basis)?),
        })
    };
    let x = terms
        .first()
        .map_or(Some(Computed::Keyword("center")), |t| item(t, Basis::Width))?;
    let y = terms
        .get(1)
        .map_or(Some(Computed::Keyword("center")), |t| {
            item(t, Basis::Height)
        })?;
    Some(Computed::List(vec![x, y]))
}

fn gradient(cx: &Cx<'_>, function: StyleFn, args: &[Term]) -> Option<Computed> {
    let mut args = args.iter().peekable();
    let shape = match function {
        StyleFn::LinearGradient | StyleFn::ConicGradient => {
            let angle = match args.peek() {
                Some(Term::Leaf(Leaf::Angle(angle))) => {
                    let angle = *angle;
                    args.next();
                    Some(angle)
                }
                _ => None,
            };
            if function == StyleFn::LinearGradient {
                GradientShape::Linear {
                    angle: angle.unwrap_or(180 * ONE),
                }
            } else {
                GradientShape::Conic {
                    from: angle.unwrap_or(0),
                }
            }
        }
        _ => {
            let circle = match args.peek() {
                Some(Term::Leaf(Leaf::Kw(keyword)))
                    if matches!(keyword.as_str(), "circle" | "ellipse") =>
                {
                    let circle = keyword.as_str() == "circle";
                    args.next();
                    circle
                }
                _ => false,
            };
            GradientShape::Radial { circle }
        }
    };
    let mut stops: Vec<(Rgba8, Option<StopPosition>)> = Vec::new();
    let mut positions_for_last = 0;
    for arg in args {
        let position = match arg {
            Term::Leaf(Leaf::Len {
                value,
                unit: Unit::Percent,
            }) => Some(StopPosition::Fraction(fixed::div(*value, 100 * ONE))),
            Term::Leaf(Leaf::Len { .. }) => match cx.term(arg, Basis::Width)? {
                Resolved::Scalar(Scalar::Px(px)) => Some(StopPosition::Px(px)),
                _ => return None,
            },
            Term::Leaf(Leaf::Num(0)) => Some(StopPosition::Fraction(0)),
            Term::Leaf(Leaf::Angle(degrees)) => Some(StopPosition::Fraction(fixed::from_ratio(
                i64::from(*degrees),
                360 * i64::from(ONE),
            ))),
            _ => None,
        };
        match position {
            Some(position) => {
                let last = stops.last_mut()?;
                if positions_for_last == 0 {
                    last.1 = Some(position);
                } else {
                    let colour = last.0;
                    stops.push((colour, Some(position)));
                }
                positions_for_last += 1;
            }
            None => {
                let Resolved::Scalar(Scalar::Color(rgba)) = cx.term(arg, Basis::Width)? else {
                    return None;
                };
                stops.push((rgba, None));
                positions_for_last = 0;
            }
        }
    }
    Some(Computed::Gradient(Gradient { shape, stops }))
}

/// The CSS absolute-positioning box of a layer in its containing box, snapped to cells.
fn layer_box(style: &ComputedStyle, metrics: ViewportMetrics, containing: CellBox) -> CellBox {
    let axis = |start: &str, end: &str, size: &str, cells: i64, axis: Axis| -> (i64, i64) {
        let extent = i64::from(metrics.cells_to_px_q16(cells, axis));
        let (a, b, s) = (
            style.length_px(start).map(i64::from),
            style.length_px(end).map(i64::from),
            style.length_px(size).map(i64::from),
        );
        let (offset, size) = match (a, b, s) {
            (a, b, None) => {
                let offset = a.unwrap_or(0);
                (offset, extent - offset - b.unwrap_or(0))
            }
            (Some(a), _, Some(s)) => (a, s),
            (None, Some(b), Some(s)) => (extent - b - s, s),
            (None, None, Some(s)) => (0, s),
        };
        (
            metrics.snap_position(offset, axis),
            metrics.snap_size(size, axis),
        )
    };
    let (x, width) = axis("left", "right", "width", containing.width, Axis::X);
    let (y, height) = axis("top", "bottom", "height", containing.height, Axis::Y);
    CellBox {
        x: containing.x + x,
        y: containing.y + y,
        width,
        height,
    }
}

/// Evaluates one media or container feature (`container`: the container's box in cells).
fn media(
    env: StyleEnv,
    feature: MediaFeature,
    cmp: Cmp,
    value: &Leaf,
    container: Option<CellBox>,
) -> bool {
    let m = env.metrics;
    let cmp = match cmp {
        Cmp::Lt => RangeCmp::Lt,
        Cmp::Le => RangeCmp::Le,
        Cmp::Eq => RangeCmp::Eq,
        Cmp::Ge => RangeCmp::Ge,
        Cmp::Gt => RangeCmp::Gt,
    };
    // `cells` follow the feature's axis, like lengths do; `rem`/`lh` are always a cell height
    // and `ch` a cell width.
    let bound_px = |leaf: &Leaf, axis: Axis| -> Option<i32> {
        match leaf {
            Leaf::Len { value, unit } => Some(match unit {
                Unit::Px => *value,
                Unit::Dp => m.resolve_q16(*value, ViewportUnit::Dp),
                Unit::Vw => m.resolve_q16(*value, ViewportUnit::Vw),
                Unit::Vh => m.resolve_q16(*value, ViewportUnit::Vh),
                Unit::Vmin => m.resolve_q16(*value, ViewportUnit::Vmin),
                Unit::Vmax => m.resolve_q16(*value, ViewportUnit::Vmax),
                Unit::Rem | Unit::Lh => m.resolve_q16(*value, ViewportUnit::CellHeight),
                Unit::Cells if axis == Axis::X => m.resolve_q16(*value, ViewportUnit::CellWidth),
                Unit::Cells => m.resolve_q16(*value, ViewportUnit::CellHeight),
                Unit::Ch => m.resolve_q16(*value, ViewportUnit::CellWidth),
                _ => return None,
            }),
            Leaf::Num(0) => Some(0),
            _ => None,
        }
    };
    // Extents as exact rationals: (numerator px, denominator).
    let (w, h): ((i128, i128), (i128, i128)) = match container {
        None => (
            (i128::from(m.width_px()), 1),
            (i128::from(m.height_px()), 1),
        ),
        Some(b) => (
            (
                i128::from(b.width) * i128::from(m.width_px()),
                i128::from(m.columns().max(1)),
            ),
            (
                i128::from(b.height) * i128::from(m.height_px()),
                i128::from(m.rows().max(1)),
            ),
        ),
    };
    let compare = |(num, den): (i128, i128), bound_q16: i32| -> bool {
        cmp.holds((num << 16).cmp(&(i128::from(bound_q16) * den)))
    };
    match feature {
        MediaFeature::Width => bound_px(value, Axis::X).is_some_and(|b| compare(w, b)),
        MediaFeature::Height => bound_px(value, Axis::Y).is_some_and(|b| compare(h, b)),
        MediaFeature::AspectRatio => match value {
            // w/h vs ratio: w_num * h_den * 2^16 vs ratio * h_num * w_den.
            Leaf::Num(ratio) => {
                let left = (w.0 * h.1) << 16;
                let right = i128::from(*ratio) * h.0 * w.1;
                cmp.holds(left.cmp(&right))
            }
            _ => false,
        },
        MediaFeature::Orientation => {
            let wanted = match value {
                Leaf::Kw(k) if k.as_str() == "portrait" => Orientation::Portrait,
                Leaf::Kw(k) if k.as_str() == "landscape" => Orientation::Landscape,
                _ => return false,
            };
            let (wl, hl) = (w.0 * h.1, h.0 * w.1);
            let actual = match wl.cmp(&hl) {
                std::cmp::Ordering::Greater => Orientation::Landscape,
                std::cmp::Ordering::Less => Orientation::Portrait,
                std::cmp::Ordering::Equal => Orientation::Square,
            };
            actual.matches(wanted)
        }
        MediaFeature::Resolution => match value {
            Leaf::Num(dppx) => m.compare_resolution(cmp, *dppx),
            _ => false,
        },
        MediaFeature::PrefersReducedMotion => match value {
            Leaf::Kw(k) => (k.as_str() == "reduce") == env.preferences.reduced_motion,
            _ => false,
        },
        MediaFeature::PrefersContrast => match value {
            Leaf::Kw(k) => {
                k.as_str()
                    == match env.preferences.contrast {
                        ContrastPreference::NoPreference => "no-preference",
                        ContrastPreference::More => "more",
                        ContrastPreference::Less => "less",
                    }
            }
            _ => false,
        },
    }
}
