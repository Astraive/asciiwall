//! Keyboard and accessible-semantics completeness model (ACC-001).
//!
//! [`UiAccessibilityModel`] describes what every control exposes to a native accessibility tree
//! (name, role, value, bounds, focus order, keyboard operation) and [`UiAccessibilityModel::validate`]
//! reports what is missing. [`FocusManager`] models modal lifecycles (trap only while open, Escape
//! always dismisses, focus returns to the invoker).
//!
//! This validates MODEL COMPLETENESS only. It is not screen-reader certification: no assistive
//! technology was run, and no egui accesskit tree is inspected here.

use std::collections::BTreeSet;
use std::fmt;

use crate::controls::{Availability, ControlInput, EditorControl};
use crate::shell::{FOCUS_ORDER, FocusTarget, SHELL_SHORTCUTS};
use ascii_config::SettingValue;

/// Control classes the model knows how to check.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ControlClass {
    Button,
    Toggle,
    Choice,
    Slider,
    NumericEntry,
    TextInput,
    ListItem,
    Status,
    Dialog,
    /// A custom control: it must declare everything explicitly.
    Custom,
}

/// Accessible role exposed to assistive technology.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Role {
    Button,
    CheckBox,
    ComboBox,
    Slider,
    SpinButton,
    TextInput,
    ListItem,
    Status,
    Dialog,
    Group,
}

impl ControlClass {
    const fn expected_role(self) -> Option<Role> {
        match self {
            Self::Button => Some(Role::Button),
            Self::Toggle => Some(Role::CheckBox),
            Self::Choice => Some(Role::ComboBox),
            Self::Slider => Some(Role::Slider),
            Self::NumericEntry => Some(Role::SpinButton),
            Self::TextInput => Some(Role::TextInput),
            Self::ListItem => Some(Role::ListItem),
            Self::Status => Some(Role::Status),
            Self::Dialog => Some(Role::Dialog),
            Self::Custom => None,
        }
    }

    const fn needs_value(self) -> bool {
        matches!(
            self,
            Self::Toggle
                | Self::Choice
                | Self::Slider
                | Self::NumericEntry
                | Self::TextInput
                | Self::Status
        )
    }

    const fn needs_bounds(self) -> bool {
        matches!(self, Self::Slider | Self::NumericEntry)
    }

    /// Status text is announced, not focused.
    const fn focusable(self) -> bool {
        !matches!(self, Self::Status)
    }

    const fn required_keys(self) -> &'static [KeyAction] {
        match self {
            Self::Button | Self::ListItem | Self::Dialog | Self::Custom => &[KeyAction::Activate],
            Self::Toggle => &[KeyAction::Toggle],
            Self::Choice => &[KeyAction::Navigate],
            Self::Slider => &[KeyAction::Adjust, KeyAction::TypeValue],
            Self::NumericEntry | Self::TextInput => &[KeyAction::TypeValue],
            Self::Status => &[],
        }
    }
}

/// A keyboard operation a control supports without a pointer.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum KeyAction {
    Activate,
    Toggle,
    Navigate,
    /// Arrow/Page keys change a slider value.
    Adjust,
    /// Typed numeric or text entry.
    TypeValue,
    Dismiss,
}

/// One control as exposed to the accessibility tree.
#[derive(Clone, Debug, PartialEq)]
pub struct AccessNode {
    pub id: String,
    pub class: ControlClass,
    pub name: String,
    pub role: Option<Role>,
    pub value: Option<String>,
    pub bounds: Option<(f64, f64)>,
    pub focus_order: Option<u32>,
    pub keyboard: Vec<KeyAction>,
    pub description: Option<String>,
    pub disabled: bool,
    /// Help shown (and announced) while disabled.
    pub disabled_help: Option<String>,
    /// Whether the control also conveys state by colour.
    pub color_coded: bool,
    /// Text or icon semantics that carry the same state without colour.
    pub state_text: Option<String>,
}

impl AccessNode {
    /// A complete node for `class`: standard role and required keyboard actions are filled in.
    #[must_use]
    pub fn new(id: &str, class: ControlClass, name: &str, focus_order: u32) -> Self {
        Self {
            id: id.to_owned(),
            class,
            name: name.to_owned(),
            role: class.expected_role(),
            value: class.needs_value().then(String::new),
            bounds: None,
            focus_order: class.focusable().then_some(focus_order),
            keyboard: class.required_keys().to_vec(),
            description: None,
            disabled: false,
            disabled_help: None,
            color_coded: false,
            state_text: None,
        }
    }

    #[must_use]
    pub fn with_value(mut self, value: &str) -> Self {
        self.value = Some(value.to_owned());
        self
    }

    #[must_use]
    pub const fn with_bounds(mut self, min: f64, max: f64) -> Self {
        self.bounds = Some((min, max));
        self
    }
}

/// A modal dialog declaration.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModalSpec {
    pub id: String,
    pub name: String,
    /// Whether Escape dismisses it.
    pub escape_dismisses: bool,
    /// Id of a visible Cancel/Close control inside the modal.
    pub cancel_control: Option<String>,
    /// Id of the control that regains focus on close.
    pub restores_focus_to: Option<String>,
    /// Parent modal when nested.
    pub parent: Option<String>,
    /// Focusable members, in Tab order.
    pub members: Vec<String>,
}

/// What is wrong with one node or modal.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum IssueKind {
    MissingName,
    MissingRole,
    WrongRole,
    MissingValue,
    MissingBounds,
    InvalidBounds,
    MissingFocusOrder,
    DuplicateFocusOrder,
    MissingKeyboard(KeyAction),
    /// A disabled control does not explain itself.
    DisabledWithoutHelp,
    /// Colour-coded state without text or icon semantics.
    ColorOnlyState,
    /// An accessible name, value or description exposes a path or window title.
    PrivateTextExposed,
    ModalWithoutDismissal,
    ModalWithoutFocusRestore,
    ModalFocusTargetMissing,
    ModalNestedWithoutParent,
    ModalEmpty,
}

/// One validation finding.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AccessibilityIssue {
    pub id: String,
    pub kind: IssueKind,
}

impl fmt::Display for AccessibilityIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {:?}", self.id, self.kind)
    }
}

/// Whether `text` looks like a local path (drive, UNC, home or rooted multi-segment) or contains
/// one of `private_titles` (window titles the host registered).
#[must_use]
pub fn exposes_private_text(text: &str, private_titles: &[String]) -> bool {
    if private_titles
        .iter()
        .any(|title| !title.is_empty() && text.contains(title.as_str()))
    {
        return true;
    }
    let bytes = text.as_bytes();
    let drive = bytes
        .windows(3)
        .any(|w| w[0].is_ascii_alphabetic() && w[1] == b':' && (w[2] == b'\\' || w[2] == b'/'));
    drive
        || text.contains("\\\\")
        || text.contains("~/")
        || text
            .split_whitespace()
            .any(|word| word.starts_with('/') && word[1..].contains('/'))
}

/// The complete accessible description of a screen.
#[derive(Clone, Debug, Default)]
pub struct UiAccessibilityModel {
    pub nodes: Vec<AccessNode>,
    pub modals: Vec<ModalSpec>,
    /// Window titles the host has seen; they must never appear in accessible text.
    pub private_titles: Vec<String>,
}

impl UiAccessibilityModel {
    /// Reports every missing or unsafe semantic. Empty means the MODEL is complete; it says
    /// nothing about real screen-reader behaviour.
    #[must_use]
    pub fn validate(&self) -> Vec<AccessibilityIssue> {
        let mut issues = Vec::new();
        let mut seen_orders = BTreeSet::new();
        for node in &self.nodes {
            let mut add = |kind| {
                issues.push(AccessibilityIssue {
                    id: node.id.clone(),
                    kind,
                });
            };
            if node.name.trim().is_empty() {
                add(IssueKind::MissingName);
            }
            match (node.role, node.class.expected_role()) {
                (None, _) => add(IssueKind::MissingRole),
                (Some(role), Some(expected)) if role != expected => add(IssueKind::WrongRole),
                _ => {}
            }
            if node.class.needs_value() && node.value.is_none() {
                add(IssueKind::MissingValue);
            }
            if node.class.needs_bounds() {
                match node.bounds {
                    None => add(IssueKind::MissingBounds),
                    Some((min, max)) if !(min.is_finite() && max.is_finite() && min <= max) => {
                        add(IssueKind::InvalidBounds);
                    }
                    Some(_) => {}
                }
            }
            if node.class.focusable() {
                match node.focus_order {
                    None => add(IssueKind::MissingFocusOrder),
                    Some(order) if !seen_orders.insert(order) => {
                        add(IssueKind::DuplicateFocusOrder);
                    }
                    Some(_) => {}
                }
                for key in node.class.required_keys() {
                    if !node.keyboard.contains(key) {
                        add(IssueKind::MissingKeyboard(*key));
                    }
                }
            }
            if node.disabled && node.disabled_help.as_deref().is_none_or(str::is_empty) {
                add(IssueKind::DisabledWithoutHelp);
            }
            if node.color_coded && node.state_text.as_deref().is_none_or(str::is_empty) {
                add(IssueKind::ColorOnlyState);
            }
            let leaks = [
                Some(node.name.as_str()),
                node.value.as_deref(),
                node.description.as_deref(),
                node.disabled_help.as_deref(),
                node.state_text.as_deref(),
            ]
            .into_iter()
            .flatten()
            .any(|text| exposes_private_text(text, &self.private_titles));
            if leaks {
                add(IssueKind::PrivateTextExposed);
            }
        }
        for modal in &self.modals {
            self.validate_modal(modal, &mut issues);
        }
        issues
    }

    fn validate_modal(&self, modal: &ModalSpec, issues: &mut Vec<AccessibilityIssue>) {
        let mut add = |kind| {
            issues.push(AccessibilityIssue {
                id: modal.id.clone(),
                kind,
            });
        };
        if modal.name.trim().is_empty() {
            add(IssueKind::MissingName);
        }
        if !modal.escape_dismisses && modal.cancel_control.is_none() {
            add(IssueKind::ModalWithoutDismissal);
        }
        match &modal.restores_focus_to {
            None => add(IssueKind::ModalWithoutFocusRestore),
            Some(target) if !self.nodes.iter().any(|n| &n.id == target) => {
                add(IssueKind::ModalFocusTargetMissing);
            }
            Some(_) => {}
        }
        if modal.members.is_empty() {
            add(IssueKind::ModalEmpty);
        }
        if let Some(parent) = &modal.parent
            && !self.modals.iter().any(|m| &m.id == parent)
        {
            add(IssueKind::ModalNestedWithoutParent);
        }
    }

    /// Nodes for every settings control: sliders also get a typed numeric entry so the value never
    /// depends on a pointer. Labels carry unit and state; help is announced when disabled.
    #[must_use]
    pub fn from_controls(controls: &[EditorControl], first_order: u32) -> Self {
        let mut model = Self::default();
        let mut order = first_order;
        for control in controls {
            let key = control.spec.key;
            let unit = control.unit().label();
            let base = humanize(key);
            let name = if unit.is_empty() {
                base
            } else {
                format!("{base} ({unit})")
            };
            let value = value_text(&control.effective, unit);
            let (class, bounds) = match &control.input {
                ControlInput::IntegerSlider { .. } | ControlInput::NumberSlider { .. } => {
                    (ControlClass::Slider, control.bounds())
                }
                ControlInput::Toggle => (ControlClass::Toggle, None),
                ControlInput::Choice { .. } => (ControlClass::Choice, None),
                ControlInput::Text { .. } => (ControlClass::TextInput, None),
            };
            let mut node = AccessNode::new(key, class, &name, order).with_value(&value);
            order += 1;
            node.bounds = bounds;
            node.description = Some(control.help().to_owned());
            node.disabled_help = match &control.availability {
                Availability::Enabled => None,
                Availability::Disabled { reason } | Availability::NotApplicable { reason } => {
                    node.disabled = true;
                    Some(format!("{}. {reason}", control.help()))
                }
            };
            if let Some((min, max)) = bounds {
                let mut entry = AccessNode::new(
                    &format!("{key}.entry"),
                    ControlClass::NumericEntry,
                    &format!("{name}, type a value"),
                    order,
                )
                .with_value(&value)
                .with_bounds(min, max);
                order += 1;
                entry.disabled = node.disabled;
                entry.disabled_help.clone_from(&node.disabled_help);
                model.nodes.push(node);
                model.nodes.push(entry);
            } else {
                model.nodes.push(node);
            }
        }
        model
    }

    /// Shell navigation, search and status with the visible local shortcut labels (no global
    /// keyboard monitor is needed: every shortcut is `FocusedWindow` scoped).
    #[must_use]
    pub fn shell() -> Self {
        let mut model = Self::default();
        for (index, target) in FOCUS_ORDER.iter().enumerate() {
            let order = u32::try_from(index).unwrap_or(u32::MAX);
            let (id, class, name) = match target {
                FocusTarget::Navigation(page) => (
                    format!("nav.{page:?}").to_lowercase(),
                    ControlClass::Button,
                    format!("{page:?}"),
                ),
                FocusTarget::Search => (
                    "shell.search".to_owned(),
                    ControlClass::TextInput,
                    "Search settings".to_owned(),
                ),
                FocusTarget::Status => (
                    "shell.status".to_owned(),
                    ControlClass::Status,
                    "Status".to_owned(),
                ),
                FocusTarget::Content => (
                    "shell.content".to_owned(),
                    ControlClass::Custom,
                    "Page content".to_owned(),
                ),
            };
            let mut node = AccessNode::new(&id, class, &name, order);
            if class == ControlClass::Custom {
                node.role = Some(Role::Group);
            }
            if class.needs_value() {
                node.value = Some(String::new());
            }
            if let Some(shortcut) = SHELL_SHORTCUTS.iter().find(|s| s.label.ends_with(&name)) {
                node.description = Some(format!("Shortcut {}", shortcut.chord));
            }
            model.nodes.push(node);
        }
        model
    }

    /// The controls the keyboard-only import, preview, Apply, pause/stop, export flow needs, plus
    /// the nonanimated library list, filter and the conflict and error dialogs.
    #[must_use]
    pub fn workflow(first_order: u32) -> Self {
        let steps: [(&str, ControlClass, &str); 10] = [
            ("library.list", ControlClass::ListItem, "Library, list view"),
            ("library.filter", ControlClass::TextInput, "Filter library"),
            ("library.import", ControlClass::Button, "Import"),
            ("editor.preview", ControlClass::Button, "Preview"),
            (
                "editor.apply",
                ControlClass::Button,
                "Apply to selected output",
            ),
            (
                "playback.pause-all",
                ControlClass::Button,
                "Pause all wallpapers",
            ),
            ("playback.stop", ControlClass::Button, "Stop"),
            ("export.start", ControlClass::Button, "Export"),
            ("dialog.cancel", ControlClass::Button, "Cancel"),
            ("dialog.confirm", ControlClass::Button, "Confirm"),
        ];
        let mut model = Self::default();
        for (index, (id, class, name)) in steps.into_iter().enumerate() {
            let order = first_order + u32::try_from(index).unwrap_or(0);
            let mut node = AccessNode::new(id, class, name, order);
            if class.needs_value() {
                node.value = Some(String::new());
            }
            model.nodes.push(node);
        }
        for (id, name) in [
            ("dialog.conflict", "Revision conflict"),
            ("dialog.error", "Import error"),
            ("dialog.confirm-remove", "Confirm removal"),
        ] {
            model.modals.push(ModalSpec {
                id: id.to_owned(),
                name: name.to_owned(),
                escape_dismisses: true,
                cancel_control: Some("dialog.cancel".to_owned()),
                restores_focus_to: Some("library.list".to_owned()),
                parent: None,
                members: vec!["dialog.cancel".to_owned(), "dialog.confirm".to_owned()],
            });
        }
        model
    }

    /// Workflow steps with no node, in flow order. Empty means every step is keyboard reachable.
    #[must_use]
    pub fn flow_gaps(&self) -> Vec<&'static str> {
        const FLOW: [&str; 8] = [
            "library.list",
            "library.filter",
            "library.import",
            "editor.preview",
            "editor.apply",
            "playback.pause-all",
            "playback.stop",
            "export.start",
        ];
        FLOW.into_iter()
            .filter(|id| !self.nodes.iter().any(|n| n.id == *id))
            .collect()
    }

    /// Merges another model, keeping ids unique by dropping duplicates from `other`.
    #[must_use]
    pub fn merged(mut self, other: Self) -> Self {
        for node in other.nodes {
            if !self.nodes.iter().any(|n| n.id == node.id) {
                self.nodes.push(node);
            }
        }
        for modal in other.modals {
            if !self.modals.iter().any(|m| m.id == modal.id) {
                self.modals.push(modal);
            }
        }
        self.private_titles.extend(other.private_titles);
        self
    }
}

fn humanize(key: &str) -> String {
    let last = key.rsplit('.').next().unwrap_or(key);
    let mut text = last.replace(['-', '_'], " ");
    if let Some(first) = text.get(..1) {
        let upper = first.to_uppercase();
        text.replace_range(..1, &upper);
    }
    text
}

fn value_text(value: &SettingValue, unit: &str) -> String {
    let body = match value {
        SettingValue::Boolean(true) => "on".to_owned(),
        SettingValue::Boolean(false) => "off".to_owned(),
        SettingValue::Integer(n) => n.to_string(),
        SettingValue::Number(n) => n.to_string(),
        SettingValue::Text(text) => text.to_string(),
    };
    if unit.is_empty() || matches!(value, SettingValue::Boolean(_) | SettingValue::Text(_)) {
        body
    } else {
        format!("{body} {unit}")
    }
}

/// Neutral, non-pressuring explanation for a denied permission. It never urges granting.
#[must_use]
pub fn neutral_denial_message(capability: &str) -> String {
    format!(
        "{capability} is off. AsciiWall keeps working without it, using sample data. \
         You can change this in Settings whenever you like."
    )
}

/// Generic description of a preview pointer/window rectangle; never a real window title or
/// position.
#[must_use]
pub fn sample_rectangle_description(index: usize) -> String {
    format!("Sample rectangle {}, generic preview shape", index + 1)
}

/// Returns `text` unchanged if it is safe to announce, else `None` (the caller announces a
/// generic message instead of the private detail).
#[must_use]
pub fn safe_announcement(text: &str, private_titles: &[String]) -> Option<String> {
    (!exposes_private_text(text, private_titles)).then(|| text.to_owned())
}

/// Live focus and modal lifecycle. A modal traps Tab only while open; Escape always closes the
/// top modal and returns focus to whatever invoked it.
#[derive(Clone, Debug, Default)]
pub struct FocusManager {
    focus: Option<String>,
    open: Vec<(ModalSpec, Option<String>)>,
}

impl FocusManager {
    #[must_use]
    pub fn focus(&self) -> Option<&str> {
        self.focus.as_deref()
    }

    /// Whether Tab is currently confined to a modal.
    #[must_use]
    pub fn trap_active(&self) -> bool {
        !self.open.is_empty()
    }

    pub fn set_focus(&mut self, id: &str) {
        self.focus = Some(id.to_owned());
    }

    /// Opens `modal`, remembering the invoker, and focuses its first member.
    pub fn open_modal(&mut self, modal: &ModalSpec) {
        self.open.push((modal.clone(), self.focus.clone()));
        self.focus = modal.members.first().cloned();
    }

    /// Moves focus within the active modal (wrapping), or within `order` when no modal is open.
    pub fn tab(&mut self, order: &[String], forward: bool) {
        let ring: &[String] = self
            .open
            .last()
            .map_or(order, |(m, _)| m.members.as_slice());
        if ring.is_empty() {
            return;
        }
        let current = self
            .focus
            .as_ref()
            .and_then(|id| ring.iter().position(|candidate| candidate == id));
        let next = match (current, forward) {
            (None, true) => 0,
            (None, false) => ring.len() - 1,
            (Some(i), true) => (i + 1) % ring.len(),
            (Some(i), false) => (i + ring.len() - 1) % ring.len(),
        };
        self.focus = Some(ring[next].clone());
    }

    /// Escape or Cancel: closes the top modal and restores focus to the invoker. Returns whether
    /// a modal was closed. Works for every modal regardless of its declaration, so no modal can be
    /// inescapable at runtime.
    pub fn dismiss(&mut self) -> bool {
        match self.open.pop() {
            Some((_, invoker)) => {
                self.focus = invoker;
                true
            }
            None => false,
        }
    }
}
