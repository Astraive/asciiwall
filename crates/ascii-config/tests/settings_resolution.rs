use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Barrier,
        atomic::{AtomicU64, Ordering},
    },
    thread,
};

use ascii_config::{
    ConfigError, ConstraintReason, ConstraintRule, Constraints, ControllerStatus, DocumentError,
    EffectiveConstraint, InvalidationClass, MAX_CONFIG_BYTES, MAX_NESTING_DEPTH, Registry,
    RegistryError, ResolveError, SemanticValidator, SettingChange, SettingDescriptor,
    SettingFallback, SettingKey, SettingLayers, SettingPhase, SettingScope, SettingSource,
    SettingType, SettingValue, SettingsController, TypeViolation, effects_descriptors,
    effects_policy_constraints, privacy_descriptors, resolve_settings,
};

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new() -> Self {
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("ascii-config-{}-{sequence}", std::process::id()));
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

fn key(value: &str) -> SettingKey {
    SettingKey::new(value).expect("valid fixture setting key")
}

fn number(value: f64) -> SettingValue {
    SettingValue::number(value).expect("finite fixture number")
}

fn descriptor(
    name: &str,
    default: SettingValue,
    value_type: SettingType,
    scope: SettingScope,
    capability: Option<&str>,
    invalidation: InvalidationClass,
    semantic_validator: SemanticValidator,
) -> SettingDescriptor {
    SettingDescriptor::new(
        key(name),
        default,
        value_type,
        scope,
        SettingPhase::V1,
        capability,
        invalidation,
        semantic_validator,
    )
    .expect("valid test descriptor")
}

fn registry() -> Arc<Registry> {
    Arc::new(
        Registry::new(
            [
                descriptor(
                    "grid.columns",
                    SettingValue::Integer(240),
                    SettingType::Integer { min: 32, max: 1024 },
                    SettingScope::P,
                    None,
                    InvalidationClass::Conversion,
                    SemanticValidator::None,
                ),
                descriptor(
                    "playback.fps",
                    SettingValue::Integer(30),
                    SettingType::Integer { min: 1, max: 120 },
                    SettingScope::P,
                    None,
                    InvalidationClass::Scheduler,
                    SemanticValidator::None,
                ),
                descriptor(
                    "conversion.brightness",
                    number(0.0),
                    SettingType::Number {
                        min: -1.0,
                        max: 1.0,
                    },
                    SettingScope::P,
                    None,
                    InvalidationClass::Conversion,
                    SemanticValidator::None,
                ),
                descriptor(
                    "conversion.gamma",
                    number(1.0),
                    SettingType::Number { min: 0.1, max: 5.0 },
                    SettingScope::P,
                    None,
                    InvalidationClass::Conversion,
                    SemanticValidator::None,
                ),
                descriptor(
                    "visibility.covered-threshold",
                    number(0.98),
                    SettingType::Number { min: 0.5, max: 1.0 },
                    SettingScope::A,
                    Some("window-rectangles"),
                    InvalidationClass::Runtime,
                    SemanticValidator::None,
                ),
                descriptor(
                    "visibility.resume-threshold",
                    number(0.9),
                    SettingType::Number {
                        min: 0.0,
                        max: 0.99,
                    },
                    SettingScope::A,
                    Some("window-rectangles"),
                    InvalidationClass::Runtime,
                    SemanticValidator::LessThan(key("visibility.covered-threshold")),
                ),
                descriptor(
                    "diagnostics.overlay",
                    SettingValue::Boolean(false),
                    SettingType::Boolean,
                    SettingScope::S,
                    None,
                    InvalidationClass::Runtime,
                    SemanticValidator::None,
                ),
            ]
            .into_iter()
            .chain(privacy_descriptors()),
        )
        .expect("valid test registry"),
    )
}

fn read_status(path: &Path) -> ControllerStatus {
    SettingsController::open(path, registry())
        .expect("open config")
        .status()
        .expect("read controller status")
}

#[test]
fn registry_metadata_and_range_endpoints_are_exact() {
    let registry = registry();
    let columns = registry
        .get_str("grid.columns")
        .expect("columns descriptor");
    assert_eq!(columns.scope(), SettingScope::P);
    assert_eq!(columns.phase(), SettingPhase::V1);
    assert_eq!(columns.invalidation(), InvalidationClass::Conversion);
    assert_eq!(columns.default(), &SettingValue::Integer(240));
    assert_eq!(
        columns.value_type(),
        &SettingType::Integer { min: 32, max: 1024 }
    );
    let pointer = registry
        .get_str("privacy.pointer-observation")
        .expect("pointer descriptor");
    assert_eq!(pointer.capability(), Some("pointer-position"));
    assert_eq!(
        pointer.semantic_validator(),
        &SemanticValidator::UnavailableFallback(SettingFallback::Boolean(false))
    );
    let resume = registry
        .get_str("visibility.resume-threshold")
        .expect("resume threshold descriptor");
    assert_eq!(
        resume.semantic_validator(),
        &SemanticValidator::LessThan(key("visibility.covered-threshold"))
    );

    for value in [32, 1024] {
        let mut layers = SettingLayers::default();
        layers.set(
            SettingSource::Package,
            key("grid.columns"),
            SettingValue::Integer(value),
        );
        assert!(resolve_settings(&registry, &layers, &Constraints::default()).is_ok());
    }
    for value in [31, 1025, i64::MAX] {
        let mut layers = SettingLayers::default();
        layers.set(
            SettingSource::Package,
            key("grid.columns"),
            SettingValue::Integer(value),
        );
        assert!(matches!(
            resolve_settings(&registry, &layers, &Constraints::default()),
            Err(ResolveError::InvalidValue {
                violation: TypeViolation::OutOfRange,
                ..
            })
        ));
    }
    for value in -32..=1088 {
        let mut layers = SettingLayers::default();
        layers.set(
            SettingSource::Package,
            key("grid.columns"),
            SettingValue::Integer(value),
        );
        assert_eq!(
            resolve_settings(&registry, &layers, &Constraints::default()).is_ok(),
            (32..=1024).contains(&value),
        );
    }
}

#[test]
fn package_scope_cannot_enable_pointer_observation() {
    let mut layers = SettingLayers::default();
    layers.set(
        SettingSource::Package,
        key("privacy.pointer-observation"),
        SettingValue::Boolean(true),
    );
    assert!(matches!(
        resolve_settings(&registry(), &layers, &Constraints::default()),
        Err(ResolveError::UnauthorizedSource {
            source: SettingSource::Package,
            scope: SettingScope::A,
            ..
        })
    ));
}

#[test]
fn cfg009_privacy_descriptors_match_the_normative_registry() {
    type PrivacyDescriptorMetadata = (
        &'static str,
        SettingValue,
        SettingType,
        Option<&'static str>,
        InvalidationClass,
        SemanticValidator,
    );
    let expected: [PrivacyDescriptorMetadata; 10] = [
        (
            "privacy.pointer-observation",
            SettingValue::Boolean(false),
            SettingType::Boolean,
            Some("pointer-position"),
            InvalidationClass::Observer,
            SemanticValidator::UnavailableFallback(SettingFallback::Boolean(false)),
        ),
        (
            "privacy.button-observation",
            SettingValue::Boolean(false),
            SettingType::Boolean,
            Some("pointer-buttons"),
            InvalidationClass::Observer,
            SemanticValidator::UnavailableFallback(SettingFallback::Boolean(false)),
        ),
        (
            "privacy.window-observation",
            SettingValue::Boolean(false),
            SettingType::Boolean,
            Some("window-state"),
            InvalidationClass::Observer,
            SemanticValidator::UnavailableFallback(SettingFallback::Boolean(false)),
        ),
        (
            "privacy.interaction-scope",
            SettingValue::text("desktop-only"),
            SettingType::Enum {
                values: vec![Arc::from("desktop-only"), Arc::from("global-observed")],
            },
            Some("pointer-position"),
            InvalidationClass::Observer,
            SemanticValidator::UnavailableFallback(SettingFallback::Text("desktop-only".into())),
        ),
        (
            "privacy.observe-right-click",
            SettingValue::Boolean(false),
            SettingType::Boolean,
            Some("pointer-buttons"),
            InvalidationClass::Observer,
            SemanticValidator::UnavailableFallback(SettingFallback::Boolean(false)),
        ),
        (
            "privacy.observe-middle-click",
            SettingValue::Boolean(false),
            SettingType::Boolean,
            Some("pointer-buttons"),
            InvalidationClass::Observer,
            SemanticValidator::UnavailableFallback(SettingFallback::Boolean(false)),
        ),
        (
            "privacy.observe-wheel",
            SettingValue::Boolean(false),
            SettingType::Boolean,
            Some("pointer-buttons"),
            InvalidationClass::Observer,
            SemanticValidator::UnavailableFallback(SettingFallback::Boolean(false)),
        ),
        (
            "privacy.network-enabled",
            SettingValue::Boolean(false),
            SettingType::Boolean,
            None,
            InvalidationClass::Controller,
            SemanticValidator::None,
        ),
        (
            "privacy.diagnostics-detail",
            SettingValue::text("redacted"),
            SettingType::Enum {
                values: vec![
                    Arc::from("minimal"),
                    Arc::from("redacted"),
                    Arc::from("explicit-full"),
                ],
            },
            None,
            InvalidationClass::Controller,
            SemanticValidator::None,
        ),
        (
            "privacy.crash-upload",
            SettingValue::Boolean(false),
            SettingType::Boolean,
            None,
            InvalidationClass::Controller,
            SemanticValidator::MustBeFalse,
        ),
    ];

    let registry = Registry::new(privacy_descriptors()).unwrap();
    assert_eq!(registry.len(), expected.len());
    for (name, default, value_type, capability, invalidation, semantic) in expected {
        let descriptor = registry.get_str(name).expect("privacy descriptor");
        assert_eq!(descriptor.default(), &default, "{name}");
        assert_eq!(descriptor.value_type(), &value_type, "{name}");
        assert_eq!(descriptor.scope(), SettingScope::A, "{name}");
        assert_eq!(descriptor.phase(), SettingPhase::V1, "{name}");
        assert_eq!(descriptor.capability(), capability, "{name}");
        assert_eq!(descriptor.invalidation(), invalidation, "{name}");
        assert_eq!(descriptor.semantic_validator(), &semantic, "{name}");
    }
}

#[test]
fn registry_rejects_unavailable_fallback_with_wrong_type() {
    let descriptor = descriptor(
        "privacy.invalid-fallback",
        SettingValue::Boolean(false),
        SettingType::Boolean,
        SettingScope::A,
        None,
        InvalidationClass::Observer,
        SemanticValidator::UnavailableFallback(SettingFallback::Text("false".into())),
    );
    assert!(matches!(
        Registry::new([descriptor]),
        Err(RegistryError::IncompatibleSemanticHook(found))
            if found == key("privacy.invalid-fallback")
    ));
}

#[test]
fn privacy_requests_are_application_only_and_independent() {
    let registry = Registry::new(privacy_descriptors()).unwrap();
    let mut layers = SettingLayers::default();
    layers.set(
        SettingSource::Application,
        key("privacy.pointer-observation"),
        SettingValue::Boolean(true),
    );
    let resolved = resolve_settings(&registry, &layers, &Constraints::default()).unwrap();
    assert_eq!(
        resolved
            .get_str("privacy.pointer-observation")
            .unwrap()
            .requested(),
        &SettingValue::Boolean(true)
    );
    for name in [
        "privacy.button-observation",
        "privacy.window-observation",
        "privacy.observe-right-click",
        "privacy.observe-middle-click",
        "privacy.observe-wheel",
    ] {
        assert_eq!(
            resolved.get_str(name).unwrap().requested(),
            &SettingValue::Boolean(false),
            "{name} consent remains independent",
        );
    }

    for source in [SettingSource::Package, SettingSource::Preset] {
        for descriptor in privacy_descriptors() {
            let mut forbidden = SettingLayers::default();
            forbidden.set(
                source,
                descriptor.key().clone(),
                descriptor.default().clone(),
            );
            assert!(
                matches!(
                    resolve_settings(&registry, &forbidden, &Constraints::default()),
                    Err(ResolveError::UnauthorizedSource {
                        source: found,
                        scope: SettingScope::A,
                        ..
                    }) if found == source
                ),
                "{source:?} cannot set {}",
                descriptor.key()
            );
        }
    }
}

#[test]
fn privacy_wrong_types_and_unknown_enums_are_rejected() {
    let directory = TestDirectory::new();
    let controller = SettingsController::open(directory.config(), registry()).unwrap();
    for name in [
        "privacy.pointer-observation",
        "privacy.button-observation",
        "privacy.window-observation",
        "privacy.observe-right-click",
        "privacy.observe-middle-click",
        "privacy.observe-wheel",
        "privacy.network-enabled",
        "privacy.crash-upload",
    ] {
        assert!(
            matches!(
                controller.apply_batch(
                    0,
                    &[(key(name), SettingChange::Set(SettingValue::text("true")))]
                ),
                Err(ConfigError::InvalidPersistentValue {
                    violation: TypeViolation::WrongType,
                    ..
                })
            ),
            "{name}"
        );
    }
    for (name, invalid) in [
        ("privacy.interaction-scope", SettingValue::Boolean(true)),
        ("privacy.diagnostics-detail", SettingValue::Boolean(true)),
    ] {
        assert!(
            matches!(
                controller.apply_batch(0, &[(key(name), SettingChange::Set(invalid))]),
                Err(ConfigError::InvalidPersistentValue {
                    violation: TypeViolation::WrongType,
                    ..
                })
            ),
            "{name}"
        );
    }
    for (name, invalid) in [
        (
            "privacy.interaction-scope",
            SettingValue::text("system-wide"),
        ),
        ("privacy.diagnostics-detail", SettingValue::text("verbose")),
    ] {
        assert!(
            matches!(
                controller.apply_batch(0, &[(key(name), SettingChange::Set(invalid))]),
                Err(ConfigError::InvalidPersistentValue {
                    violation: TypeViolation::NotAllowed,
                    ..
                })
            ),
            "{name}"
        );
    }
}

#[test]
fn privacy_capability_denial_preserves_requests_and_never_grants_consent() {
    let registry = Registry::new(privacy_descriptors()).unwrap();
    let mut layers = SettingLayers::default();
    let mut constraints = Constraints::default();
    for name in [
        "privacy.pointer-observation",
        "privacy.button-observation",
        "privacy.window-observation",
        "privacy.observe-right-click",
        "privacy.observe-middle-click",
        "privacy.observe-wheel",
    ] {
        layers.set(
            SettingSource::Application,
            key(name),
            SettingValue::Boolean(true),
        );
        constraints.set(
            key(name),
            EffectiveConstraint::Unavailable {
                fallback: SettingValue::Boolean(false),
                reason: ConstraintReason::CapabilityUnavailable,
            },
        );
    }
    layers.set(
        SettingSource::Application,
        key("privacy.interaction-scope"),
        SettingValue::text("global-observed"),
    );
    constraints.set(
        key("privacy.interaction-scope"),
        EffectiveConstraint::Unavailable {
            fallback: SettingValue::text("desktop-only"),
            reason: ConstraintReason::CapabilityUnavailable,
        },
    );
    layers.set(
        SettingSource::Application,
        key("privacy.network-enabled"),
        SettingValue::Boolean(true),
    );

    let resolved = resolve_settings(&registry, &layers, &constraints).unwrap();
    for name in [
        "privacy.pointer-observation",
        "privacy.button-observation",
        "privacy.window-observation",
        "privacy.observe-right-click",
        "privacy.observe-middle-click",
        "privacy.observe-wheel",
    ] {
        let value = resolved.get_str(name).unwrap();
        assert_eq!(value.requested(), &SettingValue::Boolean(true), "{name}");
        assert_eq!(value.source(), Some(SettingSource::Application), "{name}");
        assert_eq!(value.effective(), &SettingValue::Boolean(false), "{name}");
        assert_eq!(
            value.constraint_reason(),
            Some(ConstraintReason::CapabilityUnavailable),
            "{name}",
        );
    }
    let scope = resolved.get_str("privacy.interaction-scope").unwrap();
    assert_eq!(scope.requested(), &SettingValue::text("global-observed"));
    assert_eq!(scope.effective(), &SettingValue::text("desktop-only"));
    assert_eq!(scope.source(), Some(SettingSource::Application));
    assert_eq!(
        scope.constraint_reason(),
        Some(ConstraintReason::CapabilityUnavailable)
    );
    let network = resolved.get_str("privacy.network-enabled").unwrap();
    assert_eq!(network.requested(), &SettingValue::Boolean(true));
    assert_eq!(network.effective(), &SettingValue::Boolean(true));
    assert_eq!(network.source(), Some(SettingSource::Application));
    assert_eq!(network.constraint_reason(), None);

    let allowed = resolve_settings(&registry, &layers, &Constraints::default()).unwrap();
    assert_eq!(
        allowed
            .get_str("privacy.pointer-observation")
            .unwrap()
            .effective(),
        &SettingValue::Boolean(true)
    );
}

#[test]
fn privacy_unavailable_constraints_reject_non_fail_closed_fallbacks() {
    let registry = Registry::new(privacy_descriptors()).unwrap();
    for name in [
        "privacy.pointer-observation",
        "privacy.button-observation",
        "privacy.window-observation",
        "privacy.observe-right-click",
        "privacy.observe-middle-click",
        "privacy.observe-wheel",
    ] {
        let mut layers = SettingLayers::default();
        layers.set(
            SettingSource::Application,
            key(name),
            SettingValue::Boolean(true),
        );
        let mut constraints = Constraints::default();
        constraints.set(
            key(name),
            EffectiveConstraint::Unavailable {
                fallback: SettingValue::Boolean(true),
                reason: ConstraintReason::CapabilityUnavailable,
            },
        );
        assert!(
            matches!(
                resolve_settings(&registry, &layers, &constraints),
                Err(ResolveError::InvalidConstraint(found)) if found == key(name)
            ),
            "{name}"
        );
    }

    let mut layers = SettingLayers::default();
    layers.set(
        SettingSource::Application,
        key("privacy.interaction-scope"),
        SettingValue::text("global-observed"),
    );
    let mut constraints = Constraints::default();
    constraints.set(
        key("privacy.interaction-scope"),
        EffectiveConstraint::Unavailable {
            fallback: SettingValue::text("global-observed"),
            reason: ConstraintReason::CapabilityUnavailable,
        },
    );
    assert!(matches!(
        resolve_settings(&registry, &layers, &constraints),
        Err(ResolveError::InvalidConstraint(found))
            if found == key("privacy.interaction-scope")
    ));
}

#[test]
fn reserved_crash_upload_true_is_rejected_transactionally() {
    let directory = TestDirectory::new();
    let path = directory.config();
    let controller = SettingsController::open(&path, registry()).unwrap();
    assert!(matches!(
        controller.apply_batch(
            0,
            &[(
                key("privacy.crash-upload"),
                SettingChange::Set(SettingValue::Boolean(true))
            )]
        ),
        Err(ConfigError::Resolution(
            ResolveError::SemanticViolation { .. }
        ))
    ));
    assert_eq!(controller.snapshot().unwrap().revision(), 0);
    assert!(!path.exists());
    assert!(matches!(
        resolve_settings(
            &Registry::new(privacy_descriptors()).unwrap(),
            &SettingLayers::default(),
            &{
                let mut constraints = Constraints::default();
                constraints.set(
                    key("privacy.crash-upload"),
                    EffectiveConstraint::Unavailable {
                        fallback: SettingValue::Boolean(true),
                        reason: ConstraintReason::SafetyPolicy,
                    },
                );
                constraints
            }
        ),
        Err(ResolveError::SemanticViolation { .. })
    ));
}

#[test]
fn network_policy_persists_resets_and_reports_stale_revision() {
    let directory = TestDirectory::new();
    let path = directory.config();
    let controller = SettingsController::open(&path, registry()).unwrap();
    let enabled = controller
        .apply_batch(
            0,
            &[(
                key("privacy.network-enabled"),
                SettingChange::Set(SettingValue::Boolean(true)),
            )],
        )
        .unwrap();
    assert_eq!(enabled.revision(), 1);
    assert_eq!(
        enabled
            .effective()
            .get_str("privacy.network-enabled")
            .unwrap()
            .requested(),
        &SettingValue::Boolean(true)
    );
    assert!(matches!(
        controller.apply_batch(
            0,
            &[(
                key("privacy.network-enabled"),
                SettingChange::Set(SettingValue::Boolean(false))
            )]
        ),
        Err(ConfigError::Conflict {
            expected: 0,
            current: 1,
        })
    ));
    let reopened = SettingsController::open(&path, registry()).unwrap();
    assert_eq!(
        reopened
            .snapshot()
            .unwrap()
            .effective()
            .get_str("privacy.network-enabled")
            .unwrap()
            .requested(),
        &SettingValue::Boolean(true)
    );
    let reset = reopened
        .apply_batch(1, &[(key("privacy.network-enabled"), SettingChange::Reset)])
        .unwrap();
    assert_eq!(reset.revision(), 2);
    assert!(
        !reset
            .overrides()
            .contains_key(&key("privacy.network-enabled"))
    );
    assert_eq!(
        reset
            .effective()
            .get_str("privacy.network-enabled")
            .unwrap()
            .requested(),
        &SettingValue::Boolean(false)
    );
}

#[test]
fn synthetic_privacy_migrations_preserve_absence_defaults_and_explicit_choices() {
    // These are invented pre-release v1 documents, not deployed user data.
    let cases = [
        ("privacy.pointer-observation", "false", "true"),
        ("privacy.button-observation", "false", "true"),
        ("privacy.window-observation", "false", "true"),
        (
            "privacy.interaction-scope",
            "\"desktop-only\"",
            "\"global-observed\"",
        ),
        ("privacy.observe-right-click", "false", "true"),
        ("privacy.observe-middle-click", "false", "true"),
        ("privacy.observe-wheel", "false", "true"),
        ("privacy.network-enabled", "false", "true"),
        (
            "privacy.diagnostics-detail",
            "\"redacted\"",
            "\"explicit-full\"",
        ),
        // The reserved policy has no valid non-default choice in v1.
        ("privacy.crash-upload", "false", "false"),
    ];
    for (name, default_literal, choice_literal) in cases {
        for literal in [None, Some(default_literal), Some(choice_literal)] {
            let directory = TestDirectory::new();
            let path = directory.config();
            let entry = literal.map_or_else(String::new, |value| format!("\"{name}\" = {value}\n"));
            let old = format!(
                "# Synthetic pre-release fixture; not historical user data.\nschema_version = 1\nrevision = 4\n[settings]\n{entry}"
            );
            fs::write(&path, old.as_bytes()).unwrap();
            let controller = SettingsController::open(&path, registry()).unwrap();
            assert_eq!(
                controller.status().unwrap(),
                ControllerStatus::Ready,
                "{name}"
            );
            let migrated = controller.snapshot().unwrap();
            let descriptor = privacy_descriptors()
                .into_iter()
                .find(|d| d.key() == &key(name))
                .unwrap();
            let expected = match literal {
                None => descriptor.default().clone(),
                Some(value) if value == default_literal => descriptor.default().clone(),
                Some("\"global-observed\"") => SettingValue::text("global-observed"),
                Some("\"explicit-full\"") => SettingValue::text("explicit-full"),
                Some("true") => SettingValue::Boolean(true),
                _ => unreachable!(),
            };
            assert_eq!(migrated.revision(), 5, "{name}");
            assert_eq!(
                migrated.overrides().get(&key(name)),
                literal.map(|_| &expected),
                "{name}"
            );
            let resolved = migrated.effective().get_str(name).unwrap();
            assert_eq!(resolved.requested(), &expected, "{name}");
            assert_eq!(resolved.effective(), &expected, "{name}");
            assert_eq!(
                resolved.source(),
                literal.map(|_| SettingSource::Application),
                "{name}"
            );
            assert_eq!(resolved.constraint_reason(), None, "{name}");
            assert_eq!(
                fs::read(path.with_file_name("settings.toml.bak")).unwrap(),
                old.as_bytes()
            );

            let reopened = SettingsController::open(&path, registry()).unwrap();
            assert_eq!(
                reopened.snapshot().unwrap().as_ref(),
                migrated.as_ref(),
                "{name}"
            );
            let before = fs::read(&path).unwrap();
            assert!(
                matches!(
                    reopened.apply_batch(4, &[(key(name), SettingChange::Reset)]),
                    Err(ConfigError::Conflict {
                        expected: 4,
                        current: 5
                    })
                ),
                "{name}"
            );
            assert_eq!(fs::read(&path).unwrap(), before, "{name}");
            assert_eq!(
                reopened.snapshot().unwrap().as_ref(),
                migrated.as_ref(),
                "{name}"
            );
            let reset = reopened
                .apply_batch(5, &[(key(name), SettingChange::Reset)])
                .unwrap();
            assert!(!reset.overrides().contains_key(&key(name)), "{name}");
            let value = reset.effective().get_str(name).unwrap();
            assert_eq!(value.requested(), descriptor.default(), "{name}");
            assert_eq!(value.source(), None, "{name}");
            let after_reopen = SettingsController::open(&path, registry())
                .unwrap()
                .snapshot()
                .unwrap();
            assert_eq!(after_reopen.as_ref(), reset.as_ref(), "{name}");
        }
    }
}

#[test]
fn portable_privacy_grant_attempts_are_rejected_before_value_semantics() {
    let registry = Registry::new(privacy_descriptors()).unwrap();
    for descriptor in privacy_descriptors() {
        let name = descriptor.key().as_str();
        let attempted = match name {
            "privacy.interaction-scope" => SettingValue::text("global-observed"),
            "privacy.diagnostics-detail" => SettingValue::text("explicit-full"),
            _ => SettingValue::Boolean(true),
        };
        for source in [SettingSource::Package, SettingSource::Preset] {
            let mut layers = SettingLayers::default();
            layers.set(
                SettingSource::Application,
                descriptor.key().clone(),
                descriptor.default().clone(),
            );
            layers.set(source, descriptor.key().clone(), attempted.clone());
            assert!(
                matches!(
                    resolve_settings(&registry, &layers, &Constraints::default()),
                    Err(ResolveError::UnauthorizedSource { key: denied, source: denied_source, scope: SettingScope::A })
                        if denied == *descriptor.key() && denied_source == source
                ),
                "{name} from {source:?}"
            );
        }
    }
}

#[test]
fn preset_values_apply_to_local_output_assignments_below_assignment_and_session() {
    let registry = Registry::new([descriptor(
        "output.preference",
        SettingValue::Integer(1),
        SettingType::Integer { min: 1, max: 4 },
        SettingScope::O,
        None,
        InvalidationClass::Controller,
        SemanticValidator::None,
    )])
    .expect("valid local output registry");
    let key = key("output.preference");
    let mut layers = SettingLayers::default();
    layers.set(SettingSource::Preset, key.clone(), SettingValue::Integer(2));

    let preset = resolve_settings(&registry, &layers, &Constraints::default()).unwrap();
    let resolved = preset.get(&key).unwrap();
    assert_eq!(resolved.requested(), &SettingValue::Integer(2));
    assert_eq!(resolved.source(), Some(SettingSource::Preset));

    layers.set(
        SettingSource::Assignment,
        key.clone(),
        SettingValue::Integer(3),
    );
    let assignment = resolve_settings(&registry, &layers, &Constraints::default()).unwrap();
    let resolved = assignment.get(&key).unwrap();
    assert_eq!(resolved.requested(), &SettingValue::Integer(3));
    assert_eq!(resolved.source(), Some(SettingSource::Assignment));

    layers.set(
        SettingSource::Session,
        key.clone(),
        SettingValue::Integer(4),
    );
    let session = resolve_settings(&registry, &layers, &Constraints::default()).unwrap();
    let resolved = session.get(&key).unwrap();
    assert_eq!(resolved.requested(), &SettingValue::Integer(4));
    assert_eq!(resolved.source(), Some(SettingSource::Session));

    let mut package_layers = SettingLayers::default();
    package_layers.set(SettingSource::Package, key, SettingValue::Integer(2));
    assert!(matches!(
        resolve_settings(&registry, &package_layers, &Constraints::default()),
        Err(ResolveError::UnauthorizedSource {
            source: SettingSource::Package,
            scope: SettingScope::O,
            ..
        })
    ));
}

#[test]
fn effective_constraints_preserve_the_requested_value() {
    let registry = registry();
    let mut layers = SettingLayers::default();
    layers.set(
        SettingSource::Package,
        key("playback.fps"),
        SettingValue::Integer(60),
    );
    let mut constraints = Constraints::default();
    constraints.set(
        key("playback.fps"),
        EffectiveConstraint::AtMost {
            value: SettingValue::Integer(10),
            reason: ConstraintReason::PowerPolicy,
        },
    );
    let resolved = resolve_settings(&registry, &layers, &constraints).expect("valid resolution");
    let fps = resolved.get_str("playback.fps").expect("FPS setting");
    assert_eq!(fps.requested(), &SettingValue::Integer(60));
    assert_eq!(fps.effective(), &SettingValue::Integer(10));
    assert_eq!(fps.constraint_reason(), Some(ConstraintReason::PowerPolicy));
}

#[test]
fn inverted_semantic_thresholds_are_rejected() {
    let mut layers = SettingLayers::default();
    layers.set(
        SettingSource::Application,
        key("visibility.covered-threshold"),
        number(0.9),
    );
    layers.set(
        SettingSource::Application,
        key("visibility.resume-threshold"),
        number(0.95),
    );
    assert!(matches!(
        resolve_settings(&registry(), &layers, &Constraints::default()),
        Err(ResolveError::SemanticViolation { .. })
    ));
    assert!(SettingValue::number(f64::NAN).is_err());
    assert!(SettingValue::number(f64::INFINITY).is_err());
}

#[test]
fn synthetic_migration_preserves_defaults_absence_and_backup() {
    const OLD: &[u8] = include_bytes!("fixtures/synthetic-v1-defaults-and-absent-consent.toml");
    const GOLDEN: &[u8] = include_bytes!("fixtures/synthetic-v2-defaults-and-absent-consent.toml");
    let directory = TestDirectory::new();
    let path = directory.config();
    fs::write(&path, OLD).expect("write synthetic legacy fixture");

    let controller = SettingsController::open(&path, registry()).expect("migrate fixture");
    let migrated = controller.snapshot().expect("migrated snapshot");
    assert_eq!(migrated.revision(), 5);
    assert_eq!(
        fs::read(path.with_file_name("settings.toml.bak")).unwrap(),
        OLD
    );
    assert_eq!(fs::read(&path).unwrap().as_slice(), GOLDEN);
    let golden_path = directory.0.join("golden.toml");
    fs::write(&golden_path, GOLDEN).unwrap();
    let golden = SettingsController::open(&golden_path, registry())
        .unwrap()
        .snapshot()
        .unwrap();
    assert_eq!(migrated.as_ref(), golden.as_ref());
    assert_eq!(
        migrated
            .effective()
            .get_str("privacy.pointer-observation")
            .unwrap()
            .requested(),
        &SettingValue::Boolean(false)
    );
    assert!(
        !migrated
            .overrides()
            .contains_key(&key("privacy.pointer-observation"))
    );
}

#[test]
fn explicit_synthetic_consent_and_overrides_survive_migration_and_restore() {
    const OLD: &[u8] = include_bytes!("fixtures/synthetic-v1-explicit-overrides.toml");
    let directory = TestDirectory::new();
    let path = directory.config();
    fs::write(&path, OLD).unwrap();
    let controller = SettingsController::open(&path, registry()).unwrap();
    let migrated = controller.snapshot().unwrap();
    assert_eq!(migrated.revision(), 7);
    assert_eq!(
        migrated
            .effective()
            .get_str("privacy.pointer-observation")
            .unwrap()
            .requested(),
        &SettingValue::Boolean(true)
    );
    assert_eq!(
        migrated
            .effective()
            .get_str("conversion.gamma")
            .unwrap()
            .requested(),
        &number(1.25)
    );

    let changed = controller
        .apply_batch(
            7,
            &[(key("conversion.gamma"), SettingChange::Set(number(1.5)))],
        )
        .unwrap();
    let restored = controller.restore_backup(changed.revision()).unwrap();
    assert_eq!(restored.revision(), 9);
    assert_eq!(
        restored
            .effective()
            .get_str("conversion.gamma")
            .unwrap()
            .requested(),
        &number(1.25)
    );
}

#[test]
fn batch_validation_is_atomic_and_stale_revision_returns_current_revision() {
    let directory = TestDirectory::new();
    let path = directory.config();
    let controller = SettingsController::open(&path, registry()).unwrap();
    let invalid_batch = [
        (
            key("grid.columns"),
            SettingChange::Set(SettingValue::Integer(300)),
        ),
        (
            key("playback.fps"),
            SettingChange::Set(SettingValue::Integer(0)),
        ),
    ];
    assert!(matches!(
        controller.apply_batch(0, &invalid_batch),
        Err(ConfigError::InvalidPersistentValue {
            violation: TypeViolation::OutOfRange,
            ..
        })
    ));
    assert_eq!(controller.snapshot().unwrap().revision(), 0);
    assert!(!path.exists());

    let first = controller
        .apply_batch(
            0,
            &[(key("conversion.gamma"), SettingChange::Set(number(1.25)))],
        )
        .unwrap();
    assert_eq!(first.revision(), 1);
    assert!(matches!(
        controller.apply_batch(
            0,
            &[(key("conversion.gamma"), SettingChange::Set(number(1.5)))],
        ),
        Err(ConfigError::Conflict {
            expected: 0,
            current: 1
        })
    ));
    assert_eq!(controller.snapshot().unwrap().revision(), 1);
}

#[test]
fn invalid_custom_glyph_batch_preserves_snapshot_and_disk() {
    let directory = TestDirectory::new();
    let path = directory.config();
    let registry = Arc::new(Registry::new(ascii_config::grid_font_descriptors().unwrap()).unwrap());
    let controller = SettingsController::open(&path, registry.clone()).unwrap();
    let before = controller.snapshot().unwrap();
    let changes = [
        (
            key("grid.columns"),
            SettingChange::Set(SettingValue::Integer(300)),
        ),
        (
            key("charset.custom"),
            SettingChange::Set(SettingValue::text("\n")),
        ),
    ];

    assert!(matches!(
        controller.apply_batch(before.revision(), &changes),
        Err(ConfigError::Resolution(ResolveError::SemanticViolation { key: rejected, .. }))
            if rejected == key("charset.custom")
    ));
    assert_eq!(controller.snapshot().unwrap().as_ref(), before.as_ref());
    assert!(!path.exists());

    let valid = [
        (
            key("grid.columns"),
            SettingChange::Set(SettingValue::Integer(300)),
        ),
        (
            key("charset.custom"),
            SettingChange::Set(SettingValue::text("#.")),
        ),
    ];
    let committed = controller.apply_batch(before.revision(), &valid).unwrap();
    assert_eq!(committed.revision(), before.revision() + 1);
    let reopened = SettingsController::open(&path, registry)
        .unwrap()
        .snapshot()
        .unwrap();
    assert_eq!(
        reopened
            .effective()
            .get_str("charset.custom")
            .unwrap()
            .requested(),
        &SettingValue::text("#.")
    );
    assert_eq!(
        reopened
            .effective()
            .get_str("grid.columns")
            .unwrap()
            .requested(),
        &SettingValue::Integer(300)
    );
}

#[test]
fn invalid_font_path_batch_preserves_existing_configuration() {
    let directory = TestDirectory::new();
    let path = directory.config();
    let registry = Arc::new(Registry::new(ascii_config::grid_font_descriptors().unwrap()).unwrap());
    let controller = SettingsController::open(&path, registry).unwrap();
    let before = controller
        .apply_batch(
            0,
            &[(
                key("grid.columns"),
                SettingChange::Set(SettingValue::Integer(256)),
            )],
        )
        .unwrap();
    let bytes = fs::read(&path).unwrap();
    let changes = [
        (
            key("grid.columns"),
            SettingChange::Set(SettingValue::Integer(300)),
        ),
        (
            key("font.face"),
            SettingChange::Set(SettingValue::text("C:\\fonts\\bad.ttf")),
        ),
    ];

    assert!(matches!(
        controller.apply_batch(before.revision(), &changes),
        Err(ConfigError::Resolution(ResolveError::SemanticViolation { key: rejected, .. }))
            if rejected == key("font.face")
    ));
    assert_eq!(controller.snapshot().unwrap().as_ref(), before.as_ref());
    assert_eq!(fs::read(path).unwrap(), bytes);
}

#[test]
fn grid_font_settings_enforce_consumer_boundaries() {
    let registry = Registry::new(ascii_config::grid_font_descriptors().unwrap()).unwrap();
    let cases = [
        (
            "grid.columns",
            SettingValue::Integer(32),
            SettingValue::Integer(1024),
            SettingValue::Integer(31),
        ),
        (
            "grid.rows",
            SettingValue::Integer(0),
            SettingValue::Integer(1024),
            SettingValue::Integer(1025),
        ),
        ("grid.cell-aspect", number(0.0), number(4.0), number(4.1)),
        (
            "grid.fit",
            SettingValue::text("contain"),
            SettingValue::text("stretch"),
            SettingValue::text("invalid"),
        ),
        ("grid.anchor-x", number(0.0), number(1.0), number(-0.1)),
        ("grid.anchor-y", number(0.0), number(1.0), number(1.1)),
        (
            "grid.padding-cells",
            SettingValue::Integer(0),
            SettingValue::Integer(64),
            SettingValue::Integer(65),
        ),
        (
            "font.face",
            SettingValue::text("builtin-mono"),
            SettingValue::text("package-font"),
            SettingValue::text("C:\\font.ttf"),
        ),
        (
            "font.pixel-size",
            SettingValue::Integer(6),
            SettingValue::Integer(128),
            SettingValue::Integer(5),
        ),
        ("font.line-spacing", number(0.5), number(3.0), number(3.1)),
        (
            "font.letter-spacing",
            number(-2.0),
            number(8.0),
            number(-2.1),
        ),
        (
            "font.antialias",
            SettingValue::Boolean(false),
            SettingValue::Boolean(true),
            SettingValue::text("true"),
        ),
        (
            "charset.mode",
            SettingValue::text("ascii"),
            SettingValue::text("braille"),
            SettingValue::text("invalid"),
        ),
        (
            "charset.custom",
            SettingValue::text("#"),
            SettingValue::text("██"),
            SettingValue::text("\n"),
        ),
        (
            "charset.invert",
            SettingValue::Boolean(false),
            SettingValue::Boolean(true),
            SettingValue::Integer(1),
        ),
    ];

    for (name, first, second, invalid) in cases {
        let setting_key = key(name);
        for valid in [first, second] {
            let mut layers = SettingLayers::default();
            layers.set(SettingSource::Package, setting_key.clone(), valid.clone());
            let settings = resolve_settings(&registry, &layers, &Constraints::default())
                .unwrap_or_else(|error| panic!("{name}: valid request rejected: {error}"));
            assert_eq!(
                settings.get(&setting_key).unwrap().requested(),
                &valid,
                "{name}"
            );
        }
        let mut layers = SettingLayers::default();
        layers.set(SettingSource::Package, setting_key, invalid);
        assert!(
            resolve_settings(&registry, &layers, &Constraints::default()).is_err(),
            "{name}"
        );
    }
}

// The TOML literals are synthetic v1 inputs, not claims about deployed historical defaults.
fn grid_font_persistence_cases() -> Vec<(
    &'static str,
    SettingValue,
    SettingValue,
    &'static str,
    &'static str,
    SettingValue,
)> {
    vec![
        (
            "grid.columns",
            SettingValue::Integer(240),
            SettingValue::Integer(300),
            "240",
            "300",
            SettingValue::Integer(31),
        ),
        (
            "grid.rows",
            SettingValue::Integer(0),
            SettingValue::Integer(100),
            "0",
            "100",
            SettingValue::Integer(1025),
        ),
        (
            "grid.cell-aspect",
            number(0.0),
            number(1.5),
            "0.0",
            "1.5",
            number(4.1),
        ),
        (
            "grid.fit",
            SettingValue::text("contain"),
            SettingValue::text("cover"),
            "\"contain\"",
            "\"cover\"",
            SettingValue::text("invalid"),
        ),
        (
            "grid.anchor-x",
            number(0.5),
            number(0.25),
            "0.5",
            "0.25",
            number(-0.1),
        ),
        (
            "grid.anchor-y",
            number(0.5),
            number(0.75),
            "0.5",
            "0.75",
            number(1.1),
        ),
        (
            "grid.padding-cells",
            SettingValue::Integer(0),
            SettingValue::Integer(4),
            "0",
            "4",
            SettingValue::Integer(65),
        ),
        (
            "font.face",
            SettingValue::text("builtin-mono"),
            SettingValue::text("package-font"),
            "\"builtin-mono\"",
            "\"package-font\"",
            SettingValue::text("C:\\font.ttf"),
        ),
        (
            "font.pixel-size",
            SettingValue::Integer(16),
            SettingValue::Integer(24),
            "16",
            "24",
            SettingValue::Integer(5),
        ),
        (
            "font.line-spacing",
            number(1.0),
            number(1.5),
            "1.0",
            "1.5",
            number(3.1),
        ),
        (
            "font.letter-spacing",
            number(0.0),
            number(2.0),
            "0.0",
            "2.0",
            number(-2.1),
        ),
        (
            "font.antialias",
            SettingValue::Boolean(true),
            SettingValue::Boolean(false),
            "true",
            "false",
            SettingValue::text("true"),
        ),
        (
            "charset.mode",
            SettingValue::text("ascii"),
            SettingValue::text("blocks"),
            "\"ascii\"",
            "\"blocks\"",
            SettingValue::text("invalid"),
        ),
        (
            "charset.custom",
            SettingValue::text(" .:-=+*#%@"),
            SettingValue::text("#."),
            "\" .:-=+*#%@\"",
            "\"#.\"",
            SettingValue::text("\n"),
        ),
        (
            "charset.invert",
            SettingValue::Boolean(false),
            SettingValue::Boolean(true),
            "false",
            "true",
            SettingValue::Integer(1),
        ),
    ]
}

#[test]
fn grid_font_each_override_round_trips_and_reset_exposes_package() {
    let registry = Arc::new(Registry::new(ascii_config::grid_font_descriptors().unwrap()).unwrap());
    for (name, default, alternate, _, _, _) in grid_font_persistence_cases() {
        let directory = TestDirectory::new();
        let path = directory.config();
        let setting_key = key(name);
        let controller = SettingsController::open(&path, registry.clone()).unwrap();
        let initial = controller.snapshot().unwrap();
        assert!(!initial.overrides().contains_key(&setting_key), "{name}");
        assert_eq!(
            initial.effective().get(&setting_key).unwrap().requested(),
            &default,
            "{name}"
        );
        assert_eq!(
            initial.effective().get(&setting_key).unwrap().source(),
            None,
            "{name}"
        );

        // An explicit default is not absence: it must override a package suggestion.
        controller
            .apply_batch(
                0,
                &[(setting_key.clone(), SettingChange::Set(default.clone()))],
            )
            .unwrap();
        let reopened = SettingsController::open(&path, registry.clone()).unwrap();
        let explicit = reopened.snapshot().unwrap();
        assert_eq!(
            explicit.overrides().get(&setting_key),
            Some(&default),
            "{name}"
        );
        assert_eq!(
            explicit.effective().get(&setting_key).unwrap().source(),
            Some(SettingSource::Assignment),
            "{name}"
        );
        let mut layers = SettingLayers::default();
        layers.set(
            SettingSource::Package,
            setting_key.clone(),
            alternate.clone(),
        );
        layers.set(
            SettingSource::Assignment,
            setting_key.clone(),
            explicit.overrides()[&setting_key].clone(),
        );
        let resolved = resolve_settings(&registry, &layers, &Constraints::default()).unwrap();
        assert_eq!(
            resolved.get(&setting_key).unwrap().requested(),
            &default,
            "{name}"
        );
        assert_eq!(
            resolved.get(&setting_key).unwrap().source(),
            Some(SettingSource::Assignment),
            "{name}"
        );

        let updated = reopened
            .apply_batch(
                explicit.revision(),
                &[(setting_key.clone(), SettingChange::Set(alternate.clone()))],
            )
            .unwrap();
        let reopened = SettingsController::open(&path, registry.clone()).unwrap();
        assert_eq!(
            reopened.snapshot().unwrap().overrides().get(&setting_key),
            Some(&alternate),
            "{name}"
        );
        let reset = reopened
            .apply_batch(
                updated.revision(),
                &[(setting_key.clone(), SettingChange::Reset)],
            )
            .unwrap();
        assert!(!reset.overrides().contains_key(&setting_key), "{name}");
        let reopened = SettingsController::open(&path, registry.clone())
            .unwrap()
            .snapshot()
            .unwrap();
        assert!(!reopened.overrides().contains_key(&setting_key), "{name}");
        assert_eq!(
            reopened.effective().get(&setting_key).unwrap().requested(),
            &default,
            "{name}"
        );
        assert_eq!(
            reopened.effective().get(&setting_key).unwrap().source(),
            None,
            "{name}"
        );
        layers.remove(SettingSource::Assignment, &setting_key);
        let package = resolve_settings(&registry, &layers, &Constraints::default()).unwrap();
        assert_eq!(
            package.get(&setting_key).unwrap().requested(),
            &alternate,
            "{name}"
        );
        assert_eq!(
            package.get(&setting_key).unwrap().source(),
            Some(SettingSource::Package),
            "{name}"
        );
    }
}

#[test]
fn grid_font_each_synthetic_v1_migration_preserves_explicit_and_absent() {
    let registry = Arc::new(Registry::new(ascii_config::grid_font_descriptors().unwrap()).unwrap());
    for (name, default, alternate, default_toml, alternate_toml, _) in grid_font_persistence_cases()
    {
        for (literal, expected) in [
            (Some(default_toml), Some(&default)),
            (Some(alternate_toml), Some(&alternate)),
            (None, None),
        ] {
            let directory = TestDirectory::new();
            let path = directory.config();
            let setting_key = key(name);
            let assignment = literal
                .map(|value| format!("\"{name}\" = {value}\n"))
                .unwrap_or_default();
            let legacy = format!("schema_version = 1\nrevision = 4\n[settings]\n{assignment}");
            fs::write(&path, legacy.as_bytes()).unwrap();
            let migrated = SettingsController::open(&path, registry.clone())
                .unwrap()
                .snapshot()
                .unwrap();
            assert_eq!(migrated.revision(), 5, "{name}");
            assert_eq!(migrated.overrides().get(&setting_key), expected, "{name}");
            let value = migrated.effective().get(&setting_key).unwrap();
            assert_eq!(value.requested(), expected.unwrap_or(&default), "{name}");
            assert_eq!(
                value.source(),
                expected.map(|_| SettingSource::Assignment),
                "{name}"
            );
            assert_eq!(
                fs::read(path.with_file_name("settings.toml.bak")).unwrap(),
                legacy.as_bytes(),
                "{name}"
            );
            let reopened = SettingsController::open(&path, registry.clone())
                .unwrap()
                .snapshot()
                .unwrap();
            assert_eq!(reopened.as_ref(), migrated.as_ref(), "{name}");
        }
    }
}

#[test]
fn grid_font_each_invalid_mixed_batch_and_stale_write_preserve_disk() {
    let registry = Arc::new(Registry::new(ascii_config::grid_font_descriptors().unwrap()).unwrap());
    for (name, _, alternate, _, _, invalid) in grid_font_persistence_cases() {
        let directory = TestDirectory::new();
        let path = directory.config();
        let setting_key = key(name);
        let companion = if name == "grid.columns" {
            key("grid.rows")
        } else {
            key("grid.columns")
        };
        let companion_value = if name == "grid.columns" {
            SettingValue::Integer(100)
        } else {
            SettingValue::Integer(300)
        };
        let controller = SettingsController::open(&path, registry.clone()).unwrap();
        let before = controller
            .apply_batch(0, &[(setting_key.clone(), SettingChange::Set(alternate))])
            .unwrap();
        let bytes = fs::read(&path).unwrap();
        let error = controller
            .apply_batch(
                before.revision(),
                &[
                    (
                        companion.clone(),
                        SettingChange::Set(companion_value.clone()),
                    ),
                    (setting_key.clone(), SettingChange::Set(invalid)),
                ],
            )
            .unwrap_err();
        match error {
            ConfigError::InvalidPersistentValue { key: rejected, .. }
            | ConfigError::Resolution(ResolveError::SemanticViolation { key: rejected, .. }) => {
                assert_eq!(rejected, setting_key, "{name}")
            }
            other => panic!("{name}: unexpected rejection: {other:?}"),
        }
        assert_eq!(
            controller.snapshot().unwrap().as_ref(),
            before.as_ref(),
            "{name}"
        );
        assert_eq!(fs::read(&path).unwrap(), bytes, "{name}");
        assert!(
            matches!(
                controller.apply_batch(0, &[(companion, SettingChange::Set(companion_value))]),
                Err(ConfigError::Conflict {
                    expected: 0,
                    current: 1
                })
            ),
            "{name}"
        );
        assert_eq!(
            controller.snapshot().unwrap().as_ref(),
            before.as_ref(),
            "{name}"
        );
        assert_eq!(fs::read(&path).unwrap(), bytes, "{name}");
        assert_eq!(
            SettingsController::open(&path, registry.clone())
                .unwrap()
                .snapshot()
                .unwrap()
                .as_ref(),
            before.as_ref(),
            "{name}"
        );
    }
}

#[test]
fn concurrent_same_revision_writes_commit_exactly_once() {
    let directory = TestDirectory::new();
    let controller = Arc::new(SettingsController::open(directory.config(), registry()).unwrap());
    let barrier = Arc::new(Barrier::new(3));
    let mut workers = Vec::new();
    for gamma in [1.25, 1.5] {
        let controller = controller.clone();
        let barrier = barrier.clone();
        workers.push(thread::spawn(move || {
            barrier.wait();
            controller.apply_batch(
                0,
                &[(key("conversion.gamma"), SettingChange::Set(number(gamma)))],
            )
        }));
    }
    barrier.wait();
    let outcomes = workers
        .into_iter()
        .map(|worker| worker.join().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(outcomes.iter().filter(|result| result.is_ok()).count(), 1);
    assert_eq!(
        outcomes
            .iter()
            .filter(|result| matches!(result, Err(ConfigError::Conflict { current: 1, .. })))
            .count(),
        1
    );
    assert_eq!(controller.snapshot().unwrap().revision(), 1);
}

#[test]
fn independent_controllers_cannot_overwrite_the_same_revision() {
    let directory = TestDirectory::new();
    let path = directory.config();
    let first = Arc::new(SettingsController::open(&path, registry()).unwrap());
    let second = Arc::new(SettingsController::open(&path, registry()).unwrap());
    let barrier = Arc::new(Barrier::new(3));
    let first_worker = {
        let first = first.clone();
        let barrier = barrier.clone();
        thread::spawn(move || {
            barrier.wait();
            first.apply_batch(
                0,
                &[(key("conversion.gamma"), SettingChange::Set(number(1.25)))],
            )
        })
    };
    let second_worker = {
        let second = second.clone();
        let barrier = barrier.clone();
        thread::spawn(move || {
            barrier.wait();
            second.apply_batch(
                0,
                &[(key("conversion.gamma"), SettingChange::Set(number(1.5)))],
            )
        })
    };
    barrier.wait();
    let outcomes = [first_worker.join().unwrap(), second_worker.join().unwrap()];
    assert_eq!(outcomes.iter().filter(|result| result.is_ok()).count(), 1);
    assert_eq!(
        outcomes
            .iter()
            .filter(|result| matches!(result, Err(ConfigError::Conflict { current: 1, .. })))
            .count(),
        1
    );
}

#[cfg(windows)]
#[test]
fn stale_cross_process_controller_write_reports_current_revision() {
    const ROOT_ENV: &str = "ASCII_CONFIG_STALE_WRITER_ROOT";
    const TOKEN_ENV: &str = "ASCII_CONFIG_STALE_WRITER_TOKEN";
    const READY: &str = "stale-writer.ready";
    const PROCEED: &str = "stale-writer.proceed";
    const OUTCOME: &str = "stale-writer.outcome";
    const AUTH: &str = "stale-writer.auth";
    const CHILD_TEST: &str = "stale_cross_process_writer_child";

    let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let mut attempt = 0;
    let root = loop {
        let root = std::env::temp_dir().join(format!(
            "ascii-config-stale-writer-{}-{sequence}-{attempt}",
            std::process::id()
        ));
        match fs::create_dir(&root) {
            Ok(()) => break root,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => attempt += 1,
            Err(error) => panic!("create unique subprocess test directory: {error}"),
        }
    };
    let directory = TestDirectory(root);
    let root = &directory.0;
    let token = format!(
        "{}-{}-{sequence}-{attempt}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    use std::io::Write;
    let mut marker = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(root.join(AUTH))
        .expect("create fresh child authentication marker exclusively");
    marker.write_all(token.as_bytes()).unwrap();

    let path = root.join("settings.toml");
    let parent = SettingsController::open(&path, registry()).unwrap();
    struct ChildGuard(std::process::Child);
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            if self.0.try_wait().ok().flatten().is_some() {
                return;
            }
            let _ = self.0.kill();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while std::time::Instant::now() < deadline {
                if self.0.try_wait().ok().flatten().is_some() {
                    return;
                }
                thread::sleep(std::time::Duration::from_millis(10));
            }
        }
    }

    let mut child = ChildGuard(
        std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", CHILD_TEST, "--nocapture"])
            .env(ROOT_ENV, root)
            .env(TOKEN_ENV, &token)
            .spawn()
            .expect("start independent settings writer process"),
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !root.join(READY).exists() {
        if let Some(status) = child.0.try_wait().unwrap() {
            panic!("stale writer exited before opening its snapshot: {status}");
        }
        assert!(
            std::time::Instant::now() < deadline,
            "stale writer did not open before timeout"
        );
        thread::sleep(std::time::Duration::from_millis(10));
    }

    let committed = parent
        .apply_batch(
            0,
            &[(key("conversion.gamma"), SettingChange::Set(number(1.25)))],
        )
        .unwrap();
    assert_eq!(committed.revision(), 1);
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(root.join(PROCEED))
        .expect("release child after parent commit");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            assert!(status.success(), "stale writer process failed: {status}");
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "stale writer did not finish before timeout"
        );
        thread::sleep(std::time::Duration::from_millis(10));
    }

    assert_eq!(fs::read(root.join(OUTCOME)).unwrap(), b"conflict:0:1");
    let reopened = SettingsController::open(&path, registry()).unwrap();
    assert_eq!(reopened.snapshot().unwrap().revision(), 1);
    assert_eq!(
        reopened
            .snapshot()
            .unwrap()
            .overrides()
            .get(&key("conversion.gamma")),
        Some(&number(1.25))
    );
}

#[cfg(windows)]
#[test]
fn stale_cross_process_writer_child() {
    const ROOT_ENV: &str = "ASCII_CONFIG_STALE_WRITER_ROOT";
    const TOKEN_ENV: &str = "ASCII_CONFIG_STALE_WRITER_TOKEN";

    if !std::env::args()
        .collect::<Vec<_>>()
        .windows(2)
        .any(|args| args[0] == "--exact" && args[1] == "stale_cross_process_writer_child")
    {
        return;
    }

    let (Some(root), Some(token)) = (std::env::var_os(ROOT_ENV), std::env::var_os(TOKEN_ENV))
    else {
        return;
    };
    let root = PathBuf::from(root).canonicalize().unwrap();
    let temp = std::env::temp_dir().canonicalize().unwrap();
    assert_eq!(root.parent(), Some(temp.as_path()));
    assert!(
        root.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("ascii-config-stale-writer-")
    );
    let token = token.to_string_lossy();
    assert_eq!(
        fs::read(root.join("stale-writer.auth")).unwrap(),
        token.as_bytes()
    );
    use std::io::Write;

    let controller = SettingsController::open(root.join("settings.toml"), registry()).unwrap();
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(root.join("stale-writer.ready"))
        .expect("create child readiness marker exclusively");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !root.join("stale-writer.proceed").exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "parent did not release the stale writer"
        );
        thread::sleep(std::time::Duration::from_millis(10));
    }
    match controller.apply_batch(
        0,
        &[(key("conversion.gamma"), SettingChange::Set(number(1.5)))],
    ) {
        Err(ConfigError::Conflict {
            expected: 0,
            current: 1,
        }) => fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(root.join("stale-writer.outcome"))
            .unwrap()
            .write_all(b"conflict:0:1")
            .unwrap(),
        other => panic!("stale process received unexpected write result: {other:?}"),
    }
}

#[test]
fn future_schema_and_unclassifiable_documents_are_read_only() {
    let directory = TestDirectory::new();
    let path = directory.config();
    let future_original = b"schema_version = 99\nrevision = 17\nfuture_field = true\n";
    fs::write(&path, future_original).unwrap();
    let future = SettingsController::open(&path, registry()).unwrap();
    assert!(matches!(
        future.status().unwrap(),
        ControllerStatus::ReadOnlyFutureSchema { schema_version: 99 }
    ));
    assert!(matches!(
        future.apply_batch(17, &[]),
        Err(ConfigError::ReadOnlyFutureSchema { schema_version: 99 })
    ));
    assert!(matches!(
        future.repair(17),
        Err(ConfigError::ReadOnlyFutureSchema { schema_version: 99 })
    ));
    assert!(matches!(
        future.restore_backup(17),
        Err(ConfigError::ReadOnlyFutureSchema { schema_version: 99 })
    ));
    assert_eq!(fs::read(&path).unwrap().as_slice(), &future_original[..]);

    let library_file = directory.0.join("library").join("keep.bin");
    fs::create_dir_all(library_file.parent().unwrap()).unwrap();
    fs::write(&library_file, b"immutable user library data").unwrap();
    let corrupt_path = directory.0.join("corrupt.toml");
    let original = [0xff, 0xfe];
    fs::write(&corrupt_path, original).unwrap();
    let repair = SettingsController::open(&corrupt_path, registry()).unwrap();
    assert!(matches!(
        repair.status().unwrap(),
        ControllerStatus::ReadOnlyUnclassifiableDocument(ConfigError::Document(
            DocumentError::InvalidUtf8
        ))
    ));
    assert!(matches!(
        repair.repair(0),
        Err(ConfigError::ReadOnlyUnclassifiableDocument)
    ));
    assert!(matches!(
        repair.apply_batch(0, &[]),
        Err(ConfigError::ReadOnlyUnclassifiableDocument)
    ));
    assert!(matches!(
        repair.restore_backup(0),
        Err(ConfigError::ReadOnlyUnclassifiableDocument)
    ));
    assert_eq!(fs::read(&corrupt_path).unwrap().as_slice(), &original[..]);
    assert_eq!(
        fs::read(library_file).unwrap(),
        b"immutable user library data"
    );
}

#[test]
fn explicit_repair_remains_available_for_known_current_schema_data() {
    let directory = TestDirectory::new();
    let path = directory.config();
    let original = b"schema_version = 2\nrevision = 17\n[settings]\n\"grid.columns\" = 0\n";
    fs::write(&path, original).unwrap();
    let controller = SettingsController::open(&path, registry()).unwrap();

    assert!(matches!(
        controller.status().unwrap(),
        ControllerStatus::RepairRequired(ConfigError::InvalidPersistentValue { .. })
    ));
    assert_eq!(controller.snapshot().unwrap().revision(), 17);
    assert_eq!(fs::read(&path).unwrap().as_slice(), &original[..]);
    let repaired = controller.repair(17).unwrap();
    assert_eq!(repaired.revision(), 18);
    assert!(repaired.overrides().is_empty());
    assert_ne!(fs::read(&path).unwrap().as_slice(), &original[..]);
    let reopened = SettingsController::open(&path, registry()).unwrap();
    assert_eq!(reopened.status().unwrap(), ControllerStatus::Ready);
    let persisted = reopened.snapshot().unwrap();
    assert_eq!(persisted.revision(), 18);
    assert!(persisted.overrides().is_empty());
}

#[test]
fn explicit_repair_recovers_recognized_current_schema_decode_errors() {
    type RepairableCase<'a> = (&'a str, &'a [u8], u64, fn(&DocumentError) -> bool);

    let cases: &[RepairableCase<'_>] = &[
        (
            "malformed",
            b"schema_version = 2\nrevision = 17\n[settings]\n\"grid.columns\" = \n",
            17,
            |error| matches!(error, DocumentError::InvalidToml),
        ),
        (
            "missing-revision",
            b"schema_version = 2\n[settings]\n\"grid.columns\" = 240\n",
            0,
            |error| matches!(error, DocumentError::InvalidField("revision")),
        ),
        (
            "invalid-revision",
            b"schema_version = 2\nrevision = \"invalid\"\n[settings]\n\"grid.columns\" = 240\n",
            0,
            |error| matches!(error, DocumentError::InvalidField("revision")),
        ),
        (
            "overflow-revision",
            b"schema_version = 2\nrevision = 9223372036854775808\n[settings]\n\"grid.columns\" = 240\n",
            0,
            |error| matches!(error, DocumentError::InvalidToml),
        ),
    ];
    for (name, original, expected_revision, expected_error) in cases {
        let directory = TestDirectory::new();
        let path = directory.config();
        let backup_path = directory.0.join("settings.toml.bak");
        let backup = b"schema_version = 2\nrevision = 16\n[settings]\n";
        fs::write(&path, original).unwrap();
        fs::write(&backup_path, backup).unwrap();
        let controller = SettingsController::open(&path, registry()).unwrap();

        assert!(
            matches!(
                controller.status().unwrap(),
                ControllerStatus::RepairRequired(ConfigError::Document(error))
                    if expected_error(&error)
            ),
            "{name}"
        );
        assert_eq!(
            controller.snapshot().unwrap().revision(),
            *expected_revision
        );
        assert_eq!(fs::read(&path).unwrap().as_slice(), *original);
        assert_eq!(fs::read(&backup_path).unwrap().as_slice(), backup);

        let repaired = controller.repair(*expected_revision).unwrap();
        assert_eq!(repaired.revision(), *expected_revision + 1);
        assert!(repaired.overrides().is_empty());
        assert_eq!(fs::read(&backup_path).unwrap().as_slice(), backup);
        let archive = fs::read_dir(&directory.0)
            .unwrap()
            .map(Result::unwrap)
            .find(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("settings.toml.corrupt-")
            })
            .unwrap_or_else(|| panic!("missing {name} recovery archive"));
        assert_eq!(fs::read(archive.path()).unwrap().as_slice(), *original);
    }
}

#[test]
fn unquoted_dotted_setting_path_without_revision_remains_read_only() {
    let directory = TestDirectory::new();
    let path = directory.config();
    let original = b"schema_version = 2\n[settings]\ngrid.columns = \n";
    fs::write(&path, original).unwrap();
    let controller = SettingsController::open(&path, registry()).unwrap();

    assert!(matches!(
        controller.status().unwrap(),
        ControllerStatus::ReadOnlyUnclassifiableDocument(ConfigError::Document(
            DocumentError::InvalidToml
        ))
    ));
    assert_eq!(controller.snapshot().unwrap().revision(), 0);
    assert!(matches!(
        controller.repair(0),
        Err(ConfigError::ReadOnlyUnclassifiableDocument)
    ));
    assert_eq!(fs::read(&path).unwrap().as_slice(), &original[..]);
}

#[test]
fn dotted_setting_path_matching_single_segment_key_without_revision_is_read_only() {
    let directory = TestDirectory::new();
    let path = directory.config();
    let original = b"schema_version = 2\n[settings]\ngrid.columns = 240\n";
    let single_segment_registry = Arc::new(
        Registry::new([descriptor(
            "grid",
            SettingValue::Integer(240),
            SettingType::Integer { min: 32, max: 1024 },
            SettingScope::P,
            None,
            InvalidationClass::Conversion,
            SemanticValidator::None,
        )])
        .unwrap(),
    );
    fs::write(&path, original).unwrap();
    let controller = SettingsController::open(&path, single_segment_registry).unwrap();

    assert!(matches!(
        controller.status().unwrap(),
        ControllerStatus::ReadOnlyUnclassifiableDocument(ConfigError::Document(
            DocumentError::InvalidField("revision")
        ))
    ));
    assert_eq!(controller.snapshot().unwrap().revision(), 0);
    assert!(matches!(
        controller.repair(0),
        Err(ConfigError::ReadOnlyUnclassifiableDocument)
    ));
    assert_eq!(fs::read(&path).unwrap().as_slice(), &original[..]);
    assert!(
        !fs::read_dir(&directory.0)
            .unwrap()
            .map(Result::unwrap)
            .any(|entry| entry
                .file_name()
                .to_string_lossy()
                .starts_with("settings.toml.corrupt-"))
    );
}

#[test]
fn unknown_setting_keeps_mixed_invalid_document_read_only() {
    let directory = TestDirectory::new();
    let path = directory.config();
    let original =
        b"schema_version = 2\nrevision = 17\n[settings]\n\"grid.columns\" = 0\n\"z.unknown\" = 1\n";
    fs::write(&path, original).unwrap();
    let controller = SettingsController::open(&path, registry()).unwrap();

    assert!(matches!(
        controller.status().unwrap(),
        ControllerStatus::ReadOnlyUnclassifiableDocument(ConfigError::UnknownSetting(key))
            if key.as_str() == "z.unknown"
    ));
    assert_eq!(controller.snapshot().unwrap().revision(), 17);
    assert_eq!(fs::read(&path).unwrap().as_slice(), &original[..]);
    assert!(matches!(
        controller.repair(17),
        Err(ConfigError::ReadOnlyUnclassifiableDocument)
    ));
    assert_eq!(fs::read(&path).unwrap().as_slice(), &original[..]);
    let malformed_path = directory.0.join("unknown-malformed.toml");
    let malformed_original = b"schema_version = 2\nrevision = 17\n[settings]\n\"z.unknown\" = \n";
    fs::write(&malformed_path, malformed_original).unwrap();
    let malformed = SettingsController::open(&malformed_path, registry()).unwrap();
    assert!(matches!(
        malformed.status().unwrap(),
        ControllerStatus::ReadOnlyUnclassifiableDocument(ConfigError::Document(
            DocumentError::InvalidToml
        ))
    ));
    assert!(matches!(
        malformed.repair(17),
        Err(ConfigError::ReadOnlyUnclassifiableDocument)
    ));
    assert_eq!(
        fs::read(&malformed_path).unwrap().as_slice(),
        &malformed_original[..]
    );
}

#[test]
fn unknown_assignment_on_malformed_line_remains_read_only() {
    let directory = TestDirectory::new();
    let path = directory.config();
    let original = b"schema_version = 2\nrevision = 17\n[settings]\n\"grid.columns\" = 240, \"z.unknown\" = 1\n";
    fs::write(&path, original).unwrap();
    let controller = SettingsController::open(&path, registry()).unwrap();

    assert!(matches!(
        controller.status().unwrap(),
        ControllerStatus::ReadOnlyUnclassifiableDocument(ConfigError::Document(
            DocumentError::InvalidToml
        ))
    ));
    let revision = controller.snapshot().unwrap().revision();
    assert!(matches!(
        controller.repair(revision),
        Err(ConfigError::ReadOnlyUnclassifiableDocument)
    ));
    assert_eq!(fs::read(&path).unwrap().as_slice(), &original[..]);
}

#[test]
fn malformed_document_classes_are_rejected_before_snapshot_publication() {
    type MalformedDocumentCase<'a> = (&'a [u8], fn(&DocumentError) -> bool);

    let cases: &[MalformedDocumentCase<'_>] = &[
        (
            b"schema_version = 2\nrevision = 0\n[settings]\n\"grid.columns\" = 240\n\"grid.columns\" = 241\n",
            |error| matches!(error, DocumentError::DuplicateKey),
        ),
        (
            b"schema_version = 2\nrevision = 0\n[settings]\n\"conversion.gamma\" = nan\n",
            |error| matches!(error, DocumentError::NonFiniteNumber),
        ),
        (
            b"schema_version = 0\nrevision = 0\n[settings]\n",
            |error| matches!(error, DocumentError::UnsupportedVersion(0)),
        ),
    ];
    for (index, (bytes, expected)) in cases.iter().enumerate() {
        let directory = TestDirectory::new();
        let path = directory.0.join(format!("case-{index}.toml"));
        fs::write(&path, bytes).unwrap();
        let controller = SettingsController::open(&path, registry()).unwrap();
        assert!(matches!(
            controller.status().unwrap(),
            ControllerStatus::ReadOnlyUnclassifiableDocument(
                ConfigError::Document(error)
            ) if expected(&error)
        ));
        assert_eq!(controller.snapshot().unwrap().revision(), 0);
    }

    let directory = TestDirectory::new();
    let path = directory.config();
    let mut invalid_utf8 = b"schema_version = 2\nrevision = 0\n[settings]\n".to_vec();
    invalid_utf8.push(0xff);
    fs::write(&path, invalid_utf8).unwrap();
    assert!(matches!(
        read_status(&path),
        ControllerStatus::ReadOnlyUnclassifiableDocument(ConfigError::Document(
            DocumentError::InvalidUtf8
        ))
    ));
}

#[test]
fn nesting_unknown_keys_overflow_and_session_persistence_are_bounded() {
    let directory = TestDirectory::new();
    let path = directory.config();
    let nested = format!(
        "schema_version = 2\nrevision = 0\n[settings]\n\"grid.columns\" = {}0{}\n",
        "[".repeat(MAX_NESTING_DEPTH + 1),
        "]".repeat(MAX_NESTING_DEPTH + 1)
    );
    fs::write(&path, nested).unwrap();
    assert!(matches!(
        read_status(&path),
        ControllerStatus::ReadOnlyUnclassifiableDocument(ConfigError::Document(
            DocumentError::ExcessiveNesting { .. }
        ))
    ));

    fs::write(
        &path,
        b"schema_version = 2\nrevision = 0\n[settings]\n\"grid.colums\" = 240\n",
    )
    .unwrap();
    assert!(matches!(
        read_status(&path),
        ControllerStatus::ReadOnlyUnclassifiableDocument(ConfigError::UnknownSetting(_))
    ));

    let session_controller =
        SettingsController::open(directory.0.join("session.toml"), registry()).unwrap();
    assert!(matches!(
        session_controller.apply_batch(
            0,
            &[(
                key("diagnostics.overlay"),
                SettingChange::Set(SettingValue::Boolean(true))
            )],
        ),
        Err(ConfigError::SessionSettingCannotPersist(_))
    ));

    let oversized = vec![b' '; MAX_CONFIG_BYTES + 1];
    fs::write(&path, oversized).unwrap();
    assert!(matches!(
        read_status(&path),
        ControllerStatus::ReadOnlyUnclassifiableDocument(ConfigError::Document(
            DocumentError::TooLarge { .. }
        ))
    ));
}

#[test]
fn quoted_table_header_depth_is_preflighted_before_parsing() {
    let directory = TestDirectory::new();
    let path = directory.config();
    let suffix = ".a".repeat(MAX_NESTING_DEPTH);
    let deep_headers = [
        format!("[settings.\"x]\"{suffix}]"),
        format!(r#"[settings."x\"]"{suffix}]"#),
        format!("[settings.'x]'{suffix}]"),
    ];

    for header in deep_headers {
        let document = format!("schema_version = 2\nrevision = 0\n{header}\n");
        fs::write(&path, document).unwrap();
        assert!(matches!(
            read_status(&path),
            ControllerStatus::ReadOnlyUnclassifiableDocument(ConfigError::Document(
                DocumentError::ExcessiveNesting {
                    limit: MAX_NESTING_DEPTH
                }
            ))
        ));
    }

    for header in [r#"["extra]"]"#, "['extra]']"] {
        let document = format!("schema_version = 2\nrevision = 0\n{header}\n");
        fs::write(&path, document).unwrap();
        assert!(matches!(
            read_status(&path),
            ControllerStatus::ReadOnlyUnclassifiableDocument(ConfigError::Document(
                DocumentError::UnknownRootField(field)
            )) if field == "extra]"
        ));
    }
}

#[test]
fn oversized_registered_string_is_rejected_without_publishing_snapshot() {
    let directory = TestDirectory::new();
    let path = directory.config();
    let max_chars = MAX_CONFIG_BYTES + 1;
    let setting_key = key("application.label");
    let registry = Arc::new(
        Registry::new([descriptor(
            "application.label",
            SettingValue::text("default"),
            SettingType::String { max_chars },
            SettingScope::A,
            None,
            InvalidationClass::Controller,
            SemanticValidator::None,
        )])
        .unwrap(),
    );
    let original =
        b"schema_version = 2\nrevision = 5\n[settings]\n\"application.label\" = \"previous\"\n";
    fs::write(&path, original).unwrap();
    let controller = SettingsController::open(&path, registry).unwrap();
    let before = controller.snapshot().unwrap();
    let changes = [(
        setting_key,
        SettingChange::Set(SettingValue::text("x".repeat(max_chars))),
    )];
    let original_changes = changes.clone();

    assert!(matches!(
        controller.apply_batch(before.revision(), &changes),
        Err(ConfigError::Document(DocumentError::TooLarge {
            limit: MAX_CONFIG_BYTES
        }))
    ));
    assert_eq!(controller.snapshot().unwrap().as_ref(), before.as_ref());
    assert_eq!(changes, original_changes);
    assert_eq!(fs::read(path).unwrap().as_slice(), &original[..]);
}

#[test]
fn playback_loop_bounds_validate_requested_and_effective_values() {
    let registry = Registry::new(ascii_config::playback_scene::descriptors()).unwrap();
    let start = key("playback.loop-start-ms");
    let end = key("playback.loop-end-ms");
    let layers = |start_value, end_value| {
        let mut layers = SettingLayers::default();
        layers.set(
            SettingSource::Package,
            start.clone(),
            SettingValue::Integer(start_value),
        );
        layers.set(
            SettingSource::Package,
            end.clone(),
            SettingValue::Integer(end_value),
        );
        layers
    };
    let violation = |result| {
        assert!(matches!(
            result,
            Err(ResolveError::SemanticViolation { key, related: Some(related) })
                if key == end && related == start
        ));
    };

    for end_value in [100, 99] {
        violation(resolve_settings(
            &registry,
            &layers(100, end_value),
            &Constraints::default(),
        ));
    }
    for end_value in [0, 101] {
        let resolved =
            resolve_settings(&registry, &layers(100, end_value), &Constraints::default())
                .expect("natural end or a later explicit end is valid");
        let value = resolved.get(&end).unwrap();
        assert_eq!(value.requested(), &SettingValue::Integer(end_value));
        assert_eq!(value.effective(), &SettingValue::Integer(end_value));
        assert_eq!(value.source(), Some(SettingSource::Package));
    }

    let mut constraints = Constraints::default();
    constraints.set(
        end.clone(),
        EffectiveConstraint::Unavailable {
            fallback: SettingValue::Integer(101),
            reason: ConstraintReason::ResourceLimit,
        },
    );
    // A valid fallback cannot make an invalid request acceptable.
    violation(resolve_settings(&registry, &layers(100, 100), &constraints));

    for fallback in [100, 99] {
        constraints.set(
            end.clone(),
            EffectiveConstraint::Unavailable {
                fallback: SettingValue::Integer(fallback),
                reason: ConstraintReason::ResourceLimit,
            },
        );
        violation(resolve_settings(&registry, &layers(100, 101), &constraints));
    }
    constraints.set(
        end.clone(),
        EffectiveConstraint::Unavailable {
            fallback: SettingValue::Integer(0),
            reason: ConstraintReason::ResourceLimit,
        },
    );
    let resolved = resolve_settings(&registry, &layers(100, 101), &constraints).unwrap();
    let value = resolved.get(&end).unwrap();
    assert_eq!(value.requested(), &SettingValue::Integer(101));
    assert_eq!(value.effective(), &SettingValue::Integer(0));
    assert_eq!(value.source(), Some(SettingSource::Package));
    assert_eq!(
        value.constraint_reason(),
        Some(ConstraintReason::ResourceLimit)
    );
}

// These v1 documents are synthetic migration inputs, not historical defaults.
#[test]
fn cfg006_synthetic_migration_reopen_reset_and_package_provenance() {
    let cases = [
        (
            "playback.fps",
            "30",
            SettingValue::Integer(30),
            "60",
            SettingValue::Integer(60),
        ),
        ("playback.speed", "1.0", number(1.0), "1.5", number(1.5)),
        (
            "playback.loop",
            "true",
            SettingValue::Boolean(true),
            "false",
            SettingValue::Boolean(false),
        ),
        (
            "playback.loop-start-ms",
            "0",
            SettingValue::Integer(0),
            "100",
            SettingValue::Integer(100),
        ),
        (
            "playback.loop-end-ms",
            "0",
            SettingValue::Integer(0),
            "100",
            SettingValue::Integer(100),
        ),
        (
            "playback.resume",
            "\"continue\"",
            SettingValue::text("continue"),
            "\"restart\"",
            SettingValue::text("restart"),
        ),
        (
            "playback.loop-transition-ms",
            "0",
            SettingValue::Integer(0),
            "100",
            SettingValue::Integer(100),
        ),
        (
            "scene.seed",
            "1",
            SettingValue::Integer(1),
            "42",
            SettingValue::Integer(42),
        ),
        ("scene.time-scale", "1.0", number(1.0), "0.0", number(0.0)),
        (
            "scene.max-particles",
            "2000",
            SettingValue::Integer(2_000),
            "500",
            SettingValue::Integer(500),
        ),
        (
            "scene.simulation-hz",
            "60",
            SettingValue::Integer(60),
            "30",
            SettingValue::Integer(30),
        ),
        (
            "scene.background-motion",
            "true",
            SettingValue::Boolean(true),
            "false",
            SettingValue::Boolean(false),
        ),
    ];
    let registry = Arc::new(Registry::new(ascii_config::playback_scene::descriptors()).unwrap());
    for (name, default_toml, default, alternate_toml, alternate) in cases {
        for (literal, expected) in [
            (None, &default),
            (Some(default_toml), &default),
            (Some(alternate_toml), &alternate),
        ] {
            let directory = TestDirectory::new();
            let path = directory.config();
            let entry = literal
                .map(|value| format!("\"{name}\" = {value}\n"))
                .unwrap_or_default();
            let old = format!(
                "# Synthetic pre-release data; not deployed history.\nschema_version = 1\nrevision = 4\n[settings]\n{entry}"
            );
            fs::write(&path, old.as_bytes()).unwrap();
            let controller = SettingsController::open(&path, registry.clone()).unwrap();
            assert_eq!(
                controller.status().unwrap(),
                ControllerStatus::Ready,
                "{name}"
            );
            let migrated = controller.snapshot().unwrap();
            assert_eq!(migrated.revision(), 5, "{name}");
            assert_eq!(
                fs::read(path.with_file_name("settings.toml.bak")).unwrap(),
                old.as_bytes()
            );
            assert_eq!(
                migrated.overrides().get(&key(name)),
                literal.map(|_| expected),
                "{name}"
            );
            let setting = migrated.effective().get_str(name).unwrap();
            assert_eq!(setting.requested(), expected, "{name}");
            assert_eq!(setting.effective(), expected, "{name}");
            assert_eq!(
                setting.source(),
                literal.map(|_| SettingSource::Assignment),
                "{name}"
            );
            drop(controller);
            let controller = SettingsController::open(&path, registry.clone()).unwrap();
            assert_eq!(
                controller.snapshot().unwrap().as_ref(),
                migrated.as_ref(),
                "{name}"
            );

            // Combine the persisted assignment with a package suggestion using
            // the real resolver; the controller itself does not ingest packages.
            let mut layers = SettingLayers::default();
            layers.set(SettingSource::Package, key(name), alternate.clone());
            if let Some(value) = migrated.overrides().get(&key(name)) {
                layers.set(SettingSource::Assignment, key(name), value.clone());
            }
            let resolved = resolve_settings(&registry, &layers, &Constraints::default()).unwrap();
            let setting = resolved.get_str(name).unwrap();
            assert_eq!(
                setting.requested(),
                if literal.is_some() {
                    expected
                } else {
                    &alternate
                },
                "{name}"
            );
            assert_eq!(
                setting.source(),
                Some(if literal.is_some() {
                    SettingSource::Assignment
                } else {
                    SettingSource::Package
                }),
                "{name}"
            );

            let reset = controller
                .apply_batch(5, &[(key(name), SettingChange::Reset)])
                .unwrap();
            assert!(!reset.overrides().contains_key(&key(name)), "{name}");
            assert_eq!(
                reset.effective().get_str(name).unwrap().requested(),
                &default,
                "{name}"
            );
            drop(controller);
            let reopened = SettingsController::open(&path, registry.clone())
                .unwrap()
                .snapshot()
                .unwrap();
            assert_eq!(reopened.as_ref(), reset.as_ref(), "{name}");
            let mut package_only = SettingLayers::default();
            package_only.set(SettingSource::Package, key(name), alternate.clone());
            let resolved =
                resolve_settings(&registry, &package_only, &Constraints::default()).unwrap();
            assert_eq!(
                resolved.get_str(name).unwrap().requested(),
                &alternate,
                "{name}"
            );
            assert_eq!(
                resolved.get_str(name).unwrap().source(),
                Some(SettingSource::Package),
                "{name}"
            );
        }
    }
}

#[test]
fn cfg006_loop_batches_rollback_and_stale_writes_leave_disk_and_snapshot_unchanged() {
    let directory = TestDirectory::new();
    let path = directory.config();
    let registry = Arc::new(Registry::new(ascii_config::playback_scene::descriptors()).unwrap());
    let controller = SettingsController::open(&path, registry.clone()).unwrap();
    let initial = controller
        .apply_batch(
            0,
            &[
                (
                    key("playback.loop-start-ms"),
                    SettingChange::Set(SettingValue::Integer(100)),
                ),
                (
                    key("playback.loop-end-ms"),
                    SettingChange::Set(SettingValue::Integer(200)),
                ),
            ],
        )
        .unwrap();
    let bytes = fs::read(&path).unwrap();
    for end in [99, 100] {
        assert!(matches!(
            controller.apply_batch(
                1,
                &[
                    (
                        key("playback.fps"),
                        SettingChange::Set(SettingValue::Integer(60))
                    ),
                    (
                        key("playback.loop-end-ms"),
                        SettingChange::Set(SettingValue::Integer(end))
                    ),
                ]
            ),
            Err(ConfigError::Resolution(
                ResolveError::SemanticViolation { .. }
            ))
        ));
        assert_eq!(controller.snapshot().unwrap().as_ref(), initial.as_ref());
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }
    assert!(matches!(
        controller.apply_batch(
            0,
            &[(
                key("playback.loop-end-ms"),
                SettingChange::Set(SettingValue::Integer(0))
            )]
        ),
        Err(ConfigError::Conflict {
            expected: 0,
            current: 1
        })
    ));
    assert_eq!(controller.snapshot().unwrap().as_ref(), initial.as_ref());
    assert_eq!(fs::read(&path).unwrap(), bytes);
    let natural = controller
        .apply_batch(
            1,
            &[
                (
                    key("playback.loop-start-ms"),
                    SettingChange::Set(SettingValue::Integer(86_400_000)),
                ),
                (
                    key("playback.loop-end-ms"),
                    SettingChange::Set(SettingValue::Integer(0)),
                ),
            ],
        )
        .unwrap();
    assert_eq!(
        natural
            .effective()
            .get_str("playback.loop-end-ms")
            .unwrap()
            .requested(),
        &SettingValue::Integer(0)
    );
    drop(controller);
    assert_eq!(
        SettingsController::open(&path, registry)
            .unwrap()
            .snapshot()
            .unwrap()
            .as_ref(),
        natural.as_ref()
    );
}

#[test]
fn cfg006_nonfinite_toml_is_read_only_and_preserved() {
    let registry = Arc::new(Registry::new(ascii_config::playback_scene::descriptors()).unwrap());
    for name in ["playback.speed", "scene.time-scale"] {
        for literal in ["nan", "inf", "-inf"] {
            let directory = TestDirectory::new();
            let path = directory.config();
            let original =
                format!("schema_version = 2\nrevision = 7\n[settings]\n\"{name}\" = {literal}\n");
            fs::write(&path, original.as_bytes()).unwrap();
            let controller = SettingsController::open(&path, registry.clone()).unwrap();
            assert!(
                matches!(
                    controller.status().unwrap(),
                    ControllerStatus::ReadOnlyUnclassifiableDocument(ConfigError::Document(
                        DocumentError::NonFiniteNumber
                    ))
                ),
                "{name}={literal}"
            );
            let snapshot = controller.snapshot().unwrap();
            assert_eq!(snapshot.revision(), 0);
            assert!(matches!(
                controller.apply_batch(
                    snapshot.revision(),
                    &[(
                        key("playback.fps"),
                        SettingChange::Set(SettingValue::Integer(60))
                    )]
                ),
                Err(ConfigError::ReadOnlyUnclassifiableDocument)
            ));
            assert_eq!(fs::read(&path).unwrap(), original.as_bytes());
        }
    }
}

#[test]
fn every_effect_setting_persists_reopens_resets_and_rejects_stale_revisions() {
    for (name, default, requested) in effects_cases() {
        let directory = TestDirectory::new();
        let path = directory.config();
        let setting_key = key(name);
        let registry = effects_registry();
        let controller = SettingsController::open(&path, registry.clone()).unwrap();

        let written = controller
            .apply_batch(
                0,
                &[(setting_key.clone(), SettingChange::Set(requested.clone()))],
            )
            .unwrap();
        assert_eq!(written.revision(), 1, "{name}");
        let resolved = written.effective().get_str(name).unwrap();
        assert_eq!(resolved.requested(), &requested, "{name}");
        assert_eq!(resolved.effective(), &requested, "{name}");
        assert_eq!(resolved.source(), Some(SettingSource::Assignment), "{name}");

        let mut layered = SettingLayers::default();
        layered.set(SettingSource::Package, setting_key.clone(), default.clone());
        layered.set(
            SettingSource::Assignment,
            setting_key.clone(),
            requested.clone(),
        );
        let before_reset = resolve_settings(&registry, &layered, &Constraints::default()).unwrap();
        let before_reset = before_reset.get(&setting_key).unwrap();
        assert_eq!(before_reset.requested(), &requested, "{name}");
        assert_eq!(before_reset.effective(), &requested, "{name}");
        assert_eq!(
            before_reset.source(),
            Some(SettingSource::Assignment),
            "{name}"
        );

        assert!(matches!(
            controller.apply_batch(
                0,
                &[(setting_key.clone(), SettingChange::Set(default.clone()))],
            ),
            Err(ConfigError::Conflict {
                expected: 0,
                current: 1
            })
        ));
        assert_eq!(
            controller.snapshot().unwrap().as_ref(),
            written.as_ref(),
            "{name}"
        );
        drop(controller);

        let reopened = SettingsController::open(&path, registry.clone()).unwrap();
        let persisted = reopened.snapshot().unwrap();
        assert_eq!(persisted.revision(), 1, "{name}");
        assert_eq!(
            persisted.overrides().get(&setting_key),
            Some(&requested),
            "{name}"
        );
        let persisted_value = persisted.effective().get_str(name).unwrap();
        assert_eq!(persisted_value.requested(), &requested, "{name}");
        assert_eq!(
            persisted_value.source(),
            Some(SettingSource::Assignment),
            "{name}"
        );
        let reset = reopened
            .apply_batch(1, &[(setting_key.clone(), SettingChange::Reset)])
            .unwrap();
        assert_eq!(reset.revision(), 2, "{name}");
        assert!(!reset.overrides().contains_key(&setting_key), "{name}");
        let reset_value = reset.effective().get_str(name).unwrap();
        assert_eq!(reset_value.requested(), &default, "{name}");
        assert_eq!(reset_value.effective(), &default, "{name}");
        assert_eq!(reset_value.source(), None, "{name}");

        let mut package_only = SettingLayers::default();
        package_only.set(SettingSource::Package, setting_key.clone(), default.clone());
        let after_reset =
            resolve_settings(&registry, &package_only, &Constraints::default()).unwrap();
        let after_reset = after_reset.get(&setting_key).unwrap();
        assert_eq!(after_reset.requested(), &default, "{name}");
        assert_eq!(after_reset.effective(), &default, "{name}");
        assert_eq!(after_reset.source(), Some(SettingSource::Package), "{name}");
        drop(reopened);

        let reset_reopened = SettingsController::open(&path, registry).unwrap();
        let reset_persisted = reset_reopened.snapshot().unwrap();
        assert_eq!(reset_persisted.revision(), 2, "{name}");
        assert!(
            !reset_persisted.overrides().contains_key(&setting_key),
            "{name}"
        );
        let reset_value = reset_persisted.effective().get_str(name).unwrap();
        assert_eq!(reset_value.requested(), &default, "{name}");
        assert_eq!(reset_value.source(), None, "{name}");
    }
}

#[test]
fn effects_invalid_mixed_batch_preserves_existing_file() {
    let directory = TestDirectory::new();
    let path = directory.config();
    let registry = effects_registry();
    let controller = SettingsController::open(&path, registry.clone()).unwrap();
    let seeded = controller
        .apply_batch(
            0,
            &[(
                key("effects.scanlines.enabled"),
                SettingChange::Set(SettingValue::Boolean(true)),
            )],
        )
        .unwrap();
    let original_bytes = fs::read(&path).unwrap();
    let changes = [
        (
            key("effects.glitch.enabled"),
            SettingChange::Set(SettingValue::Boolean(true)),
        ),
        (
            key("effects.trails.decay"),
            SettingChange::Set(SettingValue::Number(1.0)),
        ),
    ];

    assert!(matches!(
        controller.apply_batch(seeded.revision(), &changes),
        Err(ConfigError::InvalidPersistentValue {
            key: invalid_key,
            violation: TypeViolation::OutOfRange,
        }) if invalid_key == key("effects.trails.decay")
    ));
    let unchanged = controller.snapshot().unwrap();
    assert_eq!(unchanged.as_ref(), seeded.as_ref());
    assert!(
        unchanged
            .overrides()
            .contains_key(&key("effects.scanlines.enabled"))
    );
    assert!(
        !unchanged
            .overrides()
            .contains_key(&key("effects.glitch.enabled"))
    );
    assert_eq!(
        fs::read(&path).unwrap().as_slice(),
        original_bytes.as_slice()
    );
    drop(controller);

    let reopened = SettingsController::open(&path, registry).unwrap();
    assert_eq!(reopened.snapshot().unwrap().as_ref(), seeded.as_ref());
    assert_eq!(
        fs::read(&path).unwrap().as_slice(),
        original_bytes.as_slice()
    );
}

#[test]
fn synthetic_v1_migration_preserves_every_effect_override_and_absence() {
    for (name, _, requested) in effects_cases() {
        let directory = TestDirectory::new();
        let path = directory.config();
        let legacy = format!(
            "schema_version = 1\nrevision = 8\nsettings = {{ {name:?} = {} }}\n",
            legacy_scalar(&requested)
        );
        fs::write(&path, legacy.as_bytes()).unwrap();

        let migrated = SettingsController::open(&path, effects_registry()).unwrap();
        let snapshot = migrated.snapshot().unwrap();
        assert_eq!(snapshot.revision(), 9, "{name}");
        assert_eq!(
            fs::read(path.with_file_name("settings.toml.bak"))
                .unwrap()
                .as_slice(),
            legacy.as_bytes()
        );
        assert_eq!(
            snapshot.overrides().get(&key(name)),
            Some(&requested),
            "{name}"
        );
        let resolved = snapshot.effective().get_str(name).unwrap();
        assert_eq!(resolved.requested(), &requested, "{name}");
        assert_eq!(resolved.source(), Some(SettingSource::Assignment), "{name}");
    }

    let directory = TestDirectory::new();
    let path = directory.config();
    let legacy = b"schema_version = 1\nrevision = 3\nsettings = {}\n";
    fs::write(&path, legacy).unwrap();
    let migrated = SettingsController::open(&path, effects_registry()).unwrap();
    let snapshot = migrated.snapshot().unwrap();
    assert_eq!(snapshot.revision(), 4);
    assert!(snapshot.overrides().is_empty());
    for (name, default, _) in effects_cases() {
        let resolved = snapshot.effective().get_str(name).unwrap();
        assert_eq!(resolved.requested(), &default, "{name}");
        assert_eq!(resolved.effective(), &default, "{name}");
        assert_eq!(resolved.source(), None, "{name}");
    }
}

#[test]
fn package_effect_requests_keep_provenance_through_capability_and_motion_fallbacks() {
    let registry = effects_registry();
    let cases = effects_cases();
    let mut layers = SettingLayers::default();
    for (name, _, requested) in &cases {
        layers.set(SettingSource::Package, key(name), requested.clone());
    }

    let unconstrained = resolve_settings(&registry, &layers, &Constraints::default()).unwrap();
    let constrained = resolve_settings(
        &registry,
        &layers,
        &effects_policy_constraints(false, true, false),
    )
    .unwrap();
    for (name, _, requested) in cases {
        let plain = unconstrained.get_str(name).unwrap();
        assert_eq!(plain.requested(), &requested, "{name}");
        assert_eq!(plain.effective(), &requested, "{name}");
        assert_eq!(plain.source(), Some(SettingSource::Package), "{name}");
        assert_eq!(plain.constraint_reason(), None, "{name}");

        let (effective, reason) = match name {
            "effects.bloom.enabled" => (
                SettingValue::Boolean(false),
                Some(ConstraintReason::CapabilityUnavailable),
            ),
            "effects.glitch.enabled" => (
                SettingValue::Boolean(false),
                Some(ConstraintReason::AccessibilityPolicy),
            ),
            "transition.in" | "transition.out" => (
                SettingValue::text("none"),
                Some(ConstraintReason::AccessibilityPolicy),
            ),
            "transition.duration-ms" => (
                SettingValue::Integer(0),
                Some(ConstraintReason::AccessibilityPolicy),
            ),
            "transition.on-resume" => (
                SettingValue::Boolean(false),
                Some(ConstraintReason::AccessibilityPolicy),
            ),
            _ => (requested.clone(), None),
        };
        let policy_resolved = constrained.get_str(name).unwrap();
        assert_eq!(policy_resolved.requested(), &requested, "{name}");
        assert_eq!(policy_resolved.effective(), &effective, "{name}");
        assert_eq!(
            policy_resolved.source(),
            Some(SettingSource::Package),
            "{name}"
        );
        assert_eq!(policy_resolved.constraint_reason(), reason, "{name}");
    }
}

#[test]
fn disabling_flashes_replaces_only_glitch_transition_requests() {
    let registry = effects_registry();
    for (incoming, outgoing, effective_in, effective_out, reason_in, reason_out) in [
        (
            "glitch",
            "radial",
            "fade",
            "radial",
            Some(ConstraintReason::AccessibilityPolicy),
            None,
        ),
        (
            "cascade",
            "glitch",
            "cascade",
            "fade",
            None,
            Some(ConstraintReason::AccessibilityPolicy),
        ),
    ] {
        let mut layers = SettingLayers::default();
        layers.set(
            SettingSource::Package,
            key("transition.in"),
            SettingValue::text(incoming),
        );
        layers.set(
            SettingSource::Package,
            key("transition.out"),
            SettingValue::text(outgoing),
        );
        let settings = resolve_settings(
            &registry,
            &layers,
            &effects_policy_constraints(true, false, true),
        )
        .unwrap();

        for (setting, requested, effective, reason) in [
            ("transition.in", incoming, effective_in, reason_in),
            ("transition.out", outgoing, effective_out, reason_out),
        ] {
            let resolved = settings.get_str(setting).unwrap();
            assert_eq!(
                resolved.requested(),
                &SettingValue::text(requested),
                "{setting}"
            );
            assert_eq!(
                resolved.effective(),
                &SettingValue::text(effective),
                "{setting}"
            );
            assert_eq!(resolved.source(), Some(SettingSource::Package), "{setting}");
            assert_eq!(resolved.constraint_reason(), reason, "{setting}");
        }
    }
}

#[test]
fn disallowed_value_rejects_forbidden_fallback_regardless_of_request() {
    let registry = effects_registry();
    let setting_key = key("transition.in");
    let mut constraints = Constraints::default();
    constraints.set(
        setting_key.clone(),
        EffectiveConstraint::DisallowValue {
            value: SettingValue::text("glitch"),
            fallback: SettingValue::text("glitch"),
            reason: ConstraintReason::AccessibilityPolicy,
        },
    );

    for request in ["glitch", "cascade"] {
        let mut layers = SettingLayers::default();
        layers.set(
            SettingSource::Package,
            setting_key.clone(),
            SettingValue::text(request),
        );
        assert_eq!(
            resolve_settings(&registry, &layers, &constraints).unwrap_err(),
            ResolveError::InvalidConstraint(setting_key.clone()),
            "{request}"
        );
    }
}
#[test]
fn assignment_snapshot_composes_over_distinct_package_value_and_reset_reveals_it() {
    let directory = TestDirectory::new();
    let registry = effects_registry();
    let setting_key = key("transition.duration-ms");
    let package_value = SettingValue::Integer(1800);
    let controller = SettingsController::open(directory.config(), registry.clone()).unwrap();
    let assigned = controller
        .apply_batch(
            0,
            &[(
                setting_key.clone(),
                SettingChange::Set(SettingValue::Integer(1200)),
            )],
        )
        .unwrap();

    // The consumer composes controller-owned assignment overrides with the
    // separately supplied package layer; SettingsController does not load packages.
    let mut active_layers = SettingLayers::default();
    active_layers.set(
        SettingSource::Package,
        setting_key.clone(),
        package_value.clone(),
    );
    for (key, value) in assigned.overrides() {
        active_layers.set(SettingSource::Assignment, key.clone(), value.clone());
    }
    let active = resolve_settings(&registry, &active_layers, &Constraints::default()).unwrap();
    let active_value = active.get(&setting_key).unwrap();
    assert_eq!(active_value.requested(), &SettingValue::Integer(1200));
    assert_eq!(active_value.source(), Some(SettingSource::Assignment));

    let reset = controller
        .apply_batch(
            assigned.revision(),
            &[(setting_key.clone(), SettingChange::Reset)],
        )
        .unwrap();
    let mut reset_layers = SettingLayers::default();
    reset_layers.set(
        SettingSource::Package,
        setting_key.clone(),
        package_value.clone(),
    );
    for (key, value) in reset.overrides() {
        reset_layers.set(SettingSource::Assignment, key.clone(), value.clone());
    }
    let after_reset = resolve_settings(&registry, &reset_layers, &Constraints::default()).unwrap();
    let reset_value = after_reset.get(&setting_key).unwrap();
    assert_eq!(reset_value.requested(), &package_value);
    assert_eq!(reset_value.effective(), &package_value);
    assert_eq!(reset_value.source(), Some(SettingSource::Package));
    assert_eq!(
        registry.get(&setting_key).unwrap().default(),
        &SettingValue::Integer(350)
    );
}
fn effects_registry() -> Arc<Registry> {
    Arc::new(
        Registry::new(effects_descriptors().expect("CFG-007 descriptors"))
            .expect("valid CFG-007 registry"),
    )
}

fn effects_cases() -> Vec<(&'static str, SettingValue, SettingValue)> {
    vec![
        (
            "effects.glitch.enabled",
            SettingValue::Boolean(false),
            SettingValue::Boolean(true),
        ),
        (
            "effects.glitch.strength",
            SettingValue::Number(0.1),
            SettingValue::Number(0.75),
        ),
        (
            "effects.glitch.interval-ms",
            SettingValue::Integer(3000),
            SettingValue::Integer(250),
        ),
        (
            "effects.scanlines.enabled",
            SettingValue::Boolean(false),
            SettingValue::Boolean(true),
        ),
        (
            "effects.scanlines.strength",
            SettingValue::Number(0.1),
            SettingValue::Number(0.4),
        ),
        (
            "effects.bloom.enabled",
            SettingValue::Boolean(false),
            SettingValue::Boolean(true),
        ),
        (
            "effects.bloom.strength",
            SettingValue::Number(0.2),
            SettingValue::Number(1.25),
        ),
        (
            "effects.trails.enabled",
            SettingValue::Boolean(false),
            SettingValue::Boolean(true),
        ),
        (
            "effects.trails.decay",
            SettingValue::Number(0.8),
            SettingValue::Number(0.4),
        ),
        (
            "effects.vignette",
            SettingValue::Number(0.0),
            SettingValue::Number(0.7),
        ),
        (
            "effects.noise",
            SettingValue::Number(0.0),
            SettingValue::Number(0.2),
        ),
        (
            "transition.in",
            SettingValue::text("fade"),
            SettingValue::text("cascade"),
        ),
        (
            "transition.out",
            SettingValue::text("fade"),
            SettingValue::text("radial"),
        ),
        (
            "transition.duration-ms",
            SettingValue::Integer(350),
            SettingValue::Integer(0),
        ),
        (
            "transition.easing",
            SettingValue::text("ease-in-out"),
            SettingValue::text("linear"),
        ),
        (
            "transition.direction",
            SettingValue::text("left-to-right"),
            SettingValue::text("bottom-to-top"),
        ),
        (
            "transition.on-resume",
            SettingValue::Boolean(false),
            SettingValue::Boolean(true),
        ),
    ]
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
fn cfg002_five_layers_resolve_in_ascending_priority_with_attribution() {
    let registry = registry();
    let fps = key("playback.fps");
    let order = [
        SettingSource::Package,
        SettingSource::Preset,
        SettingSource::Assignment,
        SettingSource::Session,
    ];
    let mut layers = SettingLayers::default();
    let defaults = resolve_settings(&registry, &layers, &Constraints::default()).expect("resolve");
    assert_eq!(defaults.get(&fps).expect("fps").source(), None);
    assert_eq!(
        defaults.get(&fps).expect("fps").effective(),
        &SettingValue::Integer(30)
    );
    for (index, source) in order.into_iter().enumerate() {
        layers.set(
            source,
            fps.clone(),
            SettingValue::Integer(40 + index as i64),
        );
        let resolved =
            resolve_settings(&registry, &layers, &Constraints::default()).expect("resolve");
        let value = resolved.get(&fps).expect("fps");
        assert_eq!(value.source(), Some(source));
        assert_eq!(value.effective(), &SettingValue::Integer(40 + index as i64));
        assert_eq!(value.constraint_reason(), None);
        assert_eq!(value.constraint_rule(), None);
    }
    // Every lower layer loses to every higher one, in any insertion order.
    for low in 0..order.len() {
        for high in low + 1..order.len() {
            let mut pair = SettingLayers::default();
            pair.set(order[high], fps.clone(), SettingValue::Integer(90));
            pair.set(order[low], fps.clone(), SettingValue::Integer(20));
            let resolved =
                resolve_settings(&registry, &pair, &Constraints::default()).expect("resolve");
            assert_eq!(resolved.get(&fps).expect("fps").source(), Some(order[high]));
        }
    }
    // The application layer is the fifth, authoritative only for A keys.
    layers.set(
        SettingSource::Application,
        key("visibility.covered-threshold"),
        number(0.95),
    );
    let resolved = resolve_settings(&registry, &layers, &Constraints::default()).expect("resolve");
    assert_eq!(
        resolved
            .get_str("visibility.covered-threshold")
            .expect("threshold")
            .source(),
        Some(SettingSource::Application)
    );
}

#[test]
fn cfg002_package_layer_rejects_every_non_portable_key_without_side_effects() {
    let registry = registry();
    for (name, scope) in registry
        .descriptors()
        .map(|descriptor| (descriptor.key().clone(), descriptor.scope()))
        .collect::<Vec<_>>()
    {
        if scope == SettingScope::P {
            continue;
        }
        let default = registry.get(&name).expect("descriptor").default().clone();
        let mut layers = SettingLayers::default();
        layers.set(SettingSource::Package, name.clone(), default);
        let error = resolve_settings(&registry, &layers, &Constraints::default())
            .expect_err("package must not carry A/O/S keys");
        assert!(
            matches!(error, ResolveError::UnauthorizedSource { source: SettingSource::Package, scope: rejected, .. } if rejected == scope),
            "{error:?}"
        );
    }
}

#[test]
fn cfg002_policy_cap_retains_request_and_restores_when_cleared_with_named_rule() {
    let registry = registry();
    let fps = key("playback.fps");
    let mut layers = SettingLayers::default();
    layers.set(
        SettingSource::Assignment,
        fps.clone(),
        SettingValue::Integer(60),
    );
    let before = format!("{layers:?}");
    let mut constraints = Constraints::default();
    constraints.set_with_rule(
        fps.clone(),
        EffectiveConstraint::AtMost {
            value: SettingValue::Integer(10),
            reason: ConstraintReason::PowerPolicy,
        },
        ConstraintRule::new("power.battery-saver.max-fps", None).expect("rule"),
    );
    let capped = resolve_settings(&registry, &layers, &constraints).expect("resolve");
    let value = capped.get(&fps).expect("fps");
    assert_eq!(value.requested(), &SettingValue::Integer(60));
    assert_eq!(value.effective(), &SettingValue::Integer(10));
    assert_eq!(value.source(), Some(SettingSource::Assignment));
    assert_eq!(
        value.constraint_reason(),
        Some(ConstraintReason::PowerPolicy)
    );
    assert_eq!(
        value.constraint_rule().map(ConstraintRule::rule),
        Some("power.battery-saver.max-fps")
    );
    assert_eq!(
        format!("{layers:?}"),
        before,
        "request layers are never rewritten"
    );

    constraints.remove(&fps);
    let restored = resolve_settings(&registry, &layers, &constraints).expect("resolve");
    let value = restored.get(&fps).expect("fps");
    assert_eq!(value.effective(), &SettingValue::Integer(60));
    assert_eq!(value.constraint_reason(), None);
    assert_eq!(value.constraint_rule(), None);

    // A cap above the request is not an override and reports no rule.
    constraints.set_with_rule(
        fps.clone(),
        EffectiveConstraint::AtMost {
            value: SettingValue::Integer(120),
            reason: ConstraintReason::PowerPolicy,
        },
        ConstraintRule::new("power.cap", None).expect("rule"),
    );
    let loose = resolve_settings(&registry, &layers, &constraints).expect("resolve");
    assert_eq!(loose.get(&fps).expect("fps").constraint_rule(), None);
}

#[test]
fn cfg002_unavailable_capability_names_the_missing_capability_per_control() {
    let registry = registry();
    let covered = key("visibility.covered-threshold");
    let resume = key("visibility.resume-threshold");
    let mut layers = SettingLayers::default();
    layers.set(SettingSource::Application, covered.clone(), number(0.95));
    let mut constraints = Constraints::default();
    constraints.set_with_rule(
        covered.clone(),
        EffectiveConstraint::Unavailable {
            fallback: number(0.98),
            reason: ConstraintReason::CapabilityUnavailable,
        },
        ConstraintRule::new("capability.unsupported", Some("window-rectangles")).expect("rule"),
    );
    let resolved = resolve_settings(&registry, &layers, &constraints).expect("resolve");
    let affected = resolved.get(&covered).expect("covered");
    assert_eq!(affected.requested(), &number(0.95));
    assert_eq!(affected.effective(), &number(0.98));
    assert_eq!(
        affected
            .constraint_rule()
            .and_then(ConstraintRule::missing_capability),
        Some("window-rectangles")
    );
    for (name, value) in resolved.iter() {
        if name != &covered {
            assert_eq!(
                value.constraint_reason(),
                None,
                "{name:?} must be untouched"
            );
            assert_eq!(value.constraint_rule(), None);
        }
    }
    assert_eq!(resolved.get(&resume).expect("resume").source(), None);
    assert_eq!(resolved.len(), registry.len());
}

#[test]
fn cfg002_rule_identifiers_are_bounded_and_reset_when_the_constraint_is_replaced() {
    assert!(ConstraintRule::new("", None).is_none());
    assert!(ConstraintRule::new("has space", None).is_none());
    assert!(ConstraintRule::new("line\nbreak", None).is_none());
    assert!(ConstraintRule::new("ok", Some("")).is_none());
    assert!(ConstraintRule::new(&"a".repeat(ascii_config::MAX_RULE_ID_BYTES + 1), None).is_none());
    assert!(ConstraintRule::new(&"a".repeat(ascii_config::MAX_RULE_ID_BYTES), None).is_some());

    let registry = registry();
    let fps = key("playback.fps");
    let mut layers = SettingLayers::default();
    layers.set(
        SettingSource::Session,
        fps.clone(),
        SettingValue::Integer(60),
    );
    let mut constraints = Constraints::default();
    constraints.set_with_rule(
        fps.clone(),
        EffectiveConstraint::AtMost {
            value: SettingValue::Integer(10),
            reason: ConstraintReason::PowerPolicy,
        },
        ConstraintRule::new("old.rule", None).expect("rule"),
    );
    constraints.set(
        fps.clone(),
        EffectiveConstraint::AtMost {
            value: SettingValue::Integer(20),
            reason: ConstraintReason::ResourceLimit,
        },
    );
    let resolved = resolve_settings(&registry, &layers, &constraints).expect("resolve");
    let value = resolved.get(&fps).expect("fps");
    assert_eq!(value.effective(), &SettingValue::Integer(20));
    assert_eq!(value.constraint_rule(), None);
}
