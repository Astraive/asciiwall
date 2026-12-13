//! CFG-013 evidence: local storage, cache and library policy settings.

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
    SettingType, SettingValue, SettingsController, TypeViolation, resolve_settings,
    storage_library_descriptors,
};

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new() -> Self {
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "ascii-config-storage-library-{}-{sequence}",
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
    SettingKey::new(name).expect("valid storage/library key")
}

fn registry() -> Arc<Registry> {
    Arc::new(Registry::new(storage_library_descriptors()).expect("valid CFG-013 registry"))
}

fn text(value: &str) -> SettingValue {
    SettingValue::text(value)
}

fn num(value: f64) -> SettingValue {
    SettingValue::number(value).unwrap()
}

fn int(value: i64) -> SettingValue {
    SettingValue::Integer(value)
}

fn boolean_invalid() -> Vec<(SettingValue, TypeViolation)> {
    vec![
        (text("true"), TypeViolation::WrongType),
        (text(""), TypeViolation::WrongType),
        (int(0), TypeViolation::WrongType),
        (int(1), TypeViolation::WrongType),
        (num(1.0), TypeViolation::WrongType),
    ]
}

fn integer_case(name: &'static str, default: i64, min: i64, max: i64) -> Case {
    (
        name,
        int(default),
        SettingType::Integer { min, max },
        InvalidationClass::Controller,
        vec![int(min), int(default), int(max), int(min + (max - min) / 2)],
        vec![
            (int(min - 1), TypeViolation::OutOfRange),
            (int(max + 1), TypeViolation::OutOfRange),
            (int(i64::MAX), TypeViolation::OutOfRange),
            (int(i64::MIN), TypeViolation::OutOfRange),
            (num(default as f64), TypeViolation::WrongType),
            (SettingValue::Number(f64::NAN), TypeViolation::WrongType),
            (
                SettingValue::Number(f64::INFINITY),
                TypeViolation::WrongType,
            ),
            (text(&default.to_string()), TypeViolation::WrongType),
            (SettingValue::Boolean(true), TypeViolation::WrongType),
        ],
    )
}

fn boolean_case(name: &'static str, default: bool, invalidation: InvalidationClass) -> Case {
    (
        name,
        SettingValue::Boolean(default),
        SettingType::Boolean,
        invalidation,
        vec![SettingValue::Boolean(true), SettingValue::Boolean(false)],
        boolean_invalid(),
    )
}

/// (key, default, type, change class, valid values incl. boundaries, invalid values)
type Case = (
    &'static str,
    SettingValue,
    SettingType,
    InvalidationClass,
    Vec<SettingValue>,
    Vec<(SettingValue, TypeViolation)>,
);

fn cases() -> Vec<Case> {
    use InvalidationClass::{Controller, Ui};
    vec![
        boolean_case("storage.copy-imported-media", false, Controller),
        integer_case("storage.cache-budget-mib", 2048, 64, 32768),
        integer_case("storage.cache-max-age-days", 30, 1, 365),
        boolean_case("storage.keep-import-original", true, Controller),
        boolean_case("storage.watch-local-sources", false, Controller),
        integer_case("storage.watch-debounce-ms", 300, 50, 5000),
        integer_case("storage.log-retention-days", 7, 1, 30),
        integer_case("storage.log-budget-mib", 20, 1, 100),
        (
            "library.online-catalog",
            text("disabled"),
            SettingType::Enum {
                values: ["disabled", "manual"].map(Into::into).to_vec(),
            },
            Controller,
            vec![text("disabled"), text("manual")],
            vec![
                (text("automatic"), TypeViolation::NotAllowed),
                (text("auto"), TypeViolation::NotAllowed),
                (text(""), TypeViolation::NotAllowed),
                (text("Manual"), TypeViolation::NotAllowed),
                (text("manual\n"), TypeViolation::NotAllowed),
                (text(&"x".repeat(4096)), TypeViolation::NotAllowed),
                (SettingValue::Boolean(true), TypeViolation::WrongType),
                (int(0), TypeViolation::WrongType),
                (num(1.0), TypeViolation::WrongType),
            ],
        ),
        boolean_case("library.show-incompatible", true, Ui),
        boolean_case("library.download-confirmation", true, Controller),
        boolean_case("library.retain-previous-version", true, Controller),
        boolean_case("library.apply-after-import", false, Controller),
    ]
}

#[test]
fn storage_library_descriptors_match_the_normative_registry_exactly() {
    let descriptors = storage_library_descriptors();
    let cases = cases();
    assert_eq!(descriptors.len(), 13);
    assert_eq!(descriptors.len(), cases.len());
    for (descriptor, (name, default, value_type, invalidation, _, _)) in
        descriptors.iter().zip(&cases)
    {
        assert_eq!(descriptor.key().as_str(), *name);
        assert_eq!(descriptor.default(), default, "{name}");
        assert_eq!(descriptor.value_type(), value_type, "{name}");
        assert_eq!(descriptor.scope(), SettingScope::A, "{name}");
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
fn defaults_resolve_with_no_source_and_no_background_catalog() {
    let registry = registry();
    let resolved = resolve_settings(
        &registry,
        &SettingLayers::default(),
        &Constraints::default(),
    )
    .unwrap();
    for (name, default, _, _, _, _) in cases() {
        let setting = resolved.get_str(name).unwrap();
        assert_eq!(setting.requested(), &default, "{name}");
        assert_eq!(setting.effective(), &default, "{name}");
        assert_eq!(setting.source(), None, "{name}");
    }
    // Import is not activation; the online catalog is disabled by default.
    assert_eq!(
        resolved
            .get_str("library.apply-after-import")
            .unwrap()
            .effective(),
        &SettingValue::Boolean(false)
    );
    assert_eq!(
        resolved
            .get_str("library.online-catalog")
            .unwrap()
            .effective(),
        &text("disabled")
    );
}

#[test]
fn valid_values_resolve_and_invalid_values_fail_before_persistence() {
    let registry = registry();
    for (name, _, _, _, valid, invalid) in cases() {
        for value in &valid {
            let mut layers = SettingLayers::default();
            layers.set(SettingSource::Application, key(name), value.clone());
            let resolved = resolve_settings(&registry, &layers, &Constraints::default())
                .unwrap_or_else(|error| panic!("{name} {value:?}: {error:?}"));
            let setting = resolved.get_str(name).unwrap();
            assert_eq!(setting.requested(), value, "{name}");
            assert_eq!(setting.effective(), value, "{name}");
        }
        for (value, violation) in &invalid {
            let mut layers = SettingLayers::default();
            layers.set(SettingSource::Application, key(name), value.clone());
            assert!(
                matches!(
                    resolve_settings(&registry, &layers, &Constraints::default()),
                    Err(ResolveError::InvalidValue { key: bad, violation: found })
                        if bad == key(name) && found == *violation
                ),
                "{name} {value:?}"
            );

            let directory = TestDirectory::new();
            let path = directory.config();
            let controller = SettingsController::open(&path, registry.clone()).unwrap();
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

#[test]
fn every_setting_persists_reopens_resets_and_rejects_stale_revisions() {
    for (name, default, _, _, valid, _) in cases() {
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
fn partial_failure_in_a_mixed_batch_changes_no_active_state_or_file() {
    let directory = TestDirectory::new();
    let path = directory.config();
    let registry = registry();
    let controller = SettingsController::open(&path, registry.clone()).unwrap();
    let seeded = controller
        .apply_batch(
            0,
            &[(
                key("storage.cache-budget-mib"),
                SettingChange::Set(int(4096)),
            )],
        )
        .unwrap();
    let bytes = fs::read(&path).unwrap();
    let result = controller.apply_batch(
        seeded.revision(),
        &[
            (
                key("library.apply-after-import"),
                SettingChange::Set(SettingValue::Boolean(true)),
            ),
            (key("storage.log-budget-mib"), SettingChange::Set(int(101))),
        ],
    );
    assert!(matches!(
        result,
        Err(ConfigError::InvalidPersistentValue {
            violation: TypeViolation::OutOfRange,
            ..
        })
    ));
    assert_eq!(controller.snapshot().unwrap().as_ref(), seeded.as_ref());
    assert_eq!(fs::read(&path).unwrap(), bytes);
    drop(controller);
    let reopened = SettingsController::open(&path, registry).unwrap();
    assert_eq!(reopened.snapshot().unwrap().as_ref(), seeded.as_ref());
}

#[test]
fn settings_are_application_only_never_package_preset_assignment_or_session() {
    let registry = registry();
    for descriptor in storage_library_descriptors() {
        for source in [
            SettingSource::Package,
            SettingSource::Preset,
            SettingSource::Assignment,
            SettingSource::Session,
        ] {
            let mut layers = SettingLayers::default();
            layers.set(
                source,
                descriptor.key().clone(),
                descriptor.default().clone(),
            );
            assert!(
                matches!(
                    resolve_settings(&registry, &layers, &Constraints::default()),
                    Err(ResolveError::UnauthorizedSource { key: denied, source: found, scope: SettingScope::A })
                        if denied == *descriptor.key() && found == source
                ),
                "{} from {source:?}",
                descriptor.key()
            );
        }
        let mut layers = SettingLayers::default();
        layers.set(
            SettingSource::Application,
            descriptor.key().clone(),
            descriptor.default().clone(),
        );
        assert!(resolve_settings(&registry, &layers, &Constraints::default()).is_ok());
    }
}

#[test]
fn a_package_layer_cannot_shadow_an_application_value() {
    let registry = registry();
    let mut layers = SettingLayers::default();
    layers.set(
        SettingSource::Application,
        key("library.online-catalog"),
        text("manual"),
    );
    layers.set(
        SettingSource::Package,
        key("library.online-catalog"),
        text("disabled"),
    );
    assert!(matches!(
        resolve_settings(&registry, &layers, &Constraints::default()),
        Err(ResolveError::UnauthorizedSource {
            source: SettingSource::Package,
            scope: SettingScope::A,
            ..
        })
    ));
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
    for (name, default, _, _, valid, _) in cases() {
        // Explicit override, including an explicit value equal to the default.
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

    let directory = TestDirectory::new();
    let path = directory.config();
    fs::write(&path, b"schema_version = 1\nrevision = 3\nsettings = {}\n").unwrap();
    let migrated = SettingsController::open(&path, registry()).unwrap();
    let snapshot = migrated.snapshot().unwrap();
    assert_eq!(snapshot.revision(), 4);
    assert!(snapshot.overrides().is_empty());
    for (name, default, _, _, _, _) in cases() {
        let resolved = snapshot.effective().get_str(name).unwrap();
        assert_eq!(resolved.requested(), &default, "{name}");
        assert_eq!(resolved.source(), None, "{name}");
    }
}
