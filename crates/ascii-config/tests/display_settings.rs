//! CFG-010 evidence: local display assignment and diagnostic scaling settings.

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
    SettingType, SettingValue, SettingsController, TypeViolation, display_descriptors,
    effective_manual_scale, resolve_settings,
};

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new() -> Self {
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "ascii-config-display-{}-{sequence}",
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
    SettingKey::new(name).expect("valid display key")
}

fn registry() -> Arc<Registry> {
    Arc::new(Registry::new(display_descriptors()).expect("valid CFG-010 registry"))
}

fn text(value: &str) -> SettingValue {
    SettingValue::text(value)
}

fn num(value: f64) -> SettingValue {
    SettingValue::number(value).unwrap()
}

fn enum_values(values: &[&str]) -> SettingType {
    SettingType::Enum {
        values: values.iter().map(|value| (*value).into()).collect(),
    }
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

fn wrong_types(skip_text: bool) -> Vec<(SettingValue, TypeViolation)> {
    let mut cases = vec![
        (SettingValue::Boolean(true), TypeViolation::WrongType),
        (SettingValue::Integer(1), TypeViolation::WrongType),
    ];
    if !skip_text {
        cases.push((text("independent"), TypeViolation::WrongType));
    }
    cases
}

fn enum_invalid(
    extra_wrong: Vec<(SettingValue, TypeViolation)>,
) -> Vec<(SettingValue, TypeViolation)> {
    let mut cases = vec![
        (text("unknown"), TypeViolation::NotAllowed),
        (text(""), TypeViolation::NotAllowed),
        (text("Park"), TypeViolation::NotAllowed),
        (text("park\u{0}"), TypeViolation::NotAllowed),
        (text("park\n"), TypeViolation::NotAllowed),
        (text(&"x".repeat(4096)), TypeViolation::NotAllowed),
        (num(1.0), TypeViolation::WrongType),
    ];
    cases.extend(extra_wrong);
    cases
}

fn cases() -> Vec<Case> {
    use InvalidationClass::{Runtime, Surface};
    vec![
        (
            "display.assignment-mode",
            text("independent"),
            enum_values(&["independent", "mirror", "span", "synchronized"]),
            Surface,
            ["independent", "mirror", "span", "synchronized"]
                .map(text)
                .to_vec(),
            enum_invalid(wrong_types(true)),
        ),
        (
            "display.on-disconnect",
            text("park"),
            enum_values(&["park", "move-to-primary", "stop"]),
            Surface,
            ["park", "move-to-primary", "stop"].map(text).to_vec(),
            enum_invalid(wrong_types(true)),
        ),
        (
            "display.missing-source",
            text("keep-last"),
            enum_values(&["keep-last", "static-fallback", "stop"]),
            Runtime,
            ["keep-last", "static-fallback", "stop"].map(text).to_vec(),
            enum_invalid(wrong_types(true)),
        ),
        (
            "display.output-scale",
            text("auto"),
            enum_values(&["auto", "manual"]),
            Surface,
            ["auto", "manual"].map(text).to_vec(),
            enum_invalid(wrong_types(true)),
        ),
        (
            "display.manual-scale",
            num(1.0),
            SettingType::Number { min: 0.5, max: 4.0 },
            Surface,
            vec![num(0.5), num(1.0), num(2.75), num(4.0)],
            vec![
                (num(0.4999), TypeViolation::OutOfRange),
                (num(4.0001), TypeViolation::OutOfRange),
                (num(0.0), TypeViolation::OutOfRange),
                (num(-1.0), TypeViolation::OutOfRange),
                (SettingValue::Number(f64::NAN), TypeViolation::NonFinite),
                (
                    SettingValue::Number(f64::INFINITY),
                    TypeViolation::NonFinite,
                ),
                (
                    SettingValue::Number(f64::NEG_INFINITY),
                    TypeViolation::NonFinite,
                ),
                (SettingValue::Boolean(false), TypeViolation::WrongType),
                (SettingValue::Integer(2), TypeViolation::WrongType),
                (text("2"), TypeViolation::WrongType),
            ],
        ),
        (
            "display.safe-margin-px",
            SettingValue::Integer(0),
            SettingType::Integer { min: 0, max: 256 },
            Surface,
            vec![
                SettingValue::Integer(0),
                SettingValue::Integer(1),
                SettingValue::Integer(48),
                SettingValue::Integer(256),
            ],
            vec![
                (SettingValue::Integer(-1), TypeViolation::OutOfRange),
                (SettingValue::Integer(257), TypeViolation::OutOfRange),
                (SettingValue::Integer(i64::MAX), TypeViolation::OutOfRange),
                (SettingValue::Integer(i64::MIN), TypeViolation::OutOfRange),
                (num(1.0), TypeViolation::WrongType),
                (SettingValue::Boolean(true), TypeViolation::WrongType),
                (text("8"), TypeViolation::WrongType),
            ],
        ),
    ]
}

#[test]
fn display_descriptors_match_the_normative_registry_exactly() {
    let descriptors = display_descriptors();
    let cases = cases();
    assert_eq!(descriptors.len(), cases.len());
    for (descriptor, (name, default, value_type, invalidation, _, _)) in
        descriptors.iter().zip(&cases)
    {
        assert_eq!(descriptor.key().as_str(), *name);
        assert_eq!(descriptor.default(), default, "{name}");
        assert_eq!(descriptor.value_type(), value_type, "{name}");
        assert_eq!(descriptor.scope(), SettingScope::O, "{name}");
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
    for (name, _, _, _, valid, invalid) in cases() {
        for value in &valid {
            let mut layers = SettingLayers::default();
            layers.set(SettingSource::Assignment, key(name), value.clone());
            let resolved = resolve_settings(&registry, &layers, &Constraints::default())
                .unwrap_or_else(|error| panic!("{name} {value:?}: {error:?}"));
            let setting = resolved.get_str(name).unwrap();
            assert_eq!(setting.requested(), value, "{name}");
            assert_eq!(setting.effective(), value, "{name}");
        }
        for (value, violation) in &invalid {
            let mut layers = SettingLayers::default();
            layers.set(SettingSource::Assignment, key(name), value.clone());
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
fn every_display_setting_persists_reopens_resets_and_rejects_stale_revisions() {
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
        assert_eq!(resolved.source(), Some(SettingSource::Assignment), "{name}");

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
                key("display.assignment-mode"),
                SettingChange::Set(text("mirror")),
            )],
        )
        .unwrap();
    let bytes = fs::read(&path).unwrap();
    let result = controller.apply_batch(
        seeded.revision(),
        &[
            (
                key("display.on-disconnect"),
                SettingChange::Set(text("stop")),
            ),
            (
                key("display.safe-margin-px"),
                SettingChange::Set(SettingValue::Integer(257)),
            ),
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
fn display_settings_are_never_package_requests_and_never_application_requests() {
    let registry = registry();
    for descriptor in display_descriptors() {
        for source in [SettingSource::Package, SettingSource::Application] {
            let mut layers = SettingLayers::default();
            layers.set(
                source,
                descriptor.key().clone(),
                descriptor.default().clone(),
            );
            assert!(
                matches!(
                    resolve_settings(&registry, &layers, &Constraints::default()),
                    Err(ResolveError::UnauthorizedSource { key: denied, source: found, scope: SettingScope::O })
                        if denied == *descriptor.key() && found == source
                ),
                "{} from {source:?}",
                descriptor.key()
            );
        }
        // Session requests may resolve but are never persisted by the controller.
        let mut layers = SettingLayers::default();
        layers.set(
            SettingSource::Session,
            descriptor.key().clone(),
            descriptor.default().clone(),
        );
        assert!(resolve_settings(&registry, &layers, &Constraints::default()).is_ok());
    }
}

#[test]
fn manual_scale_applies_only_in_manual_mode_and_is_retained_in_auto() {
    let registry = registry();
    let mut layers = SettingLayers::default();
    layers.set(
        SettingSource::Assignment,
        key("display.manual-scale"),
        num(2.5),
    );
    let auto = resolve_settings(&registry, &layers, &Constraints::default()).unwrap();
    assert_eq!(effective_manual_scale(&auto), None);
    let retained = auto.get_str("display.manual-scale").unwrap();
    assert_eq!(retained.requested(), &num(2.5));
    assert_eq!(retained.effective(), &num(2.5));

    layers.set(
        SettingSource::Assignment,
        key("display.output-scale"),
        text("manual"),
    );
    let manual = resolve_settings(&registry, &layers, &Constraints::default()).unwrap();
    assert_eq!(effective_manual_scale(&manual), Some(2.5));

    let default_manual = {
        let mut layers = SettingLayers::default();
        layers.set(
            SettingSource::Assignment,
            key("display.output-scale"),
            text("manual"),
        );
        resolve_settings(&registry, &layers, &Constraints::default()).unwrap()
    };
    assert_eq!(effective_manual_scale(&default_manual), Some(1.0));

    let empty = Registry::empty();
    let none =
        resolve_settings(&empty, &SettingLayers::default(), &Constraints::default()).unwrap();
    assert_eq!(effective_manual_scale(&none), None);
}

#[test]
fn modes_are_explicit_and_never_inferred_from_equal_resolution() {
    // Resolution carries no output geometry, so defaults stay independent
    // whatever the outputs look like; mirror/span need an explicit request.
    let registry = registry();
    let resolved = resolve_settings(
        &registry,
        &SettingLayers::default(),
        &Constraints::default(),
    )
    .unwrap();
    let mode = resolved.get_str("display.assignment-mode").unwrap();
    assert_eq!(mode.effective(), &text("independent"));
    assert_eq!(mode.source(), None);
    let disconnect = resolved.get_str("display.on-disconnect").unwrap();
    assert_eq!(disconnect.effective(), &text("park"));
    let missing = resolved.get_str("display.missing-source").unwrap();
    assert_eq!(missing.effective(), &text("keep-last"));
    let margin = resolved.get_str("display.safe-margin-px").unwrap();
    assert_eq!(margin.effective(), &SettingValue::Integer(0));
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
            assert_eq!(resolved.source(), Some(SettingSource::Assignment), "{name}");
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
