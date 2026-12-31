use std::collections::BTreeMap;
use std::path::PathBuf;

use ascii_runtime::diagnostics::*;
use ascii_runtime::power::PauseReason;
use ascii_runtime::recovery::*;

fn snapshot() -> DiagnosticSnapshot {
    let mut limits = BTreeMap::new();
    limits.insert("max_texture_dimension_2d".to_owned(), 16384);
    let mut counters = BTreeMap::new();
    counters.insert("frames-late".to_owned(), 7);
    DiagnosticSnapshot {
        versions: VersionInfo {
            app: "0.1.0".into(),
            format: "1.0".into(),
            ipc: 4,
        },
        host: HostInfo {
            adapter: "windows-workerw".into(),
            support_tier: "experimental".into(),
            os: "windows".into(),
        },
        gpu: Some(GpuInfo {
            backend: "dx12".into(),
            device_name: "Contoso GPU 9000".into(),
            driver: "driver C:\\Users\\alice\\drivers\\x.sys 1.2".into(),
            limits,
        }),
        displays: vec![DisplayInfo {
            name: "DELL U2723QE".into(),
            width_px: 3840,
            height_px: 2160,
            scale_percent: 150,
            rotation_degrees: 0,
        }],
        capabilities: vec![CapabilityState {
            name: "tray".into(),
            state: "unavailable".into(),
        }],
        pause_reasons: vec![PauseReason::Fullscreen, PauseReason::Battery],
        codecs: vec![CodecEntry {
            name: "h264".into(),
            decode: true,
            encode: false,
        }],
        workers: vec![WorkerHealth {
            name: "decoder".into(),
            state: "healthy".into(),
            restarts: 1,
        }],
        counters,
        safe_mode: false,
        sensitive: SensitiveData {
            window_titles: vec!["Secret Bank Statement - Chrome".into()],
            local_paths: vec![PathBuf::from("C:\\Users\\alice\\Videos\\private.mp4")],
            input_history: vec!["typed: hunter2".into()],
            source_pixels: Some(vec![0xAB; 64]),
        },
    }
}

#[test]
fn default_export_contains_no_paths_titles_input_or_pixels() {
    let report = redact(&snapshot(), &RedactionPolicy::default());
    let text = report.preview().text().to_owned();
    for leak in [
        "alice",
        "private.mp4",
        "Secret Bank",
        "Chrome",
        "hunter2",
        "C:\\",
        "Videos",
        "171",
    ] {
        assert!(!text.contains(leak), "leaked {leak}: {text}");
    }
    assert!(text.contains(REDACTED_PATH));
    assert!(text.contains("\"ipc\": 4"));
    assert!(text.contains("max_texture_dimension_2d"));
    assert!(text.contains("battery"));
}

#[test]
fn display_and_driver_redaction_is_optional_and_additive() {
    let plain = redact(&snapshot(), &RedactionPolicy::default());
    assert_eq!(plain.displays[0].name, "DELL U2723QE");
    let strict = redact(
        &snapshot(),
        &RedactionPolicy {
            redact_display_names: true,
            redact_driver_details: true,
        },
    );
    assert_eq!(strict.displays[0].name, "display-0");
    let gpu = strict.gpu.as_ref().unwrap();
    assert_eq!(gpu.device_name, REDACTED);
    assert_eq!(gpu.driver, REDACTED);
    assert!(strict.redactions.contains(&"driver-details".to_owned()));
    assert!(!strict.to_json().contains("DELL"));
}

#[test]
fn report_is_bounded_and_sanitized() {
    let mut snap = snapshot();
    snap.counters = (0..500).map(|i| (format!("c{i}"), i)).collect();
    snap.workers = (0..500)
        .map(|i| WorkerHealth {
            name: format!("w\u{1b}[31m{i}"),
            state: "x".repeat(1000),
            restarts: 0,
        })
        .collect();
    let report = redact(&snap, &RedactionPolicy::default());
    assert_eq!(report.counters.len(), MAX_REPORT_ENTRIES);
    assert_eq!(report.workers.len(), MAX_REPORT_ENTRIES);
    assert!(report.workers[0].state.len() <= 96);
    assert!(!report.workers[0].name.contains('\u{1b}'));
}

#[test]
fn export_requires_preview_confirmation_and_is_local_bytes() {
    let report = redact(&snapshot(), &RedactionPolicy::default());
    let preview = report.preview();
    let shown = preview.text().to_owned();
    let export = preview.confirm();
    assert_eq!(export.bytes(), shown.as_bytes());
}

#[test]
fn events_are_stable_rate_limited_and_rotate_within_budget() {
    let mut log = EventLog::new(LogPolicy {
        max_bytes: 400,
        max_per_id_per_window: 2,
        window_ms: 1000,
    });
    let event = LogEvent {
        id: EventId::HostCrash,
        category: ErrorCategory::Host,
        duration_ms: Some(12),
        revision: 3,
        generation: 9,
    };
    assert!(log.record(0, event));
    assert!(log.record(1, event));
    assert!(!log.record(2, event));
    assert!(log.record(1500, event));
    assert!(log.lines().last().unwrap().contains("suppressed=1"));
    assert!(log.lines()[0].contains("id=host.crash cat=host rev=3 gen=9 dur_ms=12"));
    for i in 0..200 {
        log.record(10_000 + i * 2000, event);
    }
    assert!(log.retained_bytes() <= 400);
}

#[test]
fn verbose_native_paths_need_session_opt_in_and_stay_redacted_in_export() {
    let path = PathBuf::from("C:\\Users\\alice\\secret.mp4");
    let mut log = EventLog::new(LogPolicy::default());
    assert!(!log.record_native_path(0, EventId::ImportRejected, &path));
    log.enable_verbose(VerboseSession::start(0, 1000));
    assert!(log.record_native_path(10, EventId::ImportRejected, &path));
    assert!(log.lines()[0].contains("alice"));
    assert!(log.export_lines().iter().all(|l| !l.contains("alice")));
    assert!(!log.record_native_path(5000, EventId::ImportRejected, &path));
}

#[test]
fn every_symptom_has_a_diagnosis_that_never_bypasses_checks() {
    let report = redact(&snapshot(), &RedactionPolicy::default());
    for symptom in Symptom::ALL {
        let d = diagnose(symptom, &report);
        assert!(!d.bypasses_checks);
        assert!(!d.check_first.is_empty() && !d.safe_action.is_empty());
        assert_eq!(Symptom::from_id(&d.symptom), Some(symptom));
    }
    let pause = diagnose(Symptom::UnexpectedPause, &report);
    assert!(pause.evidence.iter().any(|e| e.contains("fullscreen")));
    assert!(pause.evidence.iter().any(|e| e.contains("battery")));
    let tray = diagnose(Symptom::TrayMissing, &report);
    assert!(tray.evidence[0].contains("unavailable"));
    assert!(tray.safe_action.contains("CLI stop/quit"));
}

#[test]
fn repeated_crashes_suppress_autoload_until_repair() {
    let policy = CrashPolicy::default();
    let mut history = CrashHistory::default();
    history.record_crash(0, policy);
    history.record_crash(1000, policy);
    assert_eq!(decide_startup(false, &history).safe_mode, None);
    history.record_crash(2000, policy);
    let decision = decide_startup(false, &history);
    assert_eq!(decision.safe_mode, Some(SafeModeReason::CrashLoop));
    assert!(decision.autoload_suppressed);
    // Survives persistence and a long quiet period.
    let restored = CrashHistory::from_persisted(history.crashes_ms().to_vec(), true);
    assert!(decide_startup(false, &restored).autoload_suppressed);
    history.repair();
    assert_eq!(decide_startup(false, &history).safe_mode, None);
}

#[test]
fn old_crashes_outside_the_window_do_not_open_suppression() {
    let policy = CrashPolicy {
        max_crashes: 3,
        window_ms: 1000,
    };
    let mut history = CrashHistory::default();
    for at in [0, 5000, 10_000] {
        history.record_crash(at, policy);
    }
    assert!(!history.autoload_suppressed());
}

#[test]
fn safe_mode_flag_disables_wallpaper_observers_catalog() {
    let decision = decide_startup(true, &CrashHistory::default());
    assert_eq!(decision.safe_mode, Some(SafeModeReason::CliFlag));
    let plan = decision.plan;
    assert!(!plan.load_last_wallpaper && !plan.observer_feeds && !plan.online_catalog);
    assert!(plan.basic_ui);
}

#[test]
fn recovery_recreates_only_the_failed_component_then_stops_at_the_breaker() {
    let mut controller = RecoveryController::new(RecoveryPolicy::default());
    let mut last = 0;
    for expected in [250, 500, 1000] {
        match controller.on_failure(Component::Decoder, 100) {
            RecoveryDecision::Retry { steps, retry_at_ms } => {
                assert_eq!(retry_at_ms - 100, expected);
                last = retry_at_ms;
                assert_eq!(steps[0], RecoveryStep::PauseAssignment);
                assert_eq!(steps[1], RecoveryStep::RevealSafeBackground);
                assert_eq!(steps[2], RecoveryStep::CancelObsoleteWork);
                assert_eq!(steps[3], RecoveryStep::InvalidateGeneration);
                assert_eq!(steps[4], RecoveryStep::Recreate(Component::Decoder));
                assert_eq!(steps.len(), 5);
            }
            other => panic!("{other:?}"),
        }
    }
    assert!(last > 0);
    assert!(matches!(
        controller.on_failure(Component::Decoder, 100),
        RecoveryDecision::Stopped { .. }
    ));
    assert!(controller.breaker_open(Component::Decoder));
    // Another component is unaffected.
    assert!(matches!(
        controller.on_failure(Component::Renderer, 100),
        RecoveryDecision::Retry { .. }
    ));
    controller.repair(Component::Decoder);
    assert!(!controller.breaker_open(Component::Decoder));
}

#[test]
fn cache_clear_preserves_originals_and_stop_works_without_tray() {
    let items = [
        ("movie.mp4", StoredKind::Original),
        ("thumb-1", StoredKind::Cache),
        ("pkg.aw", StoredKind::Original),
        ("frames-9", StoredKind::Cache),
    ];
    assert_eq!(plan_cache_clear(&items), vec!["thumb-1", "frames-9"]);
    let controls = available_controls(false);
    assert!(!controls.contains(&Control::TrayMenu));
    assert!(controls.contains(&Control::CliStop) && controls.contains(&Control::CliQuit));
    assert!(controls.contains(&Control::RelaunchSettings));
}

// ---------------------------------------------------------------------------------------------
// QA-001 live host integration: persisted crash history, executed recovery, rotating logs.
// ---------------------------------------------------------------------------------------------

fn scratch(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "asciiwall-qa001-{label}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn crash_history_persists_and_rejects_untrusted_records() {
    let dir = scratch("history");
    let store = CrashHistoryStore::in_dir(&dir);
    assert_eq!(
        store.load().unwrap(),
        CrashHistory::default(),
        "missing is empty"
    );
    let mut history = CrashHistory::default();
    history.record_crash(1_000, CrashPolicy::default());
    history.begin_run(2_000);
    store.save(&history).unwrap();
    let loaded = store.load().unwrap();
    assert_eq!(loaded, history);
    assert_eq!(loaded.running_since_ms(), Some(2_000));
    assert_eq!(loaded.crashes_ms(), &[1_000]);

    for bad in [
        "",
        "asciiwall-crash-history v2\nsuppressed=0\nrunning=-\ncrashes=\n",
        "asciiwall-crash-history v1\nsuppressed=2\nrunning=-\ncrashes=\n",
        "asciiwall-crash-history v1\nsuppressed=0\nsuppressed=1\nrunning=-\ncrashes=\n",
        "asciiwall-crash-history v1\nsuppressed=0\nrunning=x\ncrashes=\n",
        "asciiwall-crash-history v1\nsuppressed=0\nrunning=-\ncrashes=1,,2\n",
        "asciiwall-crash-history v1\nsuppressed=0\nrunning=-\ncrashes=\nextra=1\n",
    ] {
        assert!(CrashHistory::parse_record(bad).is_err(), "{bad:?}");
    }
    let many: Vec<String> = (0..17).map(|n| n.to_string()).collect();
    let too_many = format!(
        "asciiwall-crash-history v1\nsuppressed=0\nrunning=-\ncrashes={}\n",
        many.join(",")
    );
    assert!(CrashHistory::parse_record(&too_many).is_err());
    std::fs::write(store.path(), "x".repeat(MAX_CRASH_RECORD_BYTES + 1)).unwrap();
    assert_eq!(store.load(), Err(CrashRecordError::TooLarge));
    // An unreadable record fails safe: autoload stays suppressed until repair.
    let decision = decide_startup(false, &CrashHistory::unreadable());
    assert_eq!(decision.safe_mode, Some(SafeModeReason::CrashLoop));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn unclean_exits_across_launches_suppress_autoload_until_repair() {
    let dir = scratch("unclean");
    let store = CrashHistoryStore::in_dir(&dir);
    let policy = CrashPolicy::default();
    // Three launches whose process died while running (the marker was never cleared).
    for launch in 0..3_u64 {
        let mut history = store.load().unwrap();
        let now = 10_000 + launch * 1_000;
        let crashed = history.recover_unclean_exit(now, policy);
        assert_eq!(crashed, launch > 0, "launch {launch}");
        assert!(decide_startup(false, &history).safe_mode.is_none());
        history.begin_run(now);
        store.save(&history).unwrap();
    }
    let mut history = store.load().unwrap();
    assert!(history.recover_unclean_exit(20_000, policy));
    store.save(&history).unwrap();
    let history = store.load().unwrap();
    assert!(history.autoload_suppressed());
    let decision = decide_startup(false, &history);
    assert_eq!(decision.safe_mode, Some(SafeModeReason::CrashLoop));
    assert_eq!(decision.plan, SafeModePlan::SAFE);
    assert!(!decision.plan.load_last_wallpaper && !decision.plan.observer_feeds);
    // A clean run does not count; repair re-enables autoload.
    let mut history = history;
    history.repair();
    history.begin_run(30_000);
    history.end_run();
    store.save(&history).unwrap();
    let mut reloaded = store.load().unwrap();
    assert!(!reloaded.recover_unclean_exit(31_000, policy));
    assert!(decide_startup(false, &reloaded).safe_mode.is_none());
    std::fs::remove_dir_all(dir).unwrap();
}

#[derive(Default)]
struct RecordingTarget {
    steps: Vec<RecoveryStep>,
    fail_recreate: bool,
}

impl RecoveryTarget for RecordingTarget {
    type Error = ();

    fn execute(&mut self, step: RecoveryStep) -> Result<(), ()> {
        self.steps.push(step);
        if self.fail_recreate && matches!(step, RecoveryStep::Recreate(_)) {
            return Err(());
        }
        Ok(())
    }
}

#[test]
fn recovery_runner_contains_now_and_recreates_only_the_failed_component_later() {
    let mut runner = RecoveryRunner::new(RecoveryPolicy::default());
    let mut target = RecordingTarget::default();
    let progress = runner
        .fail(Component::Renderer, 1_000, &mut target)
        .unwrap();
    assert_eq!(
        progress,
        RecoveryProgress::Scheduled {
            component: Component::Renderer,
            retry_at_ms: 1_250
        }
    );
    assert_eq!(
        target.steps,
        vec![
            RecoveryStep::PauseAssignment,
            RecoveryStep::RevealSafeBackground,
            RecoveryStep::CancelObsoleteWork,
            RecoveryStep::InvalidateGeneration,
        ]
    );
    // A duplicate failure report while scheduled adds no attempt and runs nothing.
    runner
        .fail(Component::Renderer, 1_100, &mut target)
        .unwrap();
    assert_eq!(target.steps.len(), 4);
    assert!(
        runner.poll(1_200, &mut target).unwrap().is_empty(),
        "backoff"
    );
    assert_eq!(
        runner.poll(1_250, &mut target).unwrap(),
        vec![RecoveryProgress::Recreated(Component::Renderer)]
    );
    assert_eq!(
        target.steps.last(),
        Some(&RecoveryStep::Recreate(Component::Renderer))
    );
    assert!(
        !target
            .steps
            .iter()
            .any(|step| matches!(step, RecoveryStep::Recreate(c) if *c != Component::Renderer))
    );
    runner.healthy(Component::Renderer);
}

#[test]
fn failed_recreations_open_the_breaker_with_an_explanation() {
    let mut runner = RecoveryRunner::new(RecoveryPolicy::default());
    let mut target = RecordingTarget {
        fail_recreate: true,
        ..RecordingTarget::default()
    };
    let mut now = 0;
    runner.fail(Component::Host, now, &mut target).unwrap();
    let mut stopped = None;
    for _ in 0..10 {
        now += 10_000;
        for progress in runner.poll(now, &mut target).unwrap() {
            if let RecoveryProgress::Stopped { explanation, .. } = progress {
                stopped = Some(explanation);
            }
        }
        if stopped.is_some() {
            break;
        }
    }
    let explanation = stopped.expect("breaker opened");
    assert!(
        explanation.contains("automatic recovery stopped"),
        "{explanation}"
    );
    assert_eq!(runner.stopped(Component::Host), Some(explanation.as_str()));
    let recreations = target
        .steps
        .iter()
        .filter(|step| matches!(step, RecoveryStep::Recreate(_)))
        .count();
    assert_eq!(recreations, 3, "bounded attempts");
    // Another component still recovers independently.
    assert!(matches!(
        runner.fail(Component::Observer, now, &mut target).unwrap(),
        RecoveryProgress::Scheduled { .. }
    ));
    runner.repair(Component::Host);
    assert!(runner.stopped(Component::Host).is_none());
}

#[test]
fn the_event_log_persists_to_bounded_rotating_files() {
    let dir = scratch("events");
    let file = RotatingLogFile::new(&dir, 600, 2);
    let mut log = EventLog::new(LogPolicy {
        max_bytes: 64 * 1024,
        max_per_id_per_window: 1_000,
        window_ms: 10_000,
    });
    log.enable_verbose(VerboseSession::start(0, 1_000_000));
    for n in 0..60_u64 {
        log.record(
            n,
            LogEvent {
                id: EventId::HostStarted,
                category: ErrorCategory::None,
                duration_ms: Some(n),
                revision: n,
                generation: 1,
            },
        );
    }
    assert!(log.record_native_path(
        61,
        EventId::ImportRejected,
        std::path::Path::new(r"C:\Users\alice\secret.png")
    ));
    let lines = log.take_unflushed();
    assert_eq!(lines.len(), 61);
    assert!(log.take_unflushed().is_empty(), "only new lines are taken");
    file.append(&lines).unwrap();
    let mut files = 0;
    for entry in std::fs::read_dir(&dir).unwrap() {
        let entry = entry.unwrap();
        files += 1;
        assert!(entry.metadata().unwrap().len() <= 600, "{entry:?}");
    }
    assert!(
        files <= 3,
        "at most the live file and two rotations: {files}"
    );
    let recent = file.read_recent(5).unwrap();
    assert_eq!(recent.len(), 5);
    assert!(recent.last().unwrap().contains(REDACTED_PATH));
    assert!(!recent.iter().any(|line| line.contains("alice")));
    assert!(recent[3].contains("id=host.started rev=59") || recent[3].contains("rev=59"));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn rotating_log_clips_before_a_partial_unicode_character_and_stays_within_budget() {
    let dir = scratch("events-unicode");
    let file = RotatingLogFile::new(&dir, 512, 1);
    let prefix = "x".repeat(510);
    file.append(&[format!("{prefix}é afterward")]).unwrap();
    let raw = std::fs::read(dir.join("events.log")).unwrap();
    assert_eq!(raw.len(), 511);
    assert_eq!(file.read_recent(1).unwrap(), [prefix]);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn oversized_diagnostic_files_do_not_hide_valid_rotations() {
    let dir = scratch("events-oversize");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("events.log"), b"x".repeat(513)).unwrap();
    std::fs::write(dir.join("events.1.log"), b"first event\nsecond event\n").unwrap();
    let file = RotatingLogFile::new(&dir, 512, 1);
    assert!(file.read_recent(0).unwrap().is_empty());
    assert_eq!(file.read_recent(1).unwrap(), ["second event"]);
    assert_eq!(
        file.read_recent(2).unwrap(),
        ["first event", "second event"]
    );
    std::fs::remove_dir_all(dir).unwrap();
}
