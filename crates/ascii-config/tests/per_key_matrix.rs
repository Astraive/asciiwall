//! CFG-006 and CFG-009 evidence: an independently parameterized per-key matrix
//! covering round-trip persistence, reopen, reset, stale-revision rejection,
//! mixed-batch rollback and package/export authority for every owned key.

use std::{
    fs,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use ascii_config::{
    ConfigError, Constraints, Registry, ResolveError, SettingChange, SettingKey, SettingLayers,
    SettingScope, SettingSource, SettingValue, SettingsController, playback_scene,
    privacy_descriptors, resolve_settings,
};

static SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new() -> Self {
        let n = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("ascii-config-matrix-{}-{n}", std::process::id()));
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

fn text(value: &str) -> SettingValue {
    SettingValue::text(value)
}

fn num(value: f64) -> SettingValue {
    SettingValue::number(value).unwrap()
}

/// (key, valid non-default value or `None` when v1 has none, invalid value)
type Case = (&'static str, Option<SettingValue>, SettingValue);

fn playback_cases() -> Vec<Case> {
    use SettingValue::{Boolean, Integer};
    vec![
        ("playback.fps", Some(Integer(60)), Integer(121)),
        ("playback.speed", Some(num(1.5)), num(4.1)),
        ("playback.loop", Some(Boolean(false)), text("yes")),
        (
            "playback.loop-start-ms",
            Some(Integer(100)),
            Integer(86_400_001),
        ),
        ("playback.loop-end-ms", Some(Integer(100)), Integer(-1)),
        ("playback.resume", Some(text("restart")), text("bogus")),
        (
            "playback.loop-transition-ms",
            Some(Integer(500)),
            Integer(2001),
        ),
        ("scene.seed", Some(Integer(7)), Integer(4_294_967_296)),
        ("scene.time-scale", Some(num(2.0)), num(4.5)),
        ("scene.max-particles", Some(Integer(500)), Integer(20_001)),
        ("scene.simulation-hz", Some(Integer(30)), Integer(14)),
        ("scene.background-motion", Some(Boolean(false)), Integer(1)),
    ]
}

fn privacy_cases() -> Vec<Case> {
    use SettingValue::Boolean;
    vec![
        (
            "privacy.pointer-observation",
            Some(Boolean(true)),
            text("yes"),
        ),
        (
            "privacy.button-observation",
            Some(Boolean(true)),
            text("yes"),
        ),
        (
            "privacy.window-observation",
            Some(Boolean(true)),
            text("yes"),
        ),
        (
            "privacy.interaction-scope",
            Some(text("global-observed")),
            text("everything"),
        ),
        (
            "privacy.observe-right-click",
            Some(Boolean(true)),
            text("yes"),
        ),
        (
            "privacy.observe-middle-click",
            Some(Boolean(true)),
            text("yes"),
        ),
        ("privacy.observe-wheel", Some(Boolean(true)), text("yes")),
        ("privacy.network-enabled", Some(Boolean(true)), text("yes")),
        (
            "privacy.diagnostics-detail",
            Some(text("minimal")),
            text("verbose"),
        ),
        // Reserved false in v1: there is no valid alternate and true is rejected.
        ("privacy.crash-upload", None, Boolean(true)),
    ]
}

fn registry_of(descriptors: Vec<ascii_config::SettingDescriptor>) -> Arc<Registry> {
    Arc::new(Registry::new(descriptors).expect("registry"))
}

/// A companion key (distinct from `name`) that is valid to change in the same batch.
fn companion(name: &str, group: &[Case]) -> (SettingKey, SettingValue) {
    let (other, value, _) = group
        .iter()
        .find(|(candidate, alt, _)| *candidate != name && alt.is_some())
        .expect("a companion exists");
    // Avoid companions that cross-validate with the key under test.
    let (other, value) = if name.starts_with("playback.loop") && other.starts_with("playback.loop")
    {
        ("scene.seed", &Some(SettingValue::Integer(9)))
    } else {
        (*other, value)
    };
    (key(other), value.clone().unwrap())
}

fn run_matrix(group: Vec<Case>, registry: &Arc<Registry>, label: &str) {
    for (name, alternate, invalid) in &group {
        let setting = key(name);
        let default = registry.get(&setting).unwrap().default().clone();
        let directory = TestDirectory::new();
        let path = directory.config();
        let controller = SettingsController::open(&path, registry.clone()).unwrap();

        // Invalid input fails before any state or disk change.
        let pristine = controller.snapshot().unwrap();
        let rejected =
            controller.apply_batch(0, &[(setting.clone(), SettingChange::Set(invalid.clone()))]);
        assert!(
            rejected.is_err(),
            "{label} {name}: invalid value must be rejected"
        );
        assert_eq!(
            controller.snapshot().unwrap().as_ref(),
            pristine.as_ref(),
            "{name}"
        );
        let Some(alternate) = alternate else {
            continue;
        };

        // Round-trip: set, reopen from disk, reset exposes the default.
        let set = controller
            .apply_batch(
                0,
                &[(setting.clone(), SettingChange::Set(alternate.clone()))],
            )
            .unwrap();
        assert_eq!(set.revision(), 1, "{name}");
        let resolved = set.effective().get(&setting).unwrap();
        assert_eq!(resolved.requested(), alternate, "{name}");
        assert_eq!(set.overrides().get(&setting), Some(alternate), "{name}");
        let reopened = SettingsController::open(&path, registry.clone()).unwrap();
        assert_eq!(
            reopened.snapshot().unwrap().as_ref(),
            set.as_ref(),
            "{name}"
        );

        // Mixed valid + invalid batch changes nothing, in memory or on disk.
        let bytes = fs::read(&path).unwrap();
        let (companion_key, companion_value) = companion(name, &group);
        let error = controller
            .apply_batch(
                set.revision(),
                &[
                    (
                        companion_key.clone(),
                        SettingChange::Set(companion_value.clone()),
                    ),
                    (setting.clone(), SettingChange::Set(invalid.clone())),
                ],
            )
            .unwrap_err();
        assert!(
            matches!(
                error,
                ConfigError::InvalidPersistentValue { .. } | ConfigError::Resolution(_)
            ),
            "{name}: {error:?}"
        );
        assert_eq!(
            controller.snapshot().unwrap().as_ref(),
            set.as_ref(),
            "{name}"
        );
        assert_eq!(fs::read(&path).unwrap(), bytes, "{name}");

        // Reset removes the override and exposes the next layer (the default).
        let reset = controller
            .apply_batch(set.revision(), &[(setting.clone(), SettingChange::Reset)])
            .unwrap();
        assert_eq!(reset.revision(), 2, "{name}");
        assert_eq!(
            reset.effective().get(&setting).unwrap().requested(),
            &default,
            "{name}"
        );
        assert!(reset.overrides().get(&setting).is_none(), "{name}");
        let after_reset = fs::read(&path).unwrap();

        // A stale writer is told the current revision and changes nothing.
        let stale =
            controller.apply_batch(0, &[(companion_key, SettingChange::Set(companion_value))]);
        assert!(
            matches!(
                stale,
                Err(ConfigError::Conflict {
                    expected: 0,
                    current: 2
                })
            ),
            "{name}: {stale:?}"
        );
        assert_eq!(
            controller.snapshot().unwrap().as_ref(),
            reset.as_ref(),
            "{name}"
        );
        assert_eq!(fs::read(&path).unwrap(), after_reset, "{name}");
    }
}

#[test]
fn every_playback_and_scene_key_round_trips_resets_and_rolls_back() {
    let registry = registry_of(playback_scene::descriptors());
    run_matrix(playback_cases(), &registry, "CFG-006");
}

#[test]
fn every_privacy_key_round_trips_resets_and_rolls_back() {
    let registry = registry_of(privacy_descriptors().into());
    run_matrix(privacy_cases(), &registry, "CFG-009");
}

#[test]
fn p_scope_keys_may_be_packaged_and_a_scope_keys_never_can() {
    for (descriptors, cases, expected_scope, package_allowed) in [
        (
            playback_scene::descriptors(),
            playback_cases(),
            SettingScope::P,
            true,
        ),
        (
            privacy_descriptors().into(),
            privacy_cases(),
            SettingScope::A,
            false,
        ),
    ] {
        let registry = Registry::new(descriptors).unwrap();
        for (name, alternate, invalid) in cases {
            let setting = key(name);
            assert_eq!(
                registry.get(&setting).unwrap().scope(),
                expected_scope,
                "{name}"
            );
            // Reserved crash-upload has no valid alternate; probe with its default.
            let value =
                alternate.unwrap_or_else(|| registry.get(&setting).unwrap().default().clone());
            let mut layers = SettingLayers::default();
            layers.set(SettingSource::Package, setting.clone(), value);
            let outcome = resolve_settings(&registry, &layers, &Constraints::default());
            if package_allowed {
                let effective = outcome.unwrap_or_else(|error| panic!("{name}: {error:?}"));
                assert_eq!(
                    effective.get(&setting).unwrap().source(),
                    Some(SettingSource::Package)
                );
            } else {
                assert!(
                    matches!(outcome, Err(ResolveError::UnauthorizedSource { .. })),
                    "{name}: package must not request application-scope keys"
                );
            }
            // An invalid package value is rejected regardless of authority.
            let mut layers = SettingLayers::default();
            layers.set(SettingSource::Package, setting.clone(), invalid);
            assert!(
                resolve_settings(&registry, &layers, &Constraints::default()).is_err(),
                "{name}"
            );
            // Application-scope requests are accepted only for A scope keys.
            let mut layers = SettingLayers::default();
            layers.set(
                SettingSource::Application,
                setting.clone(),
                registry.get(&setting).unwrap().default().clone(),
            );
            let app = resolve_settings(&registry, &layers, &Constraints::default());
            assert_eq!(app.is_ok(), !package_allowed, "{name}");
        }
    }
}

#[test]
fn reserved_crash_upload_true_is_rejected_even_via_a_complete_valid_batch() {
    let registry = registry_of(privacy_descriptors().into());
    let directory = TestDirectory::new();
    let controller = SettingsController::open(directory.config(), registry).unwrap();
    let error = controller
        .apply_batch(
            0,
            &[
                (
                    key("privacy.network-enabled"),
                    SettingChange::Set(SettingValue::Boolean(true)),
                ),
                (
                    key("privacy.crash-upload"),
                    SettingChange::Set(SettingValue::Boolean(true)),
                ),
            ],
        )
        .unwrap_err();
    assert!(
        matches!(
            error,
            ConfigError::Resolution(_) | ConfigError::InvalidPersistentValue { .. }
        ),
        "{error:?}"
    );
    assert_eq!(controller.snapshot().unwrap().revision(), 0);
}
