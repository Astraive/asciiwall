//! CFG-014 evidence: startup, recovery and session-only diagnostics settings.

use std::{
    fs,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use ascii_config::{
    ConfigError, Constraints, InvalidationClass, Registry, ResolveError, SemanticValidator,
    SettingChange, SettingKey, SettingLayers, SettingPhase, SettingScope, SettingSource,
    SettingType, SettingValue, SettingsController, TypeViolation, resolve_settings, restore_policy,
    startup_recovery_diagnostics_descriptors,
};

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new() -> Self {
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "ascii-config-startup-{}-{sequence}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create isolated test directory");
        Self(path)
    }

    fn config(&self) -> PathBuf {
        self.0.join("settings.toml")
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn key(name: &str) -> SettingKey {
    SettingKey::new(name).expect("valid key")
}

fn registry() -> Arc<Registry> {
    Arc::new(
        Registry::new(startup_recovery_diagnostics_descriptors()).expect("valid CFG-014 registry"),
    )
}

fn text(value: &str) -> SettingValue {
    SettingValue::text(value)
}

fn int(value: i64) -> SettingValue {
    SettingValue::Integer(value)
}

fn boolean_type() -> SettingType {
    SettingType::Boolean
}

type Case = (
    &'static str,
    SettingValue,
    SettingType,
    SettingScope,
    InvalidationClass,
    Vec<SettingValue>,
    Vec<(SettingValue, TypeViolation)>,
);

fn bool_invalid() -> Vec<(SettingValue, TypeViolation)> {
    vec![
        (text("true"), TypeViolation::WrongType),
        (text(""), TypeViolation::WrongType),
        (int(0), TypeViolation::WrongType),
        (int(1), TypeViolation::WrongType),
        (SettingValue::number(1.0).unwrap(), TypeViolation::WrongType),
    ]
}

fn int_invalid(min: i64, max: i64) -> Vec<(SettingValue, TypeViolation)> {
    vec![
        (int(min - 1), TypeViolation::OutOfRange),
        (int(max + 1), TypeViolation::OutOfRange),
        (int(i64::MAX), TypeViolation::OutOfRange),
        (int(i64::MIN), TypeViolation::OutOfRange),
        (SettingValue::Number(f64::NAN), TypeViolation::WrongType),
        (
            SettingValue::Number(f64::INFINITY),
            TypeViolation::WrongType,
        ),
        (
            SettingValue::number(min as f64).unwrap(),
            TypeViolation::WrongType,
        ),
        (SettingValue::Boolean(true), TypeViolation::WrongType),
        (text("5"), TypeViolation::WrongType),
    ]
}

fn cases() -> Vec<Case> {
    use InvalidationClass::{Controller, Runtime};
    use SettingScope::{A, S};
    let b = |v: bool| SettingValue::Boolean(v);
    let bools = vec![b(false), b(true)];
    let level_invalid = vec![
        (text("trace"), TypeViolation::NotAllowed),
        (text("WARN"), TypeViolation::NotAllowed),
        (text(""), TypeViolation::NotAllowed),
        (text("warn\n"), TypeViolation::NotAllowed),
        (text(&"x".repeat(4096)), TypeViolation::NotAllowed),
        (int(1), TypeViolation::WrongType),
        (SettingValue::Boolean(true), TypeViolation::WrongType),
    ];
    vec![
        (
            "startup.autostart",
            b(false),
            boolean_type(),
            A,
            Controller,
            bools.clone(),
            bool_invalid(),
        ),
        (
            "startup.restore-last",
            b(true),
            boolean_type(),
            A,
            Controller,
            bools.clone(),
            bool_invalid(),
        ),
        (
            "startup.delay-ms",
            int(1500),
            SettingType::Integer { min: 0, max: 15000 },
            A,
            Controller,
            vec![int(0), int(1), int(1500), int(14999), int(15000)],
            int_invalid(0, 15000),
        ),
        (
            "startup.open-settings",
            b(false),
            boolean_type(),
            A,
            Controller,
            bools.clone(),
            bool_invalid(),
        ),
        (
            "recovery.max-retries",
            int(3),
            SettingType::Integer { min: 0, max: 5 },
            A,
            Controller,
            vec![int(0), int(1), int(3), int(4), int(5)],
            int_invalid(0, 5),
        ),
        (
            "recovery.window-seconds",
            int(300),
            SettingType::Integer { min: 30, max: 1800 },
            A,
            Controller,
            vec![int(30), int(31), int(300), int(1799), int(1800)],
            int_invalid(30, 1800),
        ),
        (
            "recovery.static-fallback",
            b(true),
            boolean_type(),
            A,
            Runtime,
            bools.clone(),
            bool_invalid(),
        ),
        (
            "diagnostics.overlay",
            b(false),
            boolean_type(),
            S,
            Runtime,
            bools.clone(),
            bool_invalid(),
        ),
        (
            "diagnostics.log-level",
            text("warn"),
            SettingType::Enum {
                values: ["error", "warn", "info", "debug"]
                    .iter()
                    .map(|v| (*v).into())
                    .collect(),
            },
            S,
            Controller,
            ["error", "warn", "info", "debug"].map(text).to_vec(),
            level_invalid,
        ),
        (
            "diagnostics.record-metrics",
            b(false),
            boolean_type(),
            S,
            Controller,
            bools,
            bool_invalid(),
        ),
    ]
}

fn own_source(scope: SettingScope) -> SettingSource {
    match scope {
        SettingScope::A => SettingSource::Application,
        SettingScope::S => SettingSource::Session,
        _ => unreachable!(),
    }
}

#[test]
fn descriptors_match_the_normative_registry_exactly() {
    let descriptors = startup_recovery_diagnostics_descriptors();
    let cases = cases();
    assert_eq!(descriptors.len(), 10);
    assert_eq!(descriptors.len(), cases.len());
    for (descriptor, (name, default, value_type, scope, invalidation, _, _)) in
        descriptors.iter().zip(&cases)
    {
        assert_eq!(descriptor.key().as_str(), *name);
        assert_eq!(descriptor.default(), default, "{name}");
        assert_eq!(descriptor.value_type(), value_type, "{name}");
        assert_eq!(descriptor.scope(), *scope, "{name}");
        assert_eq!(descriptor.phase(), SettingPhase::V1, "{name}");
        assert_eq!(descriptor.invalidation(), *invalidation, "{name}");
        assert_eq!(descriptor.capability(), None, "{name}");
        assert_eq!(
            descriptor.semantic_validator(),
            &SemanticValidator::None,
            "{name}"
        );
    }
}

#[test]
fn valid_values_resolve_and_invalid_values_fail_before_persistence() {
    let registry = registry();
    for (name, _, _, scope, _, valid, invalid) in cases() {
        for value in &valid {
            let mut layers = SettingLayers::default();
            layers.set(own_source(scope), key(name), value.clone());
            let resolved = resolve_settings(&registry, &layers, &Constraints::default())
                .unwrap_or_else(|error| panic!("{name} {value:?}: {error:?}"));
            let setting = resolved.get_str(name).unwrap();
            assert_eq!(setting.requested(), value, "{name}");
            assert_eq!(setting.effective(), value, "{name}");
        }
        for (value, violation) in &invalid {
            let mut layers = SettingLayers::default();
            layers.set(own_source(scope), key(name), value.clone());
            assert!(
                matches!(
                    resolve_settings(&registry, &layers, &Constraints::default()),
                    Err(ResolveError::InvalidValue { key: bad, violation: found })
                        if bad == key(name) && found == *violation
                ),
                "{name} {value:?}"
            );
            if scope == SettingScope::A {
                let directory = TestDirectory::new();
                let controller =
                    SettingsController::open(directory.config(), registry.clone()).unwrap();
                let before = controller.snapshot().unwrap();
                let result = controller.apply_batch(
                    before.revision(),
                    &[(key(name), SettingChange::Set(value.clone()))],
                );
                assert!(
                    matches!(
                        &result,
                        Err(ConfigError::InvalidPersistentValue { key: bad, violation: found })
                            if *bad == key(name) && found == violation
                    ),
                    "{name} {value:?}: {result:?}"
                );
                assert_eq!(controller.snapshot().unwrap().as_ref(), before.as_ref());
            }
        }
    }
}

#[test]
fn application_settings_persist_reopen_reset_and_reject_stale_revisions() {
    for (name, default, _, scope, _, valid, _) in cases() {
        if scope != SettingScope::A {
            continue;
        }
        let requested = valid
            .iter()
            .rev()
            .find(|value| **value != default)
            .cloned()
            .expect("alternate value");
        let directory = TestDirectory::new();
        let path = directory.config();
        let registry = registry();
        let controller = SettingsController::open(&path, registry.clone()).unwrap();
        let written = controller
            .apply_batch(0, &[(key(name), SettingChange::Set(requested.clone()))])
            .unwrap();
        assert_eq!(written.revision(), 1, "{name}");
        let resolved = written.effective().get_str(name).unwrap();
        assert_eq!(resolved.requested(), &requested, "{name}");
        assert_eq!(resolved.effective(), &requested, "{name}");
        assert_eq!(
            resolved.source(),
            Some(SettingSource::Application),
            "{name}"
        );

        assert!(matches!(
            controller.apply_batch(0, &[(key(name), SettingChange::Set(default.clone()))]),
            Err(ConfigError::Conflict {
                expected: 0,
                current: 1
            })
        ));
        assert_eq!(controller.snapshot().unwrap().as_ref(), written.as_ref());
        drop(controller);

        let reopened = SettingsController::open(&path, registry.clone()).unwrap();
        let persisted = reopened.snapshot().unwrap();
        assert_eq!(persisted.overrides().get(&key(name)), Some(&requested));
        let reset = reopened
            .apply_batch(1, &[(key(name), SettingChange::Reset)])
            .unwrap();
        assert!(!reset.overrides().contains_key(&key(name)), "{name}");
        let value = reset.effective().get_str(name).unwrap();
        assert_eq!(value.requested(), &default, "{name}");
        assert_eq!(value.source(), None, "{name}");
        drop(reopened);

        let again = SettingsController::open(&path, registry).unwrap();
        let snapshot = again.snapshot().unwrap();
        assert_eq!(snapshot.revision(), 2, "{name}");
        assert!(!snapshot.overrides().contains_key(&key(name)), "{name}");
    }
}

#[test]
fn session_diagnostics_are_never_persisted_and_leave_state_and_file_unchanged() {
    let directory = TestDirectory::new();
    let path = directory.config();
    let controller = SettingsController::open(&path, registry()).unwrap();
    let seeded = controller
        .apply_batch(
            0,
            &[(key("startup.delay-ms"), SettingChange::Set(int(2000)))],
        )
        .unwrap();
    let bytes = fs::read(&path).unwrap();
    for (name, _, _, scope, _, valid, _) in cases() {
        if scope != SettingScope::S {
            continue;
        }
        for value in valid {
            let result = controller
                .apply_batch(seeded.revision(), &[(key(name), SettingChange::Set(value))]);
            assert!(
                matches!(&result, Err(ConfigError::SessionSettingCannotPersist(bad)) if *bad == key(name)),
                "{name}: {result:?}"
            );
        }
        let reset = controller.apply_batch(seeded.revision(), &[(key(name), SettingChange::Reset)]);
        assert!(
            matches!(reset, Err(ConfigError::SessionSettingCannotPersist(_))),
            "{name}"
        );
        assert_eq!(controller.snapshot().unwrap().as_ref(), seeded.as_ref());
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }
}

#[test]
fn partial_failure_in_a_mixed_batch_changes_no_active_state_or_file() {
    let directory = TestDirectory::new();
    let path = directory.config();
    let registry = registry();
    let controller = SettingsController::open(&path, registry.clone()).unwrap();
    let seeded = controller
        .apply_batch(
            0,
            &[(
                key("startup.autostart"),
                SettingChange::Set(SettingValue::Boolean(true)),
            )],
        )
        .unwrap();
    let bytes = fs::read(&path).unwrap();
    let mixes: [(&str, SettingValue); 2] = [
        ("recovery.max-retries", int(6)),
        ("diagnostics.overlay", SettingValue::Boolean(true)),
    ];
    for (bad_name, bad_value) in mixes {
        let result = controller.apply_batch(
            seeded.revision(),
            &[
                (key("startup.delay-ms"), SettingChange::Set(int(10))),
                (key(bad_name), SettingChange::Set(bad_value)),
            ],
        );
        assert!(result.is_err(), "{bad_name}");
        assert_eq!(controller.snapshot().unwrap().as_ref(), seeded.as_ref());
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }
    drop(controller);
    let reopened = SettingsController::open(&path, registry).unwrap();
    assert_eq!(reopened.snapshot().unwrap().as_ref(), seeded.as_ref());
}

#[test]
fn settings_are_never_package_requests_and_scope_sources_are_exclusive() {
    let registry = registry();
    for descriptor in startup_recovery_diagnostics_descriptors() {
        let scope = descriptor.scope();
        let allowed = own_source(scope);
        for source in [
            SettingSource::Package,
            SettingSource::Preset,
            SettingSource::Assignment,
            SettingSource::Application,
            SettingSource::Session,
        ] {
            let mut layers = SettingLayers::default();
            layers.set(
                source,
                descriptor.key().clone(),
                descriptor.default().clone(),
            );
            let result = resolve_settings(&registry, &layers, &Constraints::default());
            if source == allowed {
                assert!(result.is_ok(), "{} from {source:?}", descriptor.key());
            } else {
                assert!(
                    matches!(
                        result,
                        Err(ResolveError::UnauthorizedSource { key: ref denied, source: found, scope: found_scope })
                            if *denied == *descriptor.key() && found == source && found_scope == scope
                    ),
                    "{} from {source:?}",
                    descriptor.key()
                );
            }
        }
    }
}

#[test]
fn restore_policy_derives_from_effective_recovery_settings() {
    let registry = registry();
    let defaults = resolve_settings(
        &registry,
        &SettingLayers::default(),
        &Constraints::default(),
    )
    .unwrap();
    let policy = restore_policy(&defaults).unwrap();
    assert_eq!(policy.max_failures(), 3);
    assert_eq!(policy.window_millis(), 300_000);

    let mut layers = SettingLayers::default();
    layers.set(
        SettingSource::Application,
        key("recovery.max-retries"),
        int(0),
    );
    layers.set(
        SettingSource::Application,
        key("recovery.window-seconds"),
        int(1800),
    );
    let custom = resolve_settings(&registry, &layers, &Constraints::default()).unwrap();
    let policy = restore_policy(&custom).unwrap();
    assert_eq!(policy.max_failures(), 0);
    assert_eq!(policy.window_millis(), 1_800_000);

    let empty = resolve_settings(
        &Registry::empty(),
        &SettingLayers::default(),
        &Constraints::default(),
    )
    .unwrap();
    assert!(restore_policy(&empty).is_none());
}

fn legacy_scalar(value: &SettingValue) -> String {
    match value {
        SettingValue::Boolean(value) => value.to_string(),
        SettingValue::Integer(value) => value.to_string(),
        SettingValue::Number(value) => format!("{value:?}"),
        SettingValue::Text(value) => format!("{value:?}"),
    }
}

#[test]
fn synthetic_v1_migration_preserves_explicit_overrides_and_absence() {
    for (name, default, _, scope, _, valid, _) in cases() {
        if scope != SettingScope::A {
            continue;
        }
        for requested in [
            valid
                .iter()
                .rev()
                .find(|value| **value != default)
                .cloned()
                .unwrap(),
            default.clone(),
        ] {
            let directory = TestDirectory::new();
            let path = directory.config();
            let legacy = format!(
                "schema_version = 1\nrevision = 8\nsettings = {{ {name:?} = {} }}\n",
                legacy_scalar(&requested)
            );
            fs::write(&path, legacy.as_bytes()).unwrap();
            let migrated = SettingsController::open(&path, registry()).unwrap();
            let snapshot = migrated.snapshot().unwrap();
            assert_eq!(snapshot.revision(), 9, "{name}");
            assert_eq!(snapshot.overrides().get(&key(name)), Some(&requested));
            let resolved = snapshot.effective().get_str(name).unwrap();
            assert_eq!(resolved.requested(), &requested, "{name}");
            assert_eq!(
                resolved.source(),
                Some(SettingSource::Application),
                "{name}"
            );
            assert_eq!(
                fs::read(path.with_file_name("settings.toml.bak")).unwrap(),
                legacy.as_bytes()
            );
        }
    }

    // A session key in a persisted file is rejected rather than migrated.
    let directory = TestDirectory::new();
    let path = directory.config();
    fs::write(
        &path,
        b"schema_version = 1\nrevision = 1\nsettings = { \"diagnostics.overlay\" = true }\n",
    )
    .unwrap();
    let controller = SettingsController::open(&path, registry()).unwrap();
    assert!(matches!(
        controller.status().unwrap(),
        ascii_config::ControllerStatus::RepairRequired(_)
    ));
    assert!(controller.snapshot().unwrap().overrides().is_empty());

    let directory = TestDirectory::new();
    let path = directory.config();
    fs::write(&path, b"schema_version = 1\nrevision = 3\nsettings = {}\n").unwrap();
    let migrated = SettingsController::open(&path, registry()).unwrap();
    let snapshot = migrated.snapshot().unwrap();
    assert_eq!(snapshot.revision(), 4);
    assert!(snapshot.overrides().is_empty());
    for (name, default, ..) in cases() {
        let resolved = snapshot.effective().get_str(name).unwrap();
        assert_eq!(resolved.requested(), &default, "{name}");
        assert_eq!(resolved.source(), None, "{name}");
    }
}
