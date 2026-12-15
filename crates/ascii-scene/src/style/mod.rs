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

mod easing;
mod eval;
mod gradient;
mod media;
mod timeline;
mod transform;

use std::collections::BTreeMap;
use std::fmt;

use ascii_program::color::Rgba8;
use ascii_program::fixed::ONE;
use ascii_program::style::{
    Condition, ContainerRef, Direction, ExprToken, FillMode, Iterations, Leaf, PlayState,
    PropertyName, StyleTables, Term, Value,
};
use ascii_program::style_math::Scalar;
use ascii_program::{CustomName, Ident, ParamDecl, ParamKind};

pub use easing::{BEZIER_STEPS, Easing, LinearPoint, StepPosition};
pub use gradient::{Gradient, GradientShape, StopPosition};
pub use timeline::SceneTime;
pub use transform::{Offset, Paint, TransformFn, blend_mode, paint};

use eval::*;
use media::*;
use timeline::{AnimValue, Frame, Sample, Timing, interpolate, sample_track};

use crate::viewport::{
    Anchor, AnchorPosition, Axis, FitPolicy, MediaPreferences, RectPx, ViewportMetrics,
    ViewportUnit,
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

    /// The nearest strict ancestor (the container of `cq*` units and unnamed `@container`
    /// queries): a layer's parent layer, or a widget's parent box or overlay layer.
    #[must_use]
    pub fn container_of(&self, element: usize) -> Option<usize> {
        self.elements.get(element).and_then(|e| e.parent)
    }

    /// The strict ancestor of `element` that `container` names: a layer by id, or a box
    /// widget of the overlay layer `container.node`.
    #[must_use]
    pub fn container_element(&self, element: usize, container: &ContainerRef) -> Option<usize> {
        self.ancestors(element).find(|a| {
            let candidate = &self.elements[*a];
            match &container.widget {
                None => !candidate.widget && candidate.id == container.node,
                Some(widget) => {
                    candidate.widget
                        && candidate.id == *widget
                        && candidate
                            .overlay
                            .is_some_and(|o| self.elements[o].id == container.node)
                }
            }
        })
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
    /// An easing of the animations, transitions or keyframes tables is not a constant
    /// keyword, `cubic-bezier()`, `steps()` or `linear()` the engine can evaluate.
    InvalidEasing,
    /// The animations and transitions bind more than
    /// [`ascii_program::limits::MAX_ANIMATED_BINDINGS`] properties.
    TooManyAnimatedBindings,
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
            Self::InvalidEasing => {
                f.write_str("an easing function is not a constant the engine can evaluate")
            }
            Self::TooManyAnimatedBindings => f.write_str("too many animated property bindings"),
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
    /// Recomputes made by [`StyleEngine::advance`] because an animation or transition was
    /// running (none happen while the styles are static).
    pub timeline_recomputes: u64,
    /// Transitions started by a style change.
    pub transitions_started: u64,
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
    /// A transform list (empty for `none`).
    Transform(Vec<TransformFn>),
    /// A flexible grid track (`fr`, Q16.16).
    Fr(i32),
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

    /// The transform list (empty for `none`).
    #[must_use]
    pub fn transform(&self) -> &[TransformFn] {
        match self.values.get("transform") {
            Some(Computed::Transform(functions)) => functions,
            _ => &[],
        }
    }

    /// `transform-origin` relative to the element's box.
    #[must_use]
    pub fn transform_origin(&self) -> [Offset; 2] {
        transform::origin_of(self.values.get("transform-origin"))
    }

    /// The FX-007 composite mode of `mix-blend-mode`.
    #[must_use]
    pub fn blend_mode(&self) -> ascii_package::CompositeMode {
        blend_mode(self.keyword("mix-blend-mode"))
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
        ("transform", Computed::Transform(Vec::new())),
        ("transform-origin", List(vec![Num(ONE / 2), Num(ONE / 2)])),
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
        ("grid-template-columns", Keyword("none")),
        ("grid-template-rows", Keyword("none")),
        ("grid-column", Keyword("auto")),
        ("grid-row", Keyword("auto")),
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

/// Which element a rule styles.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Target {
    Root,
    Element(usize),
}

/// Why styles are recomputed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Cause {
    /// A re-layout or parameter change: animations are re-synced and transitions may start.
    Style,
    /// The scene clock advanced while an animation or transition was running.
    Time,
}

/// A running (or paused) CSS animation of one element.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Instance {
    element: usize,
    /// Position in the element's `animation` list.
    position: usize,
    keyframes: u16,
    animation: u16,
    /// Step at which it started (adjusted on resume).
    origin: u64,
    /// Elapsed steps frozen by `animation-play-state: paused`.
    held: Option<u64>,
}

/// A running CSS transition of one property of one element.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Running {
    element: usize,
    property: String,
    from: AnimValue,
    to: AnimValue,
    start: u64,
    transition: u16,
}

/// Animated and transitioned values of one element, applied over the cascade.
#[derive(Default)]
struct Overrides {
    customs: BTreeMap<CustomName, CustomValue>,
    props: BTreeMap<&'static str, Computed>,
}

/// Evaluates compiled style tables over a style tree at re-layout, and their animations and
/// transitions on the fixed-step scene clock.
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
    animation_easings: Vec<Easing>,
    transition_easings: Vec<Easing>,
    stop_easings: Vec<Vec<Option<Easing>>>,
    now: SceneTime,
    instances: Vec<Instance>,
    transitions: Vec<Running>,
    /// Last cascaded (pre-animation) value of every transitioned property.
    bases: BTreeMap<(usize, String), AnimValue>,
    /// Whether an animation or transition can still change a value.
    running: bool,
    output_dirty: bool,
    /// Laid-out boxes of overlay widgets from the previous layout pass (SDK-005).
    widget_boxes: Vec<Option<CellBox>>,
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

fn list_of(winners: &BTreeMap<String, Value>, property: &str) -> Vec<u16> {
    match winners.get(property) {
        Some(Value::Animations(list) | Value::Transitions(list)) => list.clone(),
        _ => Vec::new(),
    }
}

/// The cascaded (pre-animation) value of a property of `style`.
fn base_value(style: &ComputedStyle, property: &str) -> Option<AnimValue> {
    if ascii_program::style::property_spec(property).is_some() {
        style.values.get(property).cloned().map(AnimValue::Prop)
    } else {
        CustomName::new(property)
            .and_then(|name| style.customs.get(&name))
            .map(|slot| AnimValue::Custom(slot.value.clone()))
    }
}

impl StyleEngine {
    /// Binds `tables` to `tree` with the author parameters `params` at their defaults.
    ///
    /// # Errors
    ///
    /// [`StyleError::UnknownTarget`] for a rule naming a missing element,
    /// [`StyleError::ContainerNotAncestor`] for a container query whose container is not a
    /// strict ancestor of the rule's target, [`StyleError::VarCycle`],
    /// [`StyleError::InvalidEasing`] and [`StyleError::TooManyAnimatedBindings`].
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
                for (condition, container) in nodes {
                    let ok = match target {
                        Target::Root => false,
                        Target::Element(element) => {
                            tree.container_element(element, &container).is_some()
                        }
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
                    deps[at].extend(refs.iter().filter_map(&index_of));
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
        if tables.animated_bindings() > ascii_program::limits::MAX_ANIMATED_BINDINGS {
            return Err(StyleError::TooManyAnimatedBindings);
        }
        let easing = |value: &Value| Easing::from_value(value).ok_or(StyleError::InvalidEasing);
        let animation_easings = tables
            .animations
            .iter()
            .map(|animation| easing(&animation.easing))
            .collect::<Result<Vec<_>, _>>()?;
        let transition_easings = tables
            .transitions
            .iter()
            .map(|transition| easing(&transition.easing))
            .collect::<Result<Vec<_>, _>>()?;
        let stop_easings = tables
            .keyframes
            .iter()
            .map(|block| {
                block
                    .stops
                    .iter()
                    .map(|stop| stop.easing.as_ref().map(easing).transpose())
                    .collect::<Result<Vec<_>, _>>()
            })
            .collect::<Result<Vec<_>, _>>()?;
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
            animation_easings,
            transition_easings,
            stop_easings,
            now: SceneTime::default(),
            instances: Vec::new(),
            transitions: Vec::new(),
            bases: BTreeMap::new(),
            running: false,
            output_dirty: false,
            widget_boxes: vec![None; count],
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

    /// Records the laid-out boxes of overlay widgets (by element index) for container queries
    /// and container units on widgets; the next relayout recomputes when any box changed.
    pub fn set_widget_boxes(&mut self, boxes: &[(usize, CellBox)]) {
        let mut next = vec![None; self.widget_boxes.len()];
        for (element, cell_box) in boxes {
            if let Some(slot) = next.get_mut(*element)
                && self.tree.elements[*element].widget
            {
                *slot = Some(*cell_box);
            }
        }
        if next != self.widget_boxes {
            self.widget_boxes = next;
            self.generation += 1;
        }
    }

    /// The laid-out box of a widget from the last layout pass.
    #[must_use]
    pub fn widget_box(&self, element: usize) -> Option<CellBox> {
        self.widget_boxes.get(element).copied().flatten()
    }

    #[must_use]
    pub const fn tree(&self) -> &StyleTree {
        &self.tree
    }

    #[must_use]
    pub const fn tables(&self) -> &StyleTables {
        &self.tables
    }

    #[must_use]
    pub const fn stats(&self) -> StyleStats {
        self.stats
    }

    /// The current scene time.
    #[must_use]
    pub const fn now(&self) -> SceneTime {
        self.now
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

    /// Whether no animation or transition can change a value any more: paused, finished,
    /// frozen by reduced motion, or absent. A static engine does no work in [`Self::advance`].
    #[must_use]
    pub const fn is_static(&self) -> bool {
        !self.running
    }

    /// Reports and clears whether a relayout or an advance changed a computed style.
    pub fn take_output_dirty(&mut self) -> bool {
        std::mem::take(&mut self.output_dirty)
    }

    /// Re-evaluates conditions and computed styles for `env`. Returns `false`, doing no style
    /// work, when neither `env`, any parameter nor a widget box changed since the last
    /// recompute.
    pub fn relayout(&mut self, env: StyleEnv) -> bool {
        self.stats.relayouts += 1;
        if self.last == Some((env, self.generation)) {
            return false;
        }
        self.last = Some((env, self.generation));
        self.stats.recomputes += 1;
        self.recompute(env, Cause::Style);
        true
    }

    /// Moves the scene clock to `time` (fixed steps; never the wall clock). While an
    /// animation or transition is running this recomputes the styles at the new time and
    /// returns whether a computed value changed; otherwise it does nothing and returns `false`.
    pub fn advance(&mut self, time: SceneTime) -> bool {
        self.now = time;
        let Some((env, _)) = self.last else {
            return false;
        };
        if !self.running {
            return false;
        }
        self.stats.timeline_recomputes += 1;
        self.recompute(env, Cause::Time)
    }

    /// Recomputes every style; returns whether a computed value changed.
    fn recompute(&mut self, env: StyleEnv, cause: Cause) -> bool {
        let metrics = env.metrics;
        let viewport = CellBox {
            x: 0,
            y: 0,
            width: i64::from(metrics.columns()),
            height: i64::from(metrics.rows()),
        };
        let previous = std::mem::take(&mut self.computed);
        let previous_root = self.root.clone();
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
        let no_overrides = BTreeMap::new();
        self.style_element(
            Target::Root,
            &mut root,
            None,
            viewport,
            viewport,
            base_font,
            env,
            &mut memo,
            &no_overrides,
        );
        self.root = root;
        let mut running = false;
        self.computed = Vec::with_capacity(self.tree.elements.len());
        for element in 0..self.tree.elements.len() {
            let info = self.tree.elements[element].clone();
            let parent_style = match info.parent {
                Some(parent) => self.computed[parent].clone(),
                None => self.root.clone(),
            };
            let containing = match (info.widget, info.parent) {
                (true, Some(parent)) if parent != info.overlay.unwrap_or(usize::MAX) => self
                    .widget_box(parent)
                    .unwrap_or(self.computed[parent].box_cells),
                (true, _) => info
                    .overlay
                    .map_or(viewport, |o| self.computed[o].box_cells),
                (false, Some(parent)) => self.computed[parent].box_cells,
                (false, None) => viewport,
            };
            let container = self
                .tree
                .container_of(element)
                .map_or(viewport, |c| self.box_of(c));
            let fresh = |parent_style: &ComputedStyle| ComputedStyle {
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
            let mut style = fresh(&parent_style);
            let winners = self.style_element(
                Target::Element(element),
                &mut style,
                Some(&parent_style),
                containing,
                container,
                parent_style.font_size_px(),
                env,
                &mut memo,
                &no_overrides,
            );
            let rendered = parent_style.rendered && style.keyword("display") != Some("none");
            let cx = MotionCx {
                env,
                containing,
                container,
                parent_font: parent_style.font_size_px(),
            };
            let (overrides, element_running) =
                self.motion(element, &winners, &style, rendered, cx, cause);
            running |= element_running;
            if !overrides.customs.is_empty() {
                // Animated custom properties: cascade again so every var() sees them.
                style = fresh(&parent_style);
                self.style_element(
                    Target::Element(element),
                    &mut style,
                    Some(&parent_style),
                    containing,
                    container,
                    parent_style.font_size_px(),
                    env,
                    &mut memo,
                    &overrides.customs,
                );
            }
            for (name, value) in overrides.props {
                style.values.insert(name, value);
            }
            if !info.widget {
                style.box_cells = layer_box(&style, metrics, containing);
            }
            style.rendered = rendered;
            self.computed.push(style);
        }
        self.running = running;
        let changed = self.computed != previous || self.root != previous_root;
        self.output_dirty |= changed;
        changed
    }

    /// The box of an element: a layer's cell box, or a widget's laid-out box (its containing
    /// box before the first layout).
    fn box_of(&self, element: usize) -> CellBox {
        self.widget_box(element)
            .unwrap_or_else(|| self.computed[element].box_cells)
    }

    /// Syncs, samples and applies the animations and transitions of `element`.
    fn motion(
        &mut self,
        element: usize,
        winners: &BTreeMap<String, Value>,
        style: &ComputedStyle,
        rendered: bool,
        cx: MotionCx,
        cause: Cause,
    ) -> (Overrides, bool) {
        let reduced = cx.env.preferences.reduced_motion;
        let now = self.now;
        // Animations: `display: none` cancels them; a changed name list restarts the changed
        // entries (CSS identity is the name at a list position).
        let list = if rendered {
            list_of(winners, "animation")
        } else {
            Vec::new()
        };
        if cause == Cause::Style || list.is_empty() {
            self.sync_instances(element, &list);
        }
        let mut values: BTreeMap<String, AnimValue> = BTreeMap::new();
        let mut running = false;
        {
            let eval = Cx {
                metrics: cx.env.metrics,
                containing: cx.containing,
                container: cx.container,
                parent_font: cx.parent_font,
                font: style.font_size_px(),
                current_color: style.color(),
                customs: &style.customs,
                params: &self.values,
            };
            for instance in self.instances.iter().filter(|i| i.element == element) {
                let animation = &self.tables.animations[usize::from(instance.animation)];
                let timing = Timing {
                    duration_ms: animation.duration_ms,
                    delay_ms: animation.delay_ms,
                    iterations: animation.iterations,
                    direction: animation.direction,
                    fill: animation.fill_mode,
                };
                let sample = if reduced {
                    timing.reduced()
                } else {
                    match instance.held {
                        Some(held) => Sample {
                            running: false,
                            ..timing.sample(held, now.hz)
                        },
                        None => timing.sample(now.step.saturating_sub(instance.origin), now.hz),
                    }
                };
                running |= sample.running;
                let Some(progress) = sample.progress else {
                    continue;
                };
                let kf = usize::from(instance.keyframes);
                let block = &self.tables.keyframes[kf];
                let stops: Vec<BTreeMap<String, Value>> = block
                    .stops
                    .iter()
                    .map(|stop| {
                        let mut map = BTreeMap::new();
                        for decl in &stop.decls {
                            if decl.prop.as_str() == "inset" {
                                expand_inset(&decl.value, &mut map);
                            } else {
                                map.insert(decl.prop.as_str().to_owned(), decl.value.clone());
                            }
                        }
                        map
                    })
                    .collect();
                let mut properties: Vec<&String> = stops.iter().flat_map(BTreeMap::keys).collect();
                properties.sort();
                properties.dedup();
                for property in properties {
                    let Some(base) = base_value(style, property) else {
                        continue;
                    };
                    let mut frames: Vec<Frame<'_>> = Vec::with_capacity(stops.len() + 2);
                    for (index, stop) in stops.iter().enumerate() {
                        let Some(value) = stop.get(property) else {
                            continue;
                        };
                        // A value invalid at computed-value time leaves the keyframe out.
                        let Some(value) = self.keyframe_value(&eval, property, value) else {
                            continue;
                        };
                        frames.push(Frame {
                            at: block.stops[index].at,
                            value,
                            easing: self.stop_easings[kf][index].as_ref(),
                        });
                    }
                    if frames.first().is_none_or(|f| f.at != 0) {
                        frames.insert(
                            0,
                            Frame {
                                at: 0,
                                value: base.clone(),
                                easing: None,
                            },
                        );
                    }
                    if frames.last().is_none_or(|f| f.at != ONE) {
                        frames.push(Frame {
                            at: ONE,
                            value: base,
                            easing: None,
                        });
                    }
                    let easing = &self.animation_easings[usize::from(instance.animation)];
                    values.insert(property.clone(), sample_track(&frames, easing, progress));
                }
            }
        }
        // Transitions win over animations, as in the CSS cascade.
        let transitioned = if rendered {
            list_of(winners, "transition")
        } else {
            Vec::new()
        };
        let mut listed: Vec<String> = Vec::with_capacity(transitioned.len());
        for index in transitioned {
            let transition = &self.tables.transitions[usize::from(index)];
            let property = transition.prop.as_str().to_owned();
            let Some(base) = base_value(style, &property) else {
                continue;
            };
            listed.push(property.clone());
            let key = (element, property.clone());
            let changed = self
                .bases
                .get(&key)
                .is_some_and(|previous| *previous != base);
            if cause == Cause::Style && changed {
                let at = self
                    .transitions
                    .iter()
                    .position(|r| r.element == element && r.property == property);
                let current = at
                    .map(|at| self.transition_value(&self.transitions[at]).0)
                    .or_else(|| self.bases.get(&key).cloned());
                if let Some(at) = at {
                    self.transitions.remove(at);
                }
                let combined =
                    i64::from(transition.duration_ms.max(0)) + i64::from(transition.delay_ms);
                if let Some(from) = current
                    && !reduced
                    && combined > 0
                    && transition.duration_ms > 0
                {
                    self.transitions.push(Running {
                        element,
                        property: property.clone(),
                        from,
                        to: base.clone(),
                        start: now.step,
                        transition: index,
                    });
                    self.stats.transitions_started += 1;
                }
            }
            self.bases.insert(key, base);
        }
        self.bases
            .retain(|(e, property), _| *e != element || listed.contains(property));
        self.transitions
            .retain(|r| r.element != element || (!reduced && listed.contains(&r.property)));
        let mut finished = Vec::new();
        for (at, running_transition) in self.transitions.iter().enumerate() {
            if running_transition.element != element {
                continue;
            }
            let (value, still) = self.transition_value(running_transition);
            if still {
                running = true;
                values.insert(running_transition.property.clone(), value);
            } else {
                finished.push(at);
            }
        }
        for at in finished.into_iter().rev() {
            self.transitions.remove(at);
        }
        let mut overrides = Overrides::default();
        for (property, value) in values {
            match (value, ascii_program::style::property_spec(&property)) {
                (AnimValue::Prop(computed), Some(spec)) => {
                    overrides.props.insert(spec.name, computed);
                }
                (AnimValue::Custom(custom), None) => {
                    if let Some(name) = CustomName::new(&property) {
                        overrides.customs.insert(name, custom);
                    }
                }
                _ => {}
            }
        }
        (overrides, running)
    }

    /// The value of a running transition now, and whether it is still running.
    fn transition_value(&self, running: &Running) -> (AnimValue, bool) {
        let transition = &self.tables.transitions[usize::from(running.transition)];
        let timing = Timing {
            duration_ms: transition.duration_ms,
            delay_ms: transition.delay_ms,
            iterations: Iterations::Finite(ONE),
            direction: Direction::Normal,
            fill: FillMode::Both,
        };
        let sample = timing.sample(self.now.step.saturating_sub(running.start), self.now.hz);
        let progress = sample.progress.unwrap_or(ONE);
        let eased = self.transition_easings[usize::from(running.transition)].sample(progress);
        (
            interpolate(&running.from, &running.to, eased),
            sample.running,
        )
    }

    fn keyframe_value(&self, cx: &Cx<'_>, property: &str, value: &Value) -> Option<AnimValue> {
        match ascii_program::style::property_spec(property) {
            Some(spec) => compute_property(cx, spec.name, value).map(AnimValue::Prop),
            None => {
                let decl = self.tables.property(property)?;
                custom_value(cx, value, decl.syntax).map(AnimValue::Custom)
            }
        }
    }

    fn sync_instances(&mut self, element: usize, list: &[u16]) {
        let now = self.now.step;
        let mut kept = Vec::with_capacity(list.len());
        for (position, &animation) in list.iter().enumerate() {
            let Some(spec) = self.tables.animations.get(usize::from(animation)) else {
                continue;
            };
            let paused = spec.play_state == PlayState::Paused;
            let existing = self.instances.iter().find(|i| {
                i.element == element && i.position == position && i.keyframes == spec.keyframes
            });
            let mut instance = existing.cloned().unwrap_or(Instance {
                element,
                position,
                keyframes: spec.keyframes,
                animation,
                origin: now,
                held: paused.then_some(0),
            });
            instance.animation = animation;
            match (paused, instance.held) {
                (true, None) => instance.held = Some(now.saturating_sub(instance.origin)),
                (false, Some(held)) => {
                    instance.origin = now.saturating_sub(held);
                    instance.held = None;
                }
                _ => {}
            }
            kept.push(instance);
        }
        self.instances.retain(|i| i.element != element);
        self.instances.extend(kept);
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
                let found =
                    self.tree.find_layer(&container.node).and_then(|layer| {
                        match &container.widget {
                            None => Some(layer),
                            Some(widget) => self.tree.find_widget(layer, widget),
                        }
                    });
                // Elements are evaluated in tree order, so an ancestor's box is already
                // computed; widgets use their box from the previous layout pass.
                let boxed = found.and_then(|n| {
                    if self.tree.elements[n].widget {
                        self.widget_box(n)
                    } else {
                        self.computed.get(n).map(|style| style.box_cells)
                    }
                });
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

    /// Cascades the rules of `target` into `style`, with `custom_overrides` (animated custom
    /// properties) winning over declared custom values. Returns the winning declarations.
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
        custom_overrides: &BTreeMap<CustomName, CustomValue>,
    ) -> BTreeMap<String, Value> {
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
            if let Some(value) = custom_overrides.get(&decl.name) {
                customs.insert(
                    decl.name.clone(),
                    CustomSlot {
                        value: value.clone(),
                        set: true,
                    },
                );
                continue;
            }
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
            if matches!(spec.name, "animation" | "transition") {
                continue;
            }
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
        winners
    }
}

/// The per-element context the timeline evaluates keyframe values in.
#[derive(Clone, Copy)]
struct MotionCx {
    env: StyleEnv,
    containing: CellBox,
    container: CellBox,
    parent_font: i32,
}
