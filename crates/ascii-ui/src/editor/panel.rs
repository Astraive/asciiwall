//! Editor panel view model (UIX-002): what the native editor panel draws for an [`EditorModel`].
//!
//! [`EditorPanel::build`] projects the model into output tabs, the D12 action bar, the pending
//! prompt with its concrete choices, the draft/capability status lines and notices. Every action's
//! enabled state is decided by dry-running [`EditorModel::dispatch`] on a copy, so the panel can
//! never offer an action the model would refuse, and a disabled action always states the model's
//! own refusal reason. Nothing here mutates the model or emits commands; the front end dispatches
//! the [`EditorAction`] a control carries.

use std::collections::BTreeSet;

use ascii_config::{EffectiveSettings, ResolveError, resolve_settings};
use ascii_core::MonitorId;

use super::model::{
    AllOutputsMode, ConflictChoice, EditorAction, EditorError, EditorModel, EditorPrompt, Notice,
    SwitchChoice,
};
use super::{EditError, UiCommand};
use crate::accessibility::model::{AccessNode, ControlClass, ModalSpec, UiAccessibilityModel};
use crate::controls::{CatalogError, EditorControl, SourceKind, build_controls};

/// One output tab.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OutputTab {
    pub output: MonitorId,
    /// Positional label such as `Display 2`; never an OS device path.
    pub label: String,
    pub selected: bool,
    pub saved_revision: u64,
    /// Saved content reference (empty when nothing is assigned).
    pub saved_content: String,
    /// The selected output's draft differs from its saved assignment.
    pub unapplied: bool,
    /// An unapplied draft is retained for this (non-selected) output.
    pub retained_draft: bool,
}

impl OutputTab {
    /// Accessible name stating selection and draft state in text.
    #[must_use]
    pub fn accessible_name(&self) -> String {
        let mut name = self.label.clone();
        if self.selected {
            name.push_str(", selected");
        }
        if self.unapplied {
            name.push_str(", unapplied changes");
        }
        if self.retained_draft {
            name.push_str(", kept draft");
        }
        name
    }
}

/// The D12 action bar entries.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum PanelActionId {
    Undo,
    Redo,
    Revert,
    Cancel,
    Preview,
    Apply,
    ApplyAllIndependent,
    ApplyAllSpan,
    Stop,
    Export,
}

impl PanelActionId {
    /// Every action in bar order.
    pub const ALL: [Self; 10] = [
        Self::Undo,
        Self::Redo,
        Self::Revert,
        Self::Cancel,
        Self::Preview,
        Self::Apply,
        Self::ApplyAllIndependent,
        Self::ApplyAllSpan,
        Self::Stop,
        Self::Export,
    ];

    /// The action the control dispatches.
    #[must_use]
    pub const fn action(self) -> EditorAction {
        match self {
            Self::Undo => EditorAction::Undo,
            Self::Redo => EditorAction::Redo,
            Self::Revert => EditorAction::Revert,
            Self::Cancel => EditorAction::Cancel,
            Self::Preview => EditorAction::Preview,
            Self::Apply => EditorAction::Apply,
            Self::ApplyAllIndependent => {
                EditorAction::RequestApplyAll(AllOutputsMode::IndependentFit)
            }
            Self::ApplyAllSpan => EditorAction::RequestApplyAll(AllOutputsMode::Span),
            Self::Stop => EditorAction::Stop,
            Self::Export => EditorAction::Export,
        }
    }

    /// Local (focused-window) keyboard chord, as accepted by [`EditorAction::for_shortcut`].
    #[must_use]
    pub const fn shortcut(self) -> Option<&'static str> {
        match self {
            Self::Undo => Some("Ctrl+Z"),
            Self::Redo => Some("Ctrl+Y"),
            Self::Revert => Some("Ctrl+Shift+R"),
            Self::Cancel => Some("Escape"),
            Self::Preview => Some("Ctrl+P"),
            Self::Apply => Some("Ctrl+Enter"),
            Self::Stop => Some("Ctrl+Shift+Period"),
            Self::Export => Some("Ctrl+E"),
            Self::ApplyAllIndependent | Self::ApplyAllSpan => None,
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Undo => "Undo",
            Self::Redo => "Redo",
            Self::Revert => "Revert to saved",
            Self::Cancel => "Cancel",
            Self::Preview => "Preview",
            Self::Apply => "Apply",
            Self::ApplyAllIndependent => "Apply to all displays (each fitted)",
            Self::ApplyAllSpan => "Apply to all displays (spanned)",
            Self::Stop => "Stop",
            Self::Export => "Export",
        }
    }
}

/// One action bar control.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PanelAction {
    pub id: PanelActionId,
    /// Visible label; Apply names its exact target.
    pub label: String,
    pub shortcut: Option<&'static str>,
    pub enabled: bool,
    /// The model's refusal, in words, when disabled.
    pub disabled_reason: Option<String>,
}

/// One answer button of a prompt.
#[derive(Clone, Debug)]
pub struct PanelChoice {
    pub label: &'static str,
    pub action: EditorAction,
}

/// The pending prompt, with its message and concrete choices.
#[derive(Clone, Debug)]
pub struct PanelPrompt {
    pub title: &'static str,
    pub message: String,
    pub choices: Vec<PanelChoice>,
}

/// The editor panel as drawn.
#[derive(Clone, Debug)]
pub struct EditorPanel {
    pub panel_open: bool,
    pub outputs: Vec<OutputTab>,
    pub actions: Vec<PanelAction>,
    pub prompt: Option<PanelPrompt>,
    /// The draft's content reference, when a draft exists.
    pub content: Option<String>,
    /// Plain explanation of unapplied state (kept visible after reopening the panel).
    pub draft_status: Option<String>,
    /// Missing capability explanation; stays visible while the capability is missing.
    pub capability: Option<String>,
    /// Notice texts, oldest first.
    pub notices: Vec<String>,
    /// In-flight Apply and preview, in words.
    pub activity: Vec<String>,
}

impl EditorPanel {
    /// Projects `model` without changing it.
    #[must_use]
    pub fn build(model: &EditorModel) -> Self {
        let selected = model.selected();
        let outputs = model
            .outputs()
            .map(|(output, saved)| OutputTab {
                output,
                label: model.output_label(output),
                selected: selected == Some(output),
                saved_revision: saved.revision,
                saved_content: saved.content.clone(),
                unapplied: selected == Some(output)
                    && model
                        .draft()
                        .is_some_and(super::model::OutputDraft::is_dirty),
                retained_draft: model.retained(output).is_some(),
            })
            .collect();
        let target = selected.map(|output| model.output_label(output));
        let actions = PanelActionId::ALL
            .into_iter()
            .map(|id| {
                let refusal = dry_run(model, id.action())
                    .err()
                    .map(|error| refusal_text(model, &error))
                    .or_else(|| no_op_reason(model, id));
                let label = match (id, &target) {
                    (PanelActionId::Apply, Some(target)) => format!("Apply to {target} only"),
                    _ => id.label().to_owned(),
                };
                PanelAction {
                    id,
                    label,
                    shortcut: id.shortcut(),
                    enabled: refusal.is_none(),
                    disabled_reason: refusal,
                }
            })
            .collect();
        let mut activity = Vec::new();
        if let Some(ticket) = model.apply_in_flight() {
            activity.push(format!("Applying (request {ticket}); Cancel stops it."));
        }
        if let Some((ticket, output)) = model.preview_in_flight() {
            activity.push(format!(
                "Rendering preview {ticket} for {}.",
                model.output_label(output)
            ));
        }
        Self {
            panel_open: model.panel_open(),
            outputs,
            actions,
            prompt: model.prompt().map(|prompt| panel_prompt(model, prompt)),
            content: model.draft().map(|draft| draft.content().to_owned()),
            draft_status: model.unapplied_explanation(),
            capability: model.capability_explanation(),
            notices: model
                .notices()
                .iter()
                .map(|notice| notice_text(model, notice))
                .collect(),
            activity,
        }
    }

    #[must_use]
    pub fn action(&self, id: PanelActionId) -> Option<&PanelAction> {
        self.actions.iter().find(|action| action.id == id)
    }

    /// The accessibility tree: output tabs, action bar, status and the prompt as a modal dialog
    /// whose choices trap focus and return it to the invoking control.
    #[must_use]
    pub fn accessibility_model(&self, first_order: u32) -> UiAccessibilityModel {
        let mut model = UiAccessibilityModel::default();
        let mut order = first_order;
        let mut next = || {
            let current = order;
            order += 1;
            current
        };
        for tab in &self.outputs {
            let mut node = AccessNode::new(
                &format!(
                    "editor.output.{}",
                    tab.label.to_lowercase().replace(' ', "-")
                ),
                ControlClass::ListItem,
                &tab.accessible_name(),
                next(),
            );
            node.description = Some(format!("Saved revision {}", tab.saved_revision));
            node.color_coded = tab.selected || tab.unapplied || tab.retained_draft;
            node.state_text = Some(tab.accessible_name());
            model.nodes.push(node);
        }
        for action in &self.actions {
            let mut node = AccessNode::new(
                &action_id(action.id),
                ControlClass::Button,
                &action.label,
                next(),
            );
            node.description = action
                .shortcut
                .map(|shortcut| format!("Keyboard shortcut {shortcut}"));
            node.disabled = !action.enabled;
            node.disabled_help.clone_from(&action.disabled_reason);
            model.nodes.push(node);
        }
        let status: Vec<String> = self
            .draft_status
            .iter()
            .chain(self.capability.iter())
            .chain(self.activity.iter())
            .chain(self.notices.iter())
            .cloned()
            .collect();
        model.nodes.push(
            AccessNode::new("editor.status", ControlClass::Status, "Editor status", 0).with_value(
                &if status.is_empty() {
                    "No unapplied changes.".to_owned()
                } else {
                    status.join(" ")
                },
            ),
        );
        if let Some(prompt) = &self.prompt {
            let dialog = "editor.prompt";
            let mut node = AccessNode::new(dialog, ControlClass::Dialog, prompt.title, next());
            node.description = Some(prompt.message.clone());
            model.nodes.push(node);
            let mut members = Vec::new();
            for choice in &prompt.choices {
                let id = format!("{dialog}.{}", choice.label.to_lowercase().replace(' ', "-"));
                model.nodes.push(AccessNode::new(
                    &id,
                    ControlClass::Button,
                    choice.label,
                    next(),
                ));
                members.push(id);
            }
            let cancel = members.last().cloned();
            model.modals.push(ModalSpec {
                id: dialog.to_owned(),
                name: prompt.title.to_owned(),
                escape_dismisses: true,
                cancel_control: cancel,
                restores_focus_to: Some(action_id(PanelActionId::Apply)),
                parent: None,
                members,
            });
        }
        model
    }
}

fn action_id(id: PanelActionId) -> String {
    format!("editor.action.{id:?}").to_lowercase()
}

/// Dry-runs one action on a copy of the model; the real model is untouched.
fn dry_run(model: &EditorModel, action: EditorAction) -> Result<Vec<UiCommand>, EditorError> {
    model.clone().dispatch(action)
}

/// Undo, Redo, Revert and Cancel are accepted as no-ops when there is nothing to do; the panel
/// shows them disabled with the reason instead.
fn no_op_reason(model: &EditorModel, id: PanelActionId) -> Option<String> {
    let draft = model.draft();
    let dirty = draft.is_some_and(super::model::OutputDraft::is_dirty);
    let busy = model.apply_in_flight().is_some() || model.preview_in_flight().is_some();
    let reason = match id {
        PanelActionId::Undo if !draft.is_some_and(super::model::OutputDraft::can_undo) => {
            "There is nothing to undo."
        }
        PanelActionId::Redo if !draft.is_some_and(super::model::OutputDraft::can_redo) => {
            "There is nothing to redo."
        }
        PanelActionId::Revert if !dirty && !busy => "Already showing the saved assignment.",
        PanelActionId::Cancel if !dirty && !busy && model.prompt().is_none() => {
            "There is nothing to cancel."
        }
        _ => return None,
    };
    Some(reason.to_owned())
}

fn panel_prompt(model: &EditorModel, prompt: &EditorPrompt) -> PanelPrompt {
    let message = prompt.message();
    match prompt {
        EditorPrompt::UnsavedSwitch { from, to, .. } => PanelPrompt {
            title: "Unapplied changes",
            message: format!(
                "{message} ({} to {})",
                model.output_label(*from),
                model.output_label(*to)
            ),
            choices: vec![
                PanelChoice {
                    label: "Apply then switch",
                    action: EditorAction::ResolveSwitch(SwitchChoice::Save),
                },
                PanelChoice {
                    label: "Discard",
                    action: EditorAction::ResolveSwitch(SwitchChoice::Discard),
                },
                PanelChoice {
                    label: "Keep as draft",
                    action: EditorAction::ResolveSwitch(SwitchChoice::Retain),
                },
                PanelChoice {
                    label: "Stay",
                    action: EditorAction::ResolveSwitch(SwitchChoice::Stay),
                },
            ],
        },
        EditorPrompt::Conflict { .. } => PanelPrompt {
            title: "Changed elsewhere",
            message,
            choices: vec![
                PanelChoice {
                    label: "Keep my edits",
                    action: EditorAction::ResolveConflict(ConflictChoice::KeepEditsOnCurrent),
                },
                PanelChoice {
                    label: "Reload",
                    action: EditorAction::ResolveConflict(ConflictChoice::Reload),
                },
            ],
        },
        EditorPrompt::ApplyAll { .. } => PanelPrompt {
            title: "Apply to all displays",
            message,
            choices: vec![
                PanelChoice {
                    label: "Apply to all",
                    action: EditorAction::ConfirmApplyAll(true),
                },
                PanelChoice {
                    label: "Cancel",
                    action: EditorAction::ConfirmApplyAll(false),
                },
            ],
        },
    }
}

/// The model's refusal in words.
#[must_use]
pub fn refusal_text(model: &EditorModel, error: &EditorError) -> String {
    match error {
        EditorError::NoOutputSelected => "Select a display first.".to_owned(),
        EditorError::OutputNotConnected(output) => {
            format!("{} is not connected.", model.output_label(*output))
        }
        EditorError::PromptPending => "Answer the open question first.".to_owned(),
        EditorError::Conflict {
            current_revision, ..
        } => format!(
            "The saved assignment changed elsewhere (revision {current_revision}); reload or \
             keep your edits first."
        ),
        EditorError::ApplyInFlight => "An Apply is still in progress.".to_owned(),
        EditorError::NothingToApply => "There are no unapplied changes.".to_owned(),
        EditorError::NothingAssigned => "Nothing is assigned to this display.".to_owned(),
        EditorError::InvalidContent => "Choose valid content first.".to_owned(),
        EditorError::InvalidVariantName => "Enter a variant name.".to_owned(),
        EditorError::Edit(EditError::NothingToApply) => {
            "There is nothing to undo or redo.".to_owned()
        }
        EditorError::Edit(error) => format!("This change is not allowed: {error:?}."),
    }
}

fn notice_text(model: &EditorModel, notice: &Notice) -> String {
    match notice {
        Notice::Applied { output, revision } => format!(
            "Applied to {} (saved revision {revision}).",
            model.output_label(*output)
        ),
        Notice::ApplyFailed { output, failure } => format!(
            "Apply to {} failed: {failure:?}. The previous wallpaper and saved assignment are \
             unchanged.",
            model.output_label(*output)
        ),
        Notice::ApplyDiscarded { output } => format!(
            "Apply to {} was cancelled; nothing changed.",
            model.output_label(*output)
        ),
        Notice::StaleCompletionIgnored { ticket } => {
            format!("An outdated result (request {ticket}) was ignored.")
        }
        Notice::CapabilityMissing(text) => text.clone(),
        Notice::DraftRetained { output } => format!(
            "Unapplied changes are kept as a draft for {}.",
            model.output_label(*output)
        ),
        Notice::OutputDisconnected { output } => format!(
            "{} was disconnected; its draft was not applied anywhere else.",
            model.output_label(*output)
        ),
    }
}

/// The selected draft's effective settings, resolved with the model's policy constraints.
pub fn draft_effective(model: &EditorModel) -> Option<Result<EffectiveSettings, ResolveError>> {
    let draft = model.draft()?;
    Some(resolve_settings(
        model.registry(),
        &draft.settings().draft_layers(),
        model.constraints(),
    ))
}

/// The editor controls for the selected draft: requested values include unapplied edits,
/// effective values the model's policy constraints. `approved` lists host-approved capabilities.
pub fn draft_controls(
    model: &EditorModel,
    source: SourceKind,
    approved: &BTreeSet<String>,
) -> Option<Result<Vec<EditorControl>, CatalogError>> {
    let effective = match draft_effective(model)? {
        Ok(effective) => effective,
        Err(_) => return Some(Err(CatalogError::Registry)),
    };
    Some(build_controls(
        model.registry(),
        &effective,
        source,
        approved,
    ))
}
