//! CFG-011: performance, power and visibility local-policy settings.

use std::{
    fs,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use ascii_config::{
    ConfigError, ConstraintReason, Constraints, ControllerStatus, GridMetrics, GridResolutionError,
    PolicyCapabilities, Registry, ResolveError, SettingChange, SettingKey, SettingLayers,
    SettingScope, SettingSource, SettingValue, SettingsController, TypeViolation,
    policy_descriptors, power_visibility_constraints, resolve_grid, resolve_settings,
};

static SEQUENCE: AtomicU64 = AtomicU64::new(0);
struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "ascii-policy-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn config(&self) -> PathBuf {
        self.0.join("settings.toml")
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn key(name: &str) -> SettingKey {
    SettingKey::new(name).unwrap()
}
fn registry() -> Arc<Registry> {
    Arc::new(Registry::new(policy_descriptors().unwrap()).unwrap())
}

/// (key, default, non-default valid request, TOML literal, wrong-type request, out-of-range request)
type Case = (
    &'static str,
    SettingValue,
    SettingValue,
    &'static str,
    SettingValue,
    SettingValue,
);

fn int(v: i64) -> SettingValue {
    SettingValue::Integer(v)
}
fn txt(v: &str) -> SettingValue {
    SettingValue::text(v)
}
fn b(v: bool) -> SettingValue {
    SettingValue::Boolean(v)
}
fn num(v: f64) -> SettingValue {
    SettingValue::Number(v)
}

fn cases() -> Vec<Case> {
    let bad_text = txt("bogus");
    vec![
        (
            "performance.profile",
            txt("balanced"),
            txt("quiet"),
            "\"quiet\"",
            int(1),
            bad_text.clone(),
        ),
        (
            "performance.auto-quality",
            b(true),
            b(false),
            "false",
            int(1),
            int(1),
        ),
        (
            "performance.max-cells",
            int(65536),
            int(4096),
            "4096",
            txt("x"),
            int(1023),
        ),
        (
            "performance.max-live-decoders",
            int(2),
            int(4),
            "4",
            txt("x"),
            int(9),
        ),
        (
            "performance.frame-queue-depth",
            int(3),
            int(2),
            "2",
            txt("x"),
            int(4),
        ),
        (
            "performance.cpu-workers",
            int(0),
            int(8),
            "8",
            txt("x"),
            int(65),
        ),
        (
            "performance.cpu-fallback",
            txt("static"),
            txt("limited-animation"),
            "\"limited-animation\"",
            int(1),
            bad_text.clone(),
        ),
        (
            "performance.gpu-preference",
            txt("power-saving"),
            txt("auto"),
            "\"auto\"",
            int(1),
            bad_text.clone(),
        ),
        (
            "performance.memory-budget-mib",
            int(512),
            int(1024),
            "1024",
            txt("x"),
            int(127),
        ),
        (
            "performance.max-catchup-steps",
            int(4),
            int(8),
            "8",
            txt("x"),
            int(0),
        ),
        (
            "power.on-battery",
            txt("reduce"),
            txt("pause"),
            "\"pause\"",
            int(1),
            bad_text.clone(),
        ),
        (
            "power.battery-fps",
            int(10),
            int(15),
            "15",
            txt("x"),
            int(31),
        ),
        (
            "power.low-battery-percent",
            int(20),
            int(30),
            "30",
            txt("x"),
            int(4),
        ),
        (
            "power.low-battery-hysteresis",
            int(5),
            int(10),
            "10",
            txt("x"),
            int(16),
        ),
        (
            "power.pause-on-lock",
            b(true),
            b(true),
            "true",
            int(1),
            b(false),
        ),
        (
            "power.pause-on-display-sleep",
            b(true),
            b(false),
            "false",
            int(1),
            int(1),
        ),
        (
            "power.resume-policy",
            txt("revalidate"),
            txt("manual"),
            "\"manual\"",
            int(1),
            bad_text.clone(),
        ),
        (
            "visibility.pause-fullscreen",
            b(true),
            b(false),
            "false",
            int(1),
            int(1),
        ),
        (
            "visibility.pause-covered",
            b(true),
            b(false),
            "false",
            int(1),
            int(1),
        ),
        (
            "visibility.covered-threshold",
            num(0.98),
            num(0.99),
            "0.99",
            txt("x"),
            num(0.49),
        ),
        (
            "visibility.resume-threshold",
            num(0.9),
            num(0.5),
            "0.5",
            txt("x"),
            num(0.995),
        ),
        (
            "visibility.pause-delay-ms",
            int(1000),
            int(2500),
            "2500",
            txt("x"),
            int(10001),
        ),
        (
            "visibility.resume-delay-ms",
            int(300),
            int(900),
            "900",
            txt("x"),
            int(5001),
        ),
        (
            "visibility.unknown-policy",
            txt("continue-reduced"),
            txt("pause"),
            "\"pause\"",
            int(1),
            bad_text,
        ),
        (
            "visibility.global-app-rule",
            b(false),
            b(true),
            "true",
            int(1),
            int(1),
        ),
    ]
}

#[test]
fn registry_has_exactly_the_25_local_policy_keys_with_exact_metadata() {
    let registry = registry();
    assert_eq!(registry.len(), 25);
    for (name, default, ..) in cases() {
        let descriptor = registry.get_str(name).unwrap_or_else(|| panic!("{name}"));
        assert_eq!(descriptor.default(), &default, "{name}");
        assert_eq!(descriptor.scope(), SettingScope::A, "{name}");
    }
    let capability = |name: &str| {
        registry
            .get_str(name)
            .unwrap()
            .capability()
            .map(str::to_owned)
    };
    assert_eq!(capability("performance.max-cells"), None);
    assert_eq!(
        capability("power.battery-fps").as_deref(),
        Some("battery-state")
    );
    assert_eq!(
        capability("power.pause-on-lock").as_deref(),
        Some("lock-state")
    );
    assert_eq!(capability("power.pause-on-display-sleep"), None);
    assert_eq!(
        capability("visibility.pause-fullscreen").as_deref(),
        Some("window-state")
    );
    assert_eq!(
        capability("visibility.global-app-rule").as_deref(),
        Some("window-state")
    );
    assert_eq!(
        capability("visibility.pause-delay-ms").as_deref(),
        Some("window-rectangles")
    );
    assert_eq!(capability("visibility.unknown-policy"), None);
}

#[test]
fn bounds_are_inclusive_and_wrong_types_or_out_of_range_values_are_rejected() {
    let registry = registry();
    for (name, _, _, _, wrong_type, out_of_range) in cases() {
        for bad in [wrong_type, out_of_range] {
            let mut layers = SettingLayers::default();
            layers.set(SettingSource::Application, key(name), bad.clone());
            assert!(
                resolve_settings(&registry, &layers, &Constraints::default()).is_err(),
                "{name} accepted {bad:?}"
            );
        }
    }
    // Exact boundaries.
    for (name, value) in [
        ("performance.max-cells", int(1024)),
        ("performance.max-cells", int(1_048_576)),
        ("performance.cpu-workers", int(64)),
        ("performance.memory-budget-mib", int(4096)),
        ("power.battery-fps", int(30)),
        ("power.low-battery-percent", int(50)),
        ("visibility.pause-delay-ms", int(0)),
        ("visibility.covered-threshold", num(1.0)),
    ] {
        let mut layers = SettingLayers::default();
        layers.set(SettingSource::Application, key(name), value);
        resolve_settings(&registry, &layers, &Constraints::default()).unwrap();
    }
    // Non-finite numbers are rejected.
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut layers = SettingLayers::default();
        layers.set(
            SettingSource::Application,
            key("visibility.covered-threshold"),
            num(bad),
        );
        assert!(matches!(
            resolve_settings(&registry, &layers, &Constraints::default()),
            Err(ResolveError::InvalidValue { .. })
        ));
    }
}

#[test]
fn pause_on_lock_false_is_semantically_rejected() {
    let registry = registry();
    let mut layers = SettingLayers::default();
    layers.set(
        SettingSource::Application,
        key("power.pause-on-lock"),
        b(false),
    );
    assert!(resolve_settings(&registry, &layers, &Constraints::default()).is_err());
}

#[test]
fn inverted_or_equal_coverage_thresholds_are_rejected_by_the_shared_resolver() {
    let registry = registry();
    for (covered, resume) in [(0.9, 0.95), (0.9, 0.9), (0.6, 0.98)] {
        let mut layers = SettingLayers::default();
        layers.set(
            SettingSource::Application,
            key("visibility.covered-threshold"),
            num(covered),
        );
        layers.set(
            SettingSource::Application,
            key("visibility.resume-threshold"),
            num(resume),
        );
        assert!(
            resolve_settings(&registry, &layers, &Constraints::default()).is_err(),
            "{covered}/{resume}"
        );
    }
    let mut layers = SettingLayers::default();
    layers.set(
        SettingSource::Application,
        key("visibility.covered-threshold"),
        num(0.95),
    );
    layers.set(
        SettingSource::Application,
        key("visibility.resume-threshold"),
        num(0.85),
    );
    resolve_settings(&registry, &layers, &Constraints::default()).unwrap();
}

#[test]
fn portable_layers_cannot_carry_any_policy_key() {
    let registry = registry();
    for (name, _, valid, ..) in cases() {
        for source in [
            SettingSource::Package,
            SettingSource::Preset,
            SettingSource::Assignment,
            SettingSource::Session,
        ] {
            let mut layers = SettingLayers::default();
            layers.set(source, key(name), valid.clone());
            assert!(
                matches!(
                    resolve_settings(&registry, &layers, &Constraints::default()),
                    Err(ResolveError::UnauthorizedSource {
                        scope: SettingScope::A,
                        ..
                    })
                ),
                "{name} via {source:?}"
            );
        }
    }
}

#[test]
fn every_request_persists_reopens_and_resets_to_the_registry_default() {
    for (name, default, value, ..) in cases() {
        let directory = Directory::new();
        let path = directory.config();
        let registry = registry();
        let controller = SettingsController::open(&path, registry.clone()).unwrap();
        let before = controller.snapshot().unwrap();
        assert_eq!(
            before.effective().get_str(name).unwrap().requested(),
            &default
        );
        let saved = controller
            .apply_batch(0, &[(key(name), SettingChange::Set(value.clone()))])
            .unwrap();
        assert_eq!(
            saved.effective().get_str(name).unwrap().requested(),
            &value,
            "{name}"
        );
        let reopened = SettingsController::open(&path, registry.clone()).unwrap();
        assert_eq!(
            reopened.snapshot().unwrap().as_ref(),
            saved.as_ref(),
            "{name}"
        );
        let reset = reopened
            .apply_batch(saved.revision(), &[(key(name), SettingChange::Reset)])
            .unwrap();
        assert!(!reset.overrides().contains_key(&key(name)), "{name}");
        assert_eq!(
            reset.effective().get_str(name).unwrap().requested(),
            &default,
            "{name}"
        );
    }
}

#[test]
fn invalid_and_stale_edits_leave_snapshot_and_disk_unchanged() {
    for (name, _, valid, _, wrong_type, out_of_range) in cases() {
        let directory = Directory::new();
        let path = directory.config();
        let controller = SettingsController::open(&path, registry()).unwrap();
        let saved = controller
            .apply_batch(0, &[(key(name), SettingChange::Set(valid))])
            .unwrap();
        let bytes = fs::read(&path).unwrap();
        for bad in [wrong_type, out_of_range] {
            assert!(
                matches!(
                    controller.apply_batch(1, &[(key(name), SettingChange::Set(bad.clone()))]),
                    Err(ConfigError::InvalidPersistentValue { .. } | ConfigError::Resolution(_))
                ),
                "{name} accepted {bad:?}"
            );
        }
        assert!(matches!(
            controller.apply_batch(0, &[(key(name), SettingChange::Reset)]),
            Err(ConfigError::Conflict {
                expected: 0,
                current: 1
            })
        ));
        assert_eq!(
            controller.snapshot().unwrap().as_ref(),
            saved.as_ref(),
            "{name}"
        );
        assert_eq!(fs::read(&path).unwrap(), bytes, "{name}");
    }
}

#[test]
fn inverted_threshold_batch_is_rejected_atomically() {
    let directory = Directory::new();
    let controller = SettingsController::open(directory.config(), registry()).unwrap();
    let bad = [
        (
            key("visibility.covered-threshold"),
            SettingChange::Set(num(0.6)),
        ),
        (
            key("visibility.resume-threshold"),
            SettingChange::Set(num(0.9)),
        ),
    ];
    assert!(controller.apply_batch(0, &bad).is_err());
    assert_eq!(controller.snapshot().unwrap().revision(), 0);
    let good = [
        (
            key("visibility.covered-threshold"),
            SettingChange::Set(num(0.7)),
        ),
        (
            key("visibility.resume-threshold"),
            SettingChange::Set(num(0.6)),
        ),
    ];
    assert_eq!(controller.apply_batch(0, &good).unwrap().revision(), 1);
}

#[test]
fn synthetic_v1_migration_preserves_explicit_requests_and_absence() {
    for (name, default, value, literal, ..) in cases() {
        let directory = Directory::new();
        let path = directory.config();
        let old =
            format!("schema_version = 1\nrevision = 6\n\n[settings]\n\"{name}\" = {literal}\n");
        fs::write(&path, &old).unwrap();
        let registry = registry();
        let controller = SettingsController::open(&path, registry.clone()).unwrap();
        assert_eq!(
            controller.status().unwrap(),
            ControllerStatus::Ready,
            "{name}"
        );
        let migrated = controller.snapshot().unwrap();
        assert_eq!(migrated.revision(), 7);
        assert_eq!(migrated.overrides().len(), 1, "{name}");
        assert_eq!(migrated.overrides().get(&key(name)), Some(&value), "{name}");
        for (other, other_default, ..) in cases() {
            if other != name {
                assert_eq!(
                    migrated.effective().get_str(other).unwrap().requested(),
                    &other_default,
                    "{other} must stay absent/default"
                );
            }
        }
        let _ = default;
    }
}

#[test]
fn capability_denial_retains_requests_and_names_the_missing_capability() {
    let registry = registry();
    let mut layers = SettingLayers::default();
    layers.set(
        SettingSource::Application,
        key("power.on-battery"),
        txt("pause"),
    );
    layers.set(
        SettingSource::Application,
        key("visibility.pause-delay-ms"),
        int(4000),
    );
    layers.set(
        SettingSource::Application,
        key("visibility.global-app-rule"),
        b(true),
    );
    layers.set(
        SettingSource::Application,
        key("performance.max-cells"),
        int(4096),
    );
    let none = PolicyCapabilities {
        battery_state: false,
        lock_state: false,
        window_state: false,
        window_rectangles: false,
    };
    let resolved =
        resolve_settings(&registry, &layers, &power_visibility_constraints(none)).unwrap();
    for (name, requested, effective, capability) in [
        (
            "power.on-battery",
            txt("pause"),
            txt("continue"),
            "battery-state",
        ),
        (
            "visibility.pause-delay-ms",
            int(4000),
            int(1000),
            "window-rectangles",
        ),
        (
            "visibility.global-app-rule",
            b(true),
            b(false),
            "window-state",
        ),
    ] {
        let value = resolved.get_str(name).unwrap();
        assert_eq!(value.requested(), &requested, "{name}");
        assert_eq!(value.effective(), &effective, "{name}");
        assert_eq!(value.source(), Some(SettingSource::Application), "{name}");
        assert_eq!(
            value.constraint_reason(),
            Some(ConstraintReason::CapabilityUnavailable)
        );
        assert_eq!(
            value.constraint_rule().unwrap().missing_capability(),
            Some(capability),
            "{name}"
        );
    }
    let lock = resolved.get_str("power.pause-on-lock").unwrap();
    assert_eq!(lock.effective(), &b(true));
    // Capability-free keys are never constrained.
    let cells = resolved.get_str("performance.max-cells").unwrap();
    assert_eq!(cells.effective(), &int(4096));
    assert_eq!(cells.constraint_reason(), None);
    // With every capability present nothing is constrained.
    let ok = resolve_settings(
        &registry,
        &layers,
        &power_visibility_constraints(PolicyCapabilities::all()),
    )
    .unwrap();
    assert_eq!(
        ok.get_str("power.on-battery").unwrap().effective(),
        &txt("pause")
    );
}

#[test]
fn effective_cell_budget_rejects_an_individually_legal_1024_square_grid() {
    let registry = registry();
    let resolved = resolve_settings(
        &registry,
        &SettingLayers::default(),
        &Constraints::default(),
    )
    .unwrap();
    let SettingValue::Integer(max_cells) = *resolved
        .get_str("performance.max-cells")
        .unwrap()
        .effective()
    else {
        panic!("integer budget");
    };
    let metrics = |columns, rows| GridMetrics {
        columns,
        rows,
        cell_aspect: 0.5,
        source_width: 1920.0,
        source_height: 1080.0,
        font_advance: 8.0,
        line_height: 16.0,
        letter_spacing: 0.0,
        cell_caps: [u64::MAX, u64::MAX, max_cells as u64, u64::MAX],
    };
    assert_eq!(
        resolve_grid(metrics(1024, 1024)),
        Err(GridResolutionError::CellBudgetExceeded)
    );
    assert!(resolve_grid(metrics(256, 256)).is_ok());
}

#[test]
fn type_violation_is_reported_for_wrong_types() {
    let registry = registry();
    let mut layers = SettingLayers::default();
    layers.set(
        SettingSource::Application,
        key("performance.max-cells"),
        txt("many"),
    );
    let err = resolve_settings(&registry, &layers, &Constraints::default()).unwrap_err();
    assert!(
        matches!(
            err,
            ResolveError::InvalidValue {
                violation: TypeViolation::WrongType,
                ..
            }
        ),
        "{err:?}"
    );
}
