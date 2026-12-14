//! Portable plan of one native page (ACC-001, ACC-002).
//!
//! Each desktop page (Settings, Editor, Gallery) is described as an ordered list of
//! [`PlannedControl`]s projected from the `ascii-ui` view models and their accessibility nodes.
//! The Win32 renderer only creates what the plan says, in plan order, so:
//!
//! * the native tab order is the plan order, which [`PagePlan::validate`] proves is the model's
//!   focus order;
//! * every native control's accessible name is the node name, exposed the standard Win32 way
//!   (window text for buttons and check boxes, the immediately preceding label for combo boxes,
//!   sliders, entries and lists);
//! * the native role follows from the widget kind ([`WidgetKind::role`]), and
//!   [`PagePlan::access_model`] rebuilds the `ascii-ui` accessibility model from what will be
//!   rendered so the model's own validator checks names, roles, values, bounds, focus order and
//!   disabled help of the real page;
//! * disabled controls keep a visible explanation, and state is never conveyed by colour alone.
//!
//! [`layout`] places the plan for a client size and a [`ControlScale`] (user UI scale times the
//! monitor DPI factor), reflowing to one column and keeping the critical actions pinned through
//! [`plan_critical_actions`]. Nothing here touches Win32.

use std::sync::Arc;

use ascii_ui::access_policy::{
    Arrangement, ControlScale, CriticalAction, LayoutError, LayoutPlan, plan_critical_actions,
};
use ascii_ui::accessibility::model::{
    AccessNode, AccessibilityIssue, ControlClass, KeyAction, ModalSpec, UiAccessibilityModel,
};

/// Maximum controls one page plan may hold (a Settings section has well under this).
pub const MAX_PLANNED_CONTROLS: usize = 512;
/// Maximum entries of one native list.
pub const MAX_LIST_ENTRIES: usize = 4096;
/// Logical width of a critical action button.
pub const ACTION_MIN_WIDTH: u32 = 112;
/// Logical height of a critical action button.
pub const ACTION_MIN_HEIGHT: u32 = 30;

/// A colour still drawn as an ASCII thumbnail: one cell per character with its foreground.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AsciiThumbnail {
    pub columns: usize,
    pub rows: usize,
    /// Row-major characters, `columns * rows` long.
    pub characters: Vec<char>,
    /// Row-major foreground colours (RGB), `columns * rows` long.
    pub colors: Vec<[u8; 3]>,
}

impl AsciiThumbnail {
    /// Builds a thumbnail; `None` when the cell vectors do not match the grid.
    #[must_use]
    pub fn new(
        columns: usize,
        rows: usize,
        characters: Vec<char>,
        colors: Vec<[u8; 3]>,
    ) -> Option<Self> {
        let cells = columns.checked_mul(rows)?;
        (cells > 0 && characters.len() == cells && colors.len() == cells).then_some(Self {
            columns,
            rows,
            characters,
            colors,
        })
    }

    /// One row as text.
    #[must_use]
    pub fn row_text(&self, row: usize) -> String {
        self.characters
            .chunks(self.columns)
            .nth(row)
            .map(|cells| cells.iter().collect())
            .unwrap_or_default()
    }

    /// Whether any cell carries a visible (non-space) glyph.
    #[must_use]
    pub fn has_content(&self) -> bool {
        self.characters.iter().any(|character| *character != ' ')
    }
}

/// One entry of a native list.
#[derive(Clone, Debug, PartialEq)]
pub struct ListEntry {
    /// Stable id of the entry's accessibility node.
    pub id: String,
    /// Accessible text: title plus state stated in words (for example "still image").
    pub text: String,
    /// Thumbnail drawn beside the text; `None` draws the neutral placeholder.
    pub thumbnail: Option<Arc<AsciiThumbnail>>,
}

/// Trackbar position mapping for a numeric slider. Positions `0..=steps` map linearly onto
/// `min..=max` in `step` increments.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SliderScale {
    pub min: f64,
    pub max: f64,
    pub step: f64,
    pub steps: i32,
    pub integer: bool,
}

impl SliderScale {
    /// A scale with a "nice" step (a power of ten) giving at most about a thousand positions
    /// for integers and a hundred-odd for decimals. `None` for empty or non-finite bounds.
    #[must_use]
    pub fn new(min: f64, max: f64, integer: bool) -> Option<Self> {
        if !(min.is_finite() && max.is_finite()) || max <= min {
            return None;
        }
        let range = max - min;
        let target = if integer { 1000.0 } else { 100.0 };
        let mut step = 10_f64.powf((range / target).log10().floor());
        if integer {
            step = step.max(1.0);
        }
        let steps = (range / step).ceil();
        if !(1.0..=1_000_000.0).contains(&steps) {
            return None;
        }
        #[allow(clippy::cast_possible_truncation)]
        Some(Self {
            min,
            max,
            step,
            steps: steps as i32,
            integer,
        })
    }

    /// The trackbar position for `value`, clamped to the range.
    #[must_use]
    pub fn position(&self, value: f64) -> i32 {
        if !value.is_finite() {
            return 0;
        }
        let raw = ((value.clamp(self.min, self.max) - self.min) / self.step).round();
        #[allow(clippy::cast_possible_truncation)]
        let position = raw as i32;
        position.clamp(0, self.steps)
    }

    /// The value at trackbar `position`, rounded to the step's precision and clamped.
    #[must_use]
    pub fn value(&self, position: i32) -> f64 {
        let position = position.clamp(0, self.steps);
        let raw = (self.min + f64::from(position) * self.step).min(self.max);
        if self.integer {
            raw.round()
        } else {
            let decimals = (-self.step.log10()).ceil().max(0.0);
            let factor = 10_f64.powf(decimals);
            (raw * factor).round() / factor
        }
    }
}

/// What native control a planned control becomes.
#[derive(Clone, Debug, PartialEq)]
pub enum WidgetKind {
    /// Section heading (static text, not focusable).
    Heading,
    /// Explanatory paragraph (static text, not focusable).
    Text,
    /// Read-only status: `name: value`, announced as status text.
    Status,
    /// Push button; the window text is the accessible name.
    Button,
    /// Check box; the window text is the accessible name.
    Toggle { checked: bool },
    /// Drop-down list; the preceding label is the accessible name.
    Choice {
        options: Vec<String>,
        selected: Option<usize>,
    },
    /// Trackbar; the preceding label is the accessible name.
    Slider { scale: SliderScale, position: i32 },
    /// Numeric entry with an up-down buddy (spin button).
    NumberEntry,
    /// Single-line text entry.
    TextEntry,
    /// List of entries with ASCII thumbnails.
    List {
        entries: Vec<ListEntry>,
        selected: Option<usize>,
    },
    /// A modal group: while present, every control outside it is disabled, Escape activates
    /// `cancel` and focus returns to `restores_focus_to` afterwards.
    ModalGroup {
        members: Vec<String>,
        cancel: String,
        restores_focus_to: Option<String>,
    },
    /// A monospace ASCII still (draft preview); not focusable.
    Preview {
        thumbnail: Option<Arc<AsciiThumbnail>>,
    },
}

impl WidgetKind {
    /// The `ascii-ui` control class this native widget exposes.
    #[must_use]
    pub const fn class(&self) -> Option<ControlClass> {
        Some(match self {
            Self::Status => ControlClass::Status,
            Self::Button => ControlClass::Button,
            Self::Toggle { .. } => ControlClass::Toggle,
            Self::Choice { .. } => ControlClass::Choice,
            Self::Slider { .. } => ControlClass::Slider,
            Self::NumberEntry => ControlClass::NumericEntry,
            Self::TextEntry => ControlClass::TextInput,
            Self::List { .. } => ControlClass::ListItem,
            Self::ModalGroup { .. } => ControlClass::Dialog,
            Self::Heading | Self::Text | Self::Preview { .. } => return None,
        })
    }

    /// Whether the control takes keyboard focus (a Win32 tab stop).
    #[must_use]
    pub const fn focusable(&self) -> bool {
        matches!(
            self,
            Self::Button
                | Self::Toggle { .. }
                | Self::Choice { .. }
                | Self::Slider { .. }
                | Self::NumberEntry
                | Self::TextEntry
                | Self::List { .. }
        )
    }

    /// Whether the accessible name comes from a separate label drawn just before the control
    /// (the standard Win32 rule for combo boxes, trackbars, edits and list boxes).
    #[must_use]
    pub const fn labelled_by_preceding_static(&self) -> bool {
        matches!(
            self,
            Self::Choice { .. }
                | Self::Slider { .. }
                | Self::NumberEntry
                | Self::TextEntry
                | Self::List { .. }
        )
    }

    /// The Win32 window class the renderer creates for this kind.
    #[must_use]
    pub const fn native_class(&self) -> &'static str {
        match self {
            Self::Heading | Self::Text | Self::Status | Self::Preview { .. } => "Static",
            Self::Button | Self::Toggle { .. } | Self::ModalGroup { .. } => "Button",
            Self::Choice { .. } => "ComboBox",
            Self::Slider { .. } => "msctls_trackbar32",
            Self::NumberEntry | Self::TextEntry => "Edit",
            Self::List { .. } => "ListBox",
        }
    }

    /// Same native shape (kind and option/entry layout), so the renderer may update in place.
    #[must_use]
    pub fn same_shape(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Choice { options: a, .. }, Self::Choice { options: b, .. }) => a == b,
            (Self::Slider { scale: a, .. }, Self::Slider { scale: b, .. }) => a == b,
            (Self::List { entries: a, .. }, Self::List { entries: b, .. }) => {
                a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.id == b.id)
            }
            (Self::ModalGroup { members: a, .. }, Self::ModalGroup { members: b, .. }) => a == b,
            _ => std::mem::discriminant(self) == std::mem::discriminant(other),
        }
    }
}

/// One control of a page.
#[derive(Clone, Debug, PartialEq)]
pub struct PlannedControl {
    /// Stable id: the accessibility node id. Events and focus retention use it.
    pub id: String,
    pub kind: WidgetKind,
    /// Accessible name.
    pub name: String,
    /// Current value text (entries, status) or the state stated in words.
    pub value: String,
    /// Visible help under the control: the disabled explanation, state text or description.
    pub help: Option<String>,
    pub enabled: bool,
    /// Model focus order of a focusable control.
    pub focus_order: Option<u32>,
    /// Numeric bounds announced with the control.
    pub bounds: Option<(f64, f64)>,
    /// The state is also drawn with colour; `value`/`help` carry it in text.
    pub color_coded: bool,
}

impl PlannedControl {
    /// A non-interactive heading.
    #[must_use]
    pub fn heading(id: &str, text: &str) -> Self {
        Self::static_text(id, WidgetKind::Heading, text)
    }

    /// A non-interactive paragraph.
    #[must_use]
    pub fn text(id: &str, text: &str) -> Self {
        Self::static_text(id, WidgetKind::Text, text)
    }

    fn static_text(id: &str, kind: WidgetKind, text: &str) -> Self {
        Self {
            id: id.to_owned(),
            kind,
            name: text.to_owned(),
            value: String::new(),
            help: None,
            enabled: true,
            focus_order: None,
            bounds: None,
            color_coded: false,
        }
    }

    /// Projects an `ascii-ui` accessibility node onto a native widget of `kind`. The name,
    /// value, bounds, focus order and disabled state come from the node; the visible help is
    /// the disabled explanation when disabled, else the state text.
    #[must_use]
    pub fn from_node(node: &AccessNode, kind: WidgetKind) -> Self {
        let help = if node.disabled {
            node.disabled_help.clone()
        } else {
            node.state_text.clone().filter(|text| !text.is_empty())
        };
        Self {
            id: node.id.clone(),
            name: node.name.clone(),
            value: node.value.clone().unwrap_or_default(),
            help,
            enabled: !node.disabled,
            focus_order: kind.focusable().then_some(node.focus_order).flatten(),
            bounds: node.bounds,
            color_coded: node.color_coded,
            kind,
        }
    }

    /// A push button.
    #[must_use]
    pub fn button(id: &str, name: &str, order: u32, disabled_help: Option<String>) -> Self {
        Self {
            id: id.to_owned(),
            kind: WidgetKind::Button,
            name: name.to_owned(),
            value: String::new(),
            enabled: disabled_help.is_none(),
            help: disabled_help,
            focus_order: Some(order),
            bounds: None,
            color_coded: false,
        }
    }

    /// A status line.
    #[must_use]
    pub fn status(id: &str, name: &str, value: &str) -> Self {
        Self {
            id: id.to_owned(),
            kind: WidgetKind::Status,
            name: name.to_owned(),
            value: value.to_owned(),
            help: None,
            enabled: true,
            focus_order: None,
            bounds: None,
            color_coded: false,
        }
    }

    /// Text the native control displays as its window text.
    #[must_use]
    pub fn window_text(&self) -> String {
        match &self.kind {
            WidgetKind::Status if !self.value.is_empty() => {
                format!("{}: {}", self.name, self.value)
            }
            WidgetKind::NumberEntry | WidgetKind::TextEntry => self.value.clone(),
            WidgetKind::Choice { .. }
            | WidgetKind::Slider { .. }
            | WidgetKind::List { .. }
            | WidgetKind::Preview { .. } => String::new(),
            _ => self.name.clone(),
        }
    }

    /// The accessibility node the rendered control exposes.
    #[must_use]
    pub fn access_node(&self) -> Option<AccessNode> {
        let class = self.kind.class()?;
        let mut node = AccessNode::new(&self.id, class, &self.name, self.focus_order.unwrap_or(0));
        node.focus_order = self.focus_order;
        if !self.value.is_empty() || node.value.is_some() {
            node.value = Some(self.value.clone());
        }
        node.bounds = self.bounds;
        node.disabled = !self.enabled;
        node.disabled_help = (!self.enabled).then(|| self.help.clone()).flatten();
        node.color_coded = self.color_coded;
        node.state_text = (self.color_coded && !self.value.is_empty())
            .then(|| self.value.clone())
            .or_else(|| self.help.clone());
        if let WidgetKind::ModalGroup { .. } = self.kind {
            node.keyboard = vec![KeyAction::Activate, KeyAction::Dismiss];
        }
        Some(node)
    }
}

/// A complete page.
#[derive(Clone, Debug, PartialEq)]
pub struct PagePlan {
    pub title: String,
    /// Scrollable content, in focus order.
    pub controls: Vec<PlannedControl>,
    /// Pinned critical actions, most important first (for example Save, Discard).
    pub actions: Vec<PlannedControl>,
    /// Private window titles that must never be announced.
    pub private_titles: Vec<String>,
}

/// Why a plan cannot be rendered.
#[derive(Clone, Debug, PartialEq)]
pub enum PlanError {
    TooManyControls,
    DuplicateId(String),
    /// A focusable control has no focus order.
    MissingFocusOrder(String),
    /// Native tab order (plan order) disagrees with the model's focus order.
    FocusOrderNotIncreasing(String),
    TooManyListEntries(String),
    /// The model validator reported issues for what would be rendered.
    Accessibility(Vec<AccessibilityIssue>),
}

impl std::fmt::Display for PlanError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooManyControls => write!(formatter, "more than {MAX_PLANNED_CONTROLS} controls"),
            Self::DuplicateId(id) => write!(formatter, "control id {id} is used twice"),
            Self::MissingFocusOrder(id) => write!(formatter, "{id} cannot be reached by keyboard"),
            Self::FocusOrderNotIncreasing(id) => {
                write!(formatter, "{id} is out of keyboard focus order")
            }
            Self::TooManyListEntries(id) => {
                write!(formatter, "{id} has more than {MAX_LIST_ENTRIES} entries")
            }
            Self::Accessibility(issues) => {
                write!(formatter, "{} accessibility issue(s)", issues.len())?;
                for issue in issues.iter().take(3) {
                    write!(formatter, "; {}: {:?}", issue.id, issue.kind)?;
                }
                Ok(())
            }
        }
    }
}

impl PagePlan {
    /// Content then actions, in native creation (and tab) order.
    pub fn all(&self) -> impl Iterator<Item = &PlannedControl> {
        self.controls.iter().chain(self.actions.iter())
    }

    /// The control with `id`.
    #[must_use]
    pub fn find(&self, id: &str) -> Option<&PlannedControl> {
        self.all().find(|control| control.id == id)
    }

    /// The active modal group, if any.
    #[must_use]
    pub fn modal(&self) -> Option<&PlannedControl> {
        self.all()
            .find(|control| matches!(control.kind, WidgetKind::ModalGroup { .. }))
    }

    /// The `ascii-ui` accessibility model of exactly what the renderer will create.
    #[must_use]
    pub fn access_model(&self) -> UiAccessibilityModel {
        let mut model = UiAccessibilityModel {
            private_titles: self.private_titles.clone(),
            ..UiAccessibilityModel::default()
        };
        for control in self.all() {
            if let WidgetKind::ModalGroup {
                members,
                cancel,
                restores_focus_to,
            } = &control.kind
            {
                model.modals.push(ModalSpec {
                    id: control.id.clone(),
                    name: control.name.clone(),
                    escape_dismisses: true,
                    cancel_control: Some(cancel.clone()),
                    restores_focus_to: restores_focus_to.clone(),
                    parent: None,
                    members: members.clone(),
                });
                // The group is a container, not a focus stop of its own.
                continue;
            }
            if let WidgetKind::List { entries, selected } = &control.kind {
                // Each entry is exposed as a list item of the native list.
                for (index, entry) in entries.iter().enumerate() {
                    let mut node = AccessNode::new(
                        &entry.id,
                        ControlClass::ListItem,
                        &entry.text,
                        control.focus_order.unwrap_or(0),
                    );
                    // Items share the list's tab stop and are reached with the arrow keys; they
                    // take consecutive orders reserved by `renumber_focus`.
                    node.focus_order = control
                        .focus_order
                        .map(|order| order + u32::try_from(index).unwrap_or(u32::MAX));
                    node.disabled = !control.enabled;
                    node.disabled_help = (!control.enabled).then(|| control.help.clone()).flatten();
                    node.state_text = Some(if *selected == Some(index) {
                        "selected".to_owned()
                    } else {
                        "not selected".to_owned()
                    });
                    model.nodes.push(node);
                }
                continue;
            }
            if let Some(node) = control.access_node() {
                model.nodes.push(node);
            }
        }
        model
    }

    /// Checks size limits, unique ids, that native tab order equals the model focus order, and
    /// that the model validator accepts what will be rendered.
    pub fn validate(&self) -> Result<(), PlanError> {
        if self.controls.len() + self.actions.len() > MAX_PLANNED_CONTROLS {
            return Err(PlanError::TooManyControls);
        }
        let mut seen = std::collections::BTreeSet::new();
        let mut last_order: Option<u32> = None;
        for control in self.all() {
            if !seen.insert(control.id.as_str()) {
                return Err(PlanError::DuplicateId(control.id.clone()));
            }
            if let WidgetKind::List { entries, .. } = &control.kind
                && entries.len() > MAX_LIST_ENTRIES
            {
                return Err(PlanError::TooManyListEntries(control.id.clone()));
            }
            if control.kind.focusable() {
                let Some(order) = control.focus_order else {
                    return Err(PlanError::MissingFocusOrder(control.id.clone()));
                };
                if last_order.is_some_and(|last| order <= last) {
                    return Err(PlanError::FocusOrderNotIncreasing(control.id.clone()));
                }
                last_order = Some(order + list_span(&control.kind) - 1);
            }
        }
        let issues = self.access_model().validate();
        if issues.is_empty() {
            Ok(())
        } else {
            Err(PlanError::Accessibility(issues))
        }
    }

    /// Renumbers focus orders consecutively from `first` in plan order (content, then
    /// actions), so concatenated model fragments keep a single increasing order.
    pub fn renumber_focus(&mut self, first: u32) {
        let mut order = first;
        for control in self.controls.iter_mut().chain(self.actions.iter_mut()) {
            if control.kind.focusable() {
                control.focus_order = Some(order);
                order += list_span(&control.kind);
            } else {
                control.focus_order = None;
            }
        }
    }

    /// Disables every control outside the active modal group, with an explanation, so Tab and
    /// pointer input stay inside the modal (the native focus trap).
    pub fn apply_modal_trap(&mut self) {
        let Some(WidgetKind::ModalGroup { members, .. }) =
            self.modal().map(|modal| modal.kind.clone())
        else {
            return;
        };
        for control in self.controls.iter_mut().chain(self.actions.iter_mut()) {
            if control.kind.focusable() && !members.contains(&control.id) && control.enabled {
                control.enabled = false;
                control.help = Some("Answer the open prompt first.".to_owned());
            }
        }
    }
}

/// Focus orders a control occupies: one, or one per entry for a list (its items).
fn list_span(kind: &WidgetKind) -> u32 {
    match kind {
        WidgetKind::List { entries, .. } => u32::try_from(entries.len().max(1)).unwrap_or(u32::MAX),
        _ => 1,
    }
}

/// A rectangle in physical pixels relative to the page's content origin.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PixelRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl PixelRect {
    #[must_use]
    pub const fn bottom(&self) -> i32 {
        self.y + self.height
    }

    #[must_use]
    pub const fn right(&self) -> i32 {
        self.x + self.width
    }

    #[must_use]
    pub const fn overlaps(&self, other: &Self) -> bool {
        self.x < other.right()
            && other.x < self.right()
            && self.y < other.bottom()
            && other.y < self.bottom()
    }
}

/// Where one control's parts go.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PlacedControl {
    /// Separate label (accessible name) for labelled kinds.
    pub label: Option<PixelRect>,
    pub control: PixelRect,
    /// Visible help/explanation under the control.
    pub help: Option<PixelRect>,
}

/// A page laid out for one client size and scale.
#[derive(Clone, Debug, PartialEq)]
pub struct PageLayout {
    /// One entry per `plan.controls` item (scrollable content coordinates).
    pub content: Vec<PlacedControl>,
    /// Total content height in pixels (the scroll extent).
    pub content_height: i32,
    /// Height of the visible content viewport above the pinned action bar.
    pub viewport_height: i32,
    /// One entry per `plan.actions` item (client coordinates), `None` for overflowed actions.
    pub actions: Vec<Option<PixelRect>>,
    /// The "More actions" button rectangle when some actions overflow into a menu.
    pub more_actions: Option<PixelRect>,
    pub action_plan: LayoutPlan,
}

/// Measures wrapped text: `(text, width_px, heading) -> height_px`.
pub type Measure<'a> = &'a dyn Fn(&str, i32, bool) -> i32;

/// Logical (96 DPI, scale 1.0) metrics.
mod metrics {
    pub const MARGIN: f64 = 14.0;
    pub const GAP: f64 = 6.0;
    pub const SECTION_GAP: f64 = 14.0;
    pub const BUTTON: f64 = 30.0;
    pub const TOGGLE: f64 = 26.0;
    pub const CHOICE: f64 = 28.0;
    pub const SLIDER: f64 = 32.0;
    pub const ENTRY: f64 = 26.0;
    pub const LIST_ROW: f64 = 112.0;
    pub const LIST_MAX_ROWS: f64 = 4.0;
    pub const PREVIEW: f64 = 150.0;
    pub const MIN_WIDTH: f64 = 220.0;
    pub const ACTION_GAP: f64 = 8.0;
}

#[allow(clippy::cast_possible_truncation)]
fn px(value: f64, factor: f64) -> i32 {
    (value * factor).round() as i32
}

/// Lays `plan` out for a client area of `width` x `height` physical pixels.
///
/// Content flows in one column whose width follows the window (no horizontal scrolling at any
/// scale: text wraps and is measured with `measure`). The critical actions are pinned to the
/// bottom: in a row when they fit, else stacked, else the first two stay visible and the rest
/// move to a keyboard-reachable "More actions" menu. A window too small for the two primary
/// actions is an error, never silent clipping.
pub fn layout(
    plan: &PagePlan,
    width: i32,
    height: i32,
    scale: ControlScale,
    measure: Measure<'_>,
) -> Result<PageLayout, LayoutError> {
    use metrics::*;
    let factor = scale.factor();
    let margin = px(MARGIN, factor);
    let gap = px(GAP, factor);
    let column = (width - 2 * margin).max(px(MIN_WIDTH, factor));
    let wrapped = |text: &str, heading: bool| measure(text, column, heading).max(1);

    let critical: Vec<CriticalAction> = plan
        .actions
        .iter()
        .map(|_| CriticalAction {
            name: "action",
            min_width: ACTION_MIN_WIDTH,
            min_height: ACTION_MIN_HEIGHT,
        })
        .collect();
    let bar_width = u32::try_from((width - 2 * margin).max(1)).unwrap_or(1);
    let bar_height = u32::try_from((height / 2).max(1)).unwrap_or(1);
    let (action_plan, visible_count) = if critical.is_empty() {
        (
            LayoutPlan {
                arrangement: Arrangement::Row,
                visible: Vec::new(),
                overflow: Vec::new(),
            },
            0,
        )
    } else {
        let action_plan = plan_critical_actions(&critical, scale, bar_width, bar_height)?;
        let visible = action_plan.visible.len();
        (action_plan, visible)
    };
    let overflow = plan.actions.len() - visible_count;
    let button_w = px(f64::from(ACTION_MIN_WIDTH), factor);
    let button_h = px(f64::from(ACTION_MIN_HEIGHT), factor);
    let action_gap = px(ACTION_GAP, factor);
    let slots = visible_count + usize::from(overflow > 0);
    let slots_i32 = i32::try_from(slots).unwrap_or(i32::MAX);
    let bar_inner = match action_plan.arrangement {
        Arrangement::Row if slots > 0 => button_h,
        Arrangement::Stacked if slots > 0 => slots_i32 * button_h + (slots_i32 - 1) * action_gap,
        _ => 0,
    };
    let bar_total = if slots > 0 { bar_inner + 2 * margin } else { 0 };
    let viewport_height = (height - bar_total).max(0);
    let mut actions = Vec::with_capacity(plan.actions.len());
    let mut more_actions = None;
    let bar_top = viewport_height + margin;
    for slot in 0..slots {
        let slot_i32 = i32::try_from(slot).unwrap_or(i32::MAX);
        let rect = match action_plan.arrangement {
            Arrangement::Row => PixelRect {
                x: margin + slot_i32 * (button_w + action_gap),
                y: bar_top,
                width: button_w,
                height: button_h,
            },
            Arrangement::Stacked => PixelRect {
                x: margin,
                y: bar_top + slot_i32 * (button_h + action_gap),
                width: (width - 2 * margin).max(button_w),
                height: button_h,
            },
        };
        if slot < visible_count {
            actions.push(Some(rect));
        } else {
            more_actions = Some(rect);
        }
    }
    actions.resize(plan.actions.len(), None);

    let mut y = margin;
    let mut content = Vec::with_capacity(plan.controls.len());
    for (index, control) in plan.controls.iter().enumerate() {
        let mut placed = PlacedControl::default();
        if matches!(control.kind, WidgetKind::Heading) && index > 0 {
            y += px(SECTION_GAP, factor);
        }
        if control.kind.labelled_by_preceding_static() {
            let label_height = wrapped(&control.name, false);
            placed.label = Some(PixelRect {
                x: margin,
                y,
                width: column,
                height: label_height,
            });
            y += label_height + gap / 2;
        }
        let control_height = match &control.kind {
            WidgetKind::Heading => wrapped(&control.window_text(), true),
            WidgetKind::Text | WidgetKind::Status => wrapped(&control.window_text(), false),
            WidgetKind::Button => px(BUTTON, factor).max(wrapped(&control.name, false) + gap),
            WidgetKind::Toggle { .. } => px(TOGGLE, factor).max(wrapped(&control.name, false)),
            WidgetKind::Choice { .. } => px(CHOICE, factor),
            WidgetKind::Slider { .. } => px(SLIDER, factor),
            WidgetKind::NumberEntry | WidgetKind::TextEntry => px(ENTRY, factor),
            WidgetKind::List { entries, .. } => {
                #[allow(clippy::cast_precision_loss)]
                let rows = (entries.len().max(1) as f64).min(LIST_MAX_ROWS);
                px(LIST_ROW * rows, factor) + 4
            }
            WidgetKind::ModalGroup { .. } => wrapped(&control.name, true) + gap,
            WidgetKind::Preview { .. } => px(PREVIEW, factor),
        };
        let control_width = match control.kind {
            WidgetKind::Button => column.min(px(260.0, factor)).max(
                // Long button text still fits on its own.
                px(96.0, factor),
            ),
            WidgetKind::NumberEntry => column.min(px(200.0, factor)),
            _ => column,
        };
        placed.control = PixelRect {
            x: margin,
            y,
            width: control_width,
            height: control_height,
        };
        y += control_height;
        if let Some(help) = control.help.as_deref().filter(|help| !help.is_empty()) {
            let help_height = wrapped(help, false);
            placed.help = Some(PixelRect {
                x: margin,
                y: y + gap / 2,
                width: column,
                height: help_height,
            });
            y += gap / 2 + help_height;
        }
        y += gap;
        content.push(placed);
    }
    Ok(PageLayout {
        content,
        content_height: y + margin,
        viewport_height,
        actions,
        more_actions,
        action_plan,
    })
}

/// Contrast ratio of two sRGB colours (WCAG 2.x relative luminance).
#[must_use]
pub fn contrast_ratio(a: [u8; 3], b: [u8; 3]) -> f64 {
    fn channel(value: u8) -> f64 {
        let c = f64::from(value) / 255.0;
        if c <= 0.039_28 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    }
    let luminance =
        |c: [u8; 3]| 0.2126 * channel(c[0]) + 0.7152 * channel(c[1]) + 0.0722 * channel(c[2]);
    let (la, lb) = (luminance(a), luminance(b));
    let (light, dark) = if la > lb { (la, lb) } else { (lb, la) };
    (light + 0.05) / (dark + 0.05)
}

/// Chrome colours of the page windows. Artwork (thumbnail glyph colours) is never recoloured,
/// except that high contrast draws thumbnails in the text colour so glyphs stay legible.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Palette {
    pub background: [u8; 3],
    pub text: [u8; 3],
    pub disabled_text: [u8; 3],
    pub focus: [u8; 3],
    pub thumbnail_background: [u8; 3],
    /// Whether thumbnails keep their artwork colours.
    pub artwork_colors: bool,
}

impl Palette {
    pub const LIGHT: Self = Self {
        background: [255, 255, 255],
        text: [26, 26, 26],
        disabled_text: [95, 95, 95],
        focus: [0, 95, 184],
        thumbnail_background: [12, 12, 16],
        artwork_colors: true,
    };
    pub const DARK: Self = Self {
        background: [32, 32, 32],
        text: [240, 240, 240],
        disabled_text: [170, 170, 170],
        focus: [96, 205, 255],
        thumbnail_background: [0, 0, 0],
        artwork_colors: true,
    };
    /// Application high contrast (user `accessibility.high-contrast = on` while the system
    /// theme is not high contrast): white on black with a yellow focus ring.
    pub const HIGH_CONTRAST: Self = Self {
        background: [0, 0, 0],
        text: [255, 255, 255],
        disabled_text: [192, 192, 192],
        focus: [255, 255, 0],
        thumbnail_background: [0, 0, 0],
        artwork_colors: false,
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn measure(text: &str, width: i32, heading: bool) -> i32 {
        // 7 px per character, 16 px lines (20 for headings), like Segoe UI 9pt at 96 DPI.
        let per_line = (width / 7).max(1) as usize;
        let lines = text
            .split('\n')
            .map(|line| line.chars().count().div_ceil(per_line).max(1))
            .sum::<usize>() as i32;
        lines * if heading { 20 } else { 16 }
    }

    fn sample_plan() -> PagePlan {
        let mut toggle = AccessNode::new("a.toggle", ControlClass::Toggle, "Preview motion", 3);
        toggle.state_text = Some("default".to_owned());
        let mut choice =
            AccessNode::new("a.choice", ControlClass::Choice, "Theme", 4).with_value("system");
        choice.disabled = true;
        choice.disabled_help = Some("Enforced by policy.".to_owned());
        let slider = AccessNode::new("a.slider", ControlClass::Slider, "UI scale", 5)
            .with_value("1")
            .with_bounds(0.75, 2.5);
        let scale = SliderScale::new(0.75, 2.5, false).unwrap();
        PagePlan {
            title: "Settings".to_owned(),
            controls: vec![
                PlannedControl::heading("h", "Accessibility and interface"),
                PlannedControl::from_node(&toggle, WidgetKind::Toggle { checked: false }),
                PlannedControl::from_node(
                    &choice,
                    WidgetKind::Choice {
                        options: vec!["system".into(), "dark".into(), "light".into()],
                        selected: Some(0),
                    },
                ),
                PlannedControl::from_node(
                    &slider,
                    WidgetKind::Slider {
                        scale,
                        position: scale.position(1.0),
                    },
                ),
                PlannedControl::status("s", "Status", "No unsaved changes"),
            ],
            actions: vec![
                PlannedControl::button("save", "Save", 10, None),
                PlannedControl::button("discard", "Discard", 11, None),
                PlannedControl::button("reset", "Reset section", 12, None),
            ],
            private_titles: Vec::new(),
        }
    }

    #[test]
    fn slider_scale_maps_positions_to_nice_steps_and_back() {
        let decimal = SliderScale::new(0.75, 2.5, false).unwrap();
        assert!((decimal.step - 0.01).abs() < 1e-12);
        assert_eq!(decimal.steps, 175);
        assert_eq!(decimal.position(1.0), 25);
        assert!((decimal.value(25) - 1.0).abs() < 1e-12);
        assert!((decimal.value(10_000) - 2.5).abs() < 1e-12, "clamped high");
        assert!((decimal.value(-4) - 0.75).abs() < 1e-12, "clamped low");
        assert_eq!(decimal.position(f64::NAN), 0);
        let integer = SliderScale::new(0.0, 1_000_000.0, true).unwrap();
        assert_eq!(integer.step, 1000.0);
        assert_eq!(integer.steps, 1000);
        assert_eq!(integer.value(1), 1000.0);
        let small = SliderScale::new(1.0, 60.0, true).unwrap();
        assert_eq!(small.step, 1.0);
        assert_eq!(small.value(19), 20.0);
        assert!(SliderScale::new(1.0, 1.0, true).is_none());
        assert!(SliderScale::new(f64::NEG_INFINITY, 1.0, false).is_none());
    }

    #[test]
    fn plan_projects_node_name_value_focus_and_disabled_help() {
        let plan = sample_plan();
        plan.validate().expect("valid plan");
        let choice = plan.find("a.choice").unwrap();
        assert!(!choice.enabled);
        assert_eq!(choice.help.as_deref(), Some("Enforced by policy."));
        assert_eq!(choice.kind.native_class(), "ComboBox");
        assert!(choice.kind.labelled_by_preceding_static());
        let toggle = plan.find("a.toggle").unwrap();
        assert_eq!(toggle.window_text(), "Preview motion");
        assert_eq!(toggle.kind.native_class(), "Button");
        let status = plan.find("s").unwrap();
        assert_eq!(status.window_text(), "Status: No unsaved changes");
        let model = plan.access_model();
        assert!(model.validate().is_empty(), "{:?}", model.validate());
        assert_eq!(model.nodes.len(), 7, "headings are not exposed as controls");
    }

    #[test]
    fn validate_rejects_tab_order_that_disagrees_with_focus_order() {
        let mut plan = sample_plan();
        plan.controls.swap(1, 3);
        assert_eq!(
            plan.validate(),
            Err(PlanError::FocusOrderNotIncreasing("a.choice".to_owned()))
        );
        plan.renumber_focus(1);
        plan.validate().expect("renumbered plan is in order");
        let mut duplicate = sample_plan();
        duplicate.actions[1].id = "save".to_owned();
        assert_eq!(
            duplicate.validate(),
            Err(PlanError::DuplicateId("save".to_owned()))
        );
        let mut unnamed = sample_plan();
        unnamed.actions[0].name.clear();
        assert!(matches!(
            unnamed.validate(),
            Err(PlanError::Accessibility(_))
        ));
    }

    #[test]
    fn modal_trap_disables_everything_outside_the_prompt_with_an_explanation() {
        let mut plan = sample_plan();
        plan.controls.push(PlannedControl {
            id: "prompt".to_owned(),
            kind: WidgetKind::ModalGroup {
                members: vec!["prompt.stay".to_owned()],
                cancel: "prompt.stay".to_owned(),
                restores_focus_to: Some("save".to_owned()),
            },
            name: "Unsaved changes".to_owned(),
            value: String::new(),
            help: None,
            enabled: true,
            focus_order: None,
            bounds: None,
            color_coded: false,
        });
        plan.controls
            .push(PlannedControl::button("prompt.stay", "Stay", 0, None));
        plan.renumber_focus(1);
        plan.apply_modal_trap();
        plan.validate().expect("trapped plan stays valid");
        for control in plan.all().filter(|control| control.kind.focusable()) {
            assert_eq!(
                control.enabled,
                control.id == "prompt.stay",
                "{}",
                control.id
            );
            if !control.enabled {
                assert!(control.help.is_some());
            }
        }
        let model = plan.access_model();
        assert_eq!(model.modals.len(), 1);
        assert_eq!(
            model.modals[0].cancel_control.as_deref(),
            Some("prompt.stay")
        );
    }

    #[test]
    fn layout_reflows_at_200_percent_without_overlap_or_horizontal_overflow() {
        let plan = sample_plan();
        for (ui_scale, dpi) in [(1.0, 1.0), (1.0, 2.0), (2.5, 1.0), (2.0, 2.0)] {
            let scale = ControlScale::new(ui_scale, dpi).unwrap();
            let factor = scale.factor();
            let width = (520.0 * dpi) as i32;
            let height = (640.0 * dpi) as i32;
            let laid = layout(&plan, width, height, scale, &measure).expect("fits");
            let mut rects = Vec::new();
            for placed in &laid.content {
                rects.extend(placed.label);
                rects.push(placed.control);
                rects.extend(placed.help);
            }
            for (index, rect) in rects.iter().enumerate() {
                assert!(rect.width > 0 && rect.height > 0);
                for other in &rects[index + 1..] {
                    assert!(!rect.overlaps(other), "{rect:?} overlaps {other:?}");
                }
            }
            let min_column = (220.0 * factor).round() as i32;
            for placed in &laid.content {
                assert!(
                    placed.control.right() <= width.max(min_column + (28.0 * factor) as i32),
                    "no horizontal overflow beyond the minimum column"
                );
            }
            // Pinned actions never overlap the content viewport.
            for rect in laid.actions.iter().flatten() {
                assert!(rect.y >= laid.viewport_height);
                assert!(rect.bottom() <= height);
            }
            assert!(laid.actions[0].is_some() && laid.actions[1].is_some());
        }
    }

    #[test]
    fn small_window_overflows_secondary_actions_but_keeps_the_primary_two() {
        let plan = sample_plan();
        let scale = ControlScale::new(2.0, 1.0).unwrap();
        // Too narrow for a row of three at 2x and too short to stack three.
        let laid = layout(&plan, 300, 340, scale, &measure).expect("primary actions fit");
        assert_eq!(laid.action_plan.arrangement, Arrangement::Stacked);
        assert!(laid.actions[0].is_some());
        assert!(laid.actions[1].is_some());
        assert!(laid.actions[2].is_none(), "overflowed into More actions");
        assert!(laid.more_actions.is_some());
        assert_eq!(
            layout(&plan, 120, 60, scale, &measure),
            Err(LayoutError::WindowTooSmall),
            "never silently clipped"
        );
    }

    #[test]
    fn palettes_meet_contrast_targets() {
        for (palette, minimum) in [
            (Palette::LIGHT, 4.5),
            (Palette::DARK, 4.5),
            (Palette::HIGH_CONTRAST, 7.0),
        ] {
            assert!(contrast_ratio(palette.text, palette.background) >= minimum);
            assert!(contrast_ratio(palette.disabled_text, palette.background) >= 4.5);
            assert!(contrast_ratio(palette.focus, palette.background) >= 3.0);
        }
        const { assert!(!Palette::HIGH_CONTRAST.artwork_colors) };
        assert!((contrast_ratio([0, 0, 0], [255, 255, 255]) - 21.0).abs() < 0.01);
    }

    #[test]
    fn thumbnail_rejects_mismatched_cells() {
        assert!(AsciiThumbnail::new(2, 2, vec!['a'; 4], vec![[0; 3]; 3]).is_none());
        assert!(AsciiThumbnail::new(0, 2, Vec::new(), Vec::new()).is_none());
        let thumb = AsciiThumbnail::new(2, 2, vec!['a', ' ', ' ', 'b'], vec![[1; 3]; 4]).unwrap();
        assert_eq!(thumb.row_text(1), " b");
        assert!(thumb.has_content());
    }
}
