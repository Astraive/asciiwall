//! CFG-016 evidence: reserved later audio, signal and playlist control contracts.

use std::{
    fs,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use ascii_config::{
    ConfigError, Constraints, InvalidationClass, NextEntry, Registry, ResolveError,
    SemanticValidator, SettingChange, SettingKey, SettingLayers, SettingPhase, SettingScope,
    SettingSource, SettingType, SettingValue, SettingsController, TypeViolation,
    later_control_descriptors, next_playlist_entry, planning_state, resolve_settings,
};

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new() -> Self {
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "ascii-config-later-{}-{sequence}",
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
    SettingKey::new(name).expect("valid later key")
}

fn registry() -> Arc<Registry> {
    Arc::new(Registry::new(later_control_descriptors()).expect("valid CFG-016 registry"))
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

fn enum_invalid(first: &str) -> Vec<(SettingValue, TypeViolation)> {
    vec![
        (text("unknown"), TypeViolation::NotAllowed),
        (text(""), TypeViolation::NotAllowed),
        (text(&first.to_uppercase()), TypeViolation::NotAllowed),
        (text(&format!("{first}\u{0}")), TypeViolation::NotAllowed),
        (text(&format!("{first}\n")), TypeViolation::NotAllowed),
        (text(&"x".repeat(4096)), TypeViolation::NotAllowed),
        (SettingValue::Boolean(true), TypeViolation::WrongType),
        (SettingValue::Integer(1), TypeViolation::WrongType),
        (num(1.0), TypeViolation::WrongType),
    ]
}

fn boolean_invalid() -> Vec<(SettingValue, TypeViolation)> {
    vec![
        (text("true"), TypeViolation::WrongType),
        (SettingValue::Integer(0), TypeViolation::WrongType),
        (SettingValue::Integer(1), TypeViolation::WrongType),
        (num(1.0), TypeViolation::WrongType),
    ]
}

fn non_finite() -> Vec<(SettingValue, TypeViolation)> {
    vec![
        (SettingValue::Number(f64::NAN), TypeViolation::NonFinite),
        (
            SettingValue::Number(f64::INFINITY),
            TypeViolation::NonFinite,
        ),
        (
            SettingValue::Number(f64::NEG_INFINITY),
            TypeViolation::NonFinite,
        ),
    ]
}

fn integer_case(
    name: &'static str,
    default: i64,
    (min, max): (i64, i64),
    invalidation: InvalidationClass,
) -> Case {
    let mut invalid = vec![
        (SettingValue::Integer(min - 1), TypeViolation::OutOfRange),
        (SettingValue::Integer(max + 1), TypeViolation::OutOfRange),
        (SettingValue::Integer(i64::MAX), TypeViolation::OutOfRange),
        (SettingValue::Integer(i64::MIN), TypeViolation::OutOfRange),
        (num(default as f64), TypeViolation::WrongType),
        (SettingValue::Boolean(true), TypeViolation::WrongType),
        (text("8"), TypeViolation::WrongType),
    ];
    invalid.extend(
        non_finite()
            .into_iter()
            .map(|(value, _)| (value, TypeViolation::WrongType)),
    );
    (
        name,
        SettingValue::Integer(default),
        SettingType::Integer { min, max },
        invalidation,
        vec![
            SettingValue::Integer(min),
            SettingValue::Integer(max),
            SettingValue::Integer(default),
            SettingValue::Integer(min + 1),
            SettingValue::Integer(max - 1),
        ],
        invalid,
    )
}

fn boolean_case(name: &'static str, default: bool) -> Case {
    (
        name,
        SettingValue::Boolean(default),
        SettingType::Boolean,
        InvalidationClass::Runtime,
        vec![SettingValue::Boolean(true), SettingValue::Boolean(false)],
        boolean_invalid(),
    )
}

fn enum_case(
    name: &'static str,
    default: &str,
    values: &[&str],
    invalidation: InvalidationClass,
) -> Case {
    (
        name,
        text(default),
        enum_values(values),
        invalidation,
        values.iter().copied().map(text).collect(),
        enum_invalid(values[0]),
    )
}

fn cases() -> Vec<Case> {
    let mut volume_invalid = vec![
        (num(-0.0001), TypeViolation::OutOfRange),
        (num(1.0001), TypeViolation::OutOfRange),
        (num(-1.0), TypeViolation::OutOfRange),
        (num(2.0), TypeViolation::OutOfRange),
        (SettingValue::Integer(1), TypeViolation::WrongType),
        (SettingValue::Boolean(true), TypeViolation::WrongType),
        (text("0.5"), TypeViolation::WrongType),
    ];
    volume_invalid.extend(non_finite());
    vec![
        boolean_case("audio.playback-enabled", false),
        (
            "audio.volume",
            num(0.0),
            SettingType::Number { min: 0.0, max: 1.0 },
            InvalidationClass::Runtime,
            vec![num(0.0), num(0.5), num(1.0), num(0.0001), num(0.9999)],
            volume_invalid,
        ),
        enum_case(
            "audio.analysis-source",
            "none",
            &["none", "selected-file", "system-loopback", "microphone"],
            InvalidationClass::Runtime,
        ),
        integer_case(
            "audio.smoothing-ms",
            120,
            (0, 2000),
            InvalidationClass::Runtime,
        ),
        boolean_case("signals.cpu.enabled", false),
        integer_case(
            "signals.cpu.interval-ms",
            1000,
            (250, 10000),
            InvalidationClass::Runtime,
        ),
        boolean_case("playlist.shuffle", false),
        integer_case(
            "playlist.entry-seconds",
            300,
            (10, 86400),
            InvalidationClass::Runtime,
        ),
    ]
}

fn alternate(default: &SettingValue, valid: &[SettingValue]) -> SettingValue {
    valid
        .iter()
        .rev()
        .find(|value| *value != default)
        .cloned()
        .expect("alternate value")
}

#[test]
fn later_descriptors_match_the_normative_registry_exactly() {
    let descriptors = later_control_descriptors();
    let cases = cases();
    assert_eq!(descriptors.len(), 8);
    assert_eq!(descriptors.len(), cases.len());
    for (descriptor, (name, default, value_type, invalidation, _, _)) in
        descriptors.iter().zip(&cases)
    {
        assert_eq!(descriptor.key().as_str(), *name);
        assert_eq!(descriptor.default(), default, "{name}");
        assert_eq!(descriptor.value_type(), value_type, "{name}");
        assert_eq!(descriptor.scope(), SettingScope::A, "{name}");
        assert_eq!(descriptor.phase(), SettingPhase::Later, "{name}");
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
fn every_later_setting_persists_reopens_resets_and_rejects_stale_revisions() {
    for (name, default, _, _, valid, _) in cases() {
        let requested = alternate(&default, &valid);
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
                key("audio.analysis-source"),
                SettingChange::Set(text("microphone")),
            )],
        )
        .unwrap();
    let bytes = fs::read(&path).unwrap();
    let result = controller.apply_batch(
        seeded.revision(),
        &[
            (
                key("playlist.shuffle"),
                SettingChange::Set(SettingValue::Boolean(true)),
            ),
            (key("audio.volume"), SettingChange::Set(num(1.5))),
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
fn later_settings_are_application_only_and_never_package_or_assignment_requests() {
    let registry = registry();
    for descriptor in later_control_descriptors() {
        for source in [
            SettingSource::Package,
            SettingSource::Preset,
            SettingSource::Assignment,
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
        // Not session state either: session requests are rejected, so these
        // never ride along as temporary overrides.
        let mut layers = SettingLayers::default();
        layers.set(
            SettingSource::Session,
            descriptor.key().clone(),
            descriptor.default().clone(),
        );
        assert!(matches!(
            resolve_settings(&registry, &layers, &Constraints::default()),
            Err(ResolveError::UnauthorizedSource { .. })
        ));
    }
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
        for requested in [alternate(&default, &valid), default.clone()] {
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

#[test]
fn v1_shows_unavailable_planning_state_without_altering_requests() {
    let registry = registry();
    for descriptor in later_control_descriptors() {
        let name = descriptor.key().as_str();
        let state = planning_state(name).unwrap_or_else(|| panic!("{name}"));
        assert!(!state.available, "{name}");
        assert!(state.reason.contains("later release"), "{name}");
        // A stored request is unchanged by (and independent of) the state.
        let requested = descriptor.default().clone();
        let mut layers = SettingLayers::default();
        layers.set(SettingSource::Application, key(name), requested.clone());
        let resolved = resolve_settings(&registry, &layers, &Constraints::default()).unwrap();
        assert_eq!(resolved.get_str(name).unwrap().requested(), &requested);
    }
    assert!(planning_state("ui.theme").is_none());
    assert!(
        planning_state("audio.volume")
            .unwrap()
            .reason
            .contains("muted")
    );
}

#[test]
fn defaults_keep_playback_muted_and_observers_off() {
    let registry = registry();
    let effective = resolve_settings(
        &registry,
        &SettingLayers::default(),
        &Constraints::default(),
    )
    .unwrap();
    let get = |name: &str| effective.get_str(name).unwrap().effective().clone();
    assert_eq!(get("audio.playback-enabled"), SettingValue::Boolean(false));
    assert_eq!(get("audio.volume"), num(0.0));
    assert_eq!(get("audio.analysis-source"), text("none"));
    assert_eq!(get("signals.cpu.enabled"), SettingValue::Boolean(false));
}

#[test]
fn playlist_with_all_or_some_invalid_entries_terminates_within_the_retry_bound() {
    let mut probes = 0;
    let all_invalid = next_playlist_entry(1000, None, 7, true, 3, |_| {
        probes += 1;
        false
    });
    assert_eq!(all_invalid, NextEntry::Exhausted);
    assert_eq!(probes, 4, "max_retries + 1 validations, not 1000");
    assert_eq!(
        next_playlist_entry(0, None, 1, true, 3, |_| true),
        NextEntry::Exhausted
    );
    // A valid entry within the bound is found by skipping invalid ones.
    let found = next_playlist_entry(5, Some(0), 0, false, 4, |index| index == 3);
    assert_eq!(found, NextEntry::Entry(3));
    // A valid entry beyond the retry bound is not chased.
    let missed = next_playlist_entry(5, Some(0), 0, false, 1, |index| index == 4);
    assert_eq!(missed, NextEntry::Exhausted);
}

#[test]
fn seeded_shuffle_is_deterministic_and_never_repeats_immediately_when_alternatives_exist() {
    for count in [2_usize, 3, 7] {
        let mut previous = None;
        let mut sequence = Vec::new();
        for step in 0..200_u64 {
            let NextEntry::Entry(index) =
                next_playlist_entry(count, previous, 42 + step, true, 0, |_| true)
            else {
                panic!("entry expected");
            };
            assert!(index < count);
            assert_ne!(Some(index), previous, "immediate repeat at step {step}");
            previous = Some(index);
            sequence.push(index);
        }
        let mut again = Vec::new();
        let mut previous = None;
        for step in 0..200_u64 {
            let NextEntry::Entry(index) =
                next_playlist_entry(count, previous, 42 + step, true, 0, |_| true)
            else {
                panic!("entry expected");
            };
            previous = Some(index);
            again.push(index);
        }
        assert_eq!(sequence, again, "same seed, same sequence");
        assert!(
            sequence
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                > 1
        );
    }
    // A sole entry may repeat; non-shuffle order is sequential.
    assert_eq!(
        next_playlist_entry(1, Some(0), 9, true, 0, |_| true),
        NextEntry::Entry(0)
    );
    assert_eq!(
        next_playlist_entry(3, Some(2), 9, false, 0, |_| true),
        NextEntry::Entry(0)
    );
}
