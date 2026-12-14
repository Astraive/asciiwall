//! The desktop editor panel (UIX-002, QA-124 EC-118) hosted on the real desktop controller.
//!
//! [`EditorModel`] keeps revisioned per-output drafts, undo and the output-targeted Apply
//! contract; [`EditorPanel`] projects it. This host is the model's controller for the running
//! desktop:
//!
//! * outputs are the displays the wallpaper host reports, each with the desktop's saved
//!   assignment (the current scene package and the desktop's assignment revision);
//! * Apply becomes a real scene switch on the desktop, and the switch outcome is answered as
//!   [`ApplyReply::Committed`] or [`ApplyReply::Failed`] for every target;
//! * this desktop shows one scene on every display (synchronized assignment), so a
//!   selected-output Apply while several displays are connected is refused with that reason
//!   instead of changing the other displays, and "spanned" fitting is refused because the
//!   desktop fits each display on its own;
//! * setting edits are not consumed by the desktop renderer yet, so an Apply carrying them is
//!   refused before anything changes;
//! * a scene saved elsewhere (controls window, gallery, CLI) is reported as
//!   [`EditorAction::SavedChanged`], so a dirty draft gets the conflict prompt.

use std::collections::VecDeque;
use std::sync::Arc;

use ascii_config::{Registry, SettingLayers};
use ascii_core::MonitorId;
use ascii_ui::accessibility::model::ControlClass;
use ascii_ui::capability::HostCapabilities;
use ascii_ui::editor::{
    AllOutputsMode, ApplyFailure, ApplyReply, ApplyRequest, EditorAction, EditorModel, EditorPanel,
    PanelActionId, SavedAssignment, UiCommand, refusal_text,
};
use ascii_ui::reaction::{Reaction, ReactionStatus, reaction_constraints};

use super::plan::{AsciiThumbnail, ListEntry, PagePlan, PlannedControl, WidgetKind};
use super::{SceneEntry, ThumbnailSource, UiEvent};

pub const OUTPUTS_ID: &str = "editor.outputs";
pub const CONTENT_ID: &str = "editor.content";
pub const STATUS_ID: &str = "editor.status";
const PREVIEW_COLUMNS: usize = 64;
const PREVIEW_ROWS: usize = 16;

/// Work the desktop must do for the editor.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EditorRequest {
    /// Switch the desktop to `package` on behalf of Apply ticket `ticket`.
    ApplyScene { ticket: u64, package: String },
    /// Retire the queued switch of `ticket` if it has not started.
    CancelApply { ticket: u64 },
}

struct InFlight {
    ticket: u64,
    request: ApplyRequest,
}

/// The editor page host.
pub struct EditorHost {
    model: EditorModel,
    registry: Arc<Registry>,
    scenes: Vec<SceneEntry>,
    outputs: Vec<MonitorId>,
    saved_content: String,
    saved_revision: u64,
    in_flight: Option<InFlight>,
    preview: Option<(String, Arc<AsciiThumbnail>)>,
    message: Option<String>,
}

pub fn action_id(id: PanelActionId) -> String {
    format!("editor.action.{id:?}").to_lowercase()
}

fn prompt_choice_id(label: &str) -> String {
    format!("editor.prompt.{}", label.to_lowercase().replace(' ', "-"))
}

impl EditorHost {
    #[must_use]
    pub fn new(
        registry: Arc<Registry>,
        capabilities: &HostCapabilities,
        scenes: Vec<SceneEntry>,
        current: &str,
        revision: u64,
    ) -> Self {
        let mut model = EditorModel::new(Arc::clone(&registry), reaction_constraints(capabilities));
        let _ = model.dispatch(EditorAction::CapabilitiesChanged(capabilities.clone()));
        Self {
            model,
            registry,
            scenes,
            outputs: Vec::new(),
            saved_content: current.to_owned(),
            saved_revision: revision,
            in_flight: None,
            preview: None,
            message: None,
        }
    }

    #[must_use]
    pub fn model(&self) -> &EditorModel {
        &self.model
    }

    fn saved(&self) -> SavedAssignment {
        SavedAssignment {
            content: self.saved_content.clone(),
            layers: SettingLayers::default(),
            revision: self.saved_revision,
        }
    }

    fn required_feature(&self, content: &str) -> Option<String> {
        self.scenes
            .iter()
            .find(|scene| scene.package == content)
            .and_then(|scene| {
                scene
                    .reactions
                    .iter()
                    .find(|(_, value)| value != "none")
                    .map(|(reaction, _)| reaction.feature().to_owned())
            })
    }

    /// The connected displays changed.
    pub fn sync_outputs(&mut self, outputs: &[MonitorId]) {
        if self.outputs == outputs {
            return;
        }
        self.outputs = outputs.to_vec();
        let saved = self.saved();
        let list = outputs.iter().map(|id| (*id, saved.clone())).collect();
        self.dispatch(EditorAction::OutputsChanged(list));
        if self.model.selected().is_none()
            && let Some(first) = outputs.first()
        {
            self.dispatch(EditorAction::SelectOutput(*first));
        }
    }

    /// Host capabilities changed (for example pointer observation was enabled).
    pub fn capabilities_changed(&mut self, capabilities: &HostCapabilities) {
        self.dispatch(EditorAction::CapabilitiesChanged(capabilities.clone()));
    }

    /// The desktop switched scenes for someone other than this editor.
    pub fn saved_changed(&mut self, content: &str, revision: u64) {
        self.saved_content = content.to_owned();
        self.saved_revision = revision;
        let saved = self.saved();
        for output in self.outputs.clone() {
            self.dispatch(EditorAction::SavedChanged {
                output,
                saved: saved.clone(),
            });
        }
    }

    /// The desktop finished the switch for Apply `ticket`.
    pub fn apply_finished(&mut self, ticket: u64, success: bool, revision: u64) {
        let Some(in_flight) = self.in_flight.take_if(|f| f.ticket == ticket) else {
            return;
        };
        if success {
            self.saved_content = in_flight.request.content.clone();
            self.saved_revision = revision;
        }
        let saved = self.saved();
        for target in &in_flight.request.targets {
            let reply = if success {
                ApplyReply::Committed {
                    saved: saved.clone(),
                }
            } else {
                ApplyReply::Failed {
                    failure: ApplyFailure::Transition(
                        "The desktop could not start this scene; the previous wallpaper stays."
                            .to_owned(),
                    ),
                    current_revision: self.saved_revision,
                }
            };
            self.dispatch(EditorAction::ApplyFinished {
                ticket,
                output: target.output,
                reply,
            });
        }
        if success {
            // Displays outside the target list show the same scene too (synchronized).
            for output in self.outputs.clone() {
                if !in_flight.request.targets.iter().any(|t| t.output == output) {
                    self.dispatch(EditorAction::SavedChanged {
                        output,
                        saved: saved.clone(),
                    });
                }
            }
        }
    }

    /// The queued switch for `ticket` was retired before it started.
    pub fn apply_discarded(&mut self, ticket: u64) {
        let Some(in_flight) = self.in_flight.take_if(|f| f.ticket == ticket) else {
            return;
        };
        for target in in_flight.request.targets {
            self.dispatch(EditorAction::ApplyFinished {
                ticket,
                output: target.output,
                reply: ApplyReply::Discarded {
                    current_revision: self.saved_revision,
                },
            });
        }
    }

    fn dispatch(&mut self, action: EditorAction) -> Vec<UiCommand> {
        match self.model.dispatch(action) {
            Ok(commands) => commands,
            Err(error) => {
                self.message = Some(refusal_text(&self.model, &error));
                Vec::new()
            }
        }
    }

    /// Runs controller commands, returning desktop work and follow-up replies.
    fn run(
        &mut self,
        commands: Vec<UiCommand>,
        source: &dyn ThumbnailSource,
        requests: &mut Vec<EditorRequest>,
    ) {
        let mut replies: VecDeque<EditorAction> = VecDeque::new();
        let mut queue: VecDeque<UiCommand> = commands.into();
        while let Some(command) = queue.pop_front() {
            match command {
                UiCommand::ApplyAssignment(request) => {
                    if let Some(failure) = self.refusal(&request) {
                        for target in &request.targets {
                            replies.push_back(EditorAction::ApplyFinished {
                                ticket: request.ticket,
                                output: target.output,
                                reply: ApplyReply::Failed {
                                    failure: failure.clone(),
                                    current_revision: self.saved_revision,
                                },
                            });
                        }
                    } else if let Some(stale) = request
                        .targets
                        .iter()
                        .find(|target| target.expected_revision != self.saved_revision)
                    {
                        replies.push_back(EditorAction::ApplyFinished {
                            ticket: request.ticket,
                            output: stale.output,
                            reply: ApplyReply::Conflict {
                                current: self.saved(),
                            },
                        });
                        for target in request.targets.iter().filter(|t| t.output != stale.output) {
                            replies.push_back(EditorAction::ApplyFinished {
                                ticket: request.ticket,
                                output: target.output,
                                reply: ApplyReply::Discarded {
                                    current_revision: self.saved_revision,
                                },
                            });
                        }
                    } else {
                        requests.push(EditorRequest::ApplyScene {
                            ticket: request.ticket,
                            package: request.content.clone(),
                        });
                        self.in_flight = Some(InFlight {
                            ticket: request.ticket,
                            request,
                        });
                    }
                }
                UiCommand::CancelApply { ticket } => {
                    requests.push(EditorRequest::CancelApply { ticket });
                }
                UiCommand::PreviewDraft {
                    ticket,
                    output,
                    content,
                    ..
                } => {
                    match source.still(
                        &content,
                        PREVIEW_COLUMNS,
                        PREVIEW_ROWS,
                        super::gallery::STILL_AT,
                    ) {
                        Ok(still) => {
                            let title = self.title(&content);
                            self.preview = Some((title, Arc::new(still)));
                        }
                        Err(error) => {
                            self.preview = None;
                            self.message = Some(format!("The preview could not be drawn: {error}"));
                        }
                    }
                    replies.push_back(EditorAction::PreviewReady { ticket, output });
                }
                UiCommand::CancelPreview { .. } => {}
                UiCommand::ReloadSaved { output } => {
                    replies.push_back(EditorAction::SavedChanged {
                        output,
                        saved: self.saved(),
                    });
                }
                UiCommand::StopOutput { .. } => {
                    self.message = Some(
                        "This desktop shows one scene on every display, so it cannot stop a \
                         single display. Use Pause or Stop and exit in the controls window."
                            .to_owned(),
                    );
                }
                UiCommand::ExportSaved { .. } => {
                    self.message = Some(
                        "Export runs from the command line in this build (asciiwall export)."
                            .to_owned(),
                    );
                }
                UiCommand::SaveVariant { .. } => {
                    self.message =
                        Some("Saving variants is not available in the desktop yet.".to_owned());
                }
                _ => {
                    self.message =
                        Some("That action is not available in the desktop yet.".to_owned());
                }
            }
            if queue.is_empty()
                && let Some(reply) = replies.pop_front()
            {
                queue.extend(self.dispatch(reply));
            }
        }
    }

    /// Why this desktop refuses `request` before changing anything, if it does.
    fn refusal(&self, request: &ApplyRequest) -> Option<ApplyFailure> {
        if !self
            .scenes
            .iter()
            .any(|scene| scene.package == request.content)
        {
            return Some(ApplyFailure::Validation(format!(
                "{} is not a scene this desktop can show.",
                if request.content.is_empty() {
                    "Nothing"
                } else {
                    &request.content
                }
            )));
        }
        if !request.edits.is_empty() {
            return Some(ApplyFailure::Validation(
                "This desktop applies the scene only; your setting edits stay in the draft."
                    .to_owned(),
            ));
        }
        match request.all_outputs {
            Some(AllOutputsMode::Span) => Some(ApplyFailure::Validation(
                "This desktop fits each display on its own; spanning one image across displays \
                 is not supported. Use Apply to all displays (each fitted)."
                    .to_owned(),
            )),
            None if self.outputs.len() > 1 => Some(ApplyFailure::Validation(
                "This desktop shows one scene on every display, so applying to one display \
                 would change the others too. Nothing was changed; use Apply to all displays."
                    .to_owned(),
            )),
            _ => None,
        }
    }

    fn title(&self, package: &str) -> String {
        self.scenes
            .iter()
            .find(|scene| scene.package == package)
            .map_or_else(|| package.to_owned(), |scene| scene.title.clone())
    }

    /// Applies one native event.
    pub fn handle(&mut self, event: &UiEvent, source: &dyn ThumbnailSource) -> Vec<EditorRequest> {
        let action = match event {
            UiEvent::ListSelect(id, index) if id == OUTPUTS_ID => {
                let panel = EditorPanel::build(&self.model);
                match panel.outputs.get(*index) {
                    Some(tab) if !tab.selected => Some(EditorAction::SelectOutput(tab.output)),
                    _ => None,
                }
            }
            UiEvent::Choose(id, index) if id == CONTENT_ID => self
                .scenes
                .get(*index)
                .map(|scene| EditorAction::Import(scene.package.clone())),
            UiEvent::Activate(id) => self.action_for(id),
            UiEvent::Shortcut(chord) => EditorAction::for_shortcut(chord),
            UiEvent::Escape => self.escape_action(),
            _ => None,
        };
        let mut requests = Vec::new();
        if let Some(action) = action {
            self.message = None;
            if let EditorAction::Import(content) = &action {
                self.model
                    .set_required_feature(self.required_feature(content));
            }
            let commands = self.dispatch(action);
            self.run(commands, source, &mut requests);
        }
        requests
    }

    /// The action Escape performs: the open prompt's cancel choice, else Cancel when enabled.
    /// `None` lets the window close.
    pub fn escape_action(&self) -> Option<EditorAction> {
        let panel = EditorPanel::build(&self.model);
        if let Some(prompt) = &panel.prompt {
            return prompt.choices.last().map(|choice| choice.action.clone());
        }
        panel
            .action(PanelActionId::Cancel)
            .filter(|action| action.enabled)
            .map(|_| EditorAction::Cancel)
    }

    fn action_for(&self, id: &str) -> Option<EditorAction> {
        if let Some(action) = PanelActionId::ALL
            .into_iter()
            .find(|candidate| action_id(*candidate) == id)
        {
            return Some(action.action());
        }
        let panel = EditorPanel::build(&self.model);
        panel.prompt.as_ref().and_then(|prompt| {
            prompt
                .choices
                .iter()
                .find(|choice| prompt_choice_id(choice.label) == id)
                .map(|choice| choice.action.clone())
        })
    }

    /// The native plan.
    #[must_use]
    pub fn plan(&self, capabilities: &HostCapabilities) -> PagePlan {
        let panel = EditorPanel::build(&self.model);
        let model = panel.accessibility_model(1);
        let node = |id: &str| model.nodes.iter().find(|node| node.id == id);
        let mut controls = vec![
            PlannedControl::heading("editor.title", "Editor"),
            PlannedControl::text(
                "editor.intro",
                "Draft a scene for a display, preview it, then Apply. This desktop shows one \
                 scene on every display; with several displays connected use Apply to all \
                 displays.",
            ),
        ];
        let selected_tab = panel.outputs.iter().position(|tab| tab.selected);
        let entries: Vec<ListEntry> = panel
            .outputs
            .iter()
            .map(|tab| ListEntry {
                id: format!(
                    "editor.output.{}",
                    tab.label.to_lowercase().replace(' ', "-")
                ),
                text: format!(
                    "{}: {} (saved revision {})",
                    tab.accessible_name(),
                    if tab.saved_content.is_empty() {
                        "nothing assigned".to_owned()
                    } else {
                        self.title(&tab.saved_content)
                    },
                    tab.saved_revision
                ),
                thumbnail: None,
            })
            .collect();
        if entries.is_empty() {
            controls.push(PlannedControl::status(
                OUTPUTS_ID,
                "Displays",
                "Waiting for the wallpaper host to report displays.",
            ));
        } else {
            let mut list = PlannedControl::from_node(
                &ascii_ui::accessibility::model::AccessNode::new(
                    OUTPUTS_ID,
                    ControlClass::ListItem,
                    "Displays",
                    0,
                ),
                WidgetKind::List {
                    entries,
                    selected: selected_tab,
                },
            );
            list.focus_order = Some(0);
            list.help = None;
            controls.push(list);
        }
        let titles: Vec<String> = self
            .scenes
            .iter()
            .map(|scene| scene.title.clone())
            .collect();
        let selected_scene = panel.content.as_deref().and_then(|content| {
            self.scenes
                .iter()
                .position(|scene| scene.package == content)
        });
        let mut content = PlannedControl::from_node(
            &ascii_ui::accessibility::model::AccessNode::new(
                CONTENT_ID,
                ControlClass::Choice,
                "Scene for this draft",
                0,
            )
            .with_value(&selected_scene.map_or_else(String::new, |i| titles[i].clone())),
            WidgetKind::Choice {
                options: titles,
                selected: selected_scene,
            },
        );
        content.focus_order = Some(0);
        if self.model.selected().is_none() {
            content.enabled = false;
            content.help = Some("Select a display first.".to_owned());
        }
        controls.push(content);
        if let Some((title, still)) = &self.preview {
            controls.push(PlannedControl::text(
                "editor.preview-label",
                &format!("Preview of {title} (still image):"),
            ));
            controls.push(PlannedControl {
                id: "editor.preview".to_owned(),
                kind: WidgetKind::Preview {
                    thumbnail: Some(Arc::clone(still)),
                },
                name: format!("Preview of {title}"),
                value: String::new(),
                help: None,
                enabled: true,
                focus_order: None,
                bounds: None,
                color_coded: false,
            });
        }
        if let Some(status) = node("editor.status") {
            let mut status = PlannedControl::from_node(status, WidgetKind::Status);
            if let Some(message) = &self.message {
                status.value = format!("{message} {}", status.value);
            }
            controls.push(status);
        }
        if let Some(content) = panel.content.as_deref()
            && let Some(scene) = self.scenes.iter().find(|scene| scene.package == content)
        {
            let mut layers = SettingLayers::default();
            for (reaction, value) in &scene.reactions {
                if let Ok(key) = ascii_config::SettingKey::new(reaction.key()) {
                    layers.set(
                        ascii_config::SettingSource::Package,
                        key,
                        ascii_config::SettingValue::text(value),
                    );
                }
            }
            if let Ok(effective) = ascii_config::resolve_settings(
                &self.registry,
                &layers,
                &reaction_constraints(capabilities),
            ) {
                for reaction in Reaction::ALL {
                    if let Some(status) = ReactionStatus::of(reaction, &effective, capabilities) {
                        let mut control =
                            PlannedControl::from_node(&status.access_node(), WidgetKind::Status);
                        control.id = format!("editor.{}", control.id);
                        control.value = format!(
                            "requested {}; {}",
                            status.requested,
                            status.effective_label()
                        );
                        control.help = Some(status.explanation());
                        controls.push(control);
                    }
                }
            }
        }
        let pinned = [
            PanelActionId::Apply,
            PanelActionId::ApplyAllIndependent,
            PanelActionId::Cancel,
        ];
        for action in &panel.actions {
            if pinned.contains(&action.id) {
                continue;
            }
            if let Some(node) = node(&action_id(action.id)) {
                let mut button = PlannedControl::from_node(node, WidgetKind::Button);
                if button.enabled {
                    button.help = action
                        .shortcut
                        .map(|shortcut| format!("Shortcut: {shortcut}"));
                }
                controls.push(button);
            }
        }
        if let Some(prompt) = &panel.prompt {
            let members: Vec<String> = prompt
                .choices
                .iter()
                .map(|choice| prompt_choice_id(choice.label))
                .collect();
            controls.push(PlannedControl {
                id: "editor.prompt".to_owned(),
                kind: WidgetKind::ModalGroup {
                    cancel: members.last().cloned().unwrap_or_default(),
                    members: members.clone(),
                    restores_focus_to: Some(action_id(PanelActionId::Apply)),
                },
                name: prompt.title.to_owned(),
                value: String::new(),
                help: Some(prompt.message.clone()),
                enabled: true,
                focus_order: None,
                bounds: None,
                color_coded: false,
            });
            for (choice, id) in prompt.choices.iter().zip(&members) {
                controls.push(PlannedControl::button(id, choice.label, 0, None));
            }
        }
        let actions = pinned
            .iter()
            .filter_map(|id| node(&action_id(*id)))
            .map(|node| {
                let mut button = PlannedControl::from_node(node, WidgetKind::Button);
                if button.enabled {
                    button.help = None;
                }
                button
            })
            .collect();
        let mut plan = PagePlan {
            title: "AsciiWall Editor".to_owned(),
            controls,
            actions,
            private_titles: Vec::new(),
        };
        plan.renumber_focus(1);
        plan.apply_modal_trap();
        plan
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests_support::{FakeThumbnails, capabilities, scenes};
    use super::*;
    use ascii_config::standard_registry;
    use ascii_ui::capability::CapabilityState;
    use ascii_ui::editor::EditorPrompt;

    fn monitor(byte: u8) -> MonitorId {
        MonitorId::new([byte; 16]).unwrap()
    }

    fn host(outputs: &[MonitorId]) -> EditorHost {
        let registry = Arc::new(standard_registry().unwrap());
        let caps = capabilities(CapabilityState::Available);
        let mut host = EditorHost::new(registry, &caps, scenes(3), "scene.0", 1);
        host.sync_outputs(outputs);
        host
    }

    fn choose(host: &mut EditorHost, scene: usize) -> Vec<EditorRequest> {
        host.handle(
            &UiEvent::Choose(CONTENT_ID.into(), scene),
            &FakeThumbnails::default(),
        )
    }

    fn activate(host: &mut EditorHost, id: PanelActionId) -> Vec<EditorRequest> {
        host.handle(
            &UiEvent::Activate(action_id(id)),
            &FakeThumbnails::default(),
        )
    }

    #[test]
    fn single_display_apply_switches_the_real_scene_and_commits_the_revision() {
        let mut host = host(&[monitor(1)]);
        let caps = capabilities(CapabilityState::Available);
        host.plan(&caps).validate().unwrap();
        assert!(choose(&mut host, 2).is_empty());
        let plan = host.plan(&caps);
        plan.validate().unwrap();
        let apply = plan.find(&action_id(PanelActionId::Apply)).unwrap();
        assert_eq!(apply.name, "Apply to Display 1 only");
        assert!(apply.enabled);
        // Preview renders a still of the draft through the thumbnail source.
        activate(&mut host, PanelActionId::Preview);
        assert!(host.plan(&caps).find("editor.preview").is_some());
        let requests = activate(&mut host, PanelActionId::Apply);
        let [EditorRequest::ApplyScene { ticket, package }] = requests.as_slice() else {
            panic!("{requests:?}");
        };
        assert_eq!(package, "scene.2");
        assert!(host.model().apply_in_flight().is_some());
        host.apply_finished(*ticket, true, 2);
        assert!(host.model().apply_in_flight().is_none());
        let saved = host.model().saved(monitor(1)).unwrap();
        assert_eq!((saved.content.as_str(), saved.revision), ("scene.2", 2));
        assert!(!host.model().draft().unwrap().is_dirty());
    }

    #[test]
    fn failed_switch_keeps_the_previous_assignment_and_the_draft() {
        let mut host = host(&[monitor(1)]);
        choose(&mut host, 1);
        let requests = activate(&mut host, PanelActionId::Apply);
        let [EditorRequest::ApplyScene { ticket, .. }] = requests.as_slice() else {
            panic!("{requests:?}");
        };
        host.apply_finished(*ticket, false, 1);
        let saved = host.model().saved(monitor(1)).unwrap();
        assert_eq!((saved.content.as_str(), saved.revision), ("scene.0", 1));
        assert!(host.model().draft().unwrap().is_dirty(), "draft kept");
        let caps = capabilities(CapabilityState::Available);
        let status = host.plan(&caps).find(STATUS_ID).unwrap().value.clone();
        assert!(status.contains("previous wallpaper stays"), "{status}");
    }

    #[test]
    fn unsaved_draft_then_switch_output_prompts_and_never_applies_to_the_wrong_output() {
        let (one, two) = (monitor(1), monitor(2));
        let mut host = host(&[one, two]);
        let caps = capabilities(CapabilityState::Available);
        choose(&mut host, 2);
        // Selected-output Apply with two displays is refused: it would change both.
        assert!(activate(&mut host, PanelActionId::Apply).is_empty());
        assert_eq!(host.model().saved(two).unwrap().content, "scene.0");
        // Switch output with unapplied changes: the prompt appears and traps focus.
        assert!(
            host.handle(
                &UiEvent::ListSelect(OUTPUTS_ID.into(), 1),
                &FakeThumbnails::default()
            )
            .is_empty()
        );
        assert!(matches!(
            host.model().prompt(),
            Some(EditorPrompt::UnsavedSwitch { .. })
        ));
        let plan = host.plan(&caps);
        plan.validate().unwrap();
        let modal = plan.modal().expect("prompt rendered as a modal group");
        let WidgetKind::ModalGroup {
            members, cancel, ..
        } = &modal.kind
        else {
            unreachable!()
        };
        assert_eq!(cancel, "editor.prompt.stay");
        for control in plan.all().filter(|control| control.kind.focusable()) {
            assert_eq!(
                control.enabled,
                members.contains(&control.id),
                "{}",
                control.id
            );
        }
        // Escape answers Stay: nothing applied, still on Display 1 with the draft.
        assert!(
            host.handle(&UiEvent::Escape, &FakeThumbnails::default())
                .is_empty()
        );
        assert!(host.model().prompt().is_none());
        assert_eq!(host.model().selected(), Some(one));
        // Keep as draft, then switch: the draft is retained for Display 1, never applied.
        host.handle(
            &UiEvent::ListSelect(OUTPUTS_ID.into(), 1),
            &FakeThumbnails::default(),
        );
        let requests = host.handle(
            &UiEvent::Activate("editor.prompt.keep-as-draft".into()),
            &FakeThumbnails::default(),
        );
        assert!(requests.is_empty(), "keep as draft never applies");
        assert_eq!(host.model().selected(), Some(two));
        assert!(host.model().retained(one).is_some());
        assert_eq!(host.model().saved(one).unwrap().content, "scene.0");
        assert_eq!(host.model().saved(two).unwrap().content, "scene.0");
    }

    #[test]
    fn apply_to_all_displays_confirms_then_switches_once_for_every_target() {
        let (one, two) = (monitor(1), monitor(2));
        let mut host = host(&[one, two]);
        choose(&mut host, 1);
        assert!(activate(&mut host, PanelActionId::ApplyAllIndependent).is_empty());
        assert!(matches!(
            host.model().prompt(),
            Some(EditorPrompt::ApplyAll { .. })
        ));
        let requests = host.handle(
            &UiEvent::Activate("editor.prompt.apply-to-all".into()),
            &FakeThumbnails::default(),
        );
        let [EditorRequest::ApplyScene { ticket, package }] = requests.as_slice() else {
            panic!("{requests:?}");
        };
        assert_eq!(package, "scene.1");
        host.apply_finished(*ticket, true, 2);
        for output in [one, two] {
            let saved = host.model().saved(output).unwrap();
            assert_eq!((saved.content.as_str(), saved.revision), ("scene.1", 2));
        }
        // Spanned fitting is refused with a reason and changes nothing.
        choose(&mut host, 2);
        activate(&mut host, PanelActionId::ApplyAllSpan);
        let requests = host.handle(
            &UiEvent::Activate("editor.prompt.apply-to-all".into()),
            &FakeThumbnails::default(),
        );
        assert!(requests.is_empty());
        assert_eq!(host.model().saved(one).unwrap().content, "scene.1");
    }

    #[test]
    fn scene_saved_elsewhere_while_dirty_raises_the_conflict_prompt() {
        let mut host = host(&[monitor(1)]);
        choose(&mut host, 1);
        host.saved_changed("scene.2", 2);
        let requests = activate(&mut host, PanelActionId::Apply);
        // Either the model refuses on the stale base, or the controller answers Conflict.
        assert!(requests.is_empty());
        assert!(matches!(
            host.model().prompt(),
            Some(EditorPrompt::Conflict { .. })
        ));
        let requests = host.handle(
            &UiEvent::Activate("editor.prompt.reload".into()),
            &FakeThumbnails::default(),
        );
        assert!(requests.is_empty());
        assert_eq!(host.model().draft().unwrap().content(), "scene.2");
    }

    #[test]
    fn cancel_retires_a_queued_switch_and_shortcuts_drive_undo() {
        let mut host = host(&[monitor(1)]);
        choose(&mut host, 1);
        choose(&mut host, 2);
        host.handle(&UiEvent::Shortcut("Ctrl+Z"), &FakeThumbnails::default());
        assert_eq!(host.model().draft().unwrap().content(), "scene.1");
        let requests = activate(&mut host, PanelActionId::Apply);
        let [EditorRequest::ApplyScene { ticket, .. }] = requests.as_slice() else {
            panic!("{requests:?}");
        };
        let ticket = *ticket;
        let requests = host.handle(&UiEvent::Escape, &FakeThumbnails::default());
        assert_eq!(requests, vec![EditorRequest::CancelApply { ticket }]);
        host.apply_discarded(ticket);
        assert!(host.model().apply_in_flight().is_none());
        assert_eq!(host.model().saved(monitor(1)).unwrap().content, "scene.0");
        // A late completion for the retired ticket changes nothing.
        host.apply_finished(ticket, true, 9);
        assert_eq!(host.model().saved(monitor(1)).unwrap().revision, 1);
    }
}
