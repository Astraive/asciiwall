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
