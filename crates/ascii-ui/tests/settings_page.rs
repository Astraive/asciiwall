//! CFG-010 to CFG-016: registry-driven typed Settings page controls.
//!
//! Every test drives the real `ascii-config` standard registry and the real `SettingsController`
//! (the sole persisted writer) in a unique temporary directory. Lines starting with
//! `CFG-0xx receipt` are the observed resolver/UI receipts for the issues' domain cases; run with
//! `cargo test -p ascii-ui --test settings_page -- --nocapture` to print them.

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use ascii_config::{
    ConfigError, ConstraintReason, ControlKind, ExportJobSnapshot, ExportLimits, Registry,
    ResetTarget, SettingKey, SettingValue, SettingsController, standard_registry,
};
use ascii_ui::capability::{
    CapabilityConfidence, CapabilityFact, CapabilityScope, CapabilityState, HostCapabilities,
};
use ascii_ui::controls::SliderKey;
use ascii_ui::editor::{ConflictChoice, SeparateAction};
use ascii_ui::settings::{ControlState, SettingsGroup, ValueSource};
use ascii_ui::settings_page::{
    CommitError, FieldError, PageContext, PageStatus, PendingChange, Persistence, SettingsFamily,
    SettingsField, SettingsPage, label_for,
};

const CFG_010: [&str; 6] = [
    "display.assignment-mode",
    "display.on-disconnect",
    "display.missing-source",
    "display.output-scale",
    "display.manual-scale",
    "display.safe-margin-px",
];
const CFG_011: [&str; 25] = [
    "performance.profile",
    "performance.auto-quality",
    "performance.max-cells",
    "performance.max-live-decoders",
    "performance.frame-queue-depth",
    "performance.cpu-workers",
    "performance.cpu-fallback",
    "performance.gpu-preference",
    "performance.memory-budget-mib",
    "performance.max-catchup-steps",
    "power.on-battery",
    "power.battery-fps",
    "power.low-battery-percent",
    "power.low-battery-hysteresis",
    "power.pause-on-lock",
    "power.pause-on-display-sleep",
    "power.resume-policy",
    "visibility.pause-fullscreen",
    "visibility.pause-covered",
    "visibility.covered-threshold",
    "visibility.resume-threshold",
    "visibility.pause-delay-ms",
    "visibility.resume-delay-ms",
    "visibility.unknown-policy",
    "visibility.global-app-rule",
];
const CFG_012: [&str; 13] = [
    "accessibility.reduced-motion",
    "accessibility.disable-flashes",
    "accessibility.ui-scale",
    "accessibility.high-contrast",
    "accessibility.preview-motion",
    "ui.theme",
    "ui.language",
    "ui.advanced-settings",
    "ui.close-behavior",
    "ui.preview-fps",
    "ui.preview-auto-update",
    "ui.preview-debounce-ms",
    "ui.confirm-multi-output-apply",
];
const CFG_013: [&str; 13] = [
    "storage.copy-imported-media",
    "storage.cache-budget-mib",
    "storage.cache-max-age-days",
    "storage.keep-import-original",
    "storage.watch-local-sources",
    "storage.watch-debounce-ms",
    "storage.log-retention-days",
    "storage.log-budget-mib",
    "library.online-catalog",
    "library.show-incompatible",
    "library.download-confirmation",
    "library.retain-previous-version",
    "library.apply-after-import",
];
const CFG_014: [&str; 10] = [
    "startup.autostart",
    "startup.restore-last",
    "startup.delay-ms",
    "startup.open-settings",
    "recovery.max-retries",
    "recovery.window-seconds",
    "recovery.static-fallback",
    "diagnostics.overlay",
    "diagnostics.log-level",
    "diagnostics.record-metrics",
];
const CFG_015: [&str; 7] = [
    "export.columns",
    "export.width-px",
    "export.height-px",
    "export.fps",
    "export.include-original",
    "export.overwrite",
    "export.deterministic",
];
const CFG_016: [&str; 8] = [
    "audio.playback-enabled",
    "audio.volume",
    "audio.analysis-source",
    "audio.smoothing-ms",
    "signals.cpu.enabled",
    "signals.cpu.interval-ms",
    "playlist.shuffle",
    "playlist.entry-seconds",
];

fn owned_keys(family: SettingsFamily) -> &'static [&'static str] {
    match family {
        SettingsFamily::Display => &CFG_010,
        SettingsFamily::PerformancePowerVisibility => &CFG_011,
        SettingsFamily::AccessibilityInterface => &CFG_012,
        SettingsFamily::StorageLibrary => &CFG_013,
        SettingsFamily::StartupRecoveryDiagnostics => &CFG_014,
        SettingsFamily::Export => &CFG_015,
        SettingsFamily::Later => &CFG_016,
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    path: PathBuf,
    registry: Arc<Registry>,
    controller: SettingsController,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("temporary directory");
        let path = dir.path().join("settings.toml");
        let registry = Arc::new(standard_registry().expect("standard registry"));
        let controller =
            SettingsController::open(&path, registry.clone()).expect("open settings controller");
        Self {
            _dir: dir,
            path,
            registry,
            controller,
        }
    }

    fn page(&self, capabilities: HostCapabilities) -> SettingsPage {
        SettingsPage::new(
            self.registry.clone(),
            self.controller.snapshot().expect("snapshot"),
            capabilities,
        )
    }

    fn revision(&self) -> u64 {
        self.controller.snapshot().expect("snapshot").revision()
    }
}

fn fact(feature: &str, state: CapabilityState) -> CapabilityFact {
    CapabilityFact::new(
        feature,
        state,
        CapabilityConfidence::High,
        CapabilityScope::Session,
    )
    .expect("valid feature")
}

fn all_capabilities() -> HostCapabilities {
    let mut capabilities = HostCapabilities::default();
    for feature in [
        "battery-state",
        "lock-state",
        "window-state",
        "window-rectangles",
    ] {
        capabilities
            .insert(fact(feature, CapabilityState::Available))
            .expect("bounded facts");
    }
    capabilities
}

fn key(name: &str) -> SettingKey {
    SettingKey::new(name).expect("valid key")
}

fn text(value: &str) -> SettingValue {
    SettingValue::text(value)
}

fn field(page: &SettingsPage, name: &str) -> SettingsField {
    page.field(name)
        .unwrap_or_else(|| panic!("{name} has a field"))
}

fn receipt(ticket: &str, case: &str, observed: &str) {
    println!("{ticket} receipt case=\"{case}\" observed=\"{observed}\"");
}

#[test]
fn every_owned_key_has_a_typed_control_with_default_bounds_unit_and_provenance() {
    let fixture = Fixture::new();
    let page = fixture.page(all_capabilities());
    let mut total = 0;
    for family in SettingsFamily::ALL {
        let fields = page.fields_in(family);
        let keys: Vec<&str> = fields.iter().map(|field| field.key.as_str()).collect();
        let mut expected: Vec<&str> = owned_keys(family).to_vec();
        let mut sorted = keys.clone();
        sorted.sort_unstable();
        expected.sort_unstable();
        assert_eq!(
            sorted,
            expected,
            "{} owns exactly its keys",
            family.ticket()
        );
        for field in &fields {
            let name = field.key.as_str();
            let descriptor = fixture.registry.get_str(name).expect("registered");
            total += 1;
            // Label: human text, never the machine key.
            assert!(
                !field.label.is_empty() && !field.label.contains('.'),
                "{name}"
            );
            // Default and reset.
            assert_eq!(&field.default, descriptor.default(), "{name}");
            assert!(field.is_default(), "{name} starts at its default");
            assert!(field.default_text().starts_with("Default: "), "{name}");
            assert_eq!(field.reset, ResetTarget::NothingToReset, "{name}");
            assert!(!field.reset_text().is_empty(), "{name}");
            // Bounds and units for every numeric control.
            match &field.kind {
                ControlKind::Integer { min, max } => {
                    #[allow(clippy::cast_precision_loss)]
                    let bounds = (*min as f64, *max as f64);
                    assert_eq!(field.bounds(), Some(bounds), "{name}");
                    assert!(field.unit.is_some(), "{name} has a unit");
                    assert!(field.bounds_text().contains(&max.to_string()), "{name}");
                }
                ControlKind::Number { min, max } => {
                    assert_eq!(field.bounds(), Some((*min, *max)), "{name}");
                    assert!(field.unit.is_some(), "{name} has a unit");
                }
                ControlKind::Choice { options } => {
                    assert!(!options.is_empty(), "{name}");
                    assert!(field.bounds_text().starts_with("Options: "), "{name}");
                }
                ControlKind::Toggle => assert_eq!(field.bounds_text(), "On or off"),
                ControlKind::Text { max_chars } => {
                    assert!(field.bounds_text().contains(&max_chars.to_string()));
                }
            }
            // Requested/effective provenance.
            assert_eq!(field.source, ValueSource::Default, "{name}");
            assert!(field.provenance_text().starts_with("Requested "), "{name}");
            assert!(
                field.provenance_text().contains("built-in default"),
                "{name}"
            );
            // Scope: P-only export eligibility, S never persisted.
            assert_eq!(field.persistence, Persistence::of(descriptor.scope()));
            assert!(!field.persistence.package_exportable(), "{name} is not P");
            let expected_persistence = match family {
                SettingsFamily::Display => Persistence::LocalOutput,
                _ if name.starts_with("diagnostics.") => Persistence::SessionOnly,
                _ => Persistence::LocalApplication,
            };
            assert_eq!(field.persistence, expected_persistence, "{name}");
            let lines = field.explain();
            assert!(lines.iter().any(|line| line == field.persistence.label()));
        }
        // Labels are unique inside a family so accessible names are unambiguous.
        let labels: BTreeSet<&str> = fields.iter().map(|field| field.label.as_str()).collect();
        assert_eq!(labels.len(), fields.len(), "{}", family.ticket());
    }
    assert_eq!(total, 82);
    receipt(
        "CFG-010..016",
        "typed controls for every owned key",
        &format!("{total} fields with default, reset, bounds/options, unit and provenance"),
    );
}

#[test]
fn settings_inventory_includes_each_composed_descriptor_once() {
    let fixture = Fixture::new();
    let page = fixture.page(all_capabilities());
    let fields = page.fields();
    assert_eq!(
        fields.iter().map(|field| &field.key).collect::<Vec<_>>(),
        fixture
            .registry
            .descriptors()
            .map(|descriptor| descriptor.key())
            .collect::<Vec<_>>()
    );
    assert_eq!(
        fields
            .iter()
            .find(|field| field.key.as_str() == "privacy.pointer-observation")
            .map(|field| (field.group, field.family)),
        Some((SettingsGroup::Permissions, None))
    );
}

#[test]
fn settings_search_matches_key_words_and_section_names() {
    let page = Fixture::new().page(all_capabilities());
    let fields = page.search("Permissions POINTER observation");
    assert_eq!(fields.len(), 1);
    assert_eq!(fields[0].key.as_str(), "privacy.pointer-observation");
    assert_eq!(fields[0].access_nodes(1)[0].name, fields[0].label);
    assert!(page.search("permissions resume").is_empty());
    assert!(page.search(" \t").is_empty());
}

#[test]
fn accessibility_metadata_is_complete_for_every_key_in_every_capability_state() {
    let fixture = Fixture::new();
    let mut denied = HostCapabilities::default();
    for feature in [
        "battery-state",
        "lock-state",
        "window-state",
        "window-rectangles",
    ] {
        denied
            .insert(fact(feature, CapabilityState::Denied))
            .expect("bounded");
    }
    for (label, capabilities) in [
        ("available", all_capabilities()),
        ("unknown", HostCapabilities::default()),
        ("denied", denied),
    ] {
        let page = fixture.page(capabilities);
        let fields = page.fields();
        let mut order = 1_u32;
        let mut model = ascii_ui::accessibility::model::UiAccessibilityModel::default();
        for field in &fields {
            let nodes = field.access_nodes(order);
            order += u32::try_from(nodes.len()).unwrap();
            model.nodes.extend(nodes);
        }
        let issues = model.validate();
        assert!(issues.is_empty(), "{label}: {issues:?}");
        for field in fields {
            let name = field.key.as_str();
            let node = model
                .nodes
                .iter()
                .find(|node| node.id == name)
                .unwrap_or_else(|| panic!("{name} node"));
            assert!(node.name.starts_with(&field.label), "{name}");
            assert!(node.role.is_some(), "{name}");
            assert!(
                node.value.as_deref().is_some_and(|value| !value.is_empty()),
                "{name}"
            );
            assert_eq!(node.bounds, field.bounds(), "{name}");
            if field.bounds().is_some() {
                assert!(
                    model
                        .nodes
                        .iter()
                        .any(|node| node.id == format!("{name}.entry")),
                    "{name} offers typed numeric entry"
                );
            }
            assert!(
                model
                    .nodes
                    .iter()
                    .any(|node| node.id == format!("{name}.reset")),
                "{name} has a reset button"
            );
            if !field.editable() {
                assert!(node.disabled && node.disabled_help.is_some(), "{name}");
            }
        }
        receipt(
            "CFG-010..016",
            &format!("accessibility tree with capabilities {label}"),
            &format!("{} nodes, 0 issues", model.nodes.len()),
        );
    }
}

#[test]
fn committed_values_show_application_provenance_and_reset_to_default() {
    let fixture = Fixture::new();
    let mut page = fixture.page(all_capabilities());
    page.set("storage.cache-budget-mib", SettingValue::Integer(4096))
        .unwrap();
    page.set("display.safe-margin-px", SettingValue::Integer(24))
        .unwrap();
    let pending = field(&page, "storage.cache-budget-mib");
    assert_eq!(
        pending.pending,
        Some(PendingChange::Set(SettingValue::Integer(4096)))
    );
    assert!(pending.marker_text().contains("pending"));
    assert_eq!(page.status(), PageStatus::Dirty { edits: 2 });

    let before = fixture.revision();
    let receipt_ = page.commit(&fixture.controller).expect("commit");
    assert_eq!(receipt_.revision, before + 1, "one batch, one revision");
    assert_eq!(receipt_.persisted.len(), 2);
    assert_eq!(page.status(), PageStatus::Clean);

    let cache = field(&page, "storage.cache-budget-mib");
    assert_eq!(cache.source, ValueSource::Application);
    assert_eq!(cache.saved, SettingValue::Integer(4096));
    assert_eq!(cache.effective, SettingValue::Integer(4096));
    assert_eq!(cache.reset, ResetTarget::Default);
    assert!(cache.can_reset());
    assert!(
        cache
            .provenance_text()
            .contains("your application settings")
    );
    assert!(cache.reset_text().contains("2048 MiB"));
    let margin = field(&page, "display.safe-margin-px");
    assert_eq!(margin.source, ValueSource::Assignment);
    assert_eq!(margin.value_text(&margin.effective), "24 px");

    page.reset("storage.cache-budget-mib").unwrap();
    assert_eq!(
        field(&page, "storage.cache-budget-mib").pending,
        Some(PendingChange::Reset)
    );
    page.commit(&fixture.controller).expect("reset commit");
    let cache = field(&page, "storage.cache-budget-mib");
    assert_eq!(cache.source, ValueSource::Default);
    assert_eq!(cache.effective, SettingValue::Integer(2048));
    assert!(
        !fixture
            .controller
            .snapshot()
            .unwrap()
            .overrides()
            .contains_key(&key("storage.cache-budget-mib"))
    );

    // Reset of a pending-only change just drops it.
    page.set("storage.log-budget-mib", SettingValue::Integer(50))
        .unwrap();
    page.reset("storage.log-budget-mib").unwrap();
    assert!(!page.is_dirty());
    // Setting the saved value again is not a change.
    page.set("display.safe-margin-px", SettingValue::Integer(24))
        .unwrap();
    assert!(!page.is_dirty());
}

#[test]
fn typed_entry_keyboard_and_bounds_are_enforced_for_every_kind() {
    let fixture = Fixture::new();
    let mut page = fixture.page(all_capabilities());
    // Integer: endpoints accepted, just outside rejected, non-numbers rejected.
    page.enter_text("display.safe-margin-px", "0").unwrap();
    page.enter_text("display.safe-margin-px", "256").unwrap();
    for bad in ["-1", "257", "1.5", "NaN", "inf", ""] {
        assert!(
            matches!(
                page.enter_text("display.safe-margin-px", bad),
                Err(FieldError::Entry(_))
            ),
            "{bad}"
        );
    }
    // Number: endpoints and non-finite.
    page.enter_text("display.manual-scale", "0.5").unwrap();
    page.enter_text("display.manual-scale", "4").unwrap();
    for bad in ["0.49", "4.01", "NaN", "Infinity"] {
        assert!(
            page.enter_text("display.manual-scale", bad).is_err(),
            "{bad}"
        );
    }
    // Choice: only documented options.
    page.enter_text("display.assignment-mode", "span").unwrap();
    assert!(matches!(
        page.enter_text("display.assignment-mode", "mirrored"),
        Err(FieldError::NotAnOption { .. })
    ));
    // Toggle.
    page.enter_text("storage.watch-local-sources", "on")
        .unwrap();
    assert!(
        page.enter_text("storage.watch-local-sources", "maybe")
            .is_err()
    );
    // Text: control characters and length.
    assert_eq!(
        page.enter_text("ui.language", "en-\u{7}US"),
        Err(FieldError::ControlCharacters)
    );
    assert!(matches!(
        page.enter_text("ui.language", &"a".repeat(41)),
        Err(FieldError::TooLong { max_chars: 40 })
    ));
    // Keyboard: Home/End clamp to the exact bounds.
    page.adjust("visibility.pause-delay-ms", SliderKey::End)
        .unwrap();
    assert_eq!(
        field(&page, "visibility.pause-delay-ms").requested,
        SettingValue::Integer(10_000)
    );
    page.adjust("visibility.pause-delay-ms", SliderKey::PageIncrease)
        .unwrap();
    assert_eq!(
        field(&page, "visibility.pause-delay-ms").requested,
        SettingValue::Integer(10_000),
        "clamped"
    );
    page.adjust("visibility.pause-delay-ms", SliderKey::Home)
        .unwrap();
    assert_eq!(
        field(&page, "visibility.pause-delay-ms").requested,
        SettingValue::Integer(0)
    );
    // Wrong value types never reach the draft.
    assert!(matches!(
        page.set("performance.max-cells", text("65536")),
        Err(FieldError::Invalid { .. })
    ));
    assert!(matches!(
        page.set("performance.max-cells", SettingValue::Integer(1023)),
        Err(FieldError::Invalid { .. })
    ));
    assert!(matches!(
        page.set("performance.auto-quality", SettingValue::Integer(0)),
        Err(FieldError::Invalid { .. })
    ));
    assert!(matches!(
        page.set("unknown.key", SettingValue::Integer(0)),
        Err(FieldError::UnknownKey(_))
    ));
}

#[test]
fn cfg_010_display_domain_receipts() {
    let fixture = Fixture::new();
    let mut page = fixture.page(all_capabilities());
    // Manual scale set while auto mode: retained, not applied, and explained.
    page.set("display.manual-scale", SettingValue::Number(1.25))
        .unwrap();
    page.commit(&fixture.controller).unwrap();
    let scale = field(&page, "display.manual-scale");
    assert_eq!(scale.requested, SettingValue::Number(1.25));
    assert_eq!(scale.effective, SettingValue::Number(1.25));
    let inactive = scale.inactive.clone().expect("inactive in auto mode");
    assert!(inactive.contains("Output scale is manual"));
    assert!(scale.marker_text().contains("not in effect"));
    receipt(
        "CFG-010",
        "manual scale set while auto mode",
        &format!("request 1.25 x retained; {inactive}"),
    );
    page.set("display.output-scale", text("manual")).unwrap();
    page.commit(&fixture.controller).unwrap();
    assert!(field(&page, "display.manual-scale").inactive.is_none());
    let mode_notes = field(&page, "display.output-scale").notes;
    assert!(
        mode_notes
            .iter()
            .any(|note| note.contains("1.25 x is in effect"))
    );
    receipt(
        "CFG-010",
        "manual scale after switching to manual",
        "effective manual scale 1.25 x shown on Output scale",
    );

    // Equal-resolution outputs are not implicitly mirrored: the mode stays the explicit request.
    let mode = field(&page, "display.assignment-mode");
    assert_eq!(mode.effective, text("independent"));
    assert!(mode.notes[0].contains("never mirrored or spanned automatically"));
    receipt(
        "CFG-010",
        "equal-resolution outputs not implicitly mirrored",
        "assignment mode stays independent until explicitly chosen",
    );
    // Display keys are per-output local values, never exported.
    assert_eq!(mode.persistence, Persistence::LocalOutput);
    assert!(!mode.persistence.package_exportable());
    let margin = field(&page, "display.safe-margin-px");
    assert!(margin.notes[0].contains("does not guess taskbar"));
    receipt(
        "CFG-010",
        "safe margin on a small surface",
        "explicit diagnostic clipping in px, bounded 0..256; no guessed taskbar",
    );
    let missing = field(&page, "display.missing-source");
    assert!(missing.notes[0].contains("never re-imported repeatedly"));
    let disconnect = field(&page, "display.on-disconnect");
    assert!(disconnect.notes[0].contains("Park keeps"));
}

#[test]
fn cfg_011_cross_field_capability_and_enforced_receipts() {
    let fixture = Fixture::new();
    let mut page = fixture.page(all_capabilities());
    let before = fixture.revision();

    // Resume threshold equal to or exceeding the pause threshold: staged, flagged, never saved.
    page.set("visibility.resume-threshold", SettingValue::Number(0.98))
        .unwrap();
    let issue = page.issue().expect("inverted pair is flagged");
    assert_eq!(issue.key, key("visibility.resume-threshold"));
    assert_eq!(issue.related, Some(key("visibility.covered-threshold")));
    let resume = field(&page, "visibility.resume-threshold");
    assert!(resume.issue.is_some());
    assert!(field(&page, "visibility.covered-threshold").issue.is_some());
    assert!(matches!(
        page.commit(&fixture.controller),
        Err(CommitError::Invalid(_))
    ));
    assert_eq!(fixture.revision(), before, "no partial commit");
    receipt(
        "CFG-011",
        "resume threshold equal to pause threshold",
        &format!("rejected before write: {}", issue.message),
    );
    // Lowering it again clears the issue; the pair commits in one revision.
    page.set("visibility.covered-threshold", SettingValue::Number(0.8))
        .unwrap();
    page.set("visibility.resume-threshold", SettingValue::Number(0.7))
        .unwrap();
    assert!(page.issue().is_none());
    let committed = page.commit(&fixture.controller).unwrap();
    assert_eq!(committed.revision, before + 1);

    // pause-on-lock=false is semantically rejected: enforced, not an opt-out.
    assert_eq!(
        page.set("power.pause-on-lock", SettingValue::Boolean(false)),
        Err(FieldError::EnforcedPolicy(key("power.pause-on-lock")))
    );
    let lock = field(&page, "power.pause-on-lock");
    assert!(matches!(lock.state, ControlState::EnforcedPolicy(_)));
    assert!(!lock.editable());
    receipt(
        "CFG-011",
        "pause-on-lock=false",
        "refused: enforced v1 policy, shown read-only",
    );

    // Frame queue outside 2..3.
    assert!(
        page.enter_text("performance.frame-queue-depth", "4")
            .is_err()
    );
    assert!(
        page.enter_text("performance.frame-queue-depth", "1")
            .is_err()
    );
    receipt(
        "CFG-011",
        "frame queue outside 2..3",
        "typed entry refused with range 2 to 3 frames",
    );

    // Restart-required change is indicated.
    page.set("performance.cpu-workers", SettingValue::Integer(4))
        .unwrap();
    let workers = field(&page, "performance.cpu-workers");
    assert!(
        workers
            .explain()
            .iter()
            .any(|line| line.contains("restarts"))
    );
    let receipt_ = page.commit(&fixture.controller).unwrap();
    assert_eq!(
        receipt_.restart_required,
        vec![key("performance.cpu-workers")]
    );

    // Unknown battery sensor: request kept, effective fallback, exact missing capability.
    page.set("power.on-battery", text("pause")).unwrap();
    page.commit(&fixture.controller).unwrap();
    let mut no_battery = all_capabilities();
    no_battery
        .insert(CapabilityFact::unknown("battery-state"))
        .unwrap();
    page.set_capabilities(no_battery);
    let battery = field(&page, "power.on-battery");
    assert_eq!(battery.requested, text("pause"));
    assert_eq!(battery.effective, text("continue"));
    let applied = battery.override_rule.clone().expect("constrained");
    assert_eq!(applied.reason, ConstraintReason::CapabilityUnavailable);
    assert_eq!(applied.missing_capability.as_deref(), Some("battery-state"));
    assert!(matches!(battery.state, ControlState::CapabilityLimited(_)));
    assert!(battery.editable(), "the request can still be edited");
    assert!(
        battery
            .notes
            .iter()
            .any(|note| note.contains("never zero charge"))
    );
    assert_eq!(
        fixture.controller.snapshot().unwrap().overrides()[&key("power.on-battery")],
        text("pause"),
        "building controls never alters the stored request"
    );
    receipt(
        "CFG-011",
        "unknown battery sensor",
        &battery.provenance_text(),
    );

    // Window geometry denied: coverage controls limited, request kept.
    let mut no_geometry = all_capabilities();
    no_geometry
        .insert(fact("window-rectangles", CapabilityState::Denied))
        .unwrap();
    page.set_capabilities(no_geometry);
    let covered = field(&page, "visibility.pause-covered");
    assert_eq!(covered.requested, SettingValue::Boolean(true));
    assert_eq!(covered.effective, SettingValue::Boolean(false));
    assert!(matches!(covered.state, ControlState::CapabilityLimited(_)));
    receipt(
        "CFG-011",
        "window geometry denied",
        &covered.state_text().unwrap_or_default(),
    );

    // Battery FPS only applies under the reduce policy.
    page.set_capabilities(all_capabilities());
    assert!(field(&page, "power.battery-fps").inactive.is_some());
    page.set("power.on-battery", text("reduce")).unwrap();
    assert!(field(&page, "power.battery-fps").inactive.is_none());
    page.discard();
}

#[test]
fn cfg_012_accessibility_and_interface_receipts() {
    let fixture = Fixture::new();
    let context = PageContext {
        has_tray: false,
        system_locale: "de-DE".to_owned(),
        supported_locales: vec!["en-US".to_owned()],
        default_locale: "en-US".to_owned(),
    };
    let mut page = fixture.page(all_capabilities()).with_context(context);
    // Unsupported system locale visibly falls back; the request is not rewritten.
    let language = field(&page, "ui.language");
    assert_eq!(language.requested, text("system"));
    assert!(
        language.notes[0]
            .contains("Your system language \"de-DE\" is not available; showing en-US")
    );
    receipt("CFG-012", "unsupported locale", &language.notes[0]);
    // A malformed locale tag is refused before staging.
    assert!(matches!(
        page.set("ui.language", text("not a locale!")),
        Err(FieldError::Invalid { .. })
    ));
    page.set("ui.language", text("fr-FR")).unwrap();
    assert!(field(&page, "ui.language").notes[0].contains("\"fr-FR\" is not available"));

    // 200 percent UI scale without density change.
    let columns_before = page.effective().get_str("grid.columns").cloned();
    page.set("accessibility.ui-scale", SettingValue::Number(2.0))
        .unwrap();
    page.commit(&fixture.controller).unwrap();
    assert_eq!(
        page.effective().get_str("grid.columns").cloned(),
        columns_before
    );
    let scale = field(&page, "accessibility.ui-scale");
    assert_eq!(scale.value_text(&scale.effective), "2 x");
    assert!(scale.notes[0].contains("density does not change"));
    receipt(
        "CFG-012",
        "200 percent scale without density change",
        "ui-scale 2 x committed; grid.columns effective unchanged",
    );

    // Background close on a tray-less host explains relaunch recovery.
    let close = field(&page, "ui.close-behavior");
    assert!(close.notes[0].contains("launch AsciiWall again"));
    receipt(
        "CFG-012",
        "background close on tray-less host",
        &close.notes[0],
    );

    // All-output apply not explicitly chosen: the preference never makes a switch an Apply.
    let confirm = field(&page, "ui.confirm-multi-output-apply");
    assert!(confirm.notes[0].contains("Switching displays never applies"));
    assert_eq!(
        ascii_config::multi_output_apply_needs_confirmation(&page.effective(), false, 3),
        Some(false)
    );
    receipt(
        "CFG-012",
        "all-output apply not explicitly chosen",
        "no confirmation and no Apply without an explicit request",
    );

    // Preview edit storm: debounce only matters with auto update; auto-update off explains it.
    page.set("ui.preview-auto-update", SettingValue::Boolean(false))
        .unwrap();
    assert!(field(&page, "ui.preview-debounce-ms").inactive.is_some());
    assert!(
        field(&page, "ui.preview-auto-update").notes[0].contains("only the newest is rendered")
    );
    // Reduced motion: packages cannot set it; the user override is explicit.
    let motion = field(&page, "accessibility.reduced-motion");
    assert!(motion.notes[0].contains("packages cannot change it"));
}

#[test]
fn cfg_013_storage_and_library_receipts() {
    let fixture = Fixture::new();
    let mut page = fixture.page(all_capabilities());
    // Catalog disabled with network enabled: the catalog is its own confirmed action.
    assert_eq!(
        page.set("library.online-catalog", text("manual")),
        Err(FieldError::SeparateAction(
            key("library.online-catalog"),
            SeparateAction::Network
        ))
    );
    let catalog = field(&page, "library.online-catalog");
    assert_eq!(catalog.effective, text("disabled"));
    assert!(!catalog.editable());
    receipt(
        "CFG-013",
        "catalog disabled with network enabled",
        "catalog stays disabled; changing it is a separate confirmed network action",
    );
    // Import incorrectly auto-activates: off by default, and on still needs a separate step.
    let apply = field(&page, "library.apply-after-import");
    assert_eq!(apply.effective, SettingValue::Boolean(false));
    assert!(apply.notes[0].contains("never activates a wallpaper by itself"));
    receipt(
        "CFG-013",
        "import incorrectly auto-activates",
        "apply-after-import off by default; explicit confirmation step stated",
    );
    // Cache eviction targets original source: the budget states it only covers caches.
    let cache = field(&page, "storage.cache-budget-mib");
    assert!(cache.notes[0].contains("never evicted"));
    // Source watcher: debounce only matters when watching is on.
    assert!(field(&page, "storage.watch-debounce-ms").inactive.is_some());
    page.set("storage.watch-local-sources", SettingValue::Boolean(true))
        .unwrap();
    assert!(field(&page, "storage.watch-debounce-ms").inactive.is_none());
    page.commit(&fixture.controller).unwrap();
    let previous = field(&page, "library.retain-previous-version");
    assert!(previous.notes[0].contains("roll back"));
}

#[test]
fn cfg_014_startup_recovery_and_session_only_diagnostics() {
    let fixture = Fixture::new();
    let mut page = fixture.page(all_capabilities());
    // Autostart is never a settings draft edit.
    assert_eq!(
        page.set("startup.autostart", SettingValue::Boolean(true)),
        Err(FieldError::SeparateAction(
            key("startup.autostart"),
            SeparateAction::Autostart
        ))
    );
    // Diagnostics are session-only: never persisted, never restored.
    let before = fixture.revision();
    page.set("diagnostics.log-level", text("debug")).unwrap();
    page.set("diagnostics.record-metrics", SettingValue::Boolean(true))
        .unwrap();
    page.set("startup.delay-ms", SettingValue::Integer(3000))
        .unwrap();
    let committed = page.commit(&fixture.controller).unwrap();
    assert_eq!(committed.persisted, vec![key("startup.delay-ms")]);
    assert_eq!(
        committed.session,
        vec![
            key("diagnostics.log-level"),
            key("diagnostics.record-metrics")
        ]
    );
    assert_eq!(fixture.revision(), before + 1);
    let level = field(&page, "diagnostics.log-level");
    assert_eq!(level.effective, text("debug"));
    assert_eq!(level.source, ValueSource::Session);
    assert_eq!(level.persistence, Persistence::SessionOnly);
    let disk = fs::read_to_string(&fixture.path).unwrap();
    assert!(
        !disk.contains("diagnostics"),
        "session values never reach disk"
    );
    let reopened = SettingsController::open(&fixture.path, fixture.registry.clone()).unwrap();
    let restarted = SettingsPage::new(
        fixture.registry.clone(),
        reopened.snapshot().unwrap(),
        all_capabilities(),
    );
    assert_eq!(
        field(&restarted, "diagnostics.log-level").effective,
        text("warn")
    );
    receipt(
        "CFG-014",
        "diagnostics accidentally persisted",
        "log-level debug held in session only; file has no diagnostics key; restart shows warn",
    );
    // Session-only commit without persistent edits does not write a revision.
    page.set("diagnostics.overlay", SettingValue::Boolean(true))
        .unwrap();
    let session_only = page.commit(&fixture.controller).unwrap();
    assert!(session_only.persisted.is_empty());
    assert_eq!(fixture.revision(), before + 1);
    // Reset of a session value.
    page.reset("diagnostics.overlay").unwrap();
    page.commit(&fixture.controller).unwrap();
    assert!(
        !page
            .session_values()
            .contains_key(&key("diagnostics.overlay"))
    );

    // Retry count zero goes straight to safe mode; the window is not used.
    page.set("recovery.max-retries", SettingValue::Integer(0))
        .unwrap();
    let window = field(&page, "recovery.window-seconds");
    assert!(window.inactive.as_deref().unwrap().contains("safe mode"));
    let retries = field(&page, "recovery.max-retries");
    assert!(retries.notes[0].contains("Up to 0 restore attempt(s)"));
    receipt(
        "CFG-014",
        "retry count zero",
        window.inactive.as_deref().unwrap(),
    );
    let fallback = field(&page, "recovery.static-fallback");
    assert!(fallback.notes[0].contains("only with your consent"));
    receipt("CFG-014", "fallback without consent", &fallback.notes[0]);
    let debug = field(&page, "diagnostics.log-level");
    assert!(debug.notes[0].contains("stay redacted"));
}

#[test]
fn cfg_015_export_settings_never_touch_live_assignment() {
    let fixture = Fixture::new();
    let mut page = fixture.page(all_capabilities());
    let live_columns = page.effective().get_str("grid.columns").cloned();
    let live_fps = page.effective().get_str("playback.fps").cloned();
    page.set("export.columns", SettingValue::Integer(512))
        .unwrap();
    page.set("export.fps", SettingValue::Integer(60)).unwrap();
    page.set("export.width-px", SettingValue::Integer(8192))
        .unwrap();
    page.set("export.height-px", SettingValue::Integer(8192))
        .unwrap();
    page.commit(&fixture.controller).unwrap();
    assert_eq!(
        page.effective().get_str("grid.columns").cloned(),
        live_columns
    );
    assert_eq!(page.effective().get_str("playback.fps").cloned(), live_fps);
    let columns = field(&page, "export.columns");
    assert!(columns.notes[0].contains("never change"));
    receipt(
        "CFG-015",
        "export changes active grid",
        "export.columns 512 committed; live grid.columns and playback.fps unchanged",
    );
    // 8192 x 8192 beyond the aggregate budget is refused when the job binds.
    let limits = ExportLimits {
        max_frame_pixels: 16_777_216,
        max_frame_bytes: 268_435_456,
        max_total_pixel_work: 1_000_000_000,
    };
    let bound = ExportJobSnapshot::bind(&page.effective(), 10_000, &limits, false);
    assert!(bound.is_err());
    receipt(
        "CFG-015",
        "8192 x 8192 beyond aggregate budget",
        &format!("{bound:?}"),
    );
    let original = field(&page, "export.include-original");
    assert!(original.notes[0].contains("review rights and size"));
    let overwrite = field(&page, "export.overwrite");
    assert!(overwrite.notes[0].contains("atomically"));
}

#[test]
fn cfg_016_later_controls_never_appear_operational() {
    let fixture = Fixture::new();
    let mut page = fixture.page(all_capabilities());
    let model = page.accessibility_model(&[SettingsFamily::Later], 1);
    for name in CFG_016 {
        let later = field(&page, name);
        assert!(later.planned_for_later(), "{name}");
        assert!(!later.editable(), "{name}");
        assert!(!later.can_reset(), "{name}");
        assert!(
            later
                .state_text()
                .unwrap()
                .contains("Planned for a later release"),
            "{name}"
        );
        assert_eq!(
            page.set(name, later.default.clone()),
            Err(FieldError::Planning(key(name)))
        );
        let node = model.nodes.iter().find(|node| node.id == name).unwrap();
        assert!(node.disabled, "{name} is announced as unavailable");
    }
    receipt(
        "CFG-016",
        "later toggle falsely appears operational",
        "all 8 later controls read-only with planning explanation and disabled accessible state",
    );
    let analysis = field(&page, "audio.analysis-source");
    assert!(analysis.state_text().unwrap().contains("consent"));
    receipt(
        "CFG-016",
        "microphone selected without permission",
        "analysis source not selectable in v1; explanation names separate support and consent",
    );
}

#[test]
fn an_external_edit_at_the_same_revision_conflicts_without_overwriting() {
    let fixture = Fixture::new();
    let mut observed = fixture.page(all_capabilities());
    let mut saving = fixture.page(all_capabilities());
    let mut clean = fixture.page(all_capabilities());
    for draft in [&mut observed, &mut saving] {
        draft
            .set("startup.delay-ms", SettingValue::Integer(2000))
            .unwrap();
    }

    // A manual edit need not increment the revision.
    let replacement =
        b"schema_version = 2\nrevision = 0\n\n[settings]\n\"startup.delay-ms\" = 9000\n";
    fs::write(&fixture.path, replacement).unwrap();
    let reopened = SettingsController::open(&fixture.path, fixture.registry.clone()).unwrap();
    let snapshot = reopened.snapshot().unwrap();
    clean.external_change(snapshot.clone());
    observed.external_change(snapshot);
    assert_eq!(
        field(&clean, "startup.delay-ms").saved,
        SettingValue::Integer(9000)
    );
    assert_eq!(
        observed.commit(&reopened),
        Err(CommitError::ConflictPending {
            current_revision: 0,
        })
    );
    assert_eq!(
        saving.commit(&fixture.controller),
        Err(CommitError::Conflict {
            expected: 0,
            current: 0,
        })
    );
    assert_eq!(fs::read(&fixture.path).unwrap(), replacement);
    assert!(saving.is_dirty());
    saving
        .resolve_conflict(&reopened, ConflictChoice::KeepEditsOnCurrent)
        .unwrap();
    let delay = field(&saving, "startup.delay-ms");
    assert_eq!(delay.saved, SettingValue::Integer(9000));
    assert_eq!(delay.requested, SettingValue::Integer(2000));
    assert_eq!(fs::read(&fixture.path).unwrap(), replacement);
    assert_eq!(saving.commit(&reopened).unwrap().revision, 1);
}

#[test]
fn stale_revision_conflict_changes_nothing_until_explicitly_resolved() {
    let fixture = Fixture::new();
    let mut first = fixture.page(all_capabilities());
    let mut second = fixture.page(all_capabilities());
    first
        .set("startup.delay-ms", SettingValue::Integer(2000))
        .unwrap();
    first.commit(&fixture.controller).unwrap();
    let after_first = fixture.revision();

    second
        .set("startup.delay-ms", SettingValue::Integer(9000))
        .unwrap();
    second
        .set("diagnostics.overlay", SettingValue::Boolean(true))
        .unwrap();
    let result = second.commit(&fixture.controller);
    assert_eq!(
        result,
        Err(CommitError::Conflict {
            expected: after_first - 1,
            current: after_first
        })
    );
    assert_eq!(fixture.revision(), after_first, "nothing overwritten");
    assert!(second.session_values().is_empty(), "session untouched");
    assert!(second.is_dirty(), "draft kept");
    assert!(matches!(second.status(), PageStatus::Conflict { .. }));
    assert!(matches!(
        second.set("startup.delay-ms", SettingValue::Integer(1)),
        Err(FieldError::ConflictPending { .. })
    ));
    assert!(matches!(
        second.commit(&fixture.controller),
        Err(CommitError::ConflictPending { .. })
    ));
    receipt(
        "CFG-010..016",
        "stale revision",
        "conflict surfaced with current revision; no write, draft and session kept",
    );

    // Explicitly keep edits on the current revision, review, then commit.
    let rebased = second
        .resolve_conflict(&fixture.controller, ConflictChoice::KeepEditsOnCurrent)
        .unwrap();
    assert_eq!(rebased, after_first);
    let delay = field(&second, "startup.delay-ms");
    assert_eq!(delay.saved, SettingValue::Integer(2000));
    assert_eq!(delay.requested, SettingValue::Integer(9000));
    second.commit(&fixture.controller).unwrap();
    assert_eq!(fixture.revision(), after_first + 1);

    // Reload drops the draft.
    let mut third = fixture.page(all_capabilities());
    let mut writer = fixture.page(all_capabilities());
    third
        .set("startup.delay-ms", SettingValue::Integer(100))
        .unwrap();
    writer
        .set("startup.delay-ms", SettingValue::Integer(200))
        .unwrap();
    writer.commit(&fixture.controller).unwrap();
    third.external_change(fixture.controller.snapshot().unwrap());
    assert!(matches!(third.status(), PageStatus::Conflict { .. }));
    third
        .resolve_conflict(&fixture.controller, ConflictChoice::Reload)
        .unwrap();
    assert!(!third.is_dirty());
    assert_eq!(
        field(&third, "startup.delay-ms").effective,
        SettingValue::Integer(200)
    );
    // A clean page simply follows another writer.
    let mut follower = fixture.page(all_capabilities());
    writer
        .set("startup.delay-ms", SettingValue::Integer(300))
        .unwrap();
    writer.commit(&fixture.controller).unwrap();
    follower.external_change(fixture.controller.snapshot().unwrap());
    assert_eq!(follower.status(), PageStatus::Clean);
    assert_eq!(follower.revision(), fixture.revision());
}

#[test]
fn writer_failures_change_no_active_state() {
    // External modification on disk: the controller refuses the batch.
    let fixture = Fixture::new();
    let mut page = fixture.page(all_capabilities());
    page.set("startup.delay-ms", SettingValue::Integer(4000))
        .unwrap();
    page.commit(&fixture.controller).unwrap();
    let snapshot_before = page.snapshot().clone();
    let disk_before = fs::read_to_string(&fixture.path).unwrap();
    fs::write(
        &fixture.path,
        disk_before.replace("4000", "4100").into_bytes(),
    )
    .unwrap();
    page.set("startup.delay-ms", SettingValue::Integer(5000))
        .unwrap();
    page.set("diagnostics.overlay", SettingValue::Boolean(true))
        .unwrap();
    let result = page.commit(&fixture.controller);
    assert!(
        matches!(
            result,
            Err(CommitError::Store(
                ConfigError::ExternalModification { .. } | ConfigError::Conflict { .. }
            )) | Err(CommitError::Conflict { .. })
        ),
        "{result:?}"
    );
    assert_eq!(page.snapshot(), &snapshot_before);
    assert!(
        page.session_values().is_empty(),
        "mixed batch: session untouched"
    );
    assert!(page.is_dirty());
    receipt(
        "CFG-010..016",
        "partial failure",
        &format!("{result:?}: published snapshot, session values and draft unchanged"),
    );

    // Read-only future schema: the batch is refused, nothing is published.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.toml");
    fs::write(
        &path,
        b"schema_version = 99\nrevision = 17\nfuture_field = true\n",
    )
    .unwrap();
    let registry = Arc::new(standard_registry().unwrap());
    let read_only = SettingsController::open(&path, registry.clone()).unwrap();
    let mut page = SettingsPage::new(registry, read_only.snapshot().unwrap(), all_capabilities());
    page.set("ui.theme", text("dark")).unwrap();
    assert!(matches!(
        page.commit(&read_only),
        Err(CommitError::Store(ConfigError::ReadOnlyFutureSchema { .. }))
    ));
    assert_eq!(
        fs::read(&path).unwrap(),
        b"schema_version = 99\nrevision = 17\nfuture_field = true\n"
    );
    assert!(page.is_dirty());
    assert_eq!(
        page.commit(&read_only).map(|_| ()),
        Err(CommitError::Store(ConfigError::ReadOnlyFutureSchema {
            schema_version: 99
        }))
    );
}

#[test]
fn reset_family_skips_enforced_separate_and_planned_controls() {
    let fixture = Fixture::new();
    let mut page = fixture.page(all_capabilities());
    page.set("performance.max-cells", SettingValue::Integer(131_072))
        .unwrap();
    page.set("power.battery-fps", SettingValue::Integer(5))
        .unwrap();
    page.commit(&fixture.controller).unwrap();
    let staged = page
        .reset_family(SettingsFamily::PerformancePowerVisibility)
        .unwrap();
    assert_eq!(staged, 2);
    page.commit(&fixture.controller).unwrap();
    assert!(
        fixture
            .controller
            .snapshot()
            .unwrap()
            .overrides()
            .is_empty()
    );
    assert_eq!(page.reset_family(SettingsFamily::Later).unwrap(), 0);
    assert_eq!(
        page.commit(&fixture.controller),
        Err(CommitError::NothingToCommit)
    );
}

#[test]
fn labels_are_human_and_units_are_separate() {
    assert_eq!(label_for("performance.memory-budget-mib"), "Memory budget");
    assert_eq!(label_for("visibility.pause-delay-ms"), "Pause delay");
    assert_eq!(label_for("power.battery-fps"), "Battery FPS");
    assert_eq!(label_for("signals.cpu.enabled"), "CPU enabled");
    assert_eq!(
        label_for("power.low-battery-percent"),
        "Low battery threshold"
    );
    assert_eq!(label_for("display.safe-margin-px"), "Safe margin");
    let fixture = Fixture::new();
    let page = fixture.page(all_capabilities());
    for field in page.fields() {
        if field.key.as_str().ends_with("-ms") {
            assert_eq!(field.unit, Some("ms"), "{}", field.key);
        }
        let descriptor = fixture.registry.get(&field.key).unwrap();
        assert_eq!(field.persistence, Persistence::of(descriptor.scope()));
    }
}

#[test]
fn cfg_012_preview_edit_storm_renders_only_the_newest_generation() {
    use std::time::Duration;

    use ascii_ui::preview::{PreviewPolicy, PreviewScheduler};

    let fixture = Fixture::new();
    let mut page = fixture.page(all_capabilities());
    page.set("ui.preview-debounce-ms", SettingValue::Integer(200))
        .unwrap();
    page.set("ui.preview-fps", SettingValue::Integer(12))
        .unwrap();
    page.commit(&fixture.controller).unwrap();
    let policy = PreviewPolicy::from_effective(&page.effective()).unwrap();
    assert_eq!(policy.debounce(), Duration::from_millis(200));
    let mut scheduler = PreviewScheduler::new(policy);
    let mut last = None;
    for step in 0..50u64 {
        let now = Duration::from_millis(step * 10);
        last = Some(scheduler.edit(now));
        assert!(scheduler.poll(now).is_none(), "nothing renders mid-storm");
    }
    let end = Duration::from_millis(49 * 10);
    assert!(scheduler.poll(end + Duration::from_millis(199)).is_none());
    let job = scheduler
        .poll(end + Duration::from_millis(200))
        .expect("one job after the debounce");
    assert_eq!(Some(job.generation()), last);
    assert!(scheduler.poll(end + Duration::from_millis(400)).is_none());
    receipt(
        "CFG-012",
        "preview edit storm",
        "50 edits 10 ms apart with debounce 200 ms: no job mid-storm, exactly one job for the \
         newest generation",
    );
}
