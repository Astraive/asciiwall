//! SEC-007 evidence: no developer-mode switch exists in the settings authority, and no
//! package, config file, migration or session request can create one.

use std::{
    fs,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use ascii_config::{
    ConfigError, ControllerStatus, Registry, SettingChange, SettingKey, SettingValue,
    SettingsController,
};

static SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new() -> Self {
        let n = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("ascii-config-devmode-{}-{n}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn full_registry() -> Arc<Registry> {
    let mut all = Vec::new();
    all.extend(ascii_config::grid_font_descriptors().unwrap());
    all.extend(ascii_config::conversion_descriptors().unwrap());
    all.extend(ascii_config::effects_descriptors().unwrap());
    all.extend(ascii_config::playback_scene::descriptors());
    all.extend(ascii_config::interaction_descriptors());
    all.extend(ascii_config::display_descriptors());
    all.extend(ascii_config::privacy_descriptors());
    all.extend(ascii_config::policy_descriptors().unwrap());
    all.extend(ascii_config::ui_descriptors());
    all.extend(ascii_config::storage_library_descriptors());
    all.extend(ascii_config::startup_recovery_diagnostics_descriptors());
    all.extend(ascii_config::export_descriptors());
    all.extend(ascii_config::later_control_descriptors());
    Arc::new(Registry::new(all).unwrap())
}

const SPELLINGS: [&str; 6] = [
    "developer-mode",
    "developer.mode",
    "settings.developer-mode",
    "dev.mode",
    "ui.developer-mode",
    "plugins.enabled",
];

#[test]
fn the_registry_declares_no_developer_or_plugin_switch_and_no_executable_capability() {
    let registry = full_registry();
    for descriptor in registry.descriptors() {
        let key = descriptor.key().as_str();
        for forbidden in [
            "developer",
            "plugin",
            "script",
            "wasm",
            "shader",
            "sideload",
        ] {
            assert!(
                !key.contains(forbidden),
                "{key} looks like an extension switch"
            );
        }
        if let Some(capability) = descriptor.capability() {
            assert!(
                !["code", "script", "wasm", "plugin", "process", "exec"]
                    .iter()
                    .any(|word| capability.contains(word)),
                "{capability}"
            );
        }
    }
    for spelling in SPELLINGS {
        assert!(registry.get_str(spelling).is_none(), "{spelling}");
    }
}

#[test]
fn a_config_file_cannot_turn_on_developer_mode_and_stays_read_only_byte_for_byte() {
    for (schema, spelling) in [
        (2, "developer-mode"),
        (1, "developer-mode"),
        (2, "dev.mode"),
    ] {
        let directory = TestDirectory::new();
        let path = directory.0.join("settings.toml");
        let original =
            format!("schema_version = {schema}\nrevision = 3\n[settings]\n\"{spelling}\" = true\n");
        fs::write(&path, original.as_bytes()).unwrap();
        let controller = SettingsController::open(&path, full_registry()).unwrap();
        // A schema-1 file is a legacy document that the migrator must not invent keys for.
        assert!(
            matches!(
                controller.status().unwrap(),
                ControllerStatus::ReadOnlyUnclassifiableDocument(ConfigError::UnknownSetting(_))
                    | ControllerStatus::RepairRequired(_)
            ),
            "schema {schema} {spelling}: {:?}",
            controller.status().unwrap()
        );
        assert!(
            controller
                .snapshot()
                .unwrap()
                .effective()
                .get_str(spelling)
                .is_none()
        );
        assert_eq!(
            fs::read(&path).unwrap(),
            original.as_bytes(),
            "file untouched"
        );
    }
}

#[test]
fn a_batch_request_for_developer_mode_is_rejected_without_changing_state() {
    let directory = TestDirectory::new();
    let path = directory.0.join("settings.toml");
    let controller = SettingsController::open(&path, full_registry()).unwrap();
    let before = controller.snapshot().unwrap();
    for spelling in SPELLINGS {
        let Ok(key) = SettingKey::new(spelling) else {
            continue;
        };
        let result =
            controller.apply_batch(0, &[(key, SettingChange::Set(SettingValue::Boolean(true)))]);
        assert!(result.is_err(), "{spelling} must be rejected");
        assert_eq!(controller.snapshot().unwrap().as_ref(), before.as_ref());
    }
}
