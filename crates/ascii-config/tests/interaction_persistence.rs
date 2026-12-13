use std::{
    fs,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use ascii_config::{
    ConfigError, ConstraintReason, Constraints, ControllerStatus, EffectiveConstraint,
    InvalidationClass, Registry, ResolveError, SemanticValidator, SettingChange, SettingDescriptor,
    SettingKey, SettingLayers, SettingPhase, SettingScope, SettingSource, SettingType,
    SettingValue, SettingsController, interaction_descriptors, resolve_settings,
};

static SEQUENCE: AtomicU64 = AtomicU64::new(0);
struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "ascii-interaction-{}-{}",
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
    Arc::new(Registry::new(interaction_descriptors()).unwrap())
}

// Synthetic, non-default requests and their v1 TOML encodings; no historical defaults are assumed.
fn cases() -> Vec<(&'static str, SettingValue, &'static str)> {
    vec![
        (
            "interaction.pointer.mode",
            SettingValue::text("attract"),
            "\"attract\"",
        ),
        (
            "interaction.pointer.radius-cells",
            SettingValue::Number(12.5),
            "12.5",
        ),
        (
            "interaction.pointer.strength",
            SettingValue::Number(1.5),
            "1.5",
        ),
        (
            "interaction.pointer.smoothing-ms",
            SettingValue::Integer(100),
            "100",
        ),
        (
            "interaction.pointer.max-offset-cells",
            SettingValue::Number(6.0),
            "6.0",
        ),
        (
            "interaction.click.mode",
            SettingValue::text("burst"),
            "\"burst\"",
        ),
        (
            "interaction.click.radius-cells",
            SettingValue::Number(20.0),
            "20.0",
        ),
        (
            "interaction.click.duration-ms",
            SettingValue::Integer(900),
            "900",
        ),
        (
            "interaction.click.strength",
            SettingValue::Number(1.2),
            "1.2",
        ),
        (
            "interaction.click.max-active",
            SettingValue::Integer(12),
            "12",
        ),
        (
            "interaction.click.cooldown-ms",
            SettingValue::Integer(100),
            "100",
        ),
        (
            "interaction.window.mode",
            SettingValue::text("avoid"),
            "\"avoid\"",
        ),
        (
            "interaction.window.margin-cells",
            SettingValue::Number(3.0),
            "3.0",
        ),
        (
            "interaction.window.strength",
            SettingValue::Number(1.0),
            "1.0",
        ),
        (
            "interaction.window.decay-ms",
            SettingValue::Integer(300),
            "300",
        ),
    ]
}

#[test]
fn every_interaction_request_persists_reopens_resets_and_preserves_package_provenance() {
    for (name, value, _) in cases() {
        let directory = Directory::new();
        let path = directory.config();
        let registry = registry();
        let controller = SettingsController::open(&path, registry.clone()).unwrap();
        let original = controller.snapshot().unwrap();
        let default = original
            .effective()
            .get_str(name)
            .unwrap()
            .requested()
            .clone();
        assert_ne!(value, default, "{name}");
        let saved = controller
            .apply_batch(0, &[(key(name), SettingChange::Set(value.clone()))])
            .unwrap();
        assert_eq!(saved.overrides().get(&key(name)), Some(&value), "{name}");
        assert_eq!(original.revision(), 0);
        let reopened = SettingsController::open(&path, registry.clone()).unwrap();
        assert_eq!(
            reopened.snapshot().unwrap().as_ref(),
            saved.as_ref(),
            "{name}"
        );

        let mut layers = SettingLayers::default();
        layers.set(SettingSource::Package, key(name), value.clone());
        let resolved = resolve_settings(&registry, &layers, &Constraints::default()).unwrap();
        let request = resolved.get_str(name).unwrap();
        assert_eq!(request.requested(), &value);
        assert_eq!(request.source(), Some(SettingSource::Package));

        let reset = reopened
            .apply_batch(saved.revision(), &[(key(name), SettingChange::Reset)])
            .unwrap();
        assert!(!reset.overrides().contains_key(&key(name)), "{name}");
        assert_eq!(
            reset.effective().get_str(name).unwrap().requested(),
            &default,
            "{name}"
        );
        assert_eq!(
            SettingsController::open(&path, registry)
                .unwrap()
                .snapshot()
                .unwrap()
                .as_ref(),
            reset.as_ref()
        );
    }
}

#[test]
fn synthetic_v1_migration_preserves_each_request_and_absence() {
    for (name, value, literal) in cases() {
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
        assert_eq!(migrated.overrides().len(), 1);
        assert_eq!(migrated.overrides().get(&key(name)), Some(&value), "{name}");
        assert_eq!(
            fs::read(path.with_file_name("settings.toml.bak")).unwrap(),
            old.as_bytes()
        );
        assert_eq!(
            SettingsController::open(&path, registry)
                .unwrap()
                .snapshot()
                .unwrap()
                .as_ref(),
            migrated.as_ref()
        );
    }
}

#[test]
fn invalid_interaction_batches_and_stale_edits_leave_snapshot_and_disk_unchanged() {
    for (name, value, _) in cases() {
        let directory = Directory::new();
        let path = directory.config();
        let controller = SettingsController::open(&path, registry()).unwrap();
        let saved = controller
            .apply_batch(0, &[(key(name), SettingChange::Set(value.clone()))])
            .unwrap();
        let bytes = fs::read(&path).unwrap();
        let other = if name == "interaction.pointer.mode" {
            "interaction.click.mode"
        } else {
            "interaction.pointer.mode"
        };
        let companion = if other == "interaction.click.mode" {
            "burst"
        } else {
            "attract"
        };
        let invalid = [
            (
                key(other),
                SettingChange::Set(SettingValue::text(companion)),
            ),
            (key(name), SettingChange::Set(SettingValue::Boolean(true))),
        ];
        assert!(
            matches!(
                controller.apply_batch(1, &invalid),
                Err(ConfigError::InvalidPersistentValue { .. })
            ),
            "{name}"
        );
        assert!(
            matches!(
                controller.apply_batch(0, &[(key(name), SettingChange::Reset)]),
                Err(ConfigError::Conflict {
                    expected: 0,
                    current: 1
                })
            ),
            "{name}"
        );
        assert_eq!(controller.snapshot().unwrap().as_ref(), saved.as_ref());
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }
}

#[test]
fn portable_requests_do_not_grant_local_consent_and_constraints_retain_reasons() {
    // This application-scoped descriptor is a synthetic local policy input, not an OS observer.
    let consent = SettingDescriptor::new(
        key("privacy.pointer-observation"),
        SettingValue::Boolean(false),
        SettingType::Boolean,
        SettingScope::A,
        SettingPhase::V1,
        Some("pointer-position"),
        InvalidationClass::Observer,
        SemanticValidator::None,
    )
    .unwrap();
    let registry = Registry::new(interaction_descriptors().into_iter().chain([consent])).unwrap();
    let mut layers = SettingLayers::default();
    for (name, value) in [
        ("interaction.pointer.mode", "attract"),
        ("interaction.click.mode", "burst"),
        ("interaction.window.mode", "avoid"),
    ] {
        layers.set(SettingSource::Package, key(name), SettingValue::text(value));
    }
    layers.set(
        SettingSource::Package,
        key("interaction.click.strength"),
        SettingValue::Number(2.0),
    );
    let mut constraints = Constraints::default();
    for name in [
        "interaction.pointer.mode",
        "interaction.click.mode",
        "interaction.window.mode",
    ] {
        constraints.set(
            key(name),
            EffectiveConstraint::Unavailable {
                fallback: SettingValue::text("none"),
                reason: ConstraintReason::CapabilityUnavailable,
            },
        );
    }
    constraints.set(
        key("interaction.click.strength"),
        EffectiveConstraint::AtMost {
            value: SettingValue::Number(0.5),
            reason: ConstraintReason::AccessibilityPolicy,
        },
    );
    let resolved = resolve_settings(&registry, &layers, &constraints).unwrap();
    let consent = resolved.get_str("privacy.pointer-observation").unwrap();
    assert_eq!(consent.requested(), &SettingValue::Boolean(false));
    assert_eq!(consent.source(), None);
    for (name, requested) in [
        ("interaction.pointer.mode", "attract"),
        ("interaction.click.mode", "burst"),
        ("interaction.window.mode", "avoid"),
    ] {
        let value = resolved.get_str(name).unwrap();
        assert_eq!(value.requested(), &SettingValue::text(requested));
        assert_eq!(value.effective(), &SettingValue::text("none"));
        assert_eq!(value.source(), Some(SettingSource::Package));
        assert_eq!(
            value.constraint_reason(),
            Some(ConstraintReason::CapabilityUnavailable)
        );
    }
    let strength = resolved.get_str("interaction.click.strength").unwrap();
    assert_eq!(strength.requested(), &SettingValue::Number(2.0));
    assert_eq!(strength.effective(), &SettingValue::Number(0.5));
    assert_eq!(
        strength.constraint_reason(),
        Some(ConstraintReason::AccessibilityPolicy)
    );
    layers.set(
        SettingSource::Package,
        key("privacy.pointer-observation"),
        SettingValue::Boolean(true),
    );
    assert!(matches!(
        resolve_settings(&registry, &layers, &constraints),
        Err(ResolveError::UnauthorizedSource {
            source: SettingSource::Package,
            scope: SettingScope::A,
            ..
        })
    ));
}
