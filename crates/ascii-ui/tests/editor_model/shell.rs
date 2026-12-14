//! UIX-001 contract: native shell navigation, truthful persistent status, offline first run,
//! tray/close/relaunch, error categories and cancellable phase-based progress.
//!
//! Every model action is checked for the commands it emits: the first-run path must produce only
//! the editor's preview and output-targeted Apply commands (no side effect, observer grant,
//! network or download), and status must follow controller reports rather than requests.

use std::sync::Arc;

use ascii_config::{Constraints, Registry, SettingLayers, SettingValue, resolve_settings};
use ascii_core::MonitorId;
use ascii_ui::capability::CapabilityState;
use ascii_ui::editor::{
    ApplyFailure, ApplyReply, EditorAction, EditorModel, SavedAssignment, UiCommand,
};
use ascii_ui::errors::{ErrorCategory, MAX_DIAGNOSTIC_DETAIL_BYTES, RecoveryAction, UserError};
use ascii_ui::first_run::{
    FirstRun, FirstRunError, FirstRunOutcome, FirstRunStep, LOCAL_OPERATION_NOTICE,
    SAFE_BUILT_IN_SCENES,
};
use ascii_ui::progress::{CountSource, LongTask, ProgressCommand, ProgressError, TaskState};
use ascii_ui::settings::Inspector;
use ascii_ui::shell::{
    CloseBehavior, FOCUS_ORDER, FocusTarget, SHELL_SHORTCUTS, Shell, ShellCommand, ShellHost,
    ShortcutScope, TrayAction,
};
use ascii_ui::status::{
    ActiveContent, Candidate, HostMode, PauseReason, Playback, StatusModel, StatusReport,
    StatusTone,
};
use ascii_ui::{Page, editor::Notice};

use super::{first_p_key, registry};

fn output(seed: u8) -> MonitorId {
    MonitorId::new([seed; 16]).unwrap()
}

fn empty(revision: u64) -> SavedAssignment {
    SavedAssignment {
        content: String::new(),
        layers: SettingLayers::default(),
        revision,
    }
}

fn editor_with(registry: &Arc<Registry>, outputs: &[MonitorId]) -> EditorModel {
    let mut editor = EditorModel::new(registry.clone(), Constraints::default());
    editor
        .dispatch(EditorAction::OutputsChanged(
            outputs.iter().map(|id| (*id, empty(0))).collect(),
        ))
        .unwrap();
    editor
}

fn report(output: MonitorId, host: HostMode, playback: Playback) -> StatusReport {
    StatusReport {
        output,
        output_label: "Display 1".to_owned(),
        active: Some(ActiveContent {
            name: "Particles".to_owned(),
            version: "built-in 1".to_owned(),
        }),
        host,
        playback,
        pause_reasons: Vec::new(),
        effective_fps: Some(24),
        profile: "Balanced".to_owned(),
        missing_capabilities: Vec::new(),
        candidate: None,
    }
}

/// First-run commands may only be previews and output-targeted Applies.
fn assert_first_run_safe(commands: &[UiCommand]) {
    for command in commands {
        assert!(
            matches!(
                command,
                UiCommand::PreviewDraft { .. }
                    | UiCommand::CancelPreview { .. }
                    | UiCommand::ApplyAssignment(_)
            ),
            "first run emitted a non-local command: {command:?}"
        );
    }
}

/// Runs first run to the Apply on `target`; returns the Apply ticket and every command.
fn first_run_to_apply(
    editor: &mut EditorModel,
    flow: &mut FirstRun,
    target: MonitorId,
) -> (u64, Vec<UiCommand>) {
    let mut commands = Vec::new();
    assert_eq!(flow.step(), &FirstRunStep::Welcome);
    flow.begin().unwrap();
    assert_eq!(
        flow.scene(),
        SAFE_BUILT_IN_SCENES[0],
        "safe scene preselected"
    );
    commands.extend(flow.preview(editor).unwrap());
    assert!(
        commands
            .iter()
            .any(|command| matches!(command, UiCommand::PreviewDraft { content, .. } if content == SAFE_BUILT_IN_SCENES[0].content)),
        "the built-in scene is previewed before Apply"
    );
    flow.confirm_preview().unwrap();
    commands.extend(flow.choose_display(editor, target).unwrap());
    let apply = flow.apply(editor).unwrap();
    let ticket = apply
        .iter()
        .find_map(|command| match command {
            UiCommand::ApplyAssignment(request) => {
                assert_eq!(request.targets.len(), 1);
                assert_eq!(request.targets[0].output, target);
                assert!(request.all_outputs.is_none());
                assert!(
                    request.edits.is_empty(),
                    "first run keeps the scene's preset"
                );
                Some(request.ticket)
            }
            _ => None,
        })
        .expect("Apply emitted");
    commands.extend(apply);
    assert_first_run_safe(&commands);
    (ticket, commands)
}

fn commit(editor: &mut EditorModel, ticket: u64, target: MonitorId) {
    editor
        .dispatch(EditorAction::ApplyFinished {
            ticket,
            output: target,
            reply: ApplyReply::Committed {
                saved: SavedAssignment {
                    content: SAFE_BUILT_IN_SCENES[0].content.to_owned(),
                    layers: SettingLayers::default(),
                    revision: 1,
                },
            },
        })
        .unwrap();
}

#[test]
fn keyboard_reaches_all_pages_search_and_status_with_local_shortcuts_only() {
    let mut shell = Shell::new();
    let mut visited = vec![shell.focus()];
    for _ in 1..FOCUS_ORDER.len() {
        assert!(shell.key("Tab"));
        visited.push(shell.focus());
    }
    for page in Page::ALL {
        assert!(visited.contains(&FocusTarget::Navigation(page)));
    }
    assert!(visited.contains(&FocusTarget::Search));
    assert!(visited.contains(&FocusTarget::Status));
    assert!(shell.key("Tab"));
    assert_eq!(shell.focus(), FOCUS_ORDER[0], "Tab wraps");
    assert!(shell.key("Shift+Tab"));
    assert_eq!(
        shell.focus(),
        FocusTarget::Content,
        "Shift+Tab wraps backwards"
    );

    // Activating each navigation entry from the keyboard opens its page.
    for page in Page::ALL {
        while shell.focus() != FocusTarget::Navigation(page) {
            shell.key("Tab");
        }
        assert!(shell.key("Enter"));
        assert_eq!(shell.page(), page);
    }
    for (chord, page) in ["Ctrl+1", "Ctrl+2", "Ctrl+3", "Ctrl+4"]
        .into_iter()
        .zip(Page::ALL)
    {
        assert!(shell.key(chord));
        assert_eq!(shell.page(), page);
    }
    assert!(shell.key("Ctrl+F"));
    assert_eq!(shell.focus(), FocusTarget::Search);
    assert!(!shell.key("Ctrl+Alt+Q"), "unknown chords are not consumed");

    // Every visible shortcut is window-local; no global keyboard monitoring exists.
    for shortcut in SHELL_SHORTCUTS {
        assert_eq!(shortcut.scope, ShortcutScope::FocusedWindow);
        assert!(!shortcut.label.is_empty());
        assert!(shell.key(shortcut.chord), "{} is handled", shortcut.chord);
    }

    // Source-defined subareas.
    let titles = |page: Page| -> Vec<&str> {
        page.subareas()
            .iter()
            .map(|subarea| subarea.title)
            .collect()
    };
    assert_eq!(Page::Library.subareas().len(), 6);
    assert!(titles(Page::Library).iter().any(|t| t.contains("optional")));
    assert_eq!(Page::Editor.subareas().len(), 7);
    assert_eq!(Page::Displays.subareas().len(), 4);
    assert_eq!(Page::Settings.subareas().len(), 6);
    println!("navigation: {:?}", Page::ALL.map(Page::title));
}

#[test]
fn detailed_settings_are_searchable_without_hiding_effective_values() {
    let registry = registry();
    let effective = resolve_settings(
        &registry,
        &SettingLayers::default(),
        &Constraints::default(),
    )
    .unwrap();
    let inspector = Inspector::build(
        &registry,
        &effective,
        &ascii_ui::capability::HostCapabilities::default(),
    );
    assert!(inspector.search("   ").is_empty());

    // A key segment finds its control, which still explains its effective value.
    let probe = first_p_key(&registry, |value| matches!(value, SettingValue::Boolean(_)));
    let segment = probe.as_str().rsplit('.').next().unwrap().to_owned();
    let hits = inspector.search(&segment.to_uppercase());
    assert!(
        hits.iter().any(|control| control.key == probe),
        "search for `{segment}` finds {probe:?}"
    );
    for control in &hits {
        assert!(!control.explain().is_empty());
    }

    // Group titles are searchable, and multiple terms narrow the result.
    let accessibility = inspector.search("accessibility");
    assert!(!accessibility.is_empty());
    let narrowed = inspector.search(&format!("accessibility {segment}"));
    assert!(narrowed.len() <= accessibility.len());

    // Typing into search opens Settings; the query is bounded and control-free.
    let mut shell = Shell::new();
    shell.set_search(&format!("fps\u{7}{}", "x".repeat(400)));
    assert_eq!(shell.page(), Page::Settings);
    assert!(!shell.search().contains('\u{7}'));
    assert!(shell.search().len() <= ascii_ui::shell::MAX_SEARCH_BYTES);
}

#[test]
fn status_follows_controller_reports_not_requests() {
    let registry = registry();
    let target = output(1);
    let mut editor = editor_with(&registry, &[target]);
    let mut status = StatusModel::default();

    let waiting = status.view(&editor);
    assert_eq!(waiting.tone, StatusTone::Waiting);

    // An Apply request alone changes nothing in the status.
    editor
        .dispatch(EditorAction::Import("builtin:wave".to_owned()))
        .unwrap();
    let unsaved = status.view(&editor);
    assert!(unsaved.field("Unsaved").is_some(), "unsaved draft is shown");
    editor.dispatch(EditorAction::Apply).unwrap();
    assert_eq!(status.view(&editor).tone, StatusTone::Waiting);

    // Controller: live, playing.
    assert!(status.report(2, report(target, HostMode::Live, Playback::Playing)));
    let live = status.view(&editor);
    assert_eq!(live.tone, StatusTone::Live);
    assert_eq!(live.field("Display"), Some("Display 1"));
    assert_eq!(live.field("Content"), Some("Particles built-in 1"));
    assert_eq!(live.field("Frame rate"), Some("24 fps (Balanced profile)"));

    // A late, older report cannot roll the status back.
    assert!(!status.report(1, report(target, HostMode::Unavailable, Playback::Stopped)));
    assert_eq!(status.view(&editor).tone, StatusTone::Live);

    // Pause reasons and missing capabilities come from the controller.
    let mut paused = report(target, HostMode::Live, Playback::Paused);
    paused.pause_reasons = vec![
        PauseReason::FullScreen,
        PauseReason::Rule("battery\u{1b}saver".to_owned()),
    ];
    paused.missing_capabilities = vec!["pointer-position (denied)".to_owned()];
    status.report(3, paused);
    let view = status.view(&editor);
    assert_eq!(view.tone, StatusTone::Paused);
    assert!(view.headline.contains("full-screen"));
    assert!(
        !view.headline.contains('\u{1b}'),
        "report text is sanitized"
    );
    assert_eq!(view.field("Missing"), Some("pointer-position (denied)"));
    assert!(view.field("Frame rate").unwrap().starts_with("0 fps"));

    // A candidate preparing keeps the last valid wallpaper on screen.
    let mut preparing = report(target, HostMode::Live, Playback::Playing);
    preparing.candidate = Some(Candidate {
        content: ActiveContent {
            name: "Wave".to_owned(),
            version: "built-in 1".to_owned(),
        },
        phase: "Preparing glyph atlas".to_owned(),
    });
    status.report(4, preparing);
    let view = status.view(&editor);
    assert_eq!(view.field("Content"), Some("Particles built-in 1"));
    assert!(
        view.field("Preparing")
            .unwrap()
            .contains("Particles built-in 1 stays on screen")
    );
    println!("status: {} {:?}", view.headline, view.fields);
}

#[test]
fn preview_only_and_static_hosts_never_show_live_success() {
    let registry = registry();
    let target = output(1);
    let editor = editor_with(&registry, &[target]);
    for host in [
        HostMode::PreviewOnly,
        HostMode::StaticFallback,
        HostMode::Unavailable,
    ] {
        let mut status = StatusModel::default();
        status.report(1, report(target, host, Playback::Playing));
        let view = status.view(&editor);
        assert_eq!(view.tone, StatusTone::Limited, "{host:?}");
        let text = format!("{} {:?}", view.headline, view.fields).to_lowercase();
        assert!(!text.contains("running live"), "{host:?}: {text}");
        assert!(!text.contains("\"playing\""), "{host:?}: {text}");
        assert!(view.field("Frame rate").unwrap().starts_with("0 fps"));
    }
}

#[test]
fn offline_first_run_reaches_a_live_assignment_from_controller_truth() {
    let registry = registry();
    let target = output(1);
    let mut editor = editor_with(&registry, &[target]);
    let mut flow = FirstRun::new();
    assert!(LOCAL_OPERATION_NOTICE.contains("account"));
    assert!(LOCAL_OPERATION_NOTICE.contains("network"));

    let (ticket, commands) = first_run_to_apply(&mut editor, &mut flow, target);
    assert!(
        commands
            .iter()
            .all(|command| !matches!(command, UiCommand::Run(_))),
        "no side effect, observer grant, network or download"
    );

    // Not finished until the controller commits.
    flow.observe(&editor, None);
    assert_eq!(flow.step(), &FirstRunStep::Applying);
    commit(&mut editor, ticket, target);

    // Committed but no surface report yet: saved, not live.
    flow.observe(&editor, None);
    assert!(matches!(
        flow.step(),
        FirstRunStep::Finished(FirstRunOutcome::AppliedNotLive {
            host: HostMode::Unavailable,
            ..
        })
    ));
    // The controller reports the live surface.
    let live = report(target, HostMode::Live, Playback::Playing);
    flow.observe(&editor, Some(&live));
    assert_eq!(
        flow.step(),
        &FirstRunStep::Finished(FirstRunOutcome::Live { output: target })
    );
    println!("first run commands: {}", commands.len());
}

#[test]
fn first_run_on_preview_only_host_finishes_without_live_claim() {
    let registry = registry();
    let target = output(1);
    let mut editor = editor_with(&registry, &[target]);
    let mut flow = FirstRun::new();
    let (ticket, _) = first_run_to_apply(&mut editor, &mut flow, target);
    commit(&mut editor, ticket, target);
    for host in [HostMode::PreviewOnly, HostMode::StaticFallback] {
        flow.observe(&editor, Some(&report(target, host, Playback::Playing)));
        let FirstRunStep::Finished(outcome) = flow.step() else {
            panic!("finished");
        };
        assert_eq!(
            outcome,
            &FirstRunOutcome::AppliedNotLive {
                output: target,
                host
            }
        );
        assert!(!outcome.message().contains("running"));
    }
}

#[test]
fn first_run_moves_the_staged_scene_to_the_chosen_display_only() {
    let registry = registry();
    let (first, second) = (output(1), output(2));
    let mut editor = editor_with(&registry, &[first, second]);
    let mut flow = FirstRun::new();
    assert_eq!(
        flow.preview(&mut editor),
        Err(FirstRunError::WrongStep),
        "the local-operation page comes first"
    );
    let (ticket, commands) = first_run_to_apply(&mut editor, &mut flow, second);
    assert!(
        commands.iter().any(
            |command| matches!(command, UiCommand::PreviewDraft { output, .. } if *output == second)
        ),
        "the chosen display is previewed again"
    );
    assert!(
        editor.retained(first).is_none(),
        "no unapplied draft is left on the first display"
    );
    assert_eq!(editor.saved(first).unwrap().content, "");

    // A failed Apply ends first run with a categorized, safe message.
    editor
        .dispatch(EditorAction::ApplyFinished {
            ticket,
            output: second,
            reply: ApplyReply::Failed {
                failure: ApplyFailure::Transition(
                    "DXGI_ERROR_DEVICE_REMOVED at wgpu::backend::dx12 0x887A0005".to_owned(),
                ),
                current_revision: 0,
            },
        })
        .unwrap();
    assert!(
        editor
            .notices()
            .iter()
            .any(|notice| matches!(notice, Notice::ApplyFailed { .. }))
    );
    flow.observe(&editor, None);
    let FirstRunStep::Finished(FirstRunOutcome::Failed(error)) = flow.step() else {
        panic!("failure is reported: {:?}", flow.step());
    };
    assert_eq!(error.category(), ErrorCategory::GraphicsFailure);
    assert!(!error.message().contains("DXGI"));
    assert!(error.diagnostic_detail().unwrap().contains("DXGI"));
}

#[test]
fn tray_less_background_close_is_recoverable_by_relaunch() {
    let registry = registry();
    let target = output(1);
    let mut editor = editor_with(&registry, &[target]);
    let mut shell = Shell::new();
    shell.set_host(ShellHost {
        tray: CapabilityState::Unsupported,
        playlist_next_supported: true,
    });
    assert!(
        shell.tray_menu(None).is_none(),
        "no tray, no fake tray menu"
    );
    assert!(shell.tray_action(TrayAction::Quit, None).is_empty());

    // A dirty draft is explained and retained, never applied, when the panel closes.
    editor
        .dispatch(EditorAction::Import("builtin:noise".to_owned()))
        .unwrap();
    assert_eq!(shell.close_behavior(), CloseBehavior::KeepRunning);
    let closed = shell.close(&mut editor);
    assert!(!shell.controls_visible());
    assert!(closed.commands.contains(&ShellCommand::HideControls));
    assert!(
        !closed
            .commands
            .iter()
            .any(|command| matches!(command, ShellCommand::Editor(UiCommand::ApplyAssignment(_))))
    );
    let text = closed.explanations.join(" ");
    assert!(text.contains("not applied"), "{text}");
    assert!(text.contains("start AsciiWall again"), "{text}");
    assert!(!editor.panel_open());
    assert_eq!(editor.draft().unwrap().content(), "builtin:noise");

    // Relaunch always reopens the controls.
    assert_eq!(
        shell.relaunched(&mut editor),
        vec![ShellCommand::ShowControls]
    );
    assert!(shell.controls_visible());
    assert!(editor.panel_open());

    // Quit-on-close says what stops.
    shell.set_close_behavior(CloseBehavior::Quit);
    let quit = shell.close(&mut editor);
    assert!(quit.commands.contains(&ShellCommand::Quit));
    assert!(quit.explanations.join(" ").contains("wallpaper stops"));
    println!("close explanations: {:?}", closed.explanations);
}

#[test]
fn tray_actions_follow_controller_state_and_hide_unsupported_playlist() {
    let target = output(1);
    let mut shell = Shell::new();
    shell.set_host(ShellHost {
        tray: CapabilityState::Available,
        playlist_next_supported: false,
    });
    let playing = report(target, HostMode::Live, Playback::Playing);
    let menu = shell.tray_menu(Some(&playing)).unwrap();
    let actions: Vec<TrayAction> = menu.iter().map(|item| item.action).collect();
    assert_eq!(
        actions,
        [
            TrayAction::Open,
            TrayAction::PauseResume,
            TrayAction::Displays,
            TrayAction::RefreshRepair,
            TrayAction::Quit
        ]
    );
    assert!(
        shell
            .tray_action(TrayAction::NextPlaylistEntry, Some(&playing))
            .is_empty(),
        "unsupported playlist step is not a fake live action"
    );

    // Pause is a request; the label changes only when the controller reports the pause.
    assert_eq!(
        shell.tray_action(TrayAction::PauseResume, Some(&playing)),
        vec![ShellCommand::SetUserPaused(true)]
    );
    assert_eq!(shell.tray_menu(Some(&playing)).unwrap()[1].label, "Pause");
    let mut paused = report(target, HostMode::Live, Playback::Paused);
    paused.pause_reasons = vec![PauseReason::User];
    assert_eq!(shell.tray_menu(Some(&paused)).unwrap()[1].label, "Resume");
    assert_eq!(
        shell.tray_action(TrayAction::PauseResume, Some(&paused)),
        vec![ShellCommand::SetUserPaused(false)]
    );
    // Without any controller report, Pause/Resume is disabled rather than guessed.
    assert!(!shell.tray_menu(None).unwrap()[1].enabled);

    shell.go(Page::Library);
    assert_eq!(
        shell.tray_action(TrayAction::Displays, Some(&playing)),
        vec![ShellCommand::ShowControls]
    );
    assert_eq!(shell.page(), Page::Displays);
    assert_eq!(
        shell.tray_action(TrayAction::RefreshRepair, Some(&playing)),
        vec![ShellCommand::RefreshRepair]
    );

    shell.set_host(ShellHost {
        tray: CapabilityState::Available,
        playlist_next_supported: true,
    });
    assert!(
        shell
            .tray_menu(Some(&playing))
            .unwrap()
            .iter()
            .any(|item| item.action == TrayAction::NextPlaylistEntry)
    );
    assert_eq!(
        shell.tray_action(TrayAction::NextPlaylistEntry, Some(&playing)),
        vec![ShellCommand::NextPlaylistEntry]
    );
}

#[test]
fn seven_error_categories_have_distinct_safe_messages_and_one_action() {
    let native = "thread 'decoder' panicked at src/lib.rs:42:9\nstack backtrace:\n   0: \
                  rust_begin_unwind\n   1: C:\\Users\\someone\\secret.mp4";
    let mut messages = std::collections::BTreeSet::new();
    let mut actions = std::collections::BTreeSet::new();
    for category in ErrorCategory::ALL {
        let error = UserError::with_native_detail(category, native);
        let message = error.message();
        assert!(!message.contains("panicked"), "{category:?}");
        assert!(!message.contains("backtrace"), "{category:?}");
        assert!(!message.contains("secret"), "{category:?}");
        assert!(message.len() < 240, "short: {message}");
        assert!(messages.insert(message.clone()));
        assert!(actions.insert(error.action()));
        assert!(!error.action().label().is_empty());
        let detail = error.diagnostic_detail().unwrap();
        assert!(!detail.contains("backtrace"), "only the first line is kept");
        assert!(detail.len() <= MAX_DIAGNOSTIC_DETAIL_BYTES);
        println!("{category:?}: {message} [{}]", error.action().label());
    }
    assert_eq!(messages.len(), 7);
    assert_eq!(actions.len(), 7);
    assert_eq!(
        ErrorCategory::GraphicsFailure.action(),
        RecoveryAction::RefreshRepair
    );
    let long = UserError::with_native_detail(ErrorCategory::InvalidMedia, &"é".repeat(1000));
    assert!(long.diagnostic_detail().unwrap().len() <= MAX_DIAGNOSTIC_DETAIL_BYTES);
    assert!(
        UserError::with_native_detail(ErrorCategory::MissingFile, "\u{0}\u{7}")
            .diagnostic_detail()
            .is_none()
    );
}

#[test]
fn unknown_duration_work_is_phase_based_and_cancellable() {
    let phases = ["Reading file", "Decoding frames", "Converting", "Preparing"];
    let mut task = LongTask::start(7, "Importing clip.mp4", &phases).unwrap();
    // The container claims a duration; progress stays phase-based regardless.
    assert_eq!(task.percent(), None);
    assert_eq!(
        task.label(),
        "Importing clip.mp4: Step 1 of 4: Reading file"
    );
    task.enter_phase(1).unwrap();
    assert!(!task.label().contains('%'), "{}", task.label());
    assert_eq!(task.enter_phase(0), Err(ProgressError::UnknownPhase));
    assert_eq!(task.enter_phase(9), Err(ProgressError::UnknownPhase));

    // Only counts the application measured locally produce a percentage.
    task.enter_phase(2).unwrap();
    assert_eq!(
        task.measure(5, 0, CountSource::LocalItems),
        Err(ProgressError::InvalidCount)
    );
    assert_eq!(
        task.measure(6, 5, CountSource::LocalItems),
        Err(ProgressError::InvalidCount)
    );
    task.measure(3, 12, CountSource::LocalItems).unwrap();
    assert_eq!(task.percent(), Some(25));
    task.enter_phase(3).unwrap();
    assert_eq!(
        task.percent(),
        None,
        "a new phase resets the measured count"
    );

    // Cancel is offered while running, emits once, and late reports are ignored.
    assert!(task.can_cancel());
    assert_eq!(task.cancel(), Some(ProgressCommand::Cancel { task: 7 }));
    assert_eq!(task.cancel(), None);
    assert_eq!(task.enter_phase(3), Err(ProgressError::NotRunning));
    task.finish();
    assert_eq!(task.state(), &TaskState::Cancelling);
    task.cancelled();
    assert_eq!(task.state(), &TaskState::Cancelled);
    assert!(task.label().contains("Nothing was changed"));

    assert!(LongTask::start(1, "x", &[]).is_err());
    assert!(LongTask::start(1, "x", &["p"; 17]).is_err());
}
