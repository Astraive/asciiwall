//! UIX-002 contract: revisioned per-output drafts, bounded undo, layer resets and
//! output-targeted transactional Apply.
//!
//! The controller here is the real WPH-002 [`ApplyTransaction`] (one per output) behind a small
//! bridge: commands from [`EditorModel::dispatch`] are admitted, held at "prepare" until the test
//! releases them, completed through the runtime journal, and answered as [`EditorAction`]s. The
//! saved assignment is the runtime journal's published record and the visible wallpaper is the
//! transaction's active resource, so every invariant below is checked against controller truth,
//! not against the editor's own view. The bridge records a command/revision trace that
//! `--nocapture` prints as evidence.

use std::sync::Arc;

use ascii_config::{
    Constraints, Registry, SettingKey, SettingLayers, SettingScope, SettingSource, SettingValue,
    resolve_settings,
};
use ascii_core::{AssignmentId, CancellationToken, MonitorId};
use ascii_runtime::{
    ApplyBudget, ApplyDispatchError, ApplyError, ApplyJob, ApplyOutcome, ApplyTransaction,
    AssignmentDraft, AssignmentHost, CandidateCost, MemoryJournal, ReasonCode, SettingsFingerprint,
    SwitchFailure, SwitchResolution, SwitchTransition,
};
use ascii_ui::capability::{CapabilityState, HostCapabilities};
use ascii_ui::editor::{
    AllOutputsMode, ApplyFailure, ApplyReply, ConflictChoice, EditError, EditorAction, EditorError,
    EditorModel, EditorPrompt, MAX_UNDO_DEPTH, Notice, SavedAssignment, SeparateAction,
    SwitchChoice, UiCommand,
};
use ascii_ui::settings::{ControlState, control_state};

use super::{fact, registry};

const SETTINGS: SettingsFingerprint = SettingsFingerprint([3; 32]);
const BUDGET: ApplyBudget = ApplyBudget {
    aggregate_bytes: 10_000,
};

// ---------------------------------------------------------------------------------------------
// Fake host + bridge controller around the real WPH-002 transaction.

struct Active {
    content: u8,
}

#[derive(Default)]
struct Host {
    prepare_failure: Option<ReasonCode>,
    switch_failure: Option<SwitchFailure>,
}

impl AssignmentHost for Host {
    type Input = u8;
    type Prepared = u8;
    type Attached = u8;
    type Active = Active;

    fn validate(&mut self, input: &u8) -> Result<(), ReasonCode> {
        if *input == 0 {
            Err(ReasonCode::InvalidAssignment)
        } else {
            Ok(())
        }
    }

    fn prepare(&mut self, input: u8, cancellation: &CancellationToken) -> Result<u8, ReasonCode> {
        if cancellation.is_cancelled() {
            return Err(ReasonCode::ApplyCancelled);
        }
        self.prepare_failure.map_or(Ok(input), Err)
    }

    fn attach_hidden(&mut self, prepared: u8) -> Result<u8, SwitchFailure> {
        Ok(prepared)
    }

    fn switch(
        &mut self,
        _previous: Option<&Active>,
        attached: u8,
        _transition: SwitchTransition,
    ) -> Result<Active, SwitchFailure> {
        self.switch_failure
            .map_or(Ok(Active { content: attached }), Err)
    }

    fn reconcile_switch(&mut self, _previous: Option<&Active>) -> SwitchResolution<Active> {
        SwitchResolution::Previous
    }
}

struct Output {
    id: MonitorId,
    tx: ApplyTransaction<Active>,
    journal: MemoryJournal,
    /// Saved assignment for the editor, mirrored from the published journal record.
    saved: SavedAssignment,
}

struct Held {
    ticket: u64,
    output: MonitorId,
    job: ApplyJob<u8>,
    candidate: SavedAssignment,
}

struct Controller {
    host: Host,
    outputs: Vec<Output>,
    held: Vec<Held>,
    /// Content labels by host input id (id = index + 1).
    labels: Vec<String>,
    trace: Vec<String>,
}

impl Controller {
    fn new(ids: &[MonitorId]) -> Self {
        let mut controller = Self {
            host: Host::default(),
            outputs: Vec::new(),
            held: Vec::new(),
            labels: Vec::new(),
            trace: Vec::new(),
        };
        for (index, id) in ids.iter().enumerate() {
            controller.outputs.push(Output {
                id: *id,
                tx: ApplyTransaction::new(BUDGET),
                journal: MemoryJournal::default(),
                saved: SavedAssignment {
                    content: String::new(),
                    layers: SettingLayers::default(),
                    revision: 0,
                },
            });
            // Every output starts with an installed wallpaper at revision 1.
            let label = format!("installed-{index}");
            controller.cli_apply(*id, &label, SettingLayers::default());
        }
        controller.trace.clear();
        controller
    }

    fn input(&mut self, label: &str) -> u8 {
        if let Some(index) = self.labels.iter().position(|known| known == label) {
            return u8::try_from(index + 1).unwrap();
        }
        self.labels.push(label.to_owned());
        u8::try_from(self.labels.len()).unwrap()
    }

    fn output(&mut self, id: MonitorId) -> &mut Output {
        self.outputs
            .iter_mut()
            .find(|output| output.id == id)
            .expect("known output")
    }

    fn topology(&self) -> EditorAction {
        EditorAction::OutputsChanged(
            self.outputs
                .iter()
                .map(|output| (output.id, output.saved.clone()))
                .collect(),
        )
    }

    /// Saved content according to the runtime journal (controller truth).
    fn saved_content(&self, id: MonitorId) -> (String, u64) {
        let output = self.outputs.iter().find(|output| output.id == id).unwrap();
        let record = output.journal.published().expect("published");
        assert_eq!(record.revision, output.tx.revision());
        (output.saved.content.clone(), record.revision)
    }

    /// Visible wallpaper according to the transaction's active resource.
    fn visible(&self, id: MonitorId) -> String {
        let output = self.outputs.iter().find(|output| output.id == id).unwrap();
        let content = output.tx.active_resource().expect("visible").content;
        self.labels[usize::from(content) - 1].clone()
    }

    /// A second writer (CLI) applies directly against the current revision.
    fn cli_apply(&mut self, id: MonitorId, label: &str, layers: SettingLayers) -> EditorAction {
        let input = self.input(label);
        let Self { host, outputs, .. } = self;
        let output = outputs.iter_mut().find(|output| output.id == id).unwrap();
        let revision = output.tx.revision();
        let job = output
            .tx
            .apply(candidate(input), revision, host)
            .expect("cli admitted");
        let completion = job.try_execute(host).expect("cli dispatched");
        let ApplyOutcome::Committed(record) =
            output.tx.complete(completion, host, &mut output.journal)
        else {
            panic!("cli apply commits");
        };
        output.saved = SavedAssignment {
            content: label.to_owned(),
            layers,
            revision: record.revision,
        };
        self.trace
            .push(format!("cli apply {label} -> revision {}", record.revision));
        EditorAction::SavedChanged {
            output: id,
            saved: self.output(id).saved.clone(),
        }
    }

    /// Handles editor commands; returns immediate replies (conflicts, admission rejections).
    fn handle(&mut self, commands: Vec<UiCommand>) -> Vec<EditorAction> {
        let mut replies = Vec::new();
        for command in commands {
            match command {
                UiCommand::ApplyAssignment(request) => {
                    self.trace.push(format!(
                        "apply ticket {} targets {:?} all={:?}",
                        request.ticket,
                        request
                            .targets
                            .iter()
                            .map(|target| target.expected_revision)
                            .collect::<Vec<_>>(),
                        request.all_outputs
                    ));
                    let input = self.input(&request.content);
                    for target in &request.targets {
                        let mut layers = self.output(target.output).saved.layers.clone();
                        for edit in &request.edits {
                            match &edit.value {
                                Some(value) => {
                                    layers.set(edit.source, edit.key.clone(), value.clone())
                                }
                                None => {
                                    layers.remove(edit.source, &edit.key);
                                }
                            }
                        }
                        let Self { host, outputs, .. } = self;
                        let output = outputs
                            .iter_mut()
                            .find(|output| output.id == target.output)
                            .unwrap();
                        match output
                            .tx
                            .apply(candidate(input), target.expected_revision, host)
                        {
                            Ok(job) => self.held.push(Held {
                                ticket: request.ticket,
                                output: target.output,
                                job,
                                candidate: SavedAssignment {
                                    content: request.content.clone(),
                                    layers,
                                    revision: 0,
                                },
                            }),
                            Err(ApplyError::Conflict { current_revision }) => {
                                self.trace.push(format!(
                                    "conflict ticket {} expected {} current {current_revision}",
                                    request.ticket, target.expected_revision
                                ));
                                replies.push(EditorAction::ApplyFinished {
                                    ticket: request.ticket,
                                    output: target.output,
                                    reply: ApplyReply::Conflict {
                                        current: output.saved.clone(),
                                    },
                                });
                            }
                            Err(error) => replies.push(EditorAction::ApplyFinished {
                                ticket: request.ticket,
                                output: target.output,
                                reply: ApplyReply::Failed {
                                    failure: ApplyFailure::Validation(format!("{error:?}")),
                                    current_revision: output.tx.revision(),
                                },
                            }),
                        }
                    }
                }
                UiCommand::CancelApply { ticket } => {
                    self.trace.push(format!("cancel ticket {ticket}"));
                    let outputs: Vec<MonitorId> = self
                        .held
                        .iter()
                        .filter(|held| held.ticket == ticket)
                        .map(|held| held.output)
                        .collect();
                    for output in outputs {
                        self.output(output).tx.cancel();
                    }
                }
                other => self
                    .trace
                    .push(format!("{other:?}").chars().take(80).collect()),
            }
        }
        replies
    }

    /// Releases every held preparation in order and returns the completions.
    fn release(&mut self) -> Vec<EditorAction> {
        let held = std::mem::take(&mut self.held);
        let mut replies = Vec::new();
        for Held {
            ticket,
            output: id,
            job,
            mut candidate,
        } in held
        {
            let Self { host, outputs, .. } = self;
            let output = outputs.iter_mut().find(|output| output.id == id).unwrap();
            let outcome = match job.try_execute(host) {
                Ok(completion) => output.tx.complete(completion, host, &mut output.journal),
                Err(ApplyDispatchError::Cancelled) => ApplyOutcome::Discarded {
                    current_revision: output.tx.revision(),
                },
                Err(ApplyDispatchError::Busy(_)) => panic!("single preparation slot"),
            };
            let reply = match outcome {
                ApplyOutcome::Committed(record) => {
                    candidate.revision = record.revision;
                    output.saved = candidate.clone();
                    ApplyReply::Committed { saved: candidate }
                }
                ApplyOutcome::Discarded { current_revision } => {
                    ApplyReply::Discarded { current_revision }
                }
                ApplyOutcome::Failed {
                    reason,
                    current_revision,
                } => ApplyReply::Failed {
                    failure: ApplyFailure::Preparation(format!("{reason:?}")),
                    current_revision,
                },
                other => panic!("unexpected outcome {other:?}"),
            };
            self.trace.push(format!(
                "complete ticket {ticket} -> {}",
                match &reply {
                    ApplyReply::Committed { saved } => format!("committed r{}", saved.revision),
                    ApplyReply::Discarded { current_revision } =>
                        format!("discarded (saved r{current_revision})"),
                    ApplyReply::Failed {
                        failure,
                        current_revision,
                    } => format!("failed {failure:?} (saved r{current_revision})"),
                    ApplyReply::Conflict { current } => format!("conflict r{}", current.revision),
                }
            ));
            replies.push(EditorAction::ApplyFinished {
                ticket,
                output: id,
                reply,
            });
        }
        replies
    }
}

fn candidate(input: u8) -> AssignmentDraft<u8> {
    AssignmentDraft {
        assignment: AssignmentId::new([input; 16]).unwrap(),
        settings: SETTINGS,
        transition: SwitchTransition::Immediate,
        cost: CandidateCost {
            prepared_bytes: 100,
            overlap_bytes: 0,
        },
        payload: input,
    }
}

fn output_id(seed: u8) -> MonitorId {
    MonitorId::new([seed; 16]).unwrap()
}

/// Two boolean portable keys in one section and one in another section.
fn visual_keys(registry: &Registry) -> (SettingKey, SettingKey, SettingKey) {
    let keys: Vec<SettingKey> = registry
        .descriptors()
        .filter(|descriptor| {
            descriptor.scope() == SettingScope::P
                && matches!(descriptor.default(), SettingValue::Boolean(_))
                && matches!(
                    control_state(descriptor, &HostCapabilities::default()),
                    ControlState::Editable | ControlState::CapabilityLimited(_)
                )
        })
        .map(|descriptor| descriptor.key().clone())
        .collect();
    let section = |key: &SettingKey| key.as_str().split('.').next().unwrap().to_owned();
    for first in &keys {
        let peers: Vec<&SettingKey> = keys
            .iter()
            .filter(|other| *other != first && section(other) == section(first))
            .collect();
        let outsider = keys.iter().find(|other| section(other) != section(first));
        if let (Some(peer), Some(outsider)) = (peers.first(), outsider) {
            return (first.clone(), (*peer).clone(), outsider.clone());
        }
    }
    panic!("registry has portable boolean controls in two sections");
}

fn flipped(registry: &Registry, key: &SettingKey) -> SettingValue {
    let SettingValue::Boolean(default) = registry.get(key).unwrap().default() else {
        unreachable!()
    };
    SettingValue::Boolean(!default)
}

struct Rig {
    registry: Arc<Registry>,
    editor: EditorModel,
    controller: Controller,
    a: MonitorId,
    b: MonitorId,
}

impl Rig {
    fn new() -> Self {
        let registry = registry();
        let a = output_id(0xA1);
        let b = output_id(0xB2);
        let controller = Controller::new(&[a, b]);
        let mut editor = EditorModel::new(registry.clone(), Constraints::default());
        let topology = controller.topology();
        editor.dispatch(topology).unwrap();
        Self {
            registry,
            editor,
            controller,
            a,
            b,
        }
    }

    /// Dispatches an action, routes commands to the controller and feeds immediate replies back.
    fn run(&mut self, action: EditorAction) -> Result<Vec<UiCommand>, EditorError> {
        let commands = self.editor.dispatch(action)?;
        let replies = self.controller.handle(commands.clone());
        for reply in replies {
            let follow = self.editor.dispatch(reply).unwrap();
            self.controller.handle(follow);
        }
        Ok(commands)
    }

    fn release(&mut self) {
        for reply in self.controller.release() {
            let follow = self.editor.dispatch(reply).unwrap();
            let more = self.controller.handle(follow);
            assert!(more.is_empty());
        }
    }

    fn edit(&mut self, key: &SettingKey, value: SettingValue) {
        self.run(EditorAction::Edit {
            key: key.as_str().to_owned(),
            value,
        })
        .unwrap();
    }

    fn print_trace(&self, scenario: &str) {
        println!("[UIX-002] {scenario}");
        for line in &self.controller.trace {
            println!("    {line}");
        }
    }
}

fn apply_requests(commands: &[UiCommand]) -> Vec<&ascii_ui::editor::ApplyRequest> {
    commands
        .iter()
        .filter_map(|command| match command {
            UiCommand::ApplyAssignment(request) => Some(request),
            _ => None,
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------

#[test]
fn d12_keyboard_flow_import_preview_apply_stop_export_with_capability_explained() {
    let mut rig = Rig::new();
    let (visual, _, _) = visual_keys(&rig.registry);
    let a = rig.a;

    // The content needs pointer observation, which the host reports as denied.
    let mut caps = HostCapabilities::default();
    caps.insert(fact("pointer-position", CapabilityState::Denied))
        .unwrap();
    rig.run(EditorAction::CapabilitiesChanged(caps)).unwrap();
    rig.editor
        .set_required_feature(Some("pointer-position".to_owned()));
    let explanation = rig.editor.capability_explanation().expect("explained");
    assert!(explanation.contains("pointer-position"), "{explanation}");

    // Import (dialog result) then keyboard-only edit/undo/redo/preview/apply/stop/export.
    rig.run(EditorAction::Import("rain.awp".to_owned()))
        .unwrap();
    rig.edit(&visual, flipped(&rig.registry, &visual));
    for chord in ["Ctrl+Z", "Ctrl+Z", "Ctrl+Y", "Ctrl+Shift+Z"] {
        rig.run(EditorAction::for_shortcut(chord).unwrap()).unwrap();
    }
    let draft = rig.editor.draft().unwrap();
    assert_eq!(draft.content(), "rain.awp");
    assert_eq!(draft.settings().draft().count(), 1);

    let preview = rig
        .run(EditorAction::for_shortcut("Ctrl+P").unwrap())
        .unwrap();
    let Some(UiCommand::PreviewDraft { ticket, output, .. }) = preview.last().cloned() else {
        panic!("preview command");
    };
    assert_eq!(output, a);
    rig.run(EditorAction::PreviewReady { ticket, output })
        .unwrap();
    assert_eq!(rig.editor.shown_preview(), Some((ticket, a)));
    assert_eq!(
        rig.controller.visible(a),
        "installed-0",
        "preview never presents"
    );

    let apply = rig
        .run(EditorAction::for_shortcut("Ctrl+Enter").unwrap())
        .unwrap();
    let requests = apply_requests(&apply);
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].targets.len(), 1, "selected output only");
    assert_eq!(requests[0].targets[0].output, a);
    assert_eq!(requests[0].targets[0].expected_revision, 1);
    assert_eq!(requests[0].all_outputs, None);
    // Nothing is saved or visible before preparation completes.
    assert_eq!(
        rig.controller.saved_content(a),
        ("installed-0".to_owned(), 1)
    );
    assert_eq!(rig.controller.visible(a), "installed-0");
    rig.release();
    assert_eq!(rig.controller.saved_content(a), ("rain.awp".to_owned(), 2));
    assert_eq!(rig.controller.visible(a), "rain.awp");
    assert!(!rig.editor.draft().unwrap().is_dirty());
    assert_eq!(rig.editor.draft().unwrap().base_revision(), 2);

    let stop = rig
        .run(EditorAction::for_shortcut("Ctrl+Shift+Period").unwrap())
        .unwrap();
    assert_eq!(stop, vec![UiCommand::StopOutput { output: a }]);
    let export = rig
        .run(EditorAction::for_shortcut("Ctrl+E").unwrap())
        .unwrap();
    assert_eq!(
        export,
        vec![UiCommand::ExportSaved {
            output: a,
            revision: 2
        }]
    );
    // The missing-capability explanation is still visible at the end of the flow.
    assert!(
        rig.editor
            .notices()
            .iter()
            .any(|notice| matches!(notice, Notice::CapabilityMissing(_)))
    );
    rig.print_trace("D12 keyboard flow");
}

#[test]
fn cancel_preserves_saved_assignment_and_visible_wallpaper() {
    let mut rig = Rig::new();
    let (visual, _, _) = visual_keys(&rig.registry);
    let a = rig.a;
    rig.run(EditorAction::Import("storm.awp".to_owned()))
        .unwrap();
    rig.edit(&visual, flipped(&rig.registry, &visual));
    let commands = rig.run(EditorAction::Apply).unwrap();
    let ticket = apply_requests(&commands)[0].ticket;
    // Preparation is held; the user cancels.
    let cancel = rig.run(EditorAction::Cancel).unwrap();
    assert!(cancel.contains(&UiCommand::CancelApply { ticket }));
    rig.release();
    assert_eq!(
        rig.controller.saved_content(a),
        ("installed-0".to_owned(), 1)
    );
    assert_eq!(rig.controller.visible(a), "installed-0");
    let draft = rig.editor.draft().unwrap();
    assert!(!draft.is_dirty(), "cancel drops uncommitted edits");
    assert_eq!(draft.content(), "installed-0");
    assert!(
        rig.editor
            .notices()
            .contains(&Notice::StaleCompletionIgnored { ticket })
    );

    // Cancel with no Apply in flight emits nothing and changes nothing.
    rig.run(EditorAction::Import("other.awp".to_owned()))
        .unwrap();
    assert!(rig.run(EditorAction::Cancel).unwrap().is_empty());
    assert_eq!(
        rig.controller.saved_content(a),
        ("installed-0".to_owned(), 1)
    );
    rig.print_trace("cancel");
}

#[test]
fn failed_preparation_preserves_saved_assignment_and_keeps_draft_for_retry() {
    for reason in [ReasonCode::DecoderFailed, ReasonCode::GpuPreparationFailed] {
        let mut rig = Rig::new();
        let a = rig.a;
        rig.controller.host.prepare_failure = Some(reason);
        rig.run(EditorAction::Import("broken.awp".to_owned()))
            .unwrap();
        rig.run(EditorAction::Apply).unwrap();
        rig.release();
        assert_eq!(
            rig.controller.saved_content(a),
            ("installed-0".to_owned(), 1)
        );
        assert_eq!(rig.controller.visible(a), "installed-0");
        assert!(rig.editor.notices().iter().any(|notice| matches!(
            notice,
            Notice::ApplyFailed { output, failure: ApplyFailure::Preparation(text) }
                if *output == a && text == &format!("{reason:?}")
        )));
        let draft = rig.editor.draft().unwrap();
        assert!(draft.is_dirty(), "the draft survives for a retry");
        assert_eq!(draft.base_revision(), 1);

        // A transition (native switch) failure is equally harmless.
        rig.controller.host.prepare_failure = None;
        rig.controller.host.switch_failure =
            Some(SwitchFailure::NotSwitched(ReasonCode::SwitchFailed));
        rig.run(EditorAction::Apply).unwrap();
        rig.release();
        assert_eq!(
            rig.controller.saved_content(a),
            ("installed-0".to_owned(), 1)
        );
        assert_eq!(rig.controller.visible(a), "installed-0");

        // Retry once the host recovers.
        rig.controller.host.switch_failure = None;
        rig.run(EditorAction::Apply).unwrap();
        rig.release();
        assert_eq!(
            rig.controller.saved_content(a),
            ("broken.awp".to_owned(), 2)
        );
        rig.print_trace(&format!("failed preparation {reason:?}"));
    }
}

#[test]
fn output_switch_retires_in_flight_apply_and_preview_without_touching_new_output() {
    let mut rig = Rig::new();
    let (visual, _, _) = visual_keys(&rig.registry);
    let (a, b) = (rig.a, rig.b);
    rig.run(EditorAction::Import("for-a.awp".to_owned()))
        .unwrap();
    rig.edit(&visual, flipped(&rig.registry, &visual));
    let preview = rig.run(EditorAction::Preview).unwrap();
    let Some(UiCommand::PreviewDraft {
        ticket: preview_ticket,
        ..
    }) = preview.last().cloned()
    else {
        panic!("preview");
    };
    let apply = rig.run(EditorAction::Apply).unwrap();
    let apply_ticket = apply_requests(&apply)[0].ticket;
    assert_eq!(
        rig.editor.preview_in_flight(),
        None,
        "apply retires preview"
    );
    assert!(apply.contains(&UiCommand::CancelPreview {
        ticket: preview_ticket
    }));

    // Switching with unsaved edits prompts first and names the in-flight Apply.
    assert!(rig.run(EditorAction::SelectOutput(b)).unwrap().is_empty());
    let prompt = rig.editor.prompt().cloned().unwrap();
    assert_eq!(
        prompt,
        EditorPrompt::UnsavedSwitch {
            from: a,
            to: b,
            apply_in_flight: true
        }
    );
    assert!(prompt.message().contains("will be cancelled"));
    // No edit or apply proceeds while the prompt is open.
    assert_eq!(
        rig.run(EditorAction::Apply).unwrap_err(),
        EditorError::PromptPending
    );

    let switched = rig
        .run(EditorAction::ResolveSwitch(SwitchChoice::Retain))
        .unwrap();
    assert!(switched.contains(&UiCommand::CancelApply {
        ticket: apply_ticket
    }));
    assert_eq!(rig.editor.selected(), Some(b));
    // The old preview completes late for output A: ignored, nothing shown on B.
    rig.run(EditorAction::PreviewReady {
        ticket: preview_ticket,
        output: a,
    })
    .unwrap();
    assert_eq!(rig.editor.shown_preview(), None);

    // The held old-generation preparation is released after the switch.
    rig.release();
    for (output, label) in [(a, "installed-0"), (b, "installed-1")] {
        assert_eq!(rig.controller.saved_content(output), (label.to_owned(), 1));
        assert_eq!(rig.controller.visible(output), label);
    }
    let draft_b = rig.editor.draft().unwrap();
    assert_eq!(draft_b.output(), b);
    assert!(!draft_b.is_dirty(), "A's draft never attaches to B");
    assert_eq!(draft_b.content(), "installed-1");
    let retained = rig.editor.retained(a).unwrap();
    assert_eq!(retained.content(), "for-a.awp");
    assert_eq!(retained.base_revision(), 1);

    // A duplicate delayed completion for the retired ticket is ignored as well.
    rig.run(EditorAction::ApplyFinished {
        ticket: apply_ticket,
        output: a,
        reply: ApplyReply::Discarded {
            current_revision: 1,
        },
    })
    .unwrap();
    assert!(!rig.editor.draft().unwrap().is_dirty());

    // Returning to A restores the retained draft with its original association.
    rig.run(EditorAction::SelectOutput(a)).unwrap();
    let draft_a = rig.editor.draft().unwrap();
    assert_eq!(draft_a.output(), a);
    assert_eq!(draft_a.content(), "for-a.awp");
    rig.print_trace("hot output switch");
}

#[test]
fn two_writer_conflict_is_surfaced_with_current_revision_and_never_overwrites() {
    let mut rig = Rig::new();
    let (visual, _, _) = visual_keys(&rig.registry);
    let a = rig.a;
    rig.run(EditorAction::Import("ui.awp".to_owned())).unwrap();
    rig.edit(&visual, flipped(&rig.registry, &visual));

    // Race: the CLI commits while the UI has not yet heard about it; the UI Apply still expects
    // revision 1 and the controller refuses it without side effects.
    let notification = rig
        .controller
        .cli_apply(a, "cli.awp", SettingLayers::default());
    rig.run(EditorAction::Apply).unwrap();
    assert_eq!(rig.controller.saved_content(a), ("cli.awp".to_owned(), 2));
    assert_eq!(rig.controller.visible(a), "cli.awp");
    assert_eq!(
        rig.editor.prompt(),
        Some(&EditorPrompt::Conflict {
            output: a,
            base_revision: 1,
            current_revision: 2
        })
    );
    assert!(
        rig.editor
            .prompt()
            .unwrap()
            .message()
            .contains("revision 2")
    );
    // The late notification of the same revision changes nothing.
    rig.run(notification).unwrap();
    // Apply stays refused until the user chooses.
    assert_eq!(
        rig.run(EditorAction::Apply).unwrap_err(),
        EditorError::Conflict {
            output: a,
            current_revision: 2
        }
    );
    assert_eq!(rig.controller.saved_content(a), ("cli.awp".to_owned(), 2));

    // Keep edits on the current revision: explicit, applies nothing by itself.
    let kept = rig
        .run(EditorAction::ResolveConflict(
            ConflictChoice::KeepEditsOnCurrent,
        ))
        .unwrap();
    assert!(kept.is_empty());
    let draft = rig.editor.draft().unwrap();
    assert_eq!(draft.base_revision(), 2);
    assert_eq!(draft.content(), "ui.awp");
    assert_eq!(rig.controller.saved_content(a), ("cli.awp".to_owned(), 2));
    rig.run(EditorAction::Apply).unwrap();
    rig.release();
    assert_eq!(rig.controller.saved_content(a), ("ui.awp".to_owned(), 3));

    // Notification path: the CLI writes while a dirty draft is open.
    rig.run(EditorAction::Import("ui-2.awp".to_owned()))
        .unwrap();
    let notification = rig
        .controller
        .cli_apply(a, "cli-2.awp", SettingLayers::default());
    rig.run(notification).unwrap();
    assert_eq!(
        rig.editor.prompt(),
        Some(&EditorPrompt::Conflict {
            output: a,
            base_revision: 3,
            current_revision: 4
        })
    );
    rig.run(EditorAction::ResolveConflict(ConflictChoice::Reload))
        .unwrap();
    let draft = rig.editor.draft().unwrap();
    assert_eq!(draft.content(), "cli-2.awp");
    assert!(!draft.is_dirty());

    // A clean draft follows another writer silently (nothing to lose).
    let notification = rig
        .controller
        .cli_apply(a, "cli-3.awp", SettingLayers::default());
    rig.run(notification).unwrap();
    assert_eq!(rig.editor.prompt(), None);
    assert_eq!(rig.editor.draft().unwrap().content(), "cli-3.awp");
    rig.print_trace("two writers");
}

#[test]
fn cli_write_during_held_apply_discards_the_old_generation_and_prompts() {
    let mut rig = Rig::new();
    let a = rig.a;
    rig.run(EditorAction::Import("ui.awp".to_owned())).unwrap();
    rig.run(EditorAction::Apply).unwrap();
    // While the UI preparation is held, the CLI commits a newer revision.
    let notification = rig
        .controller
        .cli_apply(a, "cli.awp", SettingLayers::default());
    rig.run(notification).unwrap();
    assert_eq!(rig.editor.prompt(), None, "own Apply still in flight");
    // The old generation is released afterwards and must not commit.
    rig.release();
    assert_eq!(rig.controller.saved_content(a), ("cli.awp".to_owned(), 2));
    assert_eq!(rig.controller.visible(a), "cli.awp");
    assert!(
        rig.editor
            .notices()
            .contains(&Notice::ApplyDiscarded { output: a })
    );
    assert_eq!(
        rig.editor.prompt(),
        Some(&EditorPrompt::Conflict {
            output: a,
            base_revision: 1,
            current_revision: 2
        })
    );
    assert_eq!(rig.editor.draft().unwrap().content(), "ui.awp");
    rig.print_trace("cli write during held apply");
}

#[test]
fn apply_all_needs_explicit_confirmation_and_states_fit_scope() {
    let mut rig = Rig::new();
    let (a, b) = (rig.a, rig.b);
    rig.run(EditorAction::Import("shared.awp".to_owned()))
        .unwrap();

    // Default Apply targets the selected output only, even though both outputs are 1920x1080.
    let request = rig.editor.clone().dispatch(EditorAction::Apply).unwrap();
    let requests = apply_requests(&request);
    assert_eq!(requests[0].targets.len(), 1);
    assert_eq!(requests[0].all_outputs, None);

    for mode in [AllOutputsMode::IndependentFit, AllOutputsMode::Span] {
        assert!(
            rig.run(EditorAction::RequestApplyAll(mode))
                .unwrap()
                .is_empty()
        );
        let prompt = rig.editor.prompt().cloned().unwrap();
        assert_eq!(
            prompt,
            EditorPrompt::ApplyAll {
                mode,
                outputs: vec![a, b]
            }
        );
        assert!(prompt.message().contains(mode.explanation()));
        // Declining sends nothing.
        assert!(
            rig.run(EditorAction::ConfirmApplyAll(false))
                .unwrap()
                .is_empty()
        );
    }
    assert!(
        AllOutputsMode::IndependentFit
            .explanation()
            .contains("fitted to that display")
    );
    assert!(
        AllOutputsMode::Span
            .explanation()
            .contains("combined desktop")
    );

    rig.run(EditorAction::RequestApplyAll(AllOutputsMode::Span))
        .unwrap();
    let commands = rig.run(EditorAction::ConfirmApplyAll(true)).unwrap();
    let requests = apply_requests(&commands);
    assert_eq!(requests[0].all_outputs, Some(AllOutputsMode::Span));
    assert_eq!(
        requests[0]
            .targets
            .iter()
            .map(|target| (target.output, target.expected_revision))
            .collect::<Vec<_>>(),
        vec![(a, 1), (b, 1)]
    );
    rig.release();
    assert_eq!(rig.controller.visible(a), "shared.awp");
    assert_eq!(rig.controller.visible(b), "shared.awp");
    assert_eq!(rig.editor.apply_in_flight(), None);

    // The scope resets: the next Apply (after switching) targets only the selected output.
    rig.run(EditorAction::SelectOutput(b)).unwrap();
    rig.run(EditorAction::Import("only-b.awp".to_owned()))
        .unwrap();
    let commands = rig.run(EditorAction::Apply).unwrap();
    let requests = apply_requests(&commands);
    assert_eq!(requests[0].targets.len(), 1);
    assert_eq!(requests[0].targets[0].output, b);
    rig.release();
    assert_eq!(rig.controller.visible(a), "shared.awp");
    assert_eq!(rig.controller.visible(b), "only-b.awp");
    rig.print_trace("apply to all");
}

#[test]
fn undo_reset_and_revert_obey_layer_semantics_without_side_effects() {
    let mut rig = Rig::new();
    let (first, peer, outsider) = visual_keys(&rig.registry);
    let a = rig.a;
    // Saved assignment for A has package values and assignment overrides for all three keys.
    let mut layers = SettingLayers::default();
    for key in [&first, &peer, &outsider] {
        let SettingValue::Boolean(default) = rig.registry.get(key).unwrap().default() else {
            unreachable!()
        };
        layers.set(
            SettingSource::Package,
            key.clone(),
            SettingValue::Boolean(*default),
        );
        layers.set(
            SettingSource::Assignment,
            key.clone(),
            SettingValue::Boolean(!default),
        );
    }
    let notification = rig.controller.cli_apply(a, "pkg.awp", layers.clone());
    rig.run(notification).unwrap();
    let effective = |rig: &Rig, key: &SettingKey| {
        let layers = rig.editor.draft().unwrap().settings().draft_layers();
        resolve_settings(&rig.registry, &layers, &Constraints::default())
            .unwrap()
            .get(key)
            .unwrap()
            .effective()
            .clone()
    };
    let package = |key: &SettingKey| layers.values(SettingSource::Package)[key].clone();
    let assigned = |key: &SettingKey| layers.values(SettingSource::Assignment)[key].clone();

    // Reset control reveals the package value for that control only.
    let commands = rig
        .run(EditorAction::ResetControl(first.as_str().to_owned()))
        .unwrap();
    assert!(commands.is_empty());
    assert_eq!(effective(&rig, &first), package(&first));
    assert_eq!(effective(&rig, &peer), assigned(&peer));

    // Reset section removes the section's assignment overrides, not other sections.
    let section = first.as_str().split('.').next().unwrap().to_owned();
    rig.run(EditorAction::ResetSection(section)).unwrap();
    assert_eq!(effective(&rig, &peer), package(&peer));
    assert_eq!(effective(&rig, &outsider), assigned(&outsider));

    // Undo walks back one step at a time; redo replays.
    rig.run(EditorAction::Undo).unwrap();
    assert_eq!(effective(&rig, &peer), assigned(&peer));
    assert_eq!(effective(&rig, &first), package(&first));
    rig.run(EditorAction::Redo).unwrap();
    assert_eq!(effective(&rig, &peer), package(&peer));

    // Reset assignment returns every control to the package.
    rig.run(EditorAction::ResetAssignment).unwrap();
    for key in [&first, &peer, &outsider] {
        assert_eq!(effective(&rig, key), package(key));
    }

    // Separate actions are refused and never enter history.
    let undo_before = rig.editor.draft().unwrap().can_undo();
    let refused = rig
        .run(EditorAction::Edit {
            key: "privacy.pointer-observation".to_owned(),
            value: SettingValue::Boolean(true),
        })
        .unwrap_err();
    assert!(matches!(
        refused,
        EditorError::Edit(EditError::SeparateAction(
            _,
            SeparateAction::ObservationGrant
        ))
    ));
    assert_eq!(rig.editor.draft().unwrap().can_undo(), undo_before);

    // Revert reloads the saved revision; nothing reached the controller.
    rig.run(EditorAction::Revert).unwrap();
    for key in [&first, &peer, &outsider] {
        assert_eq!(effective(&rig, key), assigned(key));
    }
    assert_eq!(rig.controller.saved_content(a), ("pkg.awp".to_owned(), 2));
    assert!(
        !rig.controller
            .trace
            .iter()
            .any(|line| line.starts_with("apply ")),
        "undo/reset/revert never apply"
    );

    // History is bounded.
    for index in 0..(MAX_UNDO_DEPTH + 10) {
        rig.run(EditorAction::Import(format!("c{index}.awp")))
            .unwrap();
    }
    let mut undone = 0;
    while rig.editor.draft().unwrap().can_undo() {
        rig.run(EditorAction::Undo).unwrap();
        undone += 1;
    }
    assert_eq!(undone, MAX_UNDO_DEPTH);
    rig.print_trace("layer resets");
}

#[test]
fn switch_prompt_save_discard_and_panel_reopen_keep_output_association() {
    let mut rig = Rig::new();
    let (a, b) = (rig.a, rig.b);

    // Discard.
    rig.run(EditorAction::Import("drop-me.awp".to_owned()))
        .unwrap();
    rig.run(EditorAction::SelectOutput(b)).unwrap();
    rig.run(EditorAction::ResolveSwitch(SwitchChoice::Discard))
        .unwrap();
    assert_eq!(rig.editor.selected(), Some(b));
    assert!(rig.editor.retained(a).is_none());

    // Stay.
    rig.run(EditorAction::Import("for-b.awp".to_owned()))
        .unwrap();
    rig.run(EditorAction::SelectOutput(a)).unwrap();
    rig.run(EditorAction::ResolveSwitch(SwitchChoice::Stay))
        .unwrap();
    assert_eq!(rig.editor.selected(), Some(b));
    assert_eq!(rig.editor.draft().unwrap().content(), "for-b.awp");

    // Save: applies to B (its own output), switches only after the commit.
    rig.run(EditorAction::SelectOutput(a)).unwrap();
    let commands = rig
        .run(EditorAction::ResolveSwitch(SwitchChoice::Save))
        .unwrap();
    assert_eq!(apply_requests(&commands)[0].targets[0].output, b);
    assert_eq!(rig.editor.selected(), Some(b));
    rig.release();
    assert_eq!(rig.editor.selected(), Some(a));
    assert_eq!(rig.controller.visible(b), "for-b.awp");
    assert_eq!(rig.controller.visible(a), "installed-0");

    // Close and reopen: the unapplied draft stays with A and is explained.
    rig.run(EditorAction::Import("later.awp".to_owned()))
        .unwrap();
    let preview = rig.run(EditorAction::Preview).unwrap();
    let Some(UiCommand::PreviewDraft { ticket, .. }) = preview.last().cloned() else {
        panic!("preview");
    };
    let closed = rig.run(EditorAction::ClosePanel).unwrap();
    assert_eq!(closed, vec![UiCommand::CancelPreview { ticket }]);
    rig.run(EditorAction::OpenPanel).unwrap();
    assert_eq!(
        rig.editor.shown_preview(),
        None,
        "previews are not preserved"
    );
    let explanation = rig.editor.unapplied_explanation().unwrap();
    assert!(explanation.contains("Display 1"), "{explanation}");
    assert!(explanation.contains("later.awp"));
    assert_eq!(rig.editor.draft().unwrap().output(), a);
    assert_eq!(rig.controller.visible(a), "installed-0");
    rig.print_trace("switch prompt and panel");
}

#[test]
fn save_variant_carries_portable_values_only_and_leaves_package_alone() {
    let mut rig = Rig::new();
    let (visual, _, _) = visual_keys(&rig.registry);
    rig.run(EditorAction::Import("signed.awp".to_owned()))
        .unwrap();
    rig.edit(&visual, flipped(&rig.registry, &visual));
    let commands = rig
        .run(EditorAction::SaveVariant("My rain".to_owned()))
        .unwrap();
    let [
        UiCommand::SaveVariant {
            name,
            base_content,
            values,
        },
    ] = commands.as_slice()
    else {
        panic!("one variant command");
    };
    assert_eq!(name, "My rain");
    assert_eq!(base_content, "signed.awp");
    assert!(values.iter().any(|(key, _)| *key == visual));
    for (key, _) in values {
        assert_eq!(rig.registry.get(key).unwrap().scope(), SettingScope::P);
    }
    assert!(apply_requests(&commands).is_empty());
    assert_eq!(
        rig.run(EditorAction::SaveVariant("bad\nname".to_owned()))
            .unwrap_err(),
        EditorError::InvalidVariantName
    );
}

#[test]
#[ignore = "native: run the D12 manual walkthrough in docs/ui/editor-and-preview.md \
            (Native walkthrough) on a Windows desktop and record results there"]
fn d12_native_walkthrough_manual() {
    panic!(
        "Native evidence is recorded manually; this test exists so the walkthrough is named and \
         never reported as a CI pass."
    );
}

// ---------------------------------------------------------------------------------------------
// Editor panel view model: the projection the native panel draws, checked against the same
// controller-backed rig.

mod panel {
    use std::collections::BTreeSet;

    use ascii_ui::controls::SourceKind;
    use ascii_ui::editor::{EditorPanel, PanelActionId, draft_controls};

    use super::*;

    fn panel(rig: &Rig) -> EditorPanel {
        EditorPanel::build(&rig.editor)
    }

    fn enabled(panel: &EditorPanel, id: PanelActionId) -> bool {
        panel.action(id).unwrap().enabled
    }

    fn reason(panel: &EditorPanel, id: PanelActionId) -> String {
        panel
            .action(id)
            .unwrap()
            .disabled_reason
            .clone()
            .unwrap_or_default()
    }

    #[test]
    fn panel_actions_mirror_model_refusals_and_name_the_apply_target() {
        let mut rig = Rig::new();
        let (visual, _, _) = visual_keys(&rig.registry);
        let view = panel(&rig);
        assert_eq!(view.outputs.len(), 2);
        assert_eq!(view.outputs[0].label, "Display 1");
        assert!(view.outputs[0].selected, "first output selected by default");
        assert!(!enabled(&view, PanelActionId::Undo));
        assert_eq!(
            reason(&view, PanelActionId::Undo),
            "There is nothing to undo."
        );
        assert!(!enabled(&view, PanelActionId::Apply));
        assert_eq!(
            reason(&view, PanelActionId::Apply),
            "There are no unapplied changes."
        );
        assert!(
            enabled(&view, PanelActionId::Export),
            "saved content exports"
        );
        assert_eq!(view.draft_status, None);
        assert!(view.accessibility_model(1).validate().is_empty());

        rig.run(EditorAction::Import("panel.awp".to_owned()))
            .unwrap();
        rig.edit(&visual, flipped(&rig.registry, &visual));
        let view = panel(&rig);
        assert!(view.outputs[0].unapplied);
        assert!(
            view.outputs[0]
                .accessible_name()
                .contains("unapplied changes")
        );
        assert!(enabled(&view, PanelActionId::Undo));
        assert!(enabled(&view, PanelActionId::Revert));
        let apply = view.action(PanelActionId::Apply).unwrap();
        assert!(apply.enabled);
        assert_eq!(apply.label, "Apply to Display 1 only");
        assert_eq!(apply.shortcut, Some("Ctrl+Enter"));
        assert!(
            view.draft_status
                .as_deref()
                .unwrap()
                .contains("applies only to that display")
        );
        assert_eq!(view.content.as_deref(), Some("panel.awp"));
        // The draft's controls show the unapplied request.
        let controls = draft_controls(&rig.editor, SourceKind::Raster, &BTreeSet::new())
            .unwrap()
            .unwrap();
        assert!(!controls.is_empty());
        // Building the panel never changed the model.
        assert!(rig.editor.draft().unwrap().is_dirty());
        assert_eq!(rig.editor.apply_in_flight(), None);

        // Dispatching the panel's Apply sends exactly the selected output.
        let commands = rig.run(PanelActionId::Apply.action()).unwrap();
        let requests = apply_requests(&commands);
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].targets.len(), 1);
        assert_eq!(requests[0].targets[0].output, rig.a);
        let busy = panel(&rig);
        assert_eq!(
            reason(&busy, PanelActionId::Apply),
            "An Apply is still in progress."
        );
        assert!(busy.activity[0].starts_with("Applying"));
        rig.release();
        let done = panel(&rig);
        assert!(
            done.notices
                .iter()
                .any(|notice| notice.starts_with("Applied to Display 1"))
        );
        assert!(enabled(&done, PanelActionId::Export));
        rig.print_trace("editor panel apply");
    }

    #[test]
    fn panel_switch_prompt_offers_apply_discard_keep_and_stay_and_never_targets_new_output() {
        let mut rig = Rig::new();
        let (visual, _, _) = visual_keys(&rig.registry);
        let (a, b) = (rig.a, rig.b);
        let b_before = rig.controller.saved_content(b);
        rig.run(EditorAction::Import("for-a.awp".to_owned()))
            .unwrap();
        rig.edit(&visual, flipped(&rig.registry, &visual));
        rig.run(EditorAction::SelectOutput(b)).unwrap();
        let view = panel(&rig);
        let prompt = view.prompt.as_ref().expect("unsaved-switch prompt");
        let labels: Vec<&str> = prompt.choices.iter().map(|choice| choice.label).collect();
        assert_eq!(
            labels,
            ["Apply then switch", "Discard", "Keep as draft", "Stay"]
        );
        assert!(prompt.message.contains("(Display 1 to Display 2)"));
        assert_eq!(
            reason(&view, PanelActionId::Apply),
            "Answer the open question first."
        );
        let tree = view.accessibility_model(1);
        assert!(tree.validate().is_empty(), "{:?}", tree.validate());
        assert_eq!(tree.modals.len(), 1);

        // "Apply then switch" applies to the draft's own output only, then switches.
        let save = prompt.choices[0].action.clone();
        let commands = rig.run(save).unwrap();
        let requests = apply_requests(&commands);
        assert_eq!(requests.len(), 1);
        assert_eq!(
            requests[0]
                .targets
                .iter()
                .map(|target| target.output)
                .collect::<Vec<_>>(),
            vec![a],
            "never the newly selected output"
        );
        rig.release();
        assert_eq!(rig.editor.selected(), Some(b));
        assert_eq!(
            rig.controller.saved_content(b),
            b_before,
            "Display 2 untouched"
        );
        assert_eq!(rig.controller.saved_content(a).0, "for-a.awp");

        // Keep as draft: the draft stays with its output and is shown on its tab.
        rig.run(EditorAction::Import("for-b.awp".to_owned()))
            .unwrap();
        rig.run(EditorAction::SelectOutput(a)).unwrap();
        let keep = panel(&rig).prompt.unwrap().choices[2].action.clone();
        rig.run(keep).unwrap();
        let view = panel(&rig);
        let b_tab = view.outputs.iter().find(|tab| tab.output == b).unwrap();
        assert!(b_tab.retained_draft);
        assert!(b_tab.accessible_name().ends_with("kept draft"));
        assert!(
            view.notices
                .iter()
                .any(|notice| notice.contains("kept as a draft for Display 2"))
        );
        assert_eq!(
            rig.controller.saved_content(b),
            b_before,
            "retaining never applies"
        );
        rig.print_trace("editor panel switch prompt");
        println!(
            "QA-124 receipt ec=EC-118 level=model result=pass outcome=unsaved draft then output \
             switch prompts Apply then switch / Discard / Keep as draft / Stay; Apply is blocked \
             while the prompt is open; Apply then switch targets only the draft's own output \
             (WPH-002 transaction); Keep as draft never applies and marks the original tab"
        );
    }

    #[test]
    fn panel_conflict_prompt_offers_keep_or_reload_and_blocks_apply() {
        let mut rig = Rig::new();
        let (visual, _, _) = visual_keys(&rig.registry);
        rig.run(EditorAction::Import("mine.awp".to_owned()))
            .unwrap();
        rig.edit(&visual, flipped(&rig.registry, &visual));
        let base = rig.editor.draft().unwrap().base_revision();
        rig.editor
            .dispatch(EditorAction::SavedChanged {
                output: rig.a,
                saved: SavedAssignment {
                    content: "cli.awp".to_owned(),
                    layers: SettingLayers::default(),
                    revision: base + 1,
                },
            })
            .unwrap();
        let view = panel(&rig);
        let prompt = view.prompt.as_ref().expect("conflict prompt");
        assert_eq!(prompt.title, "Changed elsewhere");
        assert!(prompt.message.contains(&format!("revision {}", base + 1)));
        assert_eq!(prompt.choices.len(), 2);
        assert!(!enabled(&view, PanelActionId::Apply));
        assert!(view.accessibility_model(1).validate().is_empty());
        let reload = prompt.choices[1].action.clone();
        rig.run(reload).unwrap();
        assert_eq!(rig.editor.draft().unwrap().content(), "cli.awp");
        assert!(panel(&rig).prompt.is_none());
    }
}
