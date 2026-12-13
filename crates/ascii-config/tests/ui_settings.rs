//! CFG-012 evidence: accessibility and editor-only UI preference settings.

use std::{
    fs,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use ascii_config::{
    CloseBehavior, ConfigError, Constraints, InvalidationClass, LanguageFallback, Registry,
    ResolveError, SemanticValidator, SettingChange, SettingKey, SettingLayers, SettingPhase,
    SettingScope, SettingSource, SettingType, SettingValue, SettingsController, TypeViolation,
    accessibility_preference_active, close_behavior, multi_output_apply_needs_confirmation,
    resolve_language, resolve_settings, ui_descriptors,
};

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new() -> Self {
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("ascii-config-ui-{}-{sequence}", std::process::id()));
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
    SettingKey::new(name).expect("valid ui key")
}

fn registry() -> Arc<Registry> {
    Arc::new(Registry::new(ui_descriptors()).expect("valid CFG-012 registry"))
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
        InvalidationClass::Ui,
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
    use InvalidationClass::{Runtime, Scheduler, Ui};
    let mut flashes = boolean_case("accessibility.disable-flashes", true);
    flashes.3 = Runtime;
    let mut scale_invalid = vec![
        (num(0.7499), TypeViolation::OutOfRange),
        (num(2.5001), TypeViolation::OutOfRange),
        (num(0.0), TypeViolation::OutOfRange),
        (num(-1.0), TypeViolation::OutOfRange),
        (SettingValue::Integer(1), TypeViolation::WrongType),
        (SettingValue::Boolean(true), TypeViolation::WrongType),
        (text("1"), TypeViolation::WrongType),
    ];
    scale_invalid.extend(non_finite());
    let mut fps = integer_case("ui.preview-fps", 20, (1, 60), Scheduler);
    fps.3 = Scheduler;
    vec![
        enum_case(
            "accessibility.reduced-motion",
            "system",
            &["system", "on", "off"],
            Runtime,
        ),
        flashes,
        (
            "accessibility.ui-scale",
            num(1.0),
            SettingType::Number {
                min: 0.75,
                max: 2.5,
            },
            Ui,
            vec![num(0.75), num(1.0), num(2.0), num(2.5)],
            scale_invalid,
        ),
        enum_case(
            "accessibility.high-contrast",
            "system",
            &["system", "on", "off"],
            Ui,
        ),
        boolean_case("accessibility.preview-motion", false),
        enum_case("ui.theme", "system", &["system", "dark", "light"], Ui),
        (
            "ui.language",
            text("system"),
            SettingType::String { max_chars: 40 },
            Ui,
            ["system", "en", "en-US", "pt-BR", "zh-Hant-TW"]
                .map(text)
                .to_vec(),
            vec![
                (text(&"a".repeat(41)), TypeViolation::OutOfRange),
                (SettingValue::Boolean(true), TypeViolation::WrongType),
                (SettingValue::Integer(1), TypeViolation::WrongType),
                (num(1.0), TypeViolation::WrongType),
            ],
        ),
        boolean_case("ui.advanced-settings", false),
        enum_case(
            "ui.close-behavior",
            "background",
            &["background", "quit"],
            Ui,
        ),
        fps,
        boolean_case("ui.preview-auto-update", true),
        integer_case("ui.preview-debounce-ms", 120, (0, 1000), Ui),
        boolean_case("ui.confirm-multi-output-apply", true),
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
fn ui_descriptors_match_the_normative_registry_exactly() {
    let descriptors = ui_descriptors();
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
        let expected = if *name == "ui.language" {
            SemanticValidator::LocaleTag
        } else {
            SemanticValidator::None
        };
        assert_eq!(descriptor.semantic_validator(), &expected, "{name}");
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
fn malformed_locale_tags_fail_semantically_before_any_state_changes() {
    let registry = registry();
    for bad in [
        "",
        "e",
        "english",
        "en_US",
        "en-",
        "-en",
        "en--US",
        "en-US\n",
        "en\u{0}",
        "en-\u{e9}",
        "System",
        "12",
        "en-abcdefghi",
        "../etc",
        "en US",
    ] {
        let mut layers = SettingLayers::default();
        layers.set(SettingSource::Application, key("ui.language"), text(bad));
        assert!(
            matches!(
                resolve_settings(&registry, &layers, &Constraints::default()),
                Err(ResolveError::SemanticViolation { key: found, .. }) if found == key("ui.language")
            ),
            "{bad:?}"
        );
        let directory = TestDirectory::new();
        let path = directory.config();
        let controller = SettingsController::open(&path, registry.clone()).unwrap();
        let before = controller.snapshot().unwrap();
        assert!(
            controller
                .apply_batch(
                    before.revision(),
                    &[(key("ui.language"), SettingChange::Set(text(bad)))],
                )
                .is_err(),
            "{bad:?}"
        );
        assert_eq!(controller.snapshot().unwrap().as_ref(), before.as_ref());
        assert!(!path.exists() || SettingsController::open(&path, registry.clone()).is_ok());
    }
}

#[test]
fn every_ui_setting_persists_reopens_resets_and_rejects_stale_revisions() {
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
        .apply_batch(0, &[(key("ui.theme"), SettingChange::Set(text("dark")))])
        .unwrap();
    let bytes = fs::read(&path).unwrap();
    let result = controller.apply_batch(
        seeded.revision(),
        &[
            (
                key("accessibility.reduced-motion"),
                SettingChange::Set(text("on")),
            ),
            (
                key("ui.preview-fps"),
                SettingChange::Set(SettingValue::Integer(61)),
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

    // A semantically invalid locale in a mixed batch also changes nothing.
    assert!(
        controller
            .apply_batch(
                seeded.revision(),
                &[
                    (
                        key("ui.advanced-settings"),
                        SettingChange::Set(SettingValue::Boolean(true))
                    ),
                    (key("ui.language"), SettingChange::Set(text("en_US"))),
                ],
            )
            .is_err()
    );
    assert_eq!(controller.snapshot().unwrap().as_ref(), seeded.as_ref());
    assert_eq!(fs::read(&path).unwrap(), bytes);
    drop(controller);
    let reopened = SettingsController::open(&path, registry).unwrap();
    assert_eq!(reopened.snapshot().unwrap().as_ref(), seeded.as_ref());
}

#[test]
fn ui_settings_are_application_only_and_never_package_or_assignment_requests() {
    let registry = registry();
    for descriptor in ui_descriptors() {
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

fn effective_with(pairs: &[(&str, SettingValue)]) -> ascii_config::EffectiveSettings {
    let mut layers = SettingLayers::default();
    for (name, value) in pairs {
        layers.set(SettingSource::Application, key(name), value.clone());
    }
    resolve_settings(&registry(), &layers, &Constraints::default()).unwrap()
}

#[test]
fn system_preferences_follow_the_os_until_explicitly_overridden() {
    for name in [
        "accessibility.reduced-motion",
        "accessibility.high-contrast",
    ] {
        let default = effective_with(&[]);
        assert_eq!(
            accessibility_preference_active(&default, name, true),
            Some(true)
        );
        assert_eq!(
            accessibility_preference_active(&default, name, false),
            Some(false)
        );
        let on = effective_with(&[(name, text("on"))]);
        assert_eq!(
            accessibility_preference_active(&on, name, false),
            Some(true)
        );
        let off = effective_with(&[(name, text("off"))]);
        assert_eq!(
            accessibility_preference_active(&off, name, true),
            Some(false)
        );
    }
    let default = effective_with(&[]);
    assert_eq!(
        accessibility_preference_active(&default, "ui.theme", true),
        None
    );
    let empty = resolve_settings(
        &Registry::empty(),
        &SettingLayers::default(),
        &Constraints::default(),
    )
    .unwrap();
    assert_eq!(
        accessibility_preference_active(&empty, "accessibility.reduced-motion", true),
        None
    );
}

#[test]
fn ui_scale_and_artwork_related_settings_stay_independent() {
    let scaled = effective_with(&[("accessibility.ui-scale", num(2.0))]);
    let plain = effective_with(&[]);
    assert_eq!(
        scaled
            .get_str("accessibility.ui-scale")
            .unwrap()
            .effective(),
        &num(2.0)
    );
    // 200 percent scale touches no other setting: nothing else differs.
    for descriptor in ui_descriptors() {
        let name = descriptor.key().as_str();
        if name != "accessibility.ui-scale" {
            assert_eq!(
                scaled.get_str(name).unwrap().effective(),
                plain.get_str(name).unwrap().effective(),
                "{name}"
            );
        }
    }
    // Contrast is chrome-only: there is no artwork colour key in this fragment.
    assert!(
        ui_descriptors()
            .iter()
            .all(|d| !d.key().as_str().starts_with("color."))
    );
}

#[test]
fn unsupported_language_falls_back_visibly_without_rewriting_the_request() {
    let supported = ["en", "pt-BR", "de"];
    let unsupported = effective_with(&[("ui.language", text("ja-JP"))]);
    let resolution = resolve_language(&unsupported, &supported, "en-US", "en").unwrap();
    assert_eq!(resolution.requested(), "ja-JP");
    assert_eq!(resolution.effective(), "en");
    assert_eq!(
        resolution.fallback(),
        Some(&LanguageFallback::RequestedUnsupported)
    );
    // The stored request is untouched by the fallback.
    assert_eq!(
        unsupported.get_str("ui.language").unwrap().effective(),
        &text("ja-JP")
    );

    let system = effective_with(&[]);
    let by_system = resolve_language(&system, &supported, "de-AT", "en").unwrap();
    assert_eq!(
        (by_system.requested(), by_system.effective()),
        ("system", "de")
    );
    assert_eq!(by_system.fallback(), None);
    let system_unsupported = resolve_language(&system, &supported, "ko-KR", "en").unwrap();
    assert_eq!(system_unsupported.effective(), "en");
    assert_eq!(
        system_unsupported.fallback(),
        Some(&LanguageFallback::SystemLocaleUnsupported)
    );

    let exact = effective_with(&[("ui.language", text("PT-br"))]);
    let exact = resolve_language(&exact, &supported, "en", "en").unwrap();
    assert_eq!((exact.effective(), exact.fallback()), ("pt-BR", None));

    let empty = resolve_settings(
        &Registry::empty(),
        &SettingLayers::default(),
        &Constraints::default(),
    )
    .unwrap();
    assert_eq!(resolve_language(&empty, &supported, "en", "en"), None);
}

#[test]
fn background_close_explains_recovery_on_tray_less_hosts() {
    let default = effective_with(&[]);
    assert_eq!(close_behavior(&default), Some(CloseBehavior::Background));
    let tray = CloseBehavior::Background.explanation(true);
    let no_tray = CloseBehavior::Background.explanation(false);
    assert!(tray.contains("tray"));
    assert!(no_tray.contains("launch AsciiWall again"));
    assert!(no_tray.contains("no tray"));
    assert!(CloseBehavior::Quit.explanation(false).contains("quits"));
    let quit = effective_with(&[("ui.close-behavior", text("quit"))]);
    assert_eq!(close_behavior(&quit), Some(CloseBehavior::Quit));
}

#[test]
fn multi_output_apply_confirmation_never_makes_switching_an_apply() {
    let confirm = effective_with(&[]);
    let skip = effective_with(&[(
        "ui.confirm-multi-output-apply",
        SettingValue::Boolean(false),
    )]);
    // Only an explicit Apply to more than one output ever asks.
    assert_eq!(
        multi_output_apply_needs_confirmation(&confirm, true, 3),
        Some(true)
    );
    assert_eq!(
        multi_output_apply_needs_confirmation(&confirm, true, 1),
        Some(false)
    );
    assert_eq!(
        multi_output_apply_needs_confirmation(&confirm, false, 3),
        Some(false)
    );
    assert_eq!(
        multi_output_apply_needs_confirmation(&skip, true, 3),
        Some(false)
    );
    assert_eq!(
        multi_output_apply_needs_confirmation(&skip, false, 3),
        Some(false)
    );
}

#[test]
fn preview_budget_keys_are_separate_from_renderer_and_conversion_keys() {
    let names: Vec<_> = ui_descriptors()
        .iter()
        .map(|d| d.key().as_str().to_owned())
        .collect();
    assert!(
        names
            .iter()
            .all(|name| name.starts_with("ui.") || name.starts_with("accessibility."))
    );
    let registry = registry();
    let fps = registry.get_str("ui.preview-fps").unwrap();
    assert_eq!(fps.invalidation(), InvalidationClass::Scheduler);
    let debounce = registry.get_str("ui.preview-debounce-ms").unwrap();
    assert_eq!(debounce.default(), &SettingValue::Integer(120));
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
