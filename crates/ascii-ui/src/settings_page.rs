//! Registry-driven typed controls for the composed Settings page.
//!
//! [`SettingsPage`] turns the authoritative registry, the controller's published
//! [`SettingsSnapshot`], this session's `S`-scope values and the host capability facts into one
//! [`SettingsField`] per descriptor. Every field shows:
//!
//! * the source-owned default and what Reset would expose ([`ResetTarget`]);
//! * exact bounds and a unit for numeric values, the options of a choice and the length limit of
//!   text;
//! * the requested value with its provenance and the effective value with the policy, capability
//!   or domain rule that changed it;
//! * whether it is exported with packages (`P` only), saved on this computer (`A`/`O`) or kept for
//!   this session only (`S`);
//! * an explanation, without altering the request, when the control is unavailable, enforced,
//!   planned for a later release, owned by a separate confirmed action or irrelevant in the
//!   current combination (for example the manual scale while output scale is automatic);
//! * accessibility metadata (name, role, value, bounds, focus order, keyboard operation and
//!   disabled help) through [`SettingsField::access_nodes`].
//!
//! Edits are staged in a draft. [`SettingsPage::commit`] sends every persistent change as one
//! batch with the expected revision to the sole writer ([`SettingsStore`], implemented for
//! [`SettingsController`]). A stale revision raises a conflict that keeps the draft and changes
//! nothing; a rejected or failed batch changes neither the published snapshot nor the session
//! values. `S`-scope changes apply in memory only, after the persistent batch succeeds, so they
//! are never written to disk, packages or presets.
//!
//! Nothing here renders widgets; the desktop front end binds to these models.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use ascii_config::{
    ConfigError, Constraints, ControlContext, ControlKind, ControlNote, EffectiveSettings,
    InvalidationClass, PolicyCapabilities, Registry, ResetTarget, ResolveError, SettingChange,
    SettingDescriptor, SettingKey, SettingLayers, SettingScope, SettingSource, SettingValue,
    SettingsController, SettingsSnapshot, SourceRepresentation, close_behavior,
    effective_manual_scale, power_visibility_constraints, resolve_language, resolve_settings,
    restore_policy,
};

use crate::accessibility::model::{AccessNode, ControlClass, UiAccessibilityModel};
use crate::capability::HostCapabilities;
use crate::controls::{
    ControlInput, EntryError, SliderKey, default_step, keyboard_value, parse_numeric_entry,
};
use crate::editor::{ConflictChoice, SeparateAction};
use crate::settings::{
    ControlState, Override, SettingsGroup, ValueSource, control_state, format_value,
    matches_search, reason_label, search_terms,
};

/// Maximum staged edits in one Settings page draft (more than every registered key).
pub const MAX_DRAFT_EDITS: usize = 256;

/// The settings families whose controls this page owns, one per CFG ticket.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum SettingsFamily {
    /// `display.*` (CFG-010).
    Display,
    /// `performance.*`, `power.*`, `visibility.*` (CFG-011).
    PerformancePowerVisibility,
    /// `accessibility.*`, `ui.*` (CFG-012).
    AccessibilityInterface,
    /// `storage.*`, `library.*` (CFG-013).
    StorageLibrary,
    /// `startup.*`, `recovery.*`, `diagnostics.*` (CFG-014).
    StartupRecoveryDiagnostics,
    /// `export.*` (CFG-015).
    Export,
    /// `audio.*`, `signals.*`, `playlist.*` (CFG-016, later releases).
    Later,
}

impl SettingsFamily {
    /// Every family, in page order.
    pub const ALL: [Self; 7] = [
        Self::PerformancePowerVisibility,
        Self::AccessibilityInterface,
        Self::StorageLibrary,
        Self::StartupRecoveryDiagnostics,
        Self::Display,
        Self::Export,
        Self::Later,
    ];

    /// The family that owns `key`, by its first segment.
    #[must_use]
    pub fn of_key(key: &str) -> Option<Self> {
        Some(match key.split('.').next()? {
            "display" => Self::Display,
            "performance" | "power" | "visibility" => Self::PerformancePowerVisibility,
            "accessibility" | "ui" => Self::AccessibilityInterface,
            "storage" | "library" => Self::StorageLibrary,
            "startup" | "recovery" | "diagnostics" => Self::StartupRecoveryDiagnostics,
            "export" => Self::Export,
            "audio" | "signals" | "playlist" => Self::Later,
            _ => return None,
        })
    }

    /// The ticket that owns the family's descriptors.
    #[must_use]
    pub const fn ticket(self) -> &'static str {
        match self {
            Self::Display => "CFG-010",
            Self::PerformancePowerVisibility => "CFG-011",
            Self::AccessibilityInterface => "CFG-012",
            Self::StorageLibrary => "CFG-013",
            Self::StartupRecoveryDiagnostics => "CFG-014",
            Self::Export => "CFG-015",
            Self::Later => "CFG-016",
        }
    }

    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Display => "Displays",
            Self::PerformancePowerVisibility => "Performance, power and visibility",
            Self::AccessibilityInterface => "Accessibility and interface",
            Self::StorageLibrary => "Storage and library",
            Self::StartupRecoveryDiagnostics => "Startup, recovery and diagnostics",
            Self::Export => "Export",
            Self::Later => "Planned for later releases",
        }
    }
}

/// Where a value is kept, from the descriptor scope.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Persistence {
    /// `P`: portable visual value; the only kind a package or export may carry.
    Portable,
    /// `O`: this computer's assignment for one display; never exported.
    LocalOutput,
    /// `A`: this computer's application policy; never exported.
    LocalApplication,
    /// `S`: this session only; never saved, exported or restored.
    SessionOnly,
}

impl Persistence {
    #[must_use]
    pub const fn of(scope: SettingScope) -> Self {
        match scope {
            SettingScope::P => Self::Portable,
            SettingScope::O => Self::LocalOutput,
            SettingScope::A => Self::LocalApplication,
            SettingScope::S => Self::SessionOnly,
        }
    }

    /// Whether a package or portable export may carry the value.
    #[must_use]
    pub const fn package_exportable(self) -> bool {
        matches!(self, Self::Portable)
    }

    /// Whether the value is written to the local settings file.
    #[must_use]
    pub const fn persisted(self) -> bool {
        !matches!(self, Self::SessionOnly)
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Portable => "Saved with the wallpaper and included in portable exports.",
            Self::LocalOutput => {
                "Saved on this computer for this display only; never included in packages or \
                 exports."
            }
            Self::LocalApplication => {
                "Saved on this computer only; never included in packages, presets or exports."
            }
            Self::SessionOnly => {
                "This session only: never saved, exported or restored at the next start."
            }
        }
    }
}

/// A staged, uncommitted change.
#[derive(Clone, Debug, PartialEq)]
pub enum PendingChange {
    Set(SettingValue),
    /// Remove the stored override, exposing the next layer or the default.
    Reset,
}

/// A cross-field problem with the staged draft; Commit is refused while one exists.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FieldIssue {
    pub key: SettingKey,
    pub related: Option<SettingKey>,
    pub message: String,
}

/// One typed Settings control.
#[derive(Clone, Debug, PartialEq)]
pub struct SettingsField {
    pub key: SettingKey,
    pub family: Option<SettingsFamily>,
    pub group: SettingsGroup,
    /// Visible and accessible label (machine keys are never translated or shown as labels).
    pub label: String,
    pub kind: ControlKind,
    pub unit: Option<&'static str>,
    pub default: SettingValue,
    /// The request stored in the published snapshot or this session.
    pub saved: SettingValue,
    /// The request including the staged draft.
    pub requested: SettingValue,
    /// What the engine uses after policy and capability constraints.
    pub effective: SettingValue,
    pub source: ValueSource,
    pub override_rule: Option<Override>,
    pub reset: ResetTarget,
    pub state: ControlState,
    /// Why the value currently has no effect, with the request kept.
    pub inactive: Option<String>,
    pub persistence: Persistence,
    pub invalidation: InvalidationClass,
    pub pending: Option<PendingChange>,
    pub issue: Option<FieldIssue>,
    /// Domain facts the user must see next to the control.
    pub notes: Vec<String>,
}

impl SettingsField {
    /// Whether the page accepts a draft edit for this control.
    #[must_use]
    pub const fn editable(&self) -> bool {
        matches!(
            self.state,
            ControlState::Editable | ControlState::CapabilityLimited(_)
        )
    }

    /// Whether the Reset button is enabled.
    #[must_use]
    pub fn can_reset(&self) -> bool {
        self.editable()
            && (!matches!(self.reset, ResetTarget::NothingToReset)
                || matches!(self.pending, Some(PendingChange::Set(_))))
    }

    /// Whether the request equals the source-owned default (the default marker).
    #[must_use]
    pub fn is_default(&self) -> bool {
        self.requested == self.default
    }

    /// Inclusive numeric bounds, for sliders and numeric entries.
    #[must_use]
    pub fn bounds(&self) -> Option<(f64, f64)> {
        #[allow(clippy::cast_precision_loss)]
        match self.kind {
            ControlKind::Integer { min, max } => Some((min as f64, max as f64)),
            ControlKind::Number { min, max } => Some((min, max)),
            _ => None,
        }
    }

    /// Choice options in registry order.
    #[must_use]
    pub fn options(&self) -> Vec<&str> {
        match &self.kind {
            ControlKind::Choice { options } => options.iter().map(AsRef::as_ref).collect(),
            _ => Vec::new(),
        }
    }

    /// A value formatted with this control's unit.
    #[must_use]
    pub fn value_text(&self, value: &SettingValue) -> String {
        let body = match value {
            SettingValue::Text(text) => text.to_string(),
            other => format_value(other),
        };
        match (self.unit, value) {
            (Some(unit), SettingValue::Integer(_) | SettingValue::Number(_)) => {
                format!("{body} {unit}")
            }
            _ => body,
        }
    }

    /// The default with its unit, e.g. `Default: 1000 ms`.
    #[must_use]
    pub fn default_text(&self) -> String {
        format!("Default: {}", self.value_text(&self.default))
    }

    /// Applicable bounds: range with unit, the options of a choice or the text limit.
    #[must_use]
    pub fn bounds_text(&self) -> String {
        let unit = self.unit.map(|unit| format!(" {unit}")).unwrap_or_default();
        match &self.kind {
            ControlKind::Toggle => "On or off".to_owned(),
            ControlKind::Integer { min, max } => format!("Range: {min} to {max}{unit}"),
            ControlKind::Number { min, max } => format!("Range: {min} to {max}{unit}"),
            ControlKind::Choice { options } => format!(
                "Options: {}",
                options
                    .iter()
                    .map(AsRef::as_ref)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            ControlKind::Text { max_chars } => format!("Up to {max_chars} characters"),
        }
    }

    /// What the Reset button would do.
    #[must_use]
    pub fn reset_text(&self) -> String {
        match (&self.pending, self.reset) {
            (Some(PendingChange::Set(_)), ResetTarget::NothingToReset) => {
                "Reset discards the pending change".to_owned()
            }
            (_, ResetTarget::NothingToReset) => "Already using the inherited value".to_owned(),
            (_, ResetTarget::Default) => format!(
                "Reset returns to the default ({})",
                self.value_text(&self.default)
            ),
            (_, ResetTarget::Layer(source)) => format!(
                "Reset returns to the value from {}",
                ValueSource::from_layer(Some(source)).label()
            ),
        }
    }

    /// Requested versus effective with provenance, e.g.
    /// `Requested 0.98 from your application settings; effective 0.98.`
    #[must_use]
    pub fn provenance_text(&self) -> String {
        let mut text = format!(
            "Requested {} from {}",
            self.value_text(&self.saved),
            self.source.label()
        );
        if let Some(applied) = &self.override_rule {
            text.push_str(&format!(
                "; effective {} because of {}",
                self.value_text(&self.effective),
                reason_label(applied.reason)
            ));
            if let Some(rule) = &applied.rule {
                text.push_str(&format!(" (rule `{rule}`)"));
            }
            if let Some(capability) = &applied.missing_capability {
                text.push_str(&format!("; missing capability `{capability}`"));
            }
            text.push_str(". Your request is kept and returns when the policy clears.");
        } else {
            text.push_str(&format!(
                "; effective {}.",
                self.value_text(&self.effective)
            ));
        }
        text
    }

    /// Why the control is limited, enforced, planned, separate or inactive; `None` when it is an
    /// ordinary editable control with effect.
    #[must_use]
    pub fn state_text(&self) -> Option<String> {
        let state = match &self.state {
            ControlState::Editable => None,
            ControlState::CapabilityLimited(fact) => Some(format!(
                "{}. Your request is kept; this control has no live effect until it is available.",
                fact.explain()
            )),
            ControlState::EnforcedPolicy(reason) | ControlState::Planning(reason) => {
                Some((*reason).to_owned())
            }
            ControlState::SeparateAction(action) => Some(action.explanation().to_owned()),
        };
        match (state, &self.inactive) {
            (Some(state), Some(inactive)) => Some(format!("{state} {inactive}")),
            (Some(state), None) => Some(state),
            (None, Some(inactive)) => Some(inactive.clone()),
            (None, None) => None,
        }
    }

    /// Every line the inspector shows for this control, in order.
    #[must_use]
    pub fn explain(&self) -> Vec<String> {
        let mut lines = vec![
            self.default_text(),
            self.bounds_text(),
            self.provenance_text(),
        ];
        if let Some(pending) = &self.pending {
            lines.push(match pending {
                PendingChange::Set(value) => {
                    format!(
                        "Pending change: {} (not saved yet).",
                        self.value_text(value)
                    )
                }
                PendingChange::Reset => "Pending reset (not saved yet).".to_owned(),
            });
        }
        if let Some(issue) = &self.issue {
            lines.push(issue.message.clone());
        }
        if let Some(state) = self.state_text() {
            lines.push(state);
        }
        lines.push(self.persistence.label().to_owned());
        if self.invalidation == InvalidationClass::Restart {
            lines.push("Takes effect after AsciiWall restarts.".to_owned());
        }
        lines.extend(self.notes.iter().cloned());
        lines.push(self.reset_text());
        lines
    }

    /// Parses typed entry for any control kind, enforcing bounds, options and limits.
    pub fn parse_input(&self, text: &str) -> Result<SettingValue, FieldError> {
        parse_field_input(&self.kind, text)
    }

    /// The value a slider key moves the request to, clamped to the bounds.
    #[must_use]
    pub fn keyboard_value(&self, key: SliderKey) -> Option<SettingValue> {
        let input = control_input(&self.kind);
        keyboard_value(&input, &self.requested, default_step(&input)?, key)
    }

    /// Accessibility nodes for this control: the control itself, a typed numeric entry for
    /// sliders and the Reset button. Focus orders start at `first_order` and are consecutive.
    #[must_use]
    pub fn access_nodes(&self, first_order: u32) -> Vec<AccessNode> {
        let key = self.key.as_str();
        let name = match self.unit {
            Some(unit) if self.bounds().is_some() => format!("{} ({unit})", self.label),
            _ => self.label.clone(),
        };
        let value = self.value_text(&self.requested);
        let class = match self.kind {
            ControlKind::Toggle => ControlClass::Toggle,
            ControlKind::Integer { .. } | ControlKind::Number { .. } => ControlClass::Slider,
            ControlKind::Choice { .. } => ControlClass::Choice,
            ControlKind::Text { .. } => ControlClass::TextInput,
        };
        let disabled_help = (!self.editable()).then(|| {
            self.state_text()
                .unwrap_or_else(|| "This control cannot be changed here.".to_owned())
        });
        let description = self.explain().join(" ");
        let mut order = first_order;
        let mut nodes = Vec::with_capacity(3);
        let mut node = AccessNode::new(key, class, &name, order).with_value(&value);
        order += 1;
        node.bounds = self.bounds();
        node.description = Some(description.clone());
        node.disabled = disabled_help.is_some();
        node.disabled_help.clone_from(&disabled_help);
        // The default/overridden/pending markers are drawn with colour and also stated in text.
        node.color_coded = true;
        node.state_text = Some(self.marker_text());
        nodes.push(node);
        if let Some((min, max)) = self.bounds() {
            let mut entry = AccessNode::new(
                &format!("{key}.entry"),
                ControlClass::NumericEntry,
                &format!("{name}, type a value"),
                order,
            )
            .with_value(&value)
            .with_bounds(min, max);
            order += 1;
            entry.description = Some(self.bounds_text());
            entry.disabled = disabled_help.is_some();
            entry.disabled_help.clone_from(&disabled_help);
            nodes.push(entry);
        }
        let mut reset = AccessNode::new(
            &format!("{key}.reset"),
            ControlClass::Button,
            &format!("Reset {}", self.label),
            order,
        );
        reset.description = Some(self.reset_text());
        if !self.can_reset() {
            reset.disabled = true;
            reset.disabled_help = Some(
                disabled_help
                    .clone()
                    .unwrap_or_else(|| format!("{}.", self.reset_text())),
            );
        }
        nodes.push(reset);
        nodes
    }

    /// Text form of the visual markers (default, changed, overridden, pending, issue).
    #[must_use]
    pub fn marker_text(&self) -> String {
        let mut markers = vec![if self.is_default() {
            "default"
        } else {
            "changed from default"
        }];
        if self.override_rule.is_some() {
            markers.push("effective value differs");
        }
        if self.inactive.is_some() {
            markers.push("not in effect");
        }
        if self.pending.is_some() {
            markers.push("pending");
        }
        if self.issue.is_some() {
            markers.push("needs attention");
        }
        markers.join(", ")
    }
}

/// Why an edit was refused. Refusals change nothing.
#[derive(Clone, Debug, PartialEq)]
pub enum FieldError {
    UnknownKey(String),
    /// Enforced v1 policy, not an opt-out.
    EnforcedPolicy(SettingKey),
    /// Planned for a later release; the stored value is kept but nothing acts on it.
    Planning(SettingKey),
    /// Must go through its own confirmed action, never the settings draft.
    SeparateAction(SettingKey, SeparateAction),
    /// Typed entry was rejected.
    Entry(EntryError),
    NotAnOption {
        options: Vec<String>,
    },
    TooLong {
        max_chars: usize,
    },
    /// Control characters are never accepted in text settings.
    ControlCharacters,
    /// The value failed the descriptor's own validation.
    Invalid {
        key: SettingKey,
        message: String,
    },
    /// A writer conflict must be resolved first.
    ConflictPending {
        current_revision: u64,
    },
    TooManyEdits,
}

impl fmt::Display for FieldError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownKey(key) => write!(formatter, "unknown setting {key}"),
            Self::EnforcedPolicy(_) => {
                formatter.write_str("this value is enforced by policy in this release")
            }
            Self::Planning(_) => formatter.write_str("this control is planned for a later release"),
            Self::SeparateAction(_, action) => formatter.write_str(action.explanation()),
            Self::Entry(error) => error.fmt(formatter),
            Self::NotAnOption { options } => {
                write!(formatter, "choose one of: {}", options.join(", "))
            }
            Self::TooLong { max_chars } => write!(formatter, "use at most {max_chars} characters"),
            Self::ControlCharacters => formatter.write_str("control characters are not allowed"),
            Self::Invalid { message, .. } => formatter.write_str(message),
            Self::ConflictPending { current_revision } => write!(
                formatter,
                "settings changed elsewhere (revision {current_revision}); reload or keep your \
                 edits first"
            ),
            Self::TooManyEdits => formatter.write_str("too many pending changes"),
        }
    }
}

impl std::error::Error for FieldError {}

/// The single writer the page commits through.
pub trait SettingsStore {
    /// The currently published snapshot.
    fn current(&self) -> Result<Arc<SettingsSnapshot>, ConfigError>;
    /// One validated, atomic, revision-checked batch.
    fn apply_batch(
        &self,
        expected_revision: u64,
        changes: &[(SettingKey, SettingChange)],
    ) -> Result<Arc<SettingsSnapshot>, ConfigError>;
}

impl SettingsStore for SettingsController {
    fn current(&self) -> Result<Arc<SettingsSnapshot>, ConfigError> {
        self.snapshot()
    }

    fn apply_batch(
        &self,
        expected_revision: u64,
        changes: &[(SettingKey, SettingChange)],
    ) -> Result<Arc<SettingsSnapshot>, ConfigError> {
        Self::apply_batch(self, expected_revision, changes)
    }
}

/// What a successful commit changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitReceipt {
    /// The published revision after the commit (unchanged when only session values changed).
    pub revision: u64,
    /// Keys written to the local settings file in one batch.
    pub persisted: Vec<SettingKey>,
    /// Session-only keys changed in memory.
    pub session: Vec<SettingKey>,
    /// Committed keys that take effect only after a restart.
    pub restart_required: Vec<SettingKey>,
}

/// Why a commit did not happen. In every case the published snapshot, the session values and
/// the draft are unchanged.
#[derive(Clone, Debug, PartialEq)]
pub enum CommitError {
    NothingToCommit,
    /// A previous conflict is unresolved.
    ConflictPending {
        current_revision: u64,
    },
    /// The draft fails cross-field validation; nothing was sent.
    Invalid(FieldIssue),
    /// Another writer changed the settings file first. Nothing was overwritten.
    Conflict {
        expected: u64,
        current: u64,
    },
    /// The writer refused or failed the batch.
    Store(ConfigError),
}

impl fmt::Display for CommitError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NothingToCommit => formatter.write_str("there are no changes to save"),
            Self::ConflictPending { current_revision }
            | Self::Conflict {
                current: current_revision,
                ..
            } => write!(
                formatter,
                "settings changed elsewhere (revision {current_revision}); nothing was \
                 overwritten. Reload, or keep your edits on the current revision and review them."
            ),
            Self::Invalid(issue) => formatter.write_str(&issue.message),
            Self::Store(error) => write!(formatter, "settings were not saved: {error}"),
        }
    }
}

impl std::error::Error for CommitError {}

/// Page status shown beside Save.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PageStatus {
    Clean,
    Dirty {
        edits: usize,
    },
    Conflict {
        base_revision: u64,
        current_revision: u64,
    },
}

/// Host and environment facts some controls explain themselves with.
#[derive(Clone, Debug, PartialEq)]
pub struct PageContext {
    /// Whether the desktop offers a tray or notification icon.
    pub has_tray: bool,
    /// The OS locale (`ui.language = system`).
    pub system_locale: String,
    /// Locales the build ships.
    pub supported_locales: Vec<String>,
    /// Locale used when the request is unsupported.
    pub default_locale: String,
}

impl Default for PageContext {
    fn default() -> Self {
        Self {
            has_tray: true,
            system_locale: "en-US".to_owned(),
            supported_locales: vec!["en-US".to_owned()],
            default_locale: "en-US".to_owned(),
        }
    }
}

/// The Settings page model.
#[derive(Clone, Debug)]
pub struct SettingsPage {
    registry: Arc<Registry>,
    base: Arc<SettingsSnapshot>,
    session: BTreeMap<SettingKey, SettingValue>,
    capabilities: HostCapabilities,
    constraints: Constraints,
    context: PageContext,
    draft: BTreeMap<SettingKey, PendingChange>,
    conflict: Option<u64>,
}

impl SettingsPage {
    /// Opens the page on a published snapshot. Constraints for missing power and visibility
    /// capabilities are derived from `capabilities`, so a missing sensor shows its fallback.
    #[must_use]
    pub fn new(
        registry: Arc<Registry>,
        base: Arc<SettingsSnapshot>,
        capabilities: HostCapabilities,
    ) -> Self {
        let constraints = power_visibility_constraints(policy_capabilities(&capabilities));
        Self {
            registry,
            base,
            session: BTreeMap::new(),
            capabilities,
            constraints,
            context: PageContext::default(),
            draft: BTreeMap::new(),
            conflict: None,
        }
    }

    /// Replaces the derived constraints with the runtime policy owner's constraint set.
    #[must_use]
    pub fn with_constraints(mut self, constraints: Constraints) -> Self {
        self.constraints = constraints;
        self
    }

    #[must_use]
    pub fn with_context(mut self, context: PageContext) -> Self {
        self.context = context;
        self
    }

    /// The host facts the explanations currently use.
    #[must_use]
    pub fn context(&self) -> &PageContext {
        &self.context
    }

    /// Records whether the desktop really shows a tray or notification icon, so the close
    /// behaviour explains the recovery path the host offers. Requests are kept.
    pub fn set_has_tray(&mut self, has_tray: bool) {
        self.context.has_tray = has_tray;
    }

    /// Updates host capability facts (and the constraints derived from them). Requests are kept.
    pub fn set_capabilities(&mut self, capabilities: HostCapabilities) {
        self.constraints = power_visibility_constraints(policy_capabilities(&capabilities));
        self.capabilities = capabilities;
    }

    #[must_use]
    pub fn revision(&self) -> u64 {
        self.base.revision()
    }

    #[must_use]
    pub fn snapshot(&self) -> &Arc<SettingsSnapshot> {
        &self.base
    }

    /// Session-only values held for this run.
    #[must_use]
    pub const fn session_values(&self) -> &BTreeMap<SettingKey, SettingValue> {
        &self.session
    }

    #[must_use]
    pub fn is_dirty(&self) -> bool {
        !self.draft.is_empty()
    }

    #[must_use]
    pub fn pending(&self) -> &BTreeMap<SettingKey, PendingChange> {
        &self.draft
    }

    #[must_use]
    pub fn status(&self) -> PageStatus {
        if let Some(current) = self.conflict {
            PageStatus::Conflict {
                base_revision: self.base.revision(),
                current_revision: current,
            }
        } else if self.draft.is_empty() {
            PageStatus::Clean
        } else {
            PageStatus::Dirty {
                edits: self.draft.len(),
            }
        }
    }

    /// Every field the registry declares for `family`, in registry order.
    #[must_use]
    pub fn fields_in(&self, family: SettingsFamily) -> Vec<SettingsField> {
        self.build(|descriptor| SettingsFamily::of_key(descriptor.key().as_str()) == Some(family))
    }

    /// One field per registered descriptor, in registry order, including fields outside
    /// the CFG-010 through CFG-016 families.
    #[must_use]
    pub fn fields(&self) -> Vec<SettingsField> {
        self.build(|_| true)
    }

    /// Projects matching fields using the same key and section matching as the Inspector.
    /// An empty query matches nothing; use [`Self::fields`] to show all sections.
    #[must_use]
    pub fn search(&self, query: &str) -> Vec<SettingsField> {
        let terms = search_terms(query);
        if terms.is_empty() {
            return Vec::new();
        }
        self.build(|descriptor| {
            matches_search(
                descriptor.key().as_str(),
                SettingsGroup::of(descriptor),
                &terms,
            )
        })
    }

    /// One field, for any registered key.
    #[must_use]
    pub fn field(&self, key: &str) -> Option<SettingsField> {
        self.build(|descriptor| descriptor.key().as_str() == key)
            .into_iter()
            .next()
    }

    /// The effective settings including the draft (or the saved state when the draft is invalid).
    #[must_use]
    pub fn effective(&self) -> EffectiveSettings {
        self.resolved().0
    }

    /// The cross-field issue of the current draft, if any.
    #[must_use]
    pub fn issue(&self) -> Option<FieldIssue> {
        self.resolved().1
    }

    /// Stages `value` for `key`. Type, bounds, options and single-field semantics are checked now;
    /// cross-field problems are staged and reported by [`Self::issue`] so paired values can be
    /// edited one at a time.
    pub fn set(&mut self, key: &str, value: SettingValue) -> Result<(), FieldError> {
        let descriptor = self.editable(key)?;
        let key = descriptor.key().clone();
        self.check_single(&key, &value)?;
        if !self.draft.contains_key(&key) && self.draft.len() >= MAX_DRAFT_EDITS {
            return Err(FieldError::TooManyEdits);
        }
        if self.saved_request(&key) == Some(&value) {
            self.draft.remove(&key);
        } else {
            self.draft.insert(key, PendingChange::Set(value));
        }
        Ok(())
    }

    /// Parses typed entry for `key` and stages it.
    pub fn enter_text(&mut self, key: &str, text: &str) -> Result<(), FieldError> {
        let field = self
            .field(key)
            .ok_or_else(|| FieldError::UnknownKey(key.to_owned()))?;
        let value = field.parse_input(text)?;
        self.set(key, value)
    }

    /// Moves a slider with the keyboard and stages the result.
    pub fn adjust(&mut self, key: &str, slider: SliderKey) -> Result<(), FieldError> {
        let field = self
            .field(key)
            .ok_or_else(|| FieldError::UnknownKey(key.to_owned()))?;
        let value = field
            .keyboard_value(slider)
            .ok_or(FieldError::Entry(EntryError::NotNumeric))?;
        self.set(key, value)
    }

    /// Stages Reset for `key`: removes the stored override, or drops a pending change when there
    /// is no override.
    pub fn reset(&mut self, key: &str) -> Result<(), FieldError> {
        let descriptor = self.editable(key)?;
        let key = descriptor.key().clone();
        if self.has_saved_override(&key, descriptor.scope()) {
            self.draft.insert(key, PendingChange::Reset);
        } else {
            self.draft.remove(&key);
        }
        Ok(())
    }

    /// Stages Reset for every directly editable control of `family`. Enforced, planned and
    /// separate-action controls are left alone. Returns the number of staged resets.
    pub fn reset_family(&mut self, family: SettingsFamily) -> Result<usize, FieldError> {
        self.ensure_no_conflict()?;
        let keys: Vec<SettingKey> = self
            .fields_in(family)
            .into_iter()
            .filter(SettingsField::editable)
            .map(|field| field.key)
            .collect();
        let mut staged = 0;
        for key in keys {
            self.reset(key.as_str())?;
            if self.draft.contains_key(&key) {
                staged += 1;
            }
        }
        Ok(staged)
    }

    /// Drops every staged change.
    pub fn discard(&mut self) {
        self.draft.clear();
    }

    /// Commits the draft: persistent changes as one revision-checked batch, then session values
    /// in memory. On any error nothing changes.
    pub fn commit(&mut self, store: &impl SettingsStore) -> Result<CommitReceipt, CommitError> {
        if let Some(current) = self.conflict {
            return Err(CommitError::ConflictPending {
                current_revision: current,
            });
        }
        if self.draft.is_empty() {
            return Err(CommitError::NothingToCommit);
        }
        if let Some(issue) = self.issue() {
            return Err(CommitError::Invalid(issue));
        }
        let mut persistent = Vec::new();
        let mut session = Vec::new();
        let mut restart_required = Vec::new();
        for (key, change) in &self.draft {
            let Some(descriptor) = self.registry.get(key) else {
                continue;
            };
            if descriptor.invalidation() == InvalidationClass::Restart {
                restart_required.push(key.clone());
            }
            if descriptor.scope() == SettingScope::S {
                session.push((key.clone(), change.clone()));
            } else {
                persistent.push((
                    key.clone(),
                    match change {
                        PendingChange::Set(value) => SettingChange::Set(value.clone()),
                        PendingChange::Reset => SettingChange::Reset,
                    },
                ));
            }
        }
        let expected = self.base.revision();
        let published = if persistent.is_empty() {
            self.base.clone()
        } else {
            match store.apply_batch(expected, &persistent) {
                Ok(snapshot) => snapshot,
                Err(
                    ConfigError::Conflict { current, .. }
                    | ConfigError::ExternalModification { current },
                ) => {
                    self.conflict = Some(current);
                    return Err(CommitError::Conflict { expected, current });
                }
                Err(error) => return Err(CommitError::Store(error)),
            }
        };
        self.base = published;
        for (key, change) in &session {
            match change {
                PendingChange::Set(value) => {
                    self.session.insert(key.clone(), value.clone());
                }
                PendingChange::Reset => {
                    self.session.remove(key);
                }
            }
        }
        self.draft.clear();
        Ok(CommitReceipt {
            revision: self.base.revision(),
            persisted: persistent.into_iter().map(|(key, _)| key).collect(),
            session: session.into_iter().map(|(key, _)| key).collect(),
            restart_required,
        })
    }

    /// Resolves a writer conflict by loading the current snapshot. `Reload` drops the draft;
    /// `KeepEditsOnCurrent` keeps it on the new base for review. Nothing is written either way.
    pub fn resolve_conflict(
        &mut self,
        store: &impl SettingsStore,
        choice: ConflictChoice,
    ) -> Result<u64, ConfigError> {
        let current = store.current()?;
        self.base = current;
        self.conflict = None;
        if choice == ConflictChoice::Reload {
            self.draft.clear();
        } else {
            let base = self.base.clone();
            self.draft.retain(|key, change| match change {
                PendingChange::Set(value) => base.overrides().get(key) != Some(value),
                PendingChange::Reset => true,
            });
        }
        Ok(self.base.revision())
    }

    /// Notes that another writer published `snapshot`. A clean page follows it; a dirty page
    /// raises a conflict instead of silently rebasing the draft.
    pub fn external_change(&mut self, snapshot: Arc<SettingsSnapshot>) {
        if snapshot == self.base {
            return;
        }
        if self.draft.is_empty() {
            self.base = snapshot;
            self.conflict = None;
        } else {
            self.conflict = Some(snapshot.revision());
        }
    }

    /// The accessibility tree for every field of `families`, focus orders from `first_order`.
    #[must_use]
    pub fn accessibility_model(
        &self,
        families: &[SettingsFamily],
        first_order: u32,
    ) -> UiAccessibilityModel {
        let mut model = UiAccessibilityModel::default();
        let mut order = first_order;
        for family in families {
            for field in self.fields_in(*family) {
                let nodes = field.access_nodes(order);
                order += u32::try_from(nodes.len()).unwrap_or(u32::MAX);
                model.nodes.extend(nodes);
            }
        }
        model
    }

    fn ensure_no_conflict(&self) -> Result<(), FieldError> {
        match self.conflict {
            Some(current) => Err(FieldError::ConflictPending {
                current_revision: current,
            }),
            None => Ok(()),
        }
    }

    fn editable(&self, key: &str) -> Result<&SettingDescriptor, FieldError> {
        self.ensure_no_conflict()?;
        let descriptor = self
            .registry
            .get_str(key)
            .ok_or_else(|| FieldError::UnknownKey(key.to_owned()))?;
        let setting = descriptor.key().clone();
        match control_state(descriptor, &self.capabilities) {
            ControlState::EnforcedPolicy(_) => Err(FieldError::EnforcedPolicy(setting)),
            ControlState::Planning(_) => Err(FieldError::Planning(setting)),
            ControlState::SeparateAction(action) => {
                Err(FieldError::SeparateAction(setting, action))
            }
            ControlState::Editable | ControlState::CapabilityLimited(_) => Ok(descriptor),
        }
    }

    /// Rejects values that are invalid on their own (type, bounds, options, single-field
    /// semantics such as a malformed locale). Cross-field problems are left to [`Self::issue`].
    fn check_single(&self, key: &SettingKey, value: &SettingValue) -> Result<(), FieldError> {
        let mut layers = SettingLayers::default();
        let descriptor = self.registry.get(key).expect("editable key is registered");
        layers.set(source_for(descriptor.scope()), key.clone(), value.clone());
        match resolve_settings(&self.registry, &layers, &Constraints::default()) {
            Ok(_)
            | Err(ResolveError::SemanticViolation {
                related: Some(_), ..
            }) => Ok(()),
            Err(error) => Err(FieldError::Invalid {
                key: key.clone(),
                message: resolve_message(&self.registry, &error),
            }),
        }
    }

    fn saved_request(&self, key: &SettingKey) -> Option<&SettingValue> {
        self.session
            .get(key)
            .or_else(|| self.base.overrides().get(key))
    }

    fn has_saved_override(&self, key: &SettingKey, scope: SettingScope) -> bool {
        if scope == SettingScope::S {
            self.session.contains_key(key)
        } else {
            self.base.overrides().contains_key(key)
        }
    }

    fn saved_layers(&self) -> SettingLayers {
        let mut layers = SettingLayers::default();
        for (key, value) in self.base.overrides() {
            if let Some(descriptor) = self.registry.get(key) {
                layers.set(source_for(descriptor.scope()), key.clone(), value.clone());
            }
        }
        for (key, value) in &self.session {
            layers.set(SettingSource::Session, key.clone(), value.clone());
        }
        layers
    }

    fn draft_layers(&self) -> SettingLayers {
        let mut layers = self.saved_layers();
        for (key, change) in &self.draft {
            let Some(descriptor) = self.registry.get(key) else {
                continue;
            };
            let source = source_for(descriptor.scope());
            match change {
                PendingChange::Set(value) => layers.set(source, key.clone(), value.clone()),
                PendingChange::Reset => {
                    layers.remove(source, key);
                }
            }
        }
        layers
    }

    /// Effective settings (draft if it resolves, else saved) plus the draft's issue.
    fn resolved(&self) -> (EffectiveSettings, Option<FieldIssue>) {
        let draft = self.draft_layers();
        match resolve_settings(&self.registry, &draft, &self.constraints) {
            Ok(effective) => (effective, None),
            Err(error) => {
                let issue = issue_for(&self.registry, &error);
                let effective =
                    resolve_settings(&self.registry, &self.saved_layers(), &self.constraints)
                        .or_else(|_| {
                            resolve_settings(
                                &self.registry,
                                &self.saved_layers(),
                                &Constraints::default(),
                            )
                        })
                        .unwrap_or_else(|_| self.base.effective().clone());
                (effective, issue)
            }
        }
    }

    fn build(&self, include: impl Fn(&SettingDescriptor) -> bool) -> Vec<SettingsField> {
        let (effective, issue) = self.resolved();
        let layers = if issue.is_some() {
            self.saved_layers()
        } else {
            self.draft_layers()
        };
        let saved_layers = self.saved_layers();
        let context = ControlContext {
            representation: SourceRepresentation::RasterToCharacter,
        };
        self.registry
            .descriptors()
            .filter(|descriptor| include(descriptor))
            .filter_map(|descriptor| {
                let key = descriptor.key();
                let control =
                    ascii_config::build_control(&self.registry, &layers, &effective, context, key)?;
                let resolved = effective.get(key)?;
                let pending = self.draft.get(key).cloned();
                let requested = match &pending {
                    Some(PendingChange::Set(value)) => value.clone(),
                    _ => resolved.requested().clone(),
                };
                let saved = saved_request_in(&saved_layers, descriptor)
                    .unwrap_or_else(|| descriptor.default().clone());
                let override_rule = resolved.constraint_reason().map(|reason| Override {
                    reason,
                    rule: resolved
                        .constraint_rule()
                        .map(|rule| rule.rule().to_owned()),
                    missing_capability: resolved
                        .constraint_rule()
                        .and_then(|rule| rule.missing_capability())
                        .map(str::to_owned),
                });
                let field_issue = issue
                    .as_ref()
                    .filter(|issue| &issue.key == key || issue.related.as_ref() == Some(key));
                let mut notes = domain_notes(key.as_str(), &effective, &self.context);
                notes.extend(control.notes.iter().filter_map(note_text));
                notes.dedup();
                Some(SettingsField {
                    key: key.clone(),
                    family: SettingsFamily::of_key(key.as_str()),
                    group: SettingsGroup::of(descriptor),
                    label: label_for(key.as_str()),
                    kind: control.kind,
                    unit: settings_unit(key.as_str()),
                    default: descriptor.default().clone(),
                    saved,
                    requested,
                    effective: resolved.effective().clone(),
                    source: ValueSource::from_layer(resolved.source()),
                    override_rule,
                    reset: control.reset,
                    state: control_state(descriptor, &self.capabilities),
                    inactive: inactive_reason(key.as_str(), &effective),
                    persistence: Persistence::of(descriptor.scope()),
                    invalidation: descriptor.invalidation(),
                    pending,
                    issue: field_issue.cloned(),
                    notes,
                })
            })
            .collect()
    }
}

fn saved_request_in(
    layers: &SettingLayers,
    descriptor: &SettingDescriptor,
) -> Option<SettingValue> {
    [
        SettingSource::Session,
        SettingSource::Application,
        SettingSource::Assignment,
        SettingSource::Preset,
        SettingSource::Package,
    ]
    .into_iter()
    .find_map(|source| layers.values(source).get(descriptor.key()).cloned())
}

/// The layer a scope's local edits are written to (mirrors the controller).
const fn source_for(scope: SettingScope) -> SettingSource {
    match scope {
        SettingScope::P | SettingScope::O => SettingSource::Assignment,
        SettingScope::A => SettingSource::Application,
        SettingScope::S => SettingSource::Session,
    }
}

fn policy_capabilities(capabilities: &HostCapabilities) -> PolicyCapabilities {
    let available = |feature: &str| capabilities.fact(feature).is_available();
    PolicyCapabilities {
        battery_state: available("battery-state"),
        lock_state: available("lock-state"),
        window_state: available("window-state"),
        window_rectangles: available("window-rectangles"),
    }
}

fn issue_for(registry: &Registry, error: &ResolveError) -> Option<FieldIssue> {
    let (key, related) = match error {
        ResolveError::SemanticViolation { key, related } => (key.clone(), related.clone()),
        ResolveError::InvalidValue { key, .. }
        | ResolveError::UnknownKey(key)
        | ResolveError::InvalidConstraint(key)
        | ResolveError::UnauthorizedSource { key, .. } => (key.clone(), None),
    };
    Some(FieldIssue {
        message: resolve_message(registry, error),
        key,
        related,
    })
}

fn resolve_message(registry: &Registry, error: &ResolveError) -> String {
    let label = |key: &SettingKey| {
        registry
            .get(key)
            .map_or_else(|| key.as_str().to_owned(), |_| label_for(key.as_str()))
    };
    match error {
        ResolveError::SemanticViolation {
            key,
            related: Some(related),
        } => format!(
            "{} conflicts with {}: {}",
            label(key),
            label(related),
            pair_rule(key.as_str())
        ),
        ResolveError::SemanticViolation { key, related: None } => {
            format!("{} is not an accepted value here.", label(key))
        }
        ResolveError::InvalidValue { key, violation } => {
            format!("{} is invalid ({violation:?}).", label(key))
        }
        ResolveError::UnknownKey(key) => format!("Unknown setting {key}."),
        ResolveError::UnauthorizedSource { key, .. } => {
            format!("{} cannot be set from here.", label(key))
        }
        ResolveError::InvalidConstraint(key) => {
            format!("The policy for {} is invalid.", label(key))
        }
    }
}

fn pair_rule(key: &str) -> &'static str {
    match key {
        "visibility.resume-threshold" | "visibility.covered-threshold" => {
            "the resume threshold must stay below the covered threshold. Nothing is saved until \
             both values agree."
        }
        _ => "the values must agree before anything is saved.",
    }
}

fn note_text(note: &ControlNote) -> Option<String> {
    Some(match note {
        ControlNote::ZeroMeans(meaning) => format!("0 means: {meaning}."),
        ControlNote::CeilingNotGuarantee => "This is a ceiling, not a guaranteed rate.".to_owned(),
        ControlNote::CompanionBound(other) => {
            format!("Checked together with {}.", label_for(other))
        }
        ControlNote::PolicyMayLower => {
            "Policy may lower the effective value; your request is kept.".to_owned()
        }
        ControlNote::ReservedNonFunctional => {
            "Reserved: nothing acts on this value in this release.".to_owned()
        }
        ControlNote::FreshExportConfirmationRequired => {
            "Full detail needs a fresh confirmation for each export.".to_owned()
        }
        ControlNote::ConsentRequired { capability } => match capability {
            Some(capability) => {
                format!("Needs your explicit consent and the {capability} capability.")
            }
            None => "Needs your explicit consent.".to_owned(),
        },
        ControlNote::DistortsImage | ControlNote::UnicodeRepertoire => return None,
    })
}

fn text_of<'a>(effective: &'a EffectiveSettings, key: &str) -> Option<&'a str> {
    match effective.get_str(key)?.effective() {
        SettingValue::Text(text) => Some(text.as_ref()),
        _ => None,
    }
}

fn flag(effective: &EffectiveSettings, key: &str) -> Option<bool> {
    match effective.get_str(key)?.effective() {
        SettingValue::Boolean(value) => Some(*value),
        _ => None,
    }
}

/// Why a stored value has no effect in the current combination. The request is never changed.
fn inactive_reason(key: &str, effective: &EffectiveSettings) -> Option<String> {
    let reason = match key {
        "display.manual-scale" => {
            if effective_manual_scale(effective).is_some()
                || effective.get_str("display.output-scale").is_none()
            {
                return None;
            }
            "Applies only when Output scale is manual. In automatic mode the stored value is \
             kept but not applied."
        }
        "power.battery-fps" => {
            if text_of(effective, "power.on-battery").is_none_or(|policy| policy == "reduce") {
                return None;
            }
            "Applies only while the on-battery policy is reduce."
        }
        "visibility.covered-threshold"
        | "visibility.resume-threshold"
        | "visibility.pause-delay-ms"
        | "visibility.resume-delay-ms" => {
            if flag(effective, "visibility.pause-covered").is_none_or(|on| on) {
                return None;
            }
            "Applies only when Pause when covered is on."
        }
        "ui.preview-debounce-ms" => {
            if flag(effective, "ui.preview-auto-update").is_none_or(|on| on) {
                return None;
            }
            "Applies only when Preview auto update is on."
        }
        "storage.watch-debounce-ms" => {
            if flag(effective, "storage.watch-local-sources").is_none_or(|on| on) {
                return None;
            }
            "Applies only when Watch local sources is on."
        }
        "recovery.window-seconds" => {
            if !matches!(
                effective
                    .get_str("recovery.max-retries")
                    .map(|value| value.effective()),
                Some(SettingValue::Integer(0))
            ) {
                return None;
            }
            "Not used while Max retries is 0: a failed restore goes straight to safe mode."
        }
        _ => return None,
    };
    Some(reason.to_owned())
}

/// Domain facts shown beside a control (the UI half of each CFG domain case).
fn domain_notes(key: &str, effective: &EffectiveSettings, context: &PageContext) -> Vec<String> {
    let note = |text: &str| vec![text.to_owned()];
    match key {
        // CFG-010 displays.
        "display.assignment-mode" => note(
            "Mirror, span and synchronized are explicit choices. Displays with equal resolution \
             are never mirrored or spanned automatically.",
        ),
        "display.on-disconnect" => note(
            "Park keeps this display's assignment without an active surface until the display \
             returns.",
        ),
        "display.missing-source" => note(
            "A missing source is never re-imported repeatedly; the chosen fallback stays until \
             you repair or replace it.",
        ),
        "display.output-scale" => {
            let mut notes = vec![
                "Manual scale is a diagnostic override for this computer; it is never exported."
                    .to_owned(),
            ];
            if let Some(scale) = effective_manual_scale(effective) {
                notes.push(format!("Manual scale {scale} x is in effect."));
            }
            notes
        }
        "display.safe-margin-px" => note(
            "Explicit diagnostic clipping in pixels. AsciiWall does not guess taskbar or dock \
             sizes.",
        ),
        // CFG-011 performance, power and visibility.
        "performance.profile" => {
            note("Chooses requested limits; it does not guarantee a measured frame rate.")
        }
        "performance.auto-quality" => note(
            "May lower density or frame rate after sustained overload; your requested values are \
             kept and return when load drops.",
        ),
        "performance.max-cells" => note(
            "A global per-frame ceiling shared by all displays. A grid larger than this is \
             rejected, not silently cropped.",
        ),
        "performance.max-live-decoders" => {
            note("A global limit across all displays and transitions.")
        }
        "performance.frame-queue-depth" => {
            note("Decoded frames are queued two or three deep only.")
        }
        "performance.cpu-workers" => {
            note("0 means: choose a conservative worker count from this computer's processors.")
        }
        "performance.cpu-fallback" => note(
            "The CPU presenter is a separately tested fallback with static or limited \
             animation, not parity with the GPU renderer.",
        ),
        "performance.gpu-preference" => note("Changing the GPU recreates renderer resources."),
        "performance.memory-budget-mib" => {
            note("A global target; hard per-worker limits stay enforced independently.")
        }
        "performance.max-catchup-steps" => {
            note("Drops simulation backlog beyond this many steps instead of spiralling.")
        }
        "power.on-battery" | "power.low-battery-percent" => {
            note("A missing battery sensor means the state is unknown, never zero charge.")
        }
        "power.low-battery-hysteresis" => note(
            "Percentage points above the low-battery threshold before the low state clears, so \
             it does not toggle rapidly.",
        ),
        "power.resume-policy" => {
            note("Displays and capabilities are always revalidated before a wallpaper resumes.")
        }
        "power.pause-on-display-sleep" => {
            note("Stops decoding and rendering while the display sleeps.")
        }
        "visibility.pause-fullscreen" => {
            note("Best effort: depends on what the desktop reports about full-screen windows.")
        }
        "visibility.pause-covered" | "visibility.covered-threshold" => {
            note("Coverage is estimated from window rectangles, not exact pixel occlusion.")
        }
        "visibility.resume-threshold" => {
            note("Must stay below the covered threshold so pausing does not flicker.")
        }
        "visibility.pause-delay-ms" => note("Coverage must last this long before pausing."),
        "visibility.resume-delay-ms" => {
            note("Delays resuming so dragging a window does not flicker the wallpaper.")
        }
        "visibility.unknown-policy" => {
            note("Used whenever the desktop cannot report coverage with confidence.")
        }
        "visibility.global-app-rule" => {
            note("Applies your selected app rules to every display. Off by default.")
        }
        // CFG-012 accessibility and interface.
        "accessibility.reduced-motion" | "accessibility.high-contrast" => note(
            "System follows the operating system preference. Your explicit on or off always \
             wins; packages cannot change it.",
        ),
        "accessibility.disable-flashes" => {
            note("Conservative flash suppression; it is not a medical guarantee.")
        }
        "accessibility.ui-scale" => {
            note("Scales the controls only; wallpaper character density does not change.")
        }
        "accessibility.preview-motion" => {
            note("Gallery previews stay still unless you turn this on.")
        }
        "ui.theme" => note("Styles the controls only; wallpaper colors are never changed."),
        "ui.language" => {
            let supported: Vec<&str> = context
                .supported_locales
                .iter()
                .map(String::as_str)
                .collect();
            match resolve_language(
                effective,
                &supported,
                &context.system_locale,
                &context.default_locale,
            ) {
                Some(resolution) if resolution.fallback().is_some() => {
                    let asked = if resolution.requested() == "system" {
                        format!("Your system language \"{}\"", context.system_locale)
                    } else {
                        format!("\"{}\"", resolution.requested())
                    };
                    vec![format!(
                        "{asked} is not available; showing {} instead. Setting names in files \
                         and the command line never change with the language.",
                        resolution.effective()
                    )]
                }
                Some(resolution) => vec![format!(
                    "Showing {}. Setting names in files and the command line never change with \
                     the language.",
                    resolution.effective()
                )],
                None => Vec::new(),
            }
        }
        "ui.advanced-settings" => {
            note("Shows more controls; it does not make unavailable features available.")
        }
        "ui.close-behavior" => close_behavior(effective)
            .map(|behavior| vec![behavior.explanation(context.has_tray).to_owned()])
            .unwrap_or_default(),
        "ui.preview-fps" => {
            note("Preview has its own budget, separate from the wallpaper frame rate.")
        }
        "ui.preview-auto-update" => {
            note("Rapid edits cancel older previews; only the newest is rendered.")
        }
        "ui.confirm-multi-output-apply" => note(
            "Asks only before an Apply you chose for several displays. Switching displays never \
             applies anything.",
        ),
        // CFG-013 storage and library.
        "storage.copy-imported-media" => note(
            "Off: imports reference your original file. On: a managed copy is kept. Your \
             originals are never modified.",
        ),
        "storage.cache-budget-mib" | "storage.cache-max-age-days" => note(
            "Applies only to rebuildable caches; your sources and exported files are never \
             evicted.",
        ),
        "storage.keep-import-original" => {
            note("Keeps the original archive and its provenance separately from managed content.")
        }
        "storage.watch-local-sources" => note(
            "Watches only files you selected, never whole folders; partial writes are waited out.",
        ),
        "storage.log-retention-days" | "storage.log-budget-mib" => {
            note("Logs are redacted; both the age and the size limit apply.")
        }
        "library.online-catalog" => {
            note("Never refreshes automatically in this release; checking is a manual action.")
        }
        "library.show-incompatible" => {
            note("Incompatible items stay visible with an explanation of why.")
        }
        "library.download-confirmation" => {
            note("Downloads show source, size, license and compatibility before they start.")
        }
        "library.retain-previous-version" => {
            note("Keeps the previous version so you can roll back.")
        }
        "library.apply-after-import" => note(
            "Import never activates a wallpaper by itself. When on, a separate confirmation step \
             offers to apply after import.",
        ),
        // CFG-014 startup, recovery and diagnostics.
        "startup.restore-last" => note(
            "The last wallpaper is revalidated before it is restored, and restore stops after \
             repeated crashes.",
        ),
        "startup.open-settings" => {
            note("Settings stay reachable without a tray: launching AsciiWall again opens them.")
        }
        "recovery.max-retries" => match restore_policy(effective) {
            Some(policy) => vec![format!(
                "Up to {} restore attempt(s) within {} seconds, then safe mode.",
                policy.max_failures(),
                policy.window_millis() / 1000
            )],
            None => Vec::new(),
        },
        "recovery.static-fallback" => note(
            "A static fallback is used only with your consent; the system wallpaper setting is \
             never rewritten.",
        ),
        "diagnostics.overlay" => {
            note("Shows frame statistics over the wallpaper for this session.")
        }
        "diagnostics.log-level" => note(
            "Debug logs stay redacted; full detail needs a fresh diagnostic export confirmation.",
        ),
        "diagnostics.record-metrics" => {
            note("Records local counters only; no media, window or input content.")
        }
        // CFG-015 export.
        "export.columns" | "export.width-px" | "export.height-px" | "export.fps" => note(
            "Used only for export jobs; the live wallpaper's grid and frame rate never change.",
        ),
        "export.include-original" => {
            note("Each export asks you to review rights and size before originals are included.")
        }
        "export.overwrite" => {
            note("Replacing an existing file needs this consent and is written atomically.")
        }
        "export.deterministic" => {
            note("Fixes seed, time and ordering; pixels can still differ between GPUs.")
        }
        _ => Vec::new(),
    }
}

/// Display unit for a Settings page key; falls back to the registry's own unit table.
#[must_use]
pub fn settings_unit(key: &str) -> Option<&'static str> {
    Some(match key {
        "display.manual-scale" | "accessibility.ui-scale" => "x",
        "display.safe-margin-px" | "export.width-px" | "export.height-px" => "px",
        "performance.max-cells" => "cells",
        "performance.max-live-decoders" => "decoders",
        "performance.frame-queue-depth" => "frames",
        "performance.cpu-workers" => "workers",
        "performance.memory-budget-mib" | "storage.cache-budget-mib" | "storage.log-budget-mib" => {
            "MiB"
        }
        "performance.max-catchup-steps" => "steps",
        "power.battery-fps" | "export.fps" => "fps",
        "power.low-battery-percent" => "%",
        "power.low-battery-hysteresis" => "percentage points",
        "visibility.covered-threshold" | "visibility.resume-threshold" => "of the display",
        key if key.ends_with("-ms") => "ms",
        "storage.cache-max-age-days" | "storage.log-retention-days" => "days",
        "recovery.max-retries" => "retries",
        "recovery.window-seconds" | "playlist.entry-seconds" => "s",
        "export.columns" => "columns",
        "audio.volume" => "fraction",
        _ => return ascii_config::unit_for(key),
    })
}

/// Human label for a key: the segments after the family prefix, unit suffixes removed, common
/// abbreviations capitalized. Machine keys stay untranslated elsewhere.
#[must_use]
pub fn label_for(key: &str) -> String {
    const UNIT_SUFFIXES: [&str; 5] = ["ms", "px", "mib", "seconds", "days"];
    let rest = key.split_once('.').map_or(key, |(_, rest)| rest);
    let mut words: Vec<String> = rest
        .split(['.', '-', '_'])
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect();
    if words.len() > 1
        && words
            .last()
            .is_some_and(|last| UNIT_SUFFIXES.contains(&last.as_str()))
    {
        words.pop();
    }
    if key.starts_with("power.low-battery-percent") {
        words = vec!["low".into(), "battery".into(), "threshold".into()];
    }
    let words: Vec<String> = words
        .into_iter()
        .map(|word| match word.as_str() {
            "fps" | "cpu" | "gpu" | "ui" => word.to_uppercase(),
            _ => word,
        })
        .collect();
    let mut label = words.join(" ");
    if let Some(first) = label.get(..1) {
        let upper = first.to_uppercase();
        label.replace_range(..1, &upper);
    }
    label
}

/// The `ControlInput` equivalent of a registry control kind (for shared slider semantics).
fn control_input(kind: &ControlKind) -> ControlInput {
    match kind {
        ControlKind::Toggle => ControlInput::Toggle,
        ControlKind::Integer { min, max } => ControlInput::IntegerSlider {
            min: *min,
            max: *max,
        },
        ControlKind::Number { min, max } => ControlInput::NumberSlider {
            min: *min,
            max: *max,
        },
        ControlKind::Choice { options } => ControlInput::Choice {
            values: options.iter().map(ToString::to_string).collect(),
        },
        ControlKind::Text { max_chars } => ControlInput::Text {
            max_chars: *max_chars,
        },
    }
}

fn parse_field_input(kind: &ControlKind, text: &str) -> Result<SettingValue, FieldError> {
    match kind {
        ControlKind::Integer { .. } | ControlKind::Number { .. } => {
            parse_numeric_entry(&control_input(kind), text).map_err(FieldError::Entry)
        }
        ControlKind::Toggle => match text.trim().to_ascii_lowercase().as_str() {
            "on" | "true" | "yes" => Ok(SettingValue::Boolean(true)),
            "off" | "false" | "no" => Ok(SettingValue::Boolean(false)),
            _ => Err(FieldError::NotAnOption {
                options: vec!["on".to_owned(), "off".to_owned()],
            }),
        },
        ControlKind::Choice { options } => {
            let text = text.trim();
            options
                .iter()
                .find(|option| option.as_ref() == text)
                .map(|option| SettingValue::Text(option.clone()))
                .ok_or_else(|| FieldError::NotAnOption {
                    options: options.iter().map(ToString::to_string).collect(),
                })
        }
        ControlKind::Text { max_chars } => {
            if text.chars().any(char::is_control) {
                return Err(FieldError::ControlCharacters);
            }
            let text = text.trim();
            if text.chars().count() > *max_chars {
                return Err(FieldError::TooLong {
                    max_chars: *max_chars,
                });
            }
            Ok(SettingValue::text(text))
        }
    }
}

impl SettingsField {
    /// Whether the descriptor is declared for a later release.
    #[must_use]
    pub const fn planned_for_later(&self) -> bool {
        matches!(self.state, ControlState::Planning(_))
    }
}
