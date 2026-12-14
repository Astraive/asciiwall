//! Settings drafts, confirmed side-effect actions and the reactive-effect flow.
//!
//! The editor emits [`UiCommand`]s and nothing else. Settings edits only ever
//! produce [`UiCommand::ApplySettings`]; permission grants, autostart, network,
//! cache clear, factory reset and diagnostic export are separate
//! [`SideEffect`]s that need their own confirmation and never enter the draft,
//! its undo history or a reset to defaults.

use std::collections::BTreeMap;
use std::sync::Arc;

use ascii_config::{
    Constraints, Registry, ResolveError, SettingKey, SettingLayers, SettingScope, SettingSource,
    SettingValue, reset_assignment, reset_section, resolve_settings,
};

use ascii_core::MonitorId;

use crate::capability::{CapabilityFact, CapabilityState, HostCapabilities};
use crate::displays::RuleScope;
use crate::library::{LibraryCommand, RepairCommand};
use crate::settings::{ControlState, SettingsGroup, control_state};

mod model;
mod panel;

pub use model::{
    AllOutputsMode, ApplyFailure, ApplyReply, ApplyRequest, ApplyTarget, ConflictChoice,
    EditorAction, EditorError, EditorModel, EditorPrompt, MAX_CONTENT_LABEL_BYTES, MAX_NOTICES,
    MAX_RETAINED_DRAFTS, Notice, OutputDraft, SavedAssignment, SwitchChoice,
};
pub use panel::{
    EditorPanel, OutputTab, PanelAction, PanelActionId, PanelChoice, PanelPrompt, draft_controls,
    draft_effective, refusal_text,
};

/// Maximum draft snapshots kept for undo.
pub const MAX_UNDO_DEPTH: usize = 64;
/// Maximum synthetic samples in one reactive preview.
pub const MAX_SYNTHETIC_SAMPLES: usize = 256;

/// Settings that change only through their own confirmed action.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SeparateAction {
    ObservationGrant,
    Autostart,
    Network,
}

impl SeparateAction {
    #[must_use]
    pub const fn explanation(self) -> &'static str {
        match self {
            Self::ObservationGrant => {
                "Observation is enabled only through its own permission step, never by Apply, \
                 undo, a preset or a package."
            }
            Self::Autostart => {
                "Starting with the system is its own confirmed action, never part of Apply or undo."
            }
            Self::Network => {
                "Network access is its own confirmed action, never part of Apply, undo or a \
                 package."
            }
        }
    }
}

/// The separate action that owns `key`, if any.
#[must_use]
pub fn separate_action(key: &str) -> Option<SeparateAction> {
    match key {
        "privacy.pointer-observation"
        | "privacy.button-observation"
        | "privacy.window-observation" => Some(SeparateAction::ObservationGrant),
        "startup.autostart" => Some(SeparateAction::Autostart),
        "privacy.network-enabled" | "library.online-catalog" => Some(SeparateAction::Network),
        _ => None,
    }
}

/// One staged settings change. `value: None` removes the override (reset).
#[derive(Clone, Debug, PartialEq)]
pub struct DraftEdit {
    pub source: SettingSource,
    pub key: SettingKey,
    pub value: Option<SettingValue>,
}

/// A confirmed action with a side effect outside the settings draft.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SideEffect {
    /// Ask the host to start a supported observer after an explicit grant.
    ObserverGrant {
        feature: String,
    },
    /// Stop an observer and clear its transient history.
    ObserverRevoke {
        feature: String,
    },
    Autostart {
        enabled: bool,
    },
    Network {
        enabled: bool,
    },
    ClearCache,
    FactoryReset,
    /// Export diagnostics; `full` needs fresh consent every time.
    ExportDiagnostics {
        full: bool,
    },
}

impl SideEffect {
    /// Confirmation text shown before the action runs.
    #[must_use]
    pub fn prompt(&self) -> String {
        match self {
            Self::ObserverGrant { feature } => format!(
                "Allow AsciiWall to observe `{feature}`? Data is processed locally in memory and \
                 never stored or sent. You can turn it off at any time."
            ),
            Self::ObserverRevoke { feature } => {
                format!("Stop observing `{feature}` and clear its recent history?")
            }
            Self::Autostart { enabled: true } => {
                "Start AsciiWall when you sign in to this computer?".to_owned()
            }
            Self::Autostart { enabled: false } => {
                "Stop starting AsciiWall when you sign in?".to_owned()
            }
            Self::Network { enabled: true } => {
                "Allow explicit downloads from the online catalog? Nothing is uploaded.".to_owned()
            }
            Self::Network { enabled: false } => "Turn off network access?".to_owned(),
            Self::ClearCache => {
                "Clear cached previews and conversions? Library assets, your files and settings \
                 are kept."
                    .to_owned()
            }
            Self::FactoryReset => {
                "Reset all AsciiWall settings? Library assets and your files are not deleted."
                    .to_owned()
            }
            Self::ExportDiagnostics { full: false } => {
                "Export a redacted diagnostic report to a file you choose?".to_owned()
            }
            Self::ExportDiagnostics { full: true } => {
                "Export a full diagnostic report? It may include local paths and display details. \
                 This consent applies to this export only."
                    .to_owned()
            }
        }
    }
}

/// Every command the controls can emit.
#[derive(Clone, Debug, PartialEq)]
pub enum UiCommand {
    /// Commit a settings revision. Never carries a side effect.
    ApplySettings {
        base_revision: u64,
        edits: Vec<DraftEdit>,
    },
    /// Run a separately confirmed side effect.
    Run(SideEffect),
    /// Change a runtime-supported local app rule.
    SetAppRule {
        rule_id: String,
        enabled: bool,
        scope: RuleScope,
    },
    /// Transactional, output-targeted assignment Apply (UIX-002). The controller validates,
    /// prepares, transitions and only then commits each target against its expected revision.
    ApplyAssignment(ApplyRequest),
    /// Retire an in-flight Apply; a late completion must be discarded.
    CancelApply { ticket: u64 },
    /// Render a draft preview for exactly one output.
    PreviewDraft {
        ticket: u64,
        output: MonitorId,
        content: String,
        edits: Vec<DraftEdit>,
    },
    /// Retire an in-flight preview.
    CancelPreview { ticket: u64 },
    /// Stop the saved wallpaper on one output. Does not touch drafts.
    StopOutput { output: MonitorId },
    /// Export the saved (applied) assignment of one output at a known revision.
    ExportSaved { output: MonitorId, revision: u64 },
    /// Save the draft's portable values as a local variant of `base_content`. Signed package
    /// bytes are never modified.
    SaveVariant {
        name: String,
        base_content: String,
        values: Vec<(SettingKey, SettingValue)>,
    },
    /// Ask the controller for its current saved assignment of `output` (after a conflict or a
    /// stale completion).
    ReloadSaved { output: MonitorId },
    /// Source and font repair (UIX-005): picker, single-file inspection, local reference or
    /// variant update, font override and export font decision.
    Repair(RepairCommand),
    /// Library page (UIX-004): local index, catalog refresh, per-item import, conflict variants
    /// and dependency-aware removal. Never an activation.
    Library(LibraryCommand),
}

impl From<RepairCommand> for UiCommand {
    fn from(command: RepairCommand) -> Self {
        Self::Repair(command)
    }
}

impl From<LibraryCommand> for UiCommand {
    fn from(command: LibraryCommand) -> Self {
        Self::Library(command)
    }
}

/// Why an edit or apply was refused.
#[derive(Clone, Debug, PartialEq)]
pub enum EditError {
    UnknownKey(String),
    /// Enforced v1 policy; not an opt-out.
    EnforcedPolicy(SettingKey),
    /// Later-release control; nothing acts on it.
    Planning(SettingKey),
    /// Must go through its own confirmed action.
    SeparateAction(SettingKey, SeparateAction),
    /// The value or combination failed settings validation.
    Invalid(ResolveError),
    NothingToApply,
}

/// Revisioned settings draft with bounded undo/redo.
#[derive(Clone, Debug)]
pub struct SettingsEditor {
    registry: Arc<Registry>,
    committed: SettingLayers,
    revision: u64,
    draft: BTreeMap<SettingKey, DraftEdit>,
    undo: Vec<BTreeMap<SettingKey, DraftEdit>>,
    redo: Vec<BTreeMap<SettingKey, DraftEdit>>,
}

impl SettingsEditor {
    #[must_use]
    pub fn new(registry: Arc<Registry>, committed: SettingLayers, revision: u64) -> Self {
        Self {
            registry,
            committed,
            revision,
            draft: BTreeMap::new(),
            undo: Vec::new(),
            redo: Vec::new(),
        }
    }

    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    #[must_use]
    pub fn has_unsaved_changes(&self) -> bool {
        !self.draft.is_empty()
    }

    pub fn draft(&self) -> impl Iterator<Item = &DraftEdit> {
        self.draft.values()
    }

    /// Committed layers plus the draft.
    #[must_use]
    pub fn draft_layers(&self) -> SettingLayers {
        let mut layers = self.committed.clone();
        apply_edits(&mut layers, self.draft.values());
        layers
    }

    /// Stages a value at the layer the descriptor's scope allows.
    pub fn edit(&mut self, key: &str, value: SettingValue) -> Result<(), EditError> {
        let (key, source) = self.editable(key)?;
        self.stage(DraftEdit {
            source,
            key,
            value: Some(value),
        })
    }

    /// Stages removal of this control's override, revealing the next layer.
    pub fn reset(&mut self, key: &str) -> Result<(), EditError> {
        let (key, source) = self.editable(key)?;
        self.stage(DraftEdit {
            source,
            key,
            value: None,
        })
    }

    /// Resets every directly editable control in a group. Enforced, planning
    /// and separate-action controls are left untouched.
    pub fn reset_group(&mut self, group: SettingsGroup) -> Result<usize, EditError> {
        let keys: Vec<SettingKey> = self
            .registry
            .descriptors()
            .filter(|descriptor| SettingsGroup::of(descriptor) == group)
            .filter(|descriptor| {
                matches!(
                    control_state(descriptor, &HostCapabilities::default()),
                    ControlState::Editable | ControlState::CapabilityLimited(_)
                )
            })
            .map(|descriptor| descriptor.key().clone())
            .collect();
        let before = self.draft.clone();
        for key in &keys {
            let source = layer_for(self.registry.get(key).map(|d| d.scope()));
            self.draft.insert(
                key.clone(),
                DraftEdit {
                    source,
                    key: key.clone(),
                    value: None,
                },
            );
        }
        if let Err(error) = self.validate() {
            self.draft = before;
            return Err(error);
        }
        self.push_undo(before);
        Ok(keys.len())
    }

    /// Stages removal of every assignment-layer override in `section` (CFG-003
    /// [`reset_section`] semantics), revealing the preset/package values. Returns the number of
    /// overrides staged for removal.
    pub fn reset_section(&mut self, section: &str) -> Result<usize, EditError> {
        self.stage_removals(|layers| {
            reset_section(layers, SettingSource::Assignment, section);
        })
    }

    /// Stages removal of every assignment and session override (CFG-003 [`reset_assignment`]
    /// semantics) so the assignment's chosen preset/package shows again.
    pub fn reset_assignment(&mut self) -> Result<usize, EditError> {
        self.stage_removals(|layers| {
            reset_assignment(layers);
        })
    }

    /// The committed layers this draft is based on.
    #[must_use]
    pub const fn committed(&self) -> &SettingLayers {
        &self.committed
    }

    /// Validates the draft against `constraints` without committing anything. The controller
    /// owns the commit; the editor is rebased only after it reports success.
    pub fn pending_edits(&self, constraints: &Constraints) -> Result<Vec<DraftEdit>, EditError> {
        resolve_settings(&self.registry, &self.draft_layers(), constraints)
            .map_err(EditError::Invalid)?;
        Ok(self.draft.values().cloned().collect())
    }

    fn stage_removals(
        &mut self,
        reset: impl FnOnce(&mut SettingLayers),
    ) -> Result<usize, EditError> {
        let current = self.draft_layers();
        let mut target = current.clone();
        reset(&mut target);
        let before = self.draft.clone();
        let mut staged = 0;
        for source in [SettingSource::Assignment, SettingSource::Session] {
            for key in current.values(source).keys() {
                if !target.values(source).contains_key(key) {
                    self.draft.insert(
                        key.clone(),
                        DraftEdit {
                            source,
                            key: key.clone(),
                            value: None,
                        },
                    );
                    staged += 1;
                }
            }
        }
        if staged == 0 {
            return Ok(0);
        }
        if let Err(error) = self.validate() {
            self.draft = before;
            return Err(error);
        }
        self.push_undo(before);
        Ok(staged)
    }

    pub fn undo(&mut self) -> bool {
        let Some(previous) = self.undo.pop() else {
            return false;
        };
        self.redo.push(std::mem::replace(&mut self.draft, previous));
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo.pop() else {
            return false;
        };
        self.undo.push(std::mem::replace(&mut self.draft, next));
        true
    }

    /// Discards uncommitted edits.
    pub fn cancel(&mut self) {
        self.draft.clear();
        self.undo.clear();
        self.redo.clear();
    }

    /// Validates the draft against `constraints` and commits it as a new
    /// revision. The emitted command never contains a side effect.
    pub fn apply(&mut self, constraints: &Constraints) -> Result<UiCommand, EditError> {
        if self.draft.is_empty() {
            return Err(EditError::NothingToApply);
        }
        let layers = self.draft_layers();
        resolve_settings(&self.registry, &layers, constraints).map_err(EditError::Invalid)?;
        let edits = std::mem::take(&mut self.draft).into_values().collect();
        let command = UiCommand::ApplySettings {
            base_revision: self.revision,
            edits,
        };
        self.committed = layers;
        self.revision += 1;
        self.undo.clear();
        self.redo.clear();
        Ok(command)
    }

    fn editable(&self, key: &str) -> Result<(SettingKey, SettingSource), EditError> {
        let descriptor = self
            .registry
            .get_str(key)
            .ok_or_else(|| EditError::UnknownKey(key.to_owned()))?;
        let setting = descriptor.key().clone();
        match control_state(descriptor, &HostCapabilities::default()) {
            ControlState::EnforcedPolicy(_) => Err(EditError::EnforcedPolicy(setting)),
            ControlState::Planning(_) => Err(EditError::Planning(setting)),
            ControlState::SeparateAction(action) => Err(EditError::SeparateAction(setting, action)),
            ControlState::Editable | ControlState::CapabilityLimited(_) => {
                Ok((setting, layer_for(Some(descriptor.scope()))))
            }
        }
    }

    fn stage(&mut self, edit: DraftEdit) -> Result<(), EditError> {
        let before = self.draft.clone();
        self.draft.insert(edit.key.clone(), edit);
        if let Err(error) = self.validate() {
            self.draft = before;
            return Err(error);
        }
        self.push_undo(before);
        Ok(())
    }

    fn validate(&self) -> Result<(), EditError> {
        resolve_settings(
            &self.registry,
            &self.draft_layers(),
            &Constraints::default(),
        )
        .map(|_| ())
        .map_err(EditError::Invalid)
    }

    fn push_undo(&mut self, before: BTreeMap<SettingKey, DraftEdit>) {
        if self.undo.len() == MAX_UNDO_DEPTH {
            self.undo.remove(0);
        }
        self.undo.push(before);
        self.redo.clear();
    }
}

fn layer_for(scope: Option<SettingScope>) -> SettingSource {
    match scope {
        Some(SettingScope::A) => SettingSource::Application,
        Some(SettingScope::S) => SettingSource::Session,
        _ => SettingSource::Assignment,
    }
}

fn apply_edits<'a>(layers: &mut SettingLayers, edits: impl Iterator<Item = &'a DraftEdit>) {
    for edit in edits {
        match &edit.value {
            Some(value) => layers.set(edit.source, edit.key.clone(), value.clone()),
            None => {
                layers.remove(edit.source, &edit.key);
            }
        }
    }
}

/// A pending confirmation for one side effect.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Confirmation {
    token: u64,
    effect: SideEffect,
}

impl Confirmation {
    #[must_use]
    pub const fn effect(&self) -> &SideEffect {
        &self.effect
    }

    #[must_use]
    pub fn prompt(&self) -> String {
        self.effect.prompt()
    }
}

/// Why a side effect could not be requested or confirmed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SideEffectError {
    /// The host cannot grant this feature (unsupported, denied or unknown).
    GrantUnsupported(CapabilityFact),
    /// The confirmation was superseded or already used.
    StaleConfirmation,
}

/// Issues single-use confirmations. Only one confirmation is outstanding;
/// requesting another invalidates it, so consent is never reused.
#[derive(Clone, Debug, Default)]
pub struct SideEffects {
    next_token: u64,
    pending: Option<Confirmation>,
}

impl SideEffects {
    /// Starts a confirmation. Observer grants are offered only for features the
    /// host reports as needing permission.
    pub fn request(
        &mut self,
        effect: SideEffect,
        capabilities: &HostCapabilities,
    ) -> Result<Confirmation, SideEffectError> {
        if let SideEffect::ObserverGrant { feature } = &effect {
            let fact = capabilities.fact(feature);
            if !fact.state().grant_supported() {
                self.pending = None;
                return Err(SideEffectError::GrantUnsupported(fact));
            }
        }
        self.next_token += 1;
        let confirmation = Confirmation {
            token: self.next_token,
            effect,
        };
        self.pending = Some(confirmation.clone());
        Ok(confirmation)
    }

    /// Resolves a confirmation. `accepted == false` declines and emits nothing.
    pub fn confirm(
        &mut self,
        confirmation: &Confirmation,
        accepted: bool,
    ) -> Result<Option<UiCommand>, SideEffectError> {
        if self.pending.as_ref() != Some(confirmation) {
            return Err(SideEffectError::StaleConfirmation);
        }
        let effect = self.pending.take().map(|pending| pending.effect);
        Ok(effect.filter(|_| accepted).map(UiCommand::Run))
    }

    #[must_use]
    pub const fn pending(&self) -> Option<&Confirmation> {
        self.pending.as_ref()
    }
}

/// A reactive visual effect selected in the editor.
#[derive(Clone, Debug, PartialEq)]
pub struct ReactiveEffect {
    pub id: String,
    /// Capability the live effect needs (for example `pointer-position`).
    pub required_feature: String,
    /// Portable visual values the effect sets when applied.
    pub visual_values: Vec<(String, SettingValue)>,
}

/// Input that drove a preview.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PreviewInput {
    /// Locally generated input; no observer is involved.
    Synthetic,
}

/// A deterministic synthetic-input preview.
#[derive(Clone, Debug, PartialEq)]
pub struct SyntheticPreview {
    pub input: PreviewInput,
    /// Normalized pointer positions in `[0, 1]`.
    pub samples: Vec<(f32, f32)>,
}

/// Stage of the reactive flow.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReactiveStage {
    /// Effect chosen; capability and scope explained.
    Explained,
    /// Previewed with synthetic input.
    Previewed,
    /// The user declined (or the host cannot offer) observation.
    ObservationDeclined,
    /// The user asked for a grant; the confirmation is pending.
    GrantPending,
    /// Visual values were staged in the editor.
    Applied,
}

/// Choose effect, explain capability, preview synthetically, optionally grant,
/// then apply. Denial or an unsupported host still allows preview and apply of
/// the visual values; the live reaction then stays at its safe fallback.
#[derive(Clone, Debug)]
pub struct ReactiveFlow {
    effect: ReactiveEffect,
    fact: CapabilityFact,
    stage: ReactiveStage,
}

impl ReactiveFlow {
    #[must_use]
    pub fn start(effect: ReactiveEffect, capabilities: &HostCapabilities) -> Self {
        let fact = capabilities.fact(&effect.required_feature);
        Self {
            effect,
            fact,
            stage: ReactiveStage::Explained,
        }
    }

    #[must_use]
    pub const fn stage(&self) -> ReactiveStage {
        self.stage
    }

    #[must_use]
    pub const fn capability(&self) -> &CapabilityFact {
        &self.fact
    }

    /// Names the exact feature, its state, scope and confidence.
    #[must_use]
    pub fn explanation(&self) -> String {
        let live = match self.fact.state() {
            CapabilityState::Available => "It can react live.",
            CapabilityState::PermissionRequired => {
                "It reacts live only after you allow observation; preview works without it."
            }
            _ => "It cannot react live here; preview uses synthetic input only.",
        };
        format!(
            "Effect `{}` needs {}. {live}",
            self.effect.id,
            self.fact.explain()
        )
    }

    /// Runs a preview from deterministic synthetic input. Works in every
    /// capability state and never touches an observer.
    pub fn preview(&mut self, samples: usize) -> SyntheticPreview {
        let count = samples.clamp(1, MAX_SYNTHETIC_SAMPLES);
        let samples = (0..count)
            .map(|index| {
                let t = index as f32 / count as f32;
                let angle = t * std::f32::consts::TAU;
                (0.5 + 0.35 * angle.cos(), 0.5 + 0.35 * angle.sin())
            })
            .collect();
        if self.stage == ReactiveStage::Explained {
            self.stage = ReactiveStage::Previewed;
        }
        SyntheticPreview {
            input: PreviewInput::Synthetic,
            samples,
        }
    }

    /// The grant this flow may offer, only when the host supports a grant.
    #[must_use]
    pub fn grant_offer(&self) -> Option<SideEffect> {
        self.fact
            .state()
            .grant_supported()
            .then(|| SideEffect::ObserverGrant {
                feature: self.fact.feature().to_owned(),
            })
    }

    /// Explicitly requests the grant through the separate confirmation.
    pub fn request_grant(
        &mut self,
        side_effects: &mut SideEffects,
        capabilities: &HostCapabilities,
    ) -> Result<Confirmation, SideEffectError> {
        let Some(effect) = self.grant_offer() else {
            self.stage = ReactiveStage::ObservationDeclined;
            return Err(SideEffectError::GrantUnsupported(self.fact.clone()));
        };
        let confirmation = side_effects.request(effect, capabilities)?;
        self.stage = ReactiveStage::GrantPending;
        Ok(confirmation)
    }

    /// Declines observation; preview and apply remain available.
    pub fn decline(&mut self) {
        self.stage = ReactiveStage::ObservationDeclined;
    }

    /// Stages the effect's portable visual values. Only portable (P) keys are
    /// accepted, so applying never grants observation or local policy.
    pub fn apply(&mut self, editor: &mut SettingsEditor) -> Result<(), EditError> {
        for (key, _) in &self.effect.visual_values {
            match editor.registry.get_str(key) {
                Some(descriptor) if descriptor.scope() == SettingScope::P => {}
                Some(descriptor) => {
                    return Err(EditError::SeparateAction(
                        descriptor.key().clone(),
                        SeparateAction::ObservationGrant,
                    ));
                }
                None => return Err(EditError::UnknownKey(key.clone())),
            }
        }
        for (key, value) in &self.effect.visual_values {
            editor.edit(key, value.clone())?;
        }
        self.stage = ReactiveStage::Applied;
        Ok(())
    }
}

/// Why a package suggestion was dropped.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SuggestionRejection {
    UnknownKey,
    /// Packages may only suggest portable visual (P) values; application
    /// policy, app rules, machine paths, autostart, network and consent are
    /// local-only.
    NotPortable(SettingScope),
    InvalidValue,
}

/// Result of screening a package's suggestions.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SuggestionScreening {
    pub accepted: Vec<(SettingKey, SettingValue)>,
    pub rejected: Vec<(String, SuggestionRejection)>,
}

impl SuggestionScreening {
    /// The package layer built from accepted suggestions only.
    #[must_use]
    pub fn package_layer(&self) -> SettingLayers {
        let mut layers = SettingLayers::default();
        for (key, value) in &self.accepted {
            layers.set(SettingSource::Package, key.clone(), value.clone());
        }
        layers
    }
}

/// Splits package suggestions into accepted portable values and rejections.
/// Rejected entries never reach any layer.
pub fn screen_package_suggestions<'a>(
    registry: &Registry,
    suggestions: impl IntoIterator<Item = (&'a str, SettingValue)>,
) -> SuggestionScreening {
    let mut screening = SuggestionScreening::default();
    for (name, value) in suggestions {
        let Some(descriptor) = registry.get_str(name) else {
            screening
                .rejected
                .push((name.to_owned(), SuggestionRejection::UnknownKey));
            continue;
        };
        if descriptor.scope() != SettingScope::P || separate_action(name).is_some() {
            screening.rejected.push((
                name.to_owned(),
                SuggestionRejection::NotPortable(descriptor.scope()),
            ));
            continue;
        }
        let mut single = SettingLayers::default();
        single.set(
            SettingSource::Package,
            descriptor.key().clone(),
            value.clone(),
        );
        if resolve_settings(registry, &single, &Constraints::default()).is_err() {
            screening
                .rejected
                .push((name.to_owned(), SuggestionRejection::InvalidValue));
            continue;
        }
        screening.accepted.push((descriptor.key().clone(), value));
    }
    screening
}

/// Portable visual values only: application policy, output assignment, app
/// rules, session state and capability facts are never included.
#[must_use]
pub fn portable_values(
    registry: &Registry,
    values: &BTreeMap<SettingKey, SettingValue>,
) -> BTreeMap<SettingKey, SettingValue> {
    values
        .iter()
        .filter(|(key, _)| {
            registry
                .get(key)
                .is_some_and(|descriptor| descriptor.scope() == SettingScope::P)
        })
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}
