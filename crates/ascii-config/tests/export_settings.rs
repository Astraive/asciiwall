//! CFG-015 evidence: export job settings and independent job snapshots.

use std::{
    fs,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use ascii_config::{
    ConfigError, Constraints, ExportBindError, ExportJobSnapshot, ExportLimits, InvalidationClass,
    RationalTime, Registry, ResolveError, SemanticValidator, SettingChange, SettingKey,
    SettingLayers, SettingPhase, SettingScope, SettingSource, SettingType, SettingValue,
    SettingsController, TypeViolation, export_descriptors, resolve_settings,
};

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new() -> Self {
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "ascii-config-export-{}-{sequence}",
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
    SettingKey::new(name).expect("valid export key")
}

fn registry() -> Arc<Registry> {
    Arc::new(Registry::new(export_descriptors()).expect("valid CFG-015 registry"))
}

fn text(value: &str) -> SettingValue {
    SettingValue::text(value)
}

fn num(value: f64) -> SettingValue {
    SettingValue::number(value).unwrap()
}

/// (key, default, type, valid values incl. boundaries, invalid values)
type Case = (
    &'static str,
    SettingValue,
    SettingType,
    Vec<SettingValue>,
    Vec<(SettingValue, TypeViolation)>,
);

fn int(value: i64) -> SettingValue {
    SettingValue::Integer(value)
}

fn integer_case(name: &'static str, default: i64, min: i64, max: i64, mid: i64) -> Case {
    (
        name,
        int(default),
        SettingType::Integer { min, max },
        vec![int(min), int(default), int(mid), int(max)],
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
            (SettingValue::Boolean(true), TypeViolation::WrongType),
            (text(&default.to_string()), TypeViolation::WrongType),
        ],
    )
}

fn bool_case(name: &'static str, default: bool) -> Case {
    (
        name,
        SettingValue::Boolean(default),
        SettingType::Boolean,
        vec![SettingValue::Boolean(false), SettingValue::Boolean(true)],
        vec![
            (text("true"), TypeViolation::WrongType),
            (int(0), TypeViolation::WrongType),
            (int(1), TypeViolation::WrongType),
            (num(0.0), TypeViolation::WrongType),
        ],
    )
}

fn cases() -> Vec<Case> {
    vec![
        integer_case("export.columns", 240, 32, 1024, 500),
        integer_case("export.width-px", 1920, 64, 8192, 3840),
        integer_case("export.height-px", 1080, 64, 8192, 2160),
        integer_case("export.fps", 30, 1, 120, 60),
        bool_case("export.include-original", false),
        bool_case("export.overwrite", false),
        bool_case("export.deterministic", true),
    ]
}

#[test]
fn export_descriptors_match_the_normative_registry_exactly() {
    let descriptors = export_descriptors();
    let cases = cases();
    assert_eq!(descriptors.len(), cases.len());
    for (descriptor, (name, default, value_type, _, _)) in descriptors.iter().zip(&cases) {
        assert_eq!(descriptor.key().as_str(), *name);
        assert_eq!(descriptor.default(), default, "{name}");
        assert_eq!(descriptor.value_type(), value_type, "{name}");
        assert_eq!(descriptor.scope(), SettingScope::A, "{name}");
        assert_eq!(descriptor.phase(), SettingPhase::V1, "{name}");
        assert_eq!(descriptor.invalidation(), InvalidationClass::Job, "{name}");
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
    for (name, _, _, valid, invalid) in cases() {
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
            let outcome = resolve_settings(&registry, &layers, &Constraints::default());
            // NaN/Infinity are not integers or booleans: reported as wrong type.
            assert!(
                matches!(
                    &outcome,
                    Err(ResolveError::InvalidValue { key: bad, violation: found })
                        if *bad == key(name) && found == violation
                ),
                "{name} {value:?}: {outcome:?}"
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
fn every_export_setting_persists_reopens_resets_and_rejects_stale_revisions() {
    for (name, default, _, valid, _) in cases() {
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
        .apply_batch(0, &[(key("export.fps"), SettingChange::Set(int(60)))])
        .unwrap();
    let bytes = fs::read(&path).unwrap();
    let result = controller.apply_batch(
        seeded.revision(),
        &[
            (key("export.columns"), SettingChange::Set(int(64))),
            (key("export.width-px"), SettingChange::Set(int(8193))),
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
fn export_settings_are_application_only_and_never_portable() {
    let registry = registry();
    for descriptor in export_descriptors() {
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

fn limits() -> ExportLimits {
    ExportLimits {
        max_frame_pixels: 4096 * 4096,
        max_frame_bytes: 4096 * 4096 * 4,
        max_total_pixel_work: 1920 * 1080 * 900,
    }
}

fn resolved(overrides: &[(&str, SettingValue)]) -> ascii_config::EffectiveSettings {
    let mut layers = SettingLayers::default();
    for (name, value) in overrides {
        layers.set(SettingSource::Application, key(name), value.clone());
    }
    resolve_settings(&registry(), &layers, &Constraints::default()).unwrap()
}

#[test]
fn bind_copies_defaults_into_an_owned_snapshot() {
    let snapshot = ExportJobSnapshot::bind(&resolved(&[]), 10_000, &limits(), false).unwrap();
    assert_eq!(snapshot.columns(), 240);
    assert_eq!(snapshot.width_px(), 1920);
    assert_eq!(snapshot.height_px(), 1080);
    assert_eq!(snapshot.fps(), 30);
    assert_eq!(snapshot.frame_count(), 300);
    assert!(!snapshot.include_original());
    assert!(!snapshot.overwrite());
    assert!(snapshot.deterministic());
}

#[test]
fn per_axis_bounds_are_insufficient_total_pixels_memory_and_work_are_checked() {
    // 8192 x 8192 passes each axis bound but not the aggregate budget.
    let big = resolved(&[
        ("export.width-px", int(8192)),
        ("export.height-px", int(8192)),
    ]);
    assert!(matches!(
        ExportJobSnapshot::bind(&big, 1000, &limits(), false),
        Err(ExportBindError::FramePixelsExceeded { pixels, .. }) if pixels == 8192 * 8192
    ));
    let bytes_only = ExportLimits {
        max_frame_pixels: u64::MAX,
        ..limits()
    };
    assert!(matches!(
        ExportJobSnapshot::bind(&big, 1000, &bytes_only, false),
        Err(ExportBindError::FrameBytesExceeded { bytes, .. }) if bytes == 8192 * 8192 * 4
    ));
    // Work duration: 1 hour at 30 fps of 1080p exceeds the work cap.
    assert!(matches!(
        ExportJobSnapshot::bind(&resolved(&[]), 3_600_000, &limits(), false),
        Err(ExportBindError::WorkExceeded { .. })
    ));
    assert_eq!(
        ExportJobSnapshot::bind(&resolved(&[]), 0, &limits(), false),
        Err(ExportBindError::EmptyDuration)
    );
    // Exactly at the cap is accepted.
    let exact = ExportLimits {
        max_total_pixel_work: 1920 * 1080 * 30,
        ..limits()
    };
    assert!(ExportJobSnapshot::bind(&resolved(&[]), 1000, &exact, false).is_ok());
}

#[test]
fn original_inclusion_needs_review_and_overwrite_needs_consent() {
    let include = resolved(&[("export.include-original", SettingValue::Boolean(true))]);
    assert_eq!(
        ExportJobSnapshot::bind(&include, 1000, &limits(), false),
        Err(ExportBindError::OriginalRequiresRightsReview)
    );
    let reviewed = ExportJobSnapshot::bind(&include, 1000, &limits(), true).unwrap();
    assert!(reviewed.include_original());

    let refuse = ExportJobSnapshot::bind(&resolved(&[]), 1000, &limits(), false).unwrap();
    assert_eq!(
        refuse.check_destination(true),
        Err(ExportBindError::DestinationExists)
    );
    assert_eq!(refuse.check_destination(false), Ok(()));
    let allow = ExportJobSnapshot::bind(
        &resolved(&[("export.overwrite", SettingValue::Boolean(true))]),
        1000,
        &limits(),
        false,
    )
    .unwrap();
    assert_eq!(allow.check_destination(true), Ok(()));
}

#[test]
fn missing_descriptors_are_reported_not_defaulted() {
    let none = resolve_settings(
        &Registry::empty(),
        &SettingLayers::default(),
        &Constraints::default(),
    )
    .unwrap();
    assert_eq!(
        ExportJobSnapshot::bind(&none, 1000, &limits(), false),
        Err(ExportBindError::MissingOrMistyped("export.columns"))
    );
}

#[test]
fn frame_times_are_exact_reduced_rationals() {
    let at = |fps: i64, index: u64| {
        ExportJobSnapshot::bind(
            &resolved(&[("export.fps", int(fps))]),
            1000,
            &limits(),
            false,
        )
        .unwrap()
        .frame_time(index)
    };
    assert_eq!(
        at(30, 1),
        RationalTime {
            numerator: 1,
            denominator: 30
        }
    );
    assert_eq!(
        at(30, 45),
        RationalTime {
            numerator: 3,
            denominator: 2
        }
    );
    assert_eq!(
        at(30, 0),
        RationalTime {
            numerator: 0,
            denominator: 1
        }
    );
    assert_eq!(
        at(120, 1_000_000_007),
        RationalTime {
            numerator: 1_000_000_007,
            denominator: 120
        }
    );
}

#[test]
fn export_binding_never_touches_live_grid_or_fps_and_is_independent_of_later_changes() {
    // Live grid/FPS-style settings from another owner stay exactly as resolved.
    let mut all: Vec<_> = export_descriptors().into_iter().collect();
    all.extend(ascii_config::grid_font_descriptors().expect("grid descriptors"));
    let registry = Arc::new(Registry::new(all).expect("combined registry"));
    let directory = TestDirectory::new();
    let controller = SettingsController::open(directory.config(), registry).unwrap();
    let live = controller
        .apply_batch(
            0,
            &[(
                key("grid.columns"),
                SettingChange::Set(SettingValue::Integer(100)),
            )],
        )
        .unwrap();
    let export = controller
        .apply_batch(
            live.revision(),
            &[
                (key("export.columns"), SettingChange::Set(int(512))),
                (key("export.fps"), SettingChange::Set(int(60))),
            ],
        )
        .unwrap();
    assert_eq!(
        export
            .effective()
            .get_str("grid.columns")
            .unwrap()
            .effective(),
        &SettingValue::Integer(100)
    );
    let snapshot = ExportJobSnapshot::bind(export.effective(), 1000, &limits(), false).unwrap();
    assert_eq!((snapshot.columns(), snapshot.fps()), (512, 60));
    // Later edits do not alter the already bound job; the grid is unchanged.
    let after = controller
        .apply_batch(
            export.revision(),
            &[(key("export.columns"), SettingChange::Set(int(40)))],
        )
        .unwrap();
    assert_eq!(snapshot.columns(), 512);
    assert_eq!(
        after
            .effective()
            .get_str("grid.columns")
            .unwrap()
            .effective(),
        &SettingValue::Integer(100)
    );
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
    for (name, default, _, valid, _) in cases() {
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
    for (name, default, _, _, _) in cases() {
        let resolved = snapshot.effective().get_str(name).unwrap();
        assert_eq!(resolved.requested(), &default, "{name}");
        assert_eq!(resolved.source(), None, "{name}");
    }
}
