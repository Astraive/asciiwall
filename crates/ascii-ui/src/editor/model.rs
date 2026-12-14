//! Revisioned per-output assignment drafts, bounded undo and output-targeted Apply (UIX-002).
//!
//! [`EditorModel`] is the D12 editor contract: `dispatch(EditorAction) -> Vec<UiCommand>`. It
//! holds a draft for exactly one output at a time, separate from the saved assignment and the
//! visible wallpaper, which the controller owns:
//!
//! * Undo/redo walk a bounded draft history (content choice and settings edits). Revert reloads
//!   the saved revision; Cancel drops the draft and retires in-flight preview/Apply work. None of
//!   them emits an Apply, so the saved assignment and its resources are untouched.
//! * Apply emits [`UiCommand::ApplyAssignment`] with an explicit target list and the expected
//!   revision of every target. The draft is rebased only after the controller reports the commit
//!   for that ticket; failure, cancellation and discard keep the draft and the saved assignment.
//! * Every preview and Apply carries a ticket. Switching output, Cancel, closing the panel (for
//!   previews) or a newer request retires the ticket, so a late completion can never attach to
//!   another output's draft.
//! * A saved revision newer than the draft's base, from the CLI or another writer, raises a
//!   conflict prompt with the current revision. The draft is never silently rebased or applied
//!   over it; only an explicit [`ConflictChoice`] resolves it.
//! * Apply to the selected output is the default. Apply to all outputs needs an explicit request
//!   and a confirmation naming the fit (independent per-output fit or one spanned image); it is
//!   never inferred from an output switch or matching sizes, and it resets after each use.
//!
//! Permission grants, downloads, destructive file actions and autostart remain
//! [`SideEffect`](super::SideEffect)s with their own confirmation and never enter this history.

use std::collections::BTreeMap;
use std::sync::Arc;

use ascii_config::{Constraints, Registry, SettingLayers, SettingSource, SettingValue};
use ascii_core::MonitorId;

use super::{
    DraftEdit, EditError, MAX_UNDO_DEPTH, SettingsEditor, UiCommand, portable_values,
    separate_action,
};
use crate::capability::{CapabilityState, HostCapabilities};
use crate::displays::MAX_OUTPUTS;
use crate::settings::SettingsGroup;

/// Maximum drafts retained for outputs other than the selected one.
pub const MAX_RETAINED_DRAFTS: usize = MAX_OUTPUTS;
/// Maximum bytes of a content label (package, preset or imported source reference).
pub const MAX_CONTENT_LABEL_BYTES: usize = 256;
/// Maximum notices kept for the status area; the oldest is dropped first.
pub const MAX_NOTICES: usize = 16;

/// The saved assignment of one output, as last reported by the controller.
#[derive(Clone, Debug)]
pub struct SavedAssignment {
    /// Content reference (package, preset or imported source); empty when nothing is assigned.
    pub content: String,
    /// Saved setting layers for this assignment.
    pub layers: SettingLayers,
    /// Saved-assignment revision for this output.
    pub revision: u64,
}

impl SavedAssignment {
    /// Same content, revision and assignment/session overrides.
    #[must_use]
    pub fn same_as(&self, other: &Self) -> bool {
        self.content == other.content
            && self.revision == other.revision
            && [SettingSource::Assignment, SettingSource::Session]
                .iter()
                .all(|source| self.layers.values(*source) == other.layers.values(*source))
    }
}

/// How an explicitly confirmed all-output Apply fits the content.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AllOutputsMode {
    /// Every output gets its own copy, fitted to that output alone.
    IndependentFit,
    /// One image spans the combined desktop area.
    Span,
}

impl AllOutputsMode {
    #[must_use]
    pub const fn explanation(self) -> &'static str {
        match self {
            Self::IndependentFit => {
                "Each display gets its own copy, fitted to that display on its own. Displays of \
                 equal size still fit independently."
            }
            Self::Span => {
                "One image is stretched across the combined desktop area; each display shows only \
                 its part."
            }
        }
    }
}

/// One explicit Apply target and the saved revision the draft expects to replace there.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ApplyTarget {
    pub output: MonitorId,
    pub expected_revision: u64,
}

/// Payload of [`UiCommand::ApplyAssignment`].
#[derive(Clone, Debug, PartialEq)]
pub struct ApplyRequest {
    /// Editor ticket; the controller echoes it in every [`ApplyReply`].
    pub ticket: u64,
    /// Explicit targets. A selected-output Apply has exactly one.
    pub targets: Vec<ApplyTarget>,
    /// `None` for a selected-output Apply; the confirmed fit for an all-output Apply.
    pub all_outputs: Option<AllOutputsMode>,
    pub content: String,
    pub edits: Vec<DraftEdit>,
}

/// Categorized failure reported by the controller. The saved assignment is unchanged.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ApplyFailure {
    /// The candidate failed validation before preparation.
    Validation(String),
    /// Resource preparation (decode, conversion, atlas, budget) failed.
    Preparation(String),
    /// Attach or native switch failed; the previous wallpaper stays.
    Transition(String),
}

/// Controller reply for one target of an Apply ticket.
#[derive(Clone, Debug)]
pub enum ApplyReply {
    /// The target now presents and saves this assignment.
    Committed { saved: SavedAssignment },
    /// The expected revision was stale; `current` is the controller's saved assignment.
    Conflict { current: SavedAssignment },
    /// Validation, preparation or transition failed; nothing changed.
    Failed {
        failure: ApplyFailure,
        current_revision: u64,
    },
    /// Superseded or cancelled; resources were released and nothing changed.
    Discarded { current_revision: u64 },
}

/// Answer to the unsaved-changes prompt shown before switching output.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SwitchChoice {
    /// Apply the draft to its own output first, then switch.
    Save,
    /// Drop the draft, then switch.
    Discard,
    /// Keep the draft associated with its original output, then switch.
    Retain,
    /// Stay on the current output.
    Stay,
}

/// Answer to a writer conflict.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConflictChoice {
    /// Drop the draft and load the controller's current saved revision.
    Reload,
    /// Keep the draft's edits and explicitly re-base them on the current revision. Nothing is
    /// applied; the user reviews and applies again.
    KeepEditsOnCurrent,
}

/// Every action the editor accepts. Keyboard and pointer bindings both map onto these.
#[derive(Clone, Debug)]
pub enum EditorAction {
    /// Host topology and saved assignments (controller truth).
    OutputsChanged(Vec<(MonitorId, SavedAssignment)>),
    /// Another writer (CLI, another window) saved `saved` for `output`.
    SavedChanged {
        output: MonitorId,
        saved: SavedAssignment,
    },
    SelectOutput(MonitorId),
    ResolveSwitch(SwitchChoice),
    /// Stage content (an imported source, package or preset reference) for the draft.
    Import(String),
    Edit {
        key: String,
        value: SettingValue,
    },
    ResetControl(String),
    ResetSection(String),
    ResetGroup(SettingsGroup),
    ResetAssignment,
    Undo,
    Redo,
    Revert,
    Cancel,
    Preview,
    PreviewReady {
        ticket: u64,
        output: MonitorId,
    },
    Apply,
    RequestApplyAll(AllOutputsMode),
    ConfirmApplyAll(bool),
    ApplyFinished {
        ticket: u64,
        output: MonitorId,
        reply: ApplyReply,
    },
    ResolveConflict(ConflictChoice),
    Stop,
    Export,
    SaveVariant(String),
    ClosePanel,
    OpenPanel,
    CapabilitiesChanged(HostCapabilities),
}

impl EditorAction {
    /// Keyboard chords for the parameterless D12 actions. Import, edits and prompt answers come
    /// from focused dialogs and controls, which are keyboard reachable on their own.
    #[must_use]
    pub fn for_shortcut(chord: &str) -> Option<Self> {
        Some(match chord {
            "Ctrl+Z" => Self::Undo,
            "Ctrl+Y" | "Ctrl+Shift+Z" => Self::Redo,
            "Ctrl+P" => Self::Preview,
            "Ctrl+Enter" => Self::Apply,
            "Ctrl+Shift+R" => Self::Revert,
            "Escape" => Self::Cancel,
            "Ctrl+Shift+Period" => Self::Stop,
            "Ctrl+E" => Self::Export,
            _ => return None,
        })
    }
}

/// Why an action was refused. Refusals emit no command and change nothing.
#[derive(Clone, Debug, PartialEq)]
pub enum EditorError {
    NoOutputSelected,
    OutputNotConnected(MonitorId),
    /// A prompt must be answered first.
    PromptPending,
    /// A writer conflict must be resolved first.
    Conflict {
        output: MonitorId,
        current_revision: u64,
    },
    /// Another Apply is still in flight.
    ApplyInFlight,
    NothingToApply,
    NothingAssigned,
    InvalidContent,
    InvalidVariantName,
    Edit(EditError),
}

/// A prompt the user must answer before the editor continues.
#[derive(Clone, Debug, PartialEq)]
pub enum EditorPrompt {
    /// Unsaved edits on `from` before switching to `to`.
    UnsavedSwitch {
        from: MonitorId,
        to: MonitorId,
        apply_in_flight: bool,
    },
    /// Another writer saved a newer revision than the draft's base.
    Conflict {
        output: MonitorId,
        base_revision: u64,
        current_revision: u64,
    },
    /// Explicit confirmation of an all-output Apply.
    ApplyAll {
        mode: AllOutputsMode,
        outputs: Vec<MonitorId>,
    },
}

impl EditorPrompt {
    /// Text shown with the prompt.
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            Self::UnsavedSwitch {
                apply_in_flight, ..
            } => {
                let pending = if *apply_in_flight {
                    " The Apply in progress for this display will be cancelled."
                } else {
                    ""
                };
                format!(
                    "This display has changes that are not applied. Save them to this display, \
                     discard them, or keep them as a draft for this display before switching.\
                     {pending}"
                )
            }
            Self::Conflict {
                base_revision,
                current_revision,
                ..
            } => format!(
                "The saved assignment changed elsewhere (revision {current_revision}; your draft \
                 started from revision {base_revision}). Nothing was overwritten. Reload the \
                 current assignment, or keep your edits on top of it and review before applying."
            ),
            Self::ApplyAll { mode, outputs } => format!(
                "Apply to all {} connected displays? {} The selected display stays the default \
                 target for later applies.",
                outputs.len(),
                mode.explanation()
            ),
        }
    }
}

/// Status-area notice.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Notice {
    Applied {
        output: MonitorId,
        revision: u64,
    },
    ApplyFailed {
        output: MonitorId,
        failure: ApplyFailure,
    },
    ApplyDiscarded {
        output: MonitorId,
    },
    /// A completion for a retired ticket was ignored.
    StaleCompletionIgnored {
        ticket: u64,
    },
    /// A capability the draft's content needs is missing; the explanation stays visible.
    CapabilityMissing(String),
    /// Unapplied edits kept for an output while the panel was closed or another output selected.
    DraftRetained {
        output: MonitorId,
    },
    OutputDisconnected {
        output: MonitorId,
    },
}

/// A draft for one output.
#[derive(Clone, Debug)]
pub struct OutputDraft {
    output: MonitorId,
    base_revision: u64,
    saved_content: String,
    content: String,
    settings: SettingsEditor,
    undo: Vec<HistoryEntry>,
    redo: Vec<HistoryEntry>,
}

#[derive(Clone, Debug)]
enum HistoryEntry {
    Settings,
    Content(String),
}

impl OutputDraft {
    fn from_saved(registry: &Arc<Registry>, output: MonitorId, saved: &SavedAssignment) -> Self {
        Self {
            output,
            base_revision: saved.revision,
            saved_content: saved.content.clone(),
            content: saved.content.clone(),
            settings: SettingsEditor::new(registry.clone(), saved.layers.clone(), saved.revision),
            undo: Vec::new(),
            redo: Vec::new(),
        }
    }

    #[must_use]
    pub const fn output(&self) -> MonitorId {
        self.output
    }

    /// Saved revision this draft started from.
    #[must_use]
    pub const fn base_revision(&self) -> u64 {
        self.base_revision
    }

    #[must_use]
    pub fn content(&self) -> &str {
        &self.content
    }

    #[must_use]
    pub const fn settings(&self) -> &SettingsEditor {
        &self.settings
    }

    #[must_use]
    pub fn is_dirty(&self) -> bool {
        self.content != self.saved_content || self.settings.has_unsaved_changes()
    }

    #[must_use]
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    #[must_use]
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    fn record(&mut self, entry: HistoryEntry) {
        if self.undo.len() == MAX_UNDO_DEPTH {
            self.undo.remove(0);
        }
        self.undo.push(entry);
        self.redo.clear();
    }

    fn settings_change(
        &mut self,
        change: impl FnOnce(&mut SettingsEditor) -> Result<usize, EditError>,
    ) -> Result<(), EditError> {
        if change(&mut self.settings)? > 0 {
            self.record(HistoryEntry::Settings);
        }
        Ok(())
    }

    fn undo(&mut self) -> bool {
        let Some(entry) = self.undo.pop() else {
            return false;
        };
        let inverse = match entry {
            HistoryEntry::Settings => {
                self.settings.undo();
                HistoryEntry::Settings
            }
            HistoryEntry::Content(previous) => {
                HistoryEntry::Content(std::mem::replace(&mut self.content, previous))
            }
        };
        self.redo.push(inverse);
        true
    }

    fn redo(&mut self) -> bool {
        let Some(entry) = self.redo.pop() else {
            return false;
        };
        let inverse = match entry {
            HistoryEntry::Settings => {
                self.settings.redo();
                HistoryEntry::Settings
            }
            HistoryEntry::Content(next) => {
                HistoryEntry::Content(std::mem::replace(&mut self.content, next))
            }
        };
        self.undo.push(inverse);
        true
    }

    /// Keeps edits and content but re-bases them on `saved` (explicit conflict choice only).
    fn rebase_onto(&mut self, registry: &Arc<Registry>, saved: &SavedAssignment) {
        let mut settings =
            SettingsEditor::new(registry.clone(), saved.layers.clone(), saved.revision);
        for edit in self.settings.draft() {
            let staged = match &edit.value {
                Some(value) => settings.edit(edit.key.as_str(), value.clone()),
                None => settings.reset(edit.key.as_str()),
            };
            // An edit that no longer validates on the new base is dropped, never forced.
            let _ = staged;
        }
        self.settings = settings;
        self.base_revision = saved.revision;
        self.saved_content = saved.content.clone();
        self.undo.clear();
        self.redo.clear();
    }
}

/// Small output-keyed map in host topology order. [`MonitorId`] is opaque and unordered, and at
/// most [`MAX_OUTPUTS`] outputs exist, so a vector keeps insertion (topology) order.
#[derive(Clone, Debug)]
struct OutputMap<V> {
    entries: Vec<(MonitorId, V)>,
}

impl<V> Default for OutputMap<V> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
        }
    }
}

impl<V> OutputMap<V> {
    fn get(&self, output: &MonitorId) -> Option<&V> {
        self.entries
            .iter()
            .find(|(candidate, _)| candidate == output)
            .map(|(_, value)| value)
    }

    fn contains_key(&self, output: &MonitorId) -> bool {
        self.get(output).is_some()
    }

    fn insert(&mut self, output: MonitorId, value: V) {
        match self
            .entries
            .iter_mut()
            .find(|(candidate, _)| *candidate == output)
        {
            Some((_, slot)) => *slot = value,
            None => self.entries.push((output, value)),
        }
    }

    fn remove(&mut self, output: &MonitorId) -> Option<V> {
        let index = self
            .entries
            .iter()
            .position(|(candidate, _)| candidate == output)?;
        Some(self.entries.remove(index).1)
    }

    fn keys(&self) -> impl Iterator<Item = &MonitorId> {
        self.entries.iter().map(|(output, _)| output)
    }

    fn iter(&self) -> impl Iterator<Item = (&MonitorId, &V)> {
        self.entries.iter().map(|(output, value)| (output, value))
    }

    fn len(&self) -> usize {
        self.entries.len()
    }
}

impl<V> std::ops::Index<&MonitorId> for OutputMap<V> {
    type Output = V;

    fn index(&self, output: &MonitorId) -> &V {
        self.get(output).expect("output present")
    }
}

#[derive(Clone, Debug)]
struct InFlightApply {
    ticket: u64,
    /// Targets still awaiting a reply.
    awaiting: Vec<MonitorId>,
    /// The draft output, when the draft is among the targets.
    draft_output: Option<MonitorId>,
    /// Switch to perform once a Save-then-switch Apply commits.
    then_select: Option<MonitorId>,
}

/// The D12 editor model.
#[derive(Clone, Debug)]
pub struct EditorModel {
    registry: Arc<Registry>,
    constraints: Constraints,
    capabilities: HostCapabilities,
    outputs: OutputMap<SavedAssignment>,
    selected: Option<MonitorId>,
    draft: Option<OutputDraft>,
    retained: OutputMap<OutputDraft>,
    prompt: Option<EditorPrompt>,
    next_ticket: u64,
    apply: Option<InFlightApply>,
    preview: Option<(u64, MonitorId)>,
    shown_preview: Option<(u64, MonitorId)>,
    panel_open: bool,
    notices: Vec<Notice>,
    required_feature: Option<String>,
}

impl EditorModel {
    #[must_use]
    pub fn new(registry: Arc<Registry>, constraints: Constraints) -> Self {
        Self {
            registry,
            constraints,
            capabilities: HostCapabilities::default(),
            outputs: OutputMap::default(),
            selected: None,
            draft: None,
            retained: OutputMap::default(),
            prompt: None,
            next_ticket: 0,
            apply: None,
            preview: None,
            shown_preview: None,
            panel_open: true,
            notices: Vec::new(),
            required_feature: None,
        }
    }

    /// Declares the capability the current content needs live (for example
    /// `pointer-position`); its explanation stays visible while it is missing.
    pub fn set_required_feature(&mut self, feature: Option<String>) {
        self.required_feature = feature;
        self.refresh_capability_notice();
    }

    #[must_use]
    pub const fn selected(&self) -> Option<MonitorId> {
        self.selected
    }

    #[must_use]
    pub const fn draft(&self) -> Option<&OutputDraft> {
        self.draft.as_ref()
    }

    #[must_use]
    pub fn retained(&self, output: MonitorId) -> Option<&OutputDraft> {
        self.retained.get(&output)
    }

    #[must_use]
    pub fn saved(&self, output: MonitorId) -> Option<&SavedAssignment> {
        self.outputs.get(&output)
    }

    #[must_use]
    pub const fn prompt(&self) -> Option<&EditorPrompt> {
        self.prompt.as_ref()
    }

    #[must_use]
    pub fn notices(&self) -> &[Notice] {
        &self.notices
    }

    #[must_use]
    pub const fn panel_open(&self) -> bool {
        self.panel_open
    }

    /// Ticket of the in-flight Apply, if any.
    #[must_use]
    pub fn apply_in_flight(&self) -> Option<u64> {
        self.apply.as_ref().map(|apply| apply.ticket)
    }

    /// Ticket and output of the in-flight preview, if any.
    #[must_use]
    pub const fn preview_in_flight(&self) -> Option<(u64, MonitorId)> {
        self.preview
    }

    /// The preview currently shown, tied to its output.
    #[must_use]
    pub const fn shown_preview(&self) -> Option<(u64, MonitorId)> {
        self.shown_preview
    }

    /// Plain explanation of unapplied state, shown when the panel reopens.
    #[must_use]
    pub fn unapplied_explanation(&self) -> Option<String> {
        let draft = self.draft.as_ref().filter(|draft| draft.is_dirty())?;
        let edits = draft.settings.draft().count();
        let content = if draft.content == draft.saved_content {
            String::new()
        } else {
            format!(" and new content `{}`", draft.content)
        };
        Some(format!(
            "Unapplied draft for {} ({edits} setting change(s){content}), started from saved \
             revision {}. It applies only to that display.",
            self.output_label(draft.output),
            draft.base_revision
        ))
    }

    /// Connected outputs and their saved assignments, in host order.
    pub fn outputs(&self) -> impl Iterator<Item = (MonitorId, &SavedAssignment)> {
        self.outputs.iter().map(|(output, saved)| (*output, saved))
    }

    /// The registry drafts are validated against.
    #[must_use]
    pub const fn registry(&self) -> &Arc<Registry> {
        &self.registry
    }

    /// The policy constraints drafts are resolved with.
    #[must_use]
    pub const fn constraints(&self) -> &Constraints {
        &self.constraints
    }

    /// The host capability facts last reported.
    #[must_use]
    pub const fn capabilities(&self) -> &HostCapabilities {
        &self.capabilities
    }

    /// Effective explanation of the capability the content needs, while it is missing.
    #[must_use]
    pub fn capability_explanation(&self) -> Option<String> {
        let feature = self.required_feature.as_deref()?;
        let fact = self.capabilities.fact(feature);
        (fact.state() != CapabilityState::Available).then(|| {
            format!(
                "Live reaction needs {}. Preview and Apply still work; the effect stays at its \
                 safe fallback.",
                fact.explain()
            )
        })
    }

    /// Handles one action. Refused actions return an error, emit nothing and change nothing.
    pub fn dispatch(&mut self, action: EditorAction) -> Result<Vec<UiCommand>, EditorError> {
        match action {
            EditorAction::OutputsChanged(outputs) => Ok(self.outputs_changed(outputs)),
            EditorAction::SavedChanged { output, saved } => {
                self.saved_changed(output, saved);
                Ok(Vec::new())
            }
            EditorAction::SelectOutput(output) => self.select_output(output),
            EditorAction::ResolveSwitch(choice) => self.resolve_switch(choice),
            EditorAction::Import(content) => self.import(content),
            EditorAction::Edit { key, value } => {
                self.edit_settings(|settings| settings.edit(&key, value).map(|()| 1))
            }
            EditorAction::ResetControl(key) => {
                self.edit_settings(|settings| settings.reset(&key).map(|()| 1))
            }
            EditorAction::ResetSection(section) => {
                self.edit_settings(|settings| settings.reset_section(&section))
            }
            EditorAction::ResetGroup(group) => {
                self.edit_settings(|settings| settings.reset_group(group))
            }
            EditorAction::ResetAssignment => self.edit_settings(SettingsEditor::reset_assignment),
            EditorAction::Undo => {
                self.draft_mut()?.undo();
                Ok(Vec::new())
            }
            EditorAction::Redo => {
                self.draft_mut()?.redo();
                Ok(Vec::new())
            }
            EditorAction::Revert => self.revert(),
            EditorAction::Cancel => Ok(self.cancel()),
            EditorAction::Preview => self.preview(),
            EditorAction::PreviewReady { ticket, output } => {
                if self.preview == Some((ticket, output)) && self.selected == Some(output) {
                    self.preview = None;
                    self.shown_preview = Some((ticket, output));
                } else {
                    self.notice(Notice::StaleCompletionIgnored { ticket });
                }
                Ok(Vec::new())
            }
            EditorAction::Apply => self.apply_selected(None),
            EditorAction::RequestApplyAll(mode) => self.request_apply_all(mode),
            EditorAction::ConfirmApplyAll(accepted) => self.confirm_apply_all(accepted),
            EditorAction::ApplyFinished {
                ticket,
                output,
                reply,
            } => Ok(self.apply_finished(ticket, output, reply)),
            EditorAction::ResolveConflict(choice) => self.resolve_conflict(choice),
            EditorAction::Stop => {
                let output = self.selected_connected()?;
                Ok(vec![UiCommand::StopOutput { output }])
            }
            EditorAction::Export => {
                let output = self.selected_connected()?;
                let saved = &self.outputs[&output];
                if saved.content.is_empty() {
                    return Err(EditorError::NothingAssigned);
                }
                Ok(vec![UiCommand::ExportSaved {
                    output,
                    revision: saved.revision,
                }])
            }
            EditorAction::SaveVariant(name) => self.save_variant(name),
            EditorAction::ClosePanel => Ok(self.close_panel()),
            EditorAction::OpenPanel => {
                self.panel_open = true;
                Ok(Vec::new())
            }
            EditorAction::CapabilitiesChanged(capabilities) => {
                self.capabilities = capabilities;
                self.refresh_capability_notice();
                Ok(Vec::new())
            }
        }
    }

    fn outputs_changed(&mut self, outputs: Vec<(MonitorId, SavedAssignment)>) -> Vec<UiCommand> {
        let mut commands = Vec::new();
        let mut connected = OutputMap::default();
        for (output, saved) in outputs.into_iter().take(MAX_OUTPUTS) {
            connected.insert(output, saved);
        }
        for (output, saved) in connected.iter() {
            self.saved_changed(*output, saved.clone());
        }
        let gone: Vec<MonitorId> = self
            .outputs
            .keys()
            .filter(|output| !connected.contains_key(output))
            .copied()
            .collect();
        for output in gone {
            self.outputs.remove(&output);
            self.notice(Notice::OutputDisconnected { output });
            if self.selected == Some(output) {
                // Keep unapplied edits for the disconnected output; never move them elsewhere.
                commands.extend(self.retire_work());
                if let Some(draft) = self.draft.take().filter(OutputDraft::is_dirty) {
                    self.retain(draft);
                }
                self.selected = None;
                self.prompt = None;
            }
        }
        let first = self.outputs.keys().next().copied();
        if self.selected.is_none()
            && let Some(first) = first
        {
            self.enter_output(first);
        }
        commands
    }

    fn saved_changed(&mut self, output: MonitorId, saved: SavedAssignment) {
        let changed = self
            .outputs
            .get(&output)
            .is_none_or(|previous| !previous.same_as(&saved));
        self.outputs.insert(output, saved.clone());
        if !changed {
            return;
        }
        if let Some(draft) = self.draft.as_mut().filter(|draft| draft.output == output) {
            if draft.base_revision == saved.revision {
                return;
            }
            if draft.is_dirty() {
                if self.apply.as_ref().is_none_or(|apply| {
                    apply.draft_output != Some(output) || !apply.awaiting.contains(&output)
                }) {
                    self.prompt = Some(EditorPrompt::Conflict {
                        output,
                        base_revision: draft.base_revision,
                        current_revision: saved.revision,
                    });
                }
            } else {
                *draft = OutputDraft::from_saved(&self.registry, output, &saved);
            }
        } else if let Some(retained) = self.retained.get(&output)
            && !retained.is_dirty()
        {
            self.retained.remove(&output);
        }
    }

    fn select_output(&mut self, output: MonitorId) -> Result<Vec<UiCommand>, EditorError> {
        if !self.outputs.contains_key(&output) {
            return Err(EditorError::OutputNotConnected(output));
        }
        if self.prompt.is_some() {
            return Err(EditorError::PromptPending);
        }
        if self.selected == Some(output) {
            return Ok(Vec::new());
        }
        match (&self.draft, self.selected) {
            (Some(draft), Some(from)) if draft.is_dirty() => {
                self.prompt = Some(EditorPrompt::UnsavedSwitch {
                    from,
                    to: output,
                    apply_in_flight: self.apply.is_some(),
                });
                Ok(Vec::new())
            }
            _ => Ok(self.switch_to(output)),
        }
    }

    fn resolve_switch(&mut self, choice: SwitchChoice) -> Result<Vec<UiCommand>, EditorError> {
        let Some(EditorPrompt::UnsavedSwitch { to, .. }) = self.prompt.clone() else {
            return Err(EditorError::PromptPending);
        };
        match choice {
            SwitchChoice::Stay => {
                self.prompt = None;
                Ok(Vec::new())
            }
            SwitchChoice::Discard => {
                self.prompt = None;
                self.draft = None;
                Ok(self.switch_to(to))
            }
            SwitchChoice::Retain => {
                self.prompt = None;
                if let Some(draft) = self.draft.take() {
                    self.retain(draft);
                }
                Ok(self.switch_to(to))
            }
            SwitchChoice::Save => {
                // Apply to the draft's own output; the switch happens only after it commits. On
                // refusal the editor stays on the current output with the draft untouched.
                self.prompt = None;
                self.apply_selected(Some(to))
            }
        }
    }

    fn switch_to(&mut self, output: MonitorId) -> Vec<UiCommand> {
        let commands = self.retire_work();
        if let Some(draft) = self.draft.take().filter(OutputDraft::is_dirty) {
            self.retain(draft);
        }
        self.enter_output(output);
        commands
    }

    fn enter_output(&mut self, output: MonitorId) {
        self.selected = Some(output);
        self.shown_preview = None;
        let saved = &self.outputs[&output];
        let draft = match self.retained.remove(&output) {
            Some(retained) => {
                if retained.base_revision != saved.revision {
                    self.prompt = Some(EditorPrompt::Conflict {
                        output,
                        base_revision: retained.base_revision,
                        current_revision: saved.revision,
                    });
                }
                retained
            }
            None => OutputDraft::from_saved(&self.registry, output, saved),
        };
        self.draft = Some(draft);
    }

    fn retain(&mut self, draft: OutputDraft) {
        if self.retained.len() >= MAX_RETAINED_DRAFTS && !self.retained.contains_key(&draft.output)
        {
            return;
        }
        self.notice(Notice::DraftRetained {
            output: draft.output,
        });
        self.retained.insert(draft.output, draft);
    }

    /// Retires the in-flight preview and Apply tickets.
    fn retire_work(&mut self) -> Vec<UiCommand> {
        let mut commands = Vec::new();
        if let Some((ticket, _)) = self.preview.take() {
            commands.push(UiCommand::CancelPreview { ticket });
        }
        if let Some(apply) = self.apply.take() {
            commands.push(UiCommand::CancelApply {
                ticket: apply.ticket,
            });
        }
        self.shown_preview = None;
        commands
    }

    fn import(&mut self, content: String) -> Result<Vec<UiCommand>, EditorError> {
        if content.is_empty()
            || content.len() > MAX_CONTENT_LABEL_BYTES
            || content.chars().any(char::is_control)
        {
            return Err(EditorError::InvalidContent);
        }
        self.ensure_no_prompt()?;
        let draft = self.draft_mut()?;
        if draft.content != content {
            let previous = std::mem::replace(&mut draft.content, content);
            draft.record(HistoryEntry::Content(previous));
        }
        Ok(Vec::new())
    }

    fn edit_settings(
        &mut self,
        change: impl FnOnce(&mut SettingsEditor) -> Result<usize, EditError>,
    ) -> Result<Vec<UiCommand>, EditorError> {
        self.ensure_no_prompt()?;
        self.draft_mut()?
            .settings_change(change)
            .map_err(EditorError::Edit)?;
        Ok(Vec::new())
    }

    fn revert(&mut self) -> Result<Vec<UiCommand>, EditorError> {
        let output = self.selected_connected()?;
        if matches!(self.prompt, Some(EditorPrompt::UnsavedSwitch { .. })) {
            return Err(EditorError::PromptPending);
        }
        let commands = self.retire_work();
        self.prompt = None;
        self.draft = Some(OutputDraft::from_saved(
            &self.registry,
            output,
            &self.outputs[&output],
        ));
        Ok(commands)
    }

    fn cancel(&mut self) -> Vec<UiCommand> {
        let commands = self.retire_work();
        self.prompt = None;
        if let Some(output) = self.selected
            && let Some(saved) = self.outputs.get(&output)
        {
            self.draft = Some(OutputDraft::from_saved(&self.registry, output, saved));
        }
        commands
    }

    fn preview(&mut self) -> Result<Vec<UiCommand>, EditorError> {
        let output = self.selected_connected()?;
        self.ensure_no_prompt()?;
        let draft = self.draft.as_ref().ok_or(EditorError::NoOutputSelected)?;
        let edits = draft
            .settings
            .pending_edits(&self.constraints)
            .map_err(EditorError::Edit)?;
        if draft.content.is_empty() {
            return Err(EditorError::NothingAssigned);
        }
        let content = draft.content.clone();
        let mut commands = Vec::new();
        if let Some((ticket, _)) = self.preview.take() {
            commands.push(UiCommand::CancelPreview { ticket });
        }
        let ticket = self.ticket();
        self.preview = Some((ticket, output));
        commands.push(UiCommand::PreviewDraft {
            ticket,
            output,
            content,
            edits,
        });
        Ok(commands)
    }

    fn apply_selected(
        &mut self,
        then_select: Option<MonitorId>,
    ) -> Result<Vec<UiCommand>, EditorError> {
        let output = self.selected_connected()?;
        self.ensure_no_prompt()?;
        if self.apply.is_some() {
            return Err(EditorError::ApplyInFlight);
        }
        let draft = self.draft.as_ref().ok_or(EditorError::NoOutputSelected)?;
        if !draft.is_dirty() {
            return Err(EditorError::NothingToApply);
        }
        if draft.content.is_empty() {
            return Err(EditorError::NothingAssigned);
        }
        let current = self.outputs[&output].revision;
        if draft.base_revision != current {
            let prompt = EditorPrompt::Conflict {
                output,
                base_revision: draft.base_revision,
                current_revision: current,
            };
            self.prompt = Some(prompt);
            return Err(EditorError::Conflict {
                output,
                current_revision: current,
            });
        }
        let edits = draft
            .settings
            .pending_edits(&self.constraints)
            .map_err(EditorError::Edit)?;
        let request = ApplyRequest {
            ticket: 0,
            targets: vec![ApplyTarget {
                output,
                expected_revision: draft.base_revision,
            }],
            all_outputs: None,
            content: draft.content.clone(),
            edits,
        };
        Ok(self.send_apply(request, Some(output), then_select))
    }

    fn request_apply_all(&mut self, mode: AllOutputsMode) -> Result<Vec<UiCommand>, EditorError> {
        self.selected_connected()?;
        self.ensure_no_prompt()?;
        if self.apply.is_some() {
            return Err(EditorError::ApplyInFlight);
        }
        let draft = self.draft.as_ref().ok_or(EditorError::NoOutputSelected)?;
        if draft.content.is_empty() {
            return Err(EditorError::NothingAssigned);
        }
        draft
            .settings
            .pending_edits(&self.constraints)
            .map_err(EditorError::Edit)?;
        self.prompt = Some(EditorPrompt::ApplyAll {
            mode,
            outputs: self.outputs.keys().copied().collect(),
        });
        Ok(Vec::new())
    }

    fn confirm_apply_all(&mut self, accepted: bool) -> Result<Vec<UiCommand>, EditorError> {
        let Some(EditorPrompt::ApplyAll { mode, outputs }) = self.prompt.clone() else {
            return Err(EditorError::PromptPending);
        };
        self.prompt = None;
        if !accepted {
            return Ok(Vec::new());
        }
        let output = self.selected_connected()?;
        // The topology may have changed while the prompt was open; re-confirm if so.
        let current: Vec<MonitorId> = self.outputs.keys().copied().collect();
        if current != outputs {
            self.prompt = Some(EditorPrompt::ApplyAll {
                mode,
                outputs: current,
            });
            return Err(EditorError::PromptPending);
        }
        let draft = self.draft.as_ref().ok_or(EditorError::NoOutputSelected)?;
        if draft.base_revision != self.outputs[&output].revision {
            let current_revision = self.outputs[&output].revision;
            self.prompt = Some(EditorPrompt::Conflict {
                output,
                base_revision: draft.base_revision,
                current_revision,
            });
            return Err(EditorError::Conflict {
                output,
                current_revision,
            });
        }
        let edits = draft
            .settings
            .pending_edits(&self.constraints)
            .map_err(EditorError::Edit)?;
        let request = ApplyRequest {
            ticket: 0,
            targets: outputs
                .iter()
                .map(|target| ApplyTarget {
                    output: *target,
                    expected_revision: if *target == output {
                        draft.base_revision
                    } else {
                        self.outputs[target].revision
                    },
                })
                .collect(),
            all_outputs: Some(mode),
            content: draft.content.clone(),
            edits,
        };
        Ok(self.send_apply(request, Some(output), None))
    }

    fn send_apply(
        &mut self,
        mut request: ApplyRequest,
        draft_output: Option<MonitorId>,
        then_select: Option<MonitorId>,
    ) -> Vec<UiCommand> {
        let mut commands = Vec::new();
        if let Some((ticket, _)) = self.preview.take() {
            commands.push(UiCommand::CancelPreview { ticket });
        }
        request.ticket = self.ticket();
        self.apply = Some(InFlightApply {
            ticket: request.ticket,
            awaiting: request.targets.iter().map(|target| target.output).collect(),
            draft_output,
            then_select,
        });
        commands.push(UiCommand::ApplyAssignment(request));
        commands
    }

    fn apply_finished(
        &mut self,
        ticket: u64,
        output: MonitorId,
        reply: ApplyReply,
    ) -> Vec<UiCommand> {
        let current = self
            .apply
            .as_ref()
            .is_some_and(|apply| apply.ticket == ticket && apply.awaiting.contains(&output));
        if !current {
            // A retired ticket never touches a draft. Controller truth about its own explicit
            // target is still recorded so the saved view stays honest.
            self.notice(Notice::StaleCompletionIgnored { ticket });
            return match reply {
                ApplyReply::Committed { saved } | ApplyReply::Conflict { current: saved } => {
                    if self.outputs.contains_key(&output) {
                        self.saved_changed(output, saved);
                    }
                    Vec::new()
                }
                ApplyReply::Failed { .. } | ApplyReply::Discarded { .. } => Vec::new(),
            };
        }
        let mut commands = Vec::new();
        let apply = self.apply.as_mut().expect("checked above");
        apply.awaiting.retain(|target| *target != output);
        let done = apply.awaiting.is_empty();
        let is_draft_output = apply.draft_output == Some(output);
        let then_select = apply.then_select;
        if done {
            self.apply = None;
        }
        match reply {
            ApplyReply::Committed { saved } => {
                self.notice(Notice::Applied {
                    output,
                    revision: saved.revision,
                });
                if self.outputs.contains_key(&output) {
                    self.outputs.insert(output, saved.clone());
                }
                if is_draft_output
                    && let Some(draft) = self.draft.as_mut().filter(|d| d.output == output)
                {
                    *draft = OutputDraft::from_saved(&self.registry, output, &saved);
                    if let Some(to) = then_select
                        && self.outputs.contains_key(&to)
                    {
                        commands.extend(self.switch_to(to));
                    }
                }
                // A retained draft for another target keeps its old base revision; entering that
                // output raises a conflict prompt instead of silently rebasing it.
            }
            ApplyReply::Conflict { current } => {
                let current_revision = current.revision;
                if self.outputs.contains_key(&output) {
                    self.outputs.insert(output, current);
                }
                if is_draft_output && let Some(draft) = self.draft.as_ref() {
                    self.prompt = Some(EditorPrompt::Conflict {
                        output,
                        base_revision: draft.base_revision,
                        current_revision,
                    });
                }
            }
            ApplyReply::Failed { failure, .. } => {
                self.notice(Notice::ApplyFailed { output, failure });
                self.raise_conflict_if_behind(is_draft_output, output);
            }
            ApplyReply::Discarded { .. } => {
                self.notice(Notice::ApplyDiscarded { output });
                self.raise_conflict_if_behind(is_draft_output, output);
            }
        }
        commands
    }

    /// After an uncommitted reply, a draft whose base fell behind (another writer committed
    /// while it was in flight) gets the conflict prompt instead of a silent retry.
    fn raise_conflict_if_behind(&mut self, is_draft_output: bool, output: MonitorId) {
        let (Some(draft), Some(saved)) = (self.draft.as_ref(), self.outputs.get(&output)) else {
            return;
        };
        if is_draft_output
            && draft.output == output
            && draft.is_dirty()
            && draft.base_revision != saved.revision
            && self.prompt.is_none()
        {
            self.prompt = Some(EditorPrompt::Conflict {
                output,
                base_revision: draft.base_revision,
                current_revision: saved.revision,
            });
        }
    }

    fn resolve_conflict(&mut self, choice: ConflictChoice) -> Result<Vec<UiCommand>, EditorError> {
        let Some(EditorPrompt::Conflict { output, .. }) = self.prompt.clone() else {
            return Err(EditorError::PromptPending);
        };
        self.prompt = None;
        let Some(saved) = self.outputs.get(&output).cloned() else {
            return Err(EditorError::OutputNotConnected(output));
        };
        let draft = self
            .draft
            .as_mut()
            .filter(|draft| draft.output == output)
            .ok_or(EditorError::NoOutputSelected)?;
        match choice {
            ConflictChoice::Reload => {
                *draft = OutputDraft::from_saved(&self.registry, output, &saved);
            }
            ConflictChoice::KeepEditsOnCurrent => draft.rebase_onto(&self.registry, &saved),
        }
        Ok(Vec::new())
    }

    fn save_variant(&mut self, name: String) -> Result<Vec<UiCommand>, EditorError> {
        if name.trim().is_empty()
            || name.len() > MAX_CONTENT_LABEL_BYTES
            || name.chars().any(char::is_control)
        {
            return Err(EditorError::InvalidVariantName);
        }
        let draft = self.draft.as_ref().ok_or(EditorError::NoOutputSelected)?;
        if draft.content.is_empty() {
            return Err(EditorError::NothingAssigned);
        }
        draft
            .settings
            .pending_edits(&self.constraints)
            .map_err(EditorError::Edit)?;
        let layers = draft.settings.draft_layers();
        let mut requested = BTreeMap::new();
        for source in [
            SettingSource::Package,
            SettingSource::Preset,
            SettingSource::Assignment,
        ] {
            for (key, value) in layers.values(source) {
                requested.insert(key.clone(), value.clone());
            }
        }
        let values = portable_values(&self.registry, &requested)
            .into_iter()
            .filter(|(key, _)| separate_action(key.as_str()).is_none())
            .collect();
        Ok(vec![UiCommand::SaveVariant {
            name,
            base_content: draft.content.clone(),
            values,
        }])
    }

    fn close_panel(&mut self) -> Vec<UiCommand> {
        self.panel_open = false;
        let mut commands = Vec::new();
        if let Some((ticket, _)) = self.preview.take() {
            commands.push(UiCommand::CancelPreview { ticket });
        }
        self.shown_preview = None;
        if let Some(draft) = self.draft.as_ref().filter(|draft| draft.is_dirty()) {
            self.notice(Notice::DraftRetained {
                output: draft.output,
            });
        }
        commands
    }

    fn refresh_capability_notice(&mut self) {
        self.notices
            .retain(|notice| !matches!(notice, Notice::CapabilityMissing(_)));
        if let Some(text) = self.capability_explanation() {
            self.notice(Notice::CapabilityMissing(text));
        }
    }

    fn notice(&mut self, notice: Notice) {
        if self.notices.len() == MAX_NOTICES {
            // Keep a missing-capability explanation visible; drop the oldest other notice.
            let index = self
                .notices
                .iter()
                .position(|notice| !matches!(notice, Notice::CapabilityMissing(_)))
                .unwrap_or(0);
            self.notices.remove(index);
        }
        self.notices.push(notice);
    }

    fn ticket(&mut self) -> u64 {
        self.next_ticket += 1;
        self.next_ticket
    }

    fn ensure_no_prompt(&self) -> Result<(), EditorError> {
        match &self.prompt {
            None => Ok(()),
            Some(EditorPrompt::Conflict {
                output,
                current_revision,
                ..
            }) => Err(EditorError::Conflict {
                output: *output,
                current_revision: *current_revision,
            }),
            Some(_) => Err(EditorError::PromptPending),
        }
    }

    fn selected_connected(&self) -> Result<MonitorId, EditorError> {
        let output = self.selected.ok_or(EditorError::NoOutputSelected)?;
        if self.outputs.contains_key(&output) {
            Ok(output)
        } else {
            Err(EditorError::OutputNotConnected(output))
        }
    }

    /// Positional label such as `Display 2`; `a disconnected display` when not connected.
    #[must_use]
    pub fn output_label(&self, output: MonitorId) -> String {
        self.outputs
            .keys()
            .position(|candidate| *candidate == output)
            .map_or_else(
                || "a disconnected display".to_owned(),
                |index| format!("Display {}", index + 1),
            )
    }

    fn draft_mut(&mut self) -> Result<&mut OutputDraft, EditorError> {
        self.draft.as_mut().ok_or(EditorError::NoOutputSelected)
    }
}
