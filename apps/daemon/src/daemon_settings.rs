// Settings the daemon applies live (APP-001).
//
// The daemon never writes settings. The settings app commits through `SettingsController` and
// the CLI through `asciiwall config`; both replace the same `settings.toml`. The daemon watches
// the config directory with one change notification handle (no polling) and, on a change, reads
// the file once with `read_only_snapshot` (bounded, validated, never migrated on disk). A write
// storm collapses into one reload per new revision: an unchanged revision is not re-applied.
// A file that does not validate keeps the last good settings, and the rejection is reported to
// clients as `SettingsReloaded { applied: false, reason }`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use ascii_config::{Registry, SettingValue, read_only_snapshot, standard_registry};

/// Largest settings file the daemon reads.
const MAX_SETTINGS_BYTES: u64 = 1024 * 1024;

/// What `power.on-battery` asks for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BatteryPolicy {
    Continue,
    Reduce,
    Static,
    Pause,
}

/// The effective values the daemon applies.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DaemonSettings {
    /// Settings revision these values came from; zero for the built-in defaults.
    pub(crate) revision: u64,
    /// `playback.fps`: the presentation cap while animating.
    pub(crate) fps: u32,
    /// `power.battery-fps`: the cap on battery under the `reduce` policy.
    pub(crate) battery_fps: u32,
    pub(crate) on_battery: BatteryPolicy,
    /// `power.pause-on-display-sleep`.
    pub(crate) pause_on_display_sleep: bool,
    /// `privacy.pointer-observation`: the user's consent to global pointer observation.
    pub(crate) pointer_observation: bool,
    /// `startup.open-settings`: open the settings app once after an autostart.
    pub(crate) open_settings: bool,
    /// `privacy.interaction-scope = global-observed`: clicks react everywhere (INT-002).
    pub(crate) clicks_everywhere: bool,
}

impl Default for DaemonSettings {
    fn default() -> Self {
        Self {
            revision: 0,
            fps: 30,
            battery_fps: 10,
            on_battery: BatteryPolicy::Reduce,
            pause_on_display_sleep: true,
            pointer_observation: false,
            open_settings: false,
            clicks_everywhere: false,
        }
    }
}

impl DaemonSettings {
    /// The presentation cap for the current power source. Zero means present no animation
    /// frames at all (`static` or `pause` on battery).
    pub(crate) fn fps_cap(&self, on_battery: bool) -> u32 {
        if !on_battery {
            return self.fps.clamp(1, 120);
        }
        match self.on_battery {
            BatteryPolicy::Continue => self.fps.clamp(1, 120),
            BatteryPolicy::Reduce => self.fps.min(self.battery_fps).clamp(1, 120),
            BatteryPolicy::Static | BatteryPolicy::Pause => 0,
        }
    }

    /// A short JSON-safe summary of the effective values, for `SettingsReloaded`.
    pub(crate) fn summary(&self) -> serde_json::Value {
        serde_json::json!({
            "playback.fps": self.fps,
            "power.battery-fps": self.battery_fps,
            "power.on-battery": match self.on_battery {
                BatteryPolicy::Continue => "continue",
                BatteryPolicy::Reduce => "reduce",
                BatteryPolicy::Static => "static",
                BatteryPolicy::Pause => "pause",
            },
            "power.pause-on-display-sleep": self.pause_on_display_sleep,
            "privacy.pointer-observation": self.pointer_observation,
            "startup.open-settings": self.open_settings,
            "privacy.interaction-scope": if self.clicks_everywhere {
                "global-observed"
            } else {
                "desktop-only"
            },
        })
    }
}

/// Reads and validates settings files against the standard registry.
pub(crate) struct SettingsReader {
    registry: Option<Arc<Registry>>,
    path: PathBuf,
}

/// Result of one reload.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Reload {
    /// The file holds the revision already applied: nothing to do.
    Unchanged,
    /// New effective settings to apply.
    Applied(DaemonSettings),
    /// The file did not validate; the last good settings stay in effect.
    Rejected { reason: String },
}

impl SettingsReader {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self {
            registry: standard_registry().ok().map(Arc::new),
            path,
        }
    }

    /// Reads the current file. `current` is the revision already applied.
    pub(crate) fn reload(&self, current: Option<u64>) -> Reload {
        let Some(registry) = self.registry.as_deref() else {
            return Reload::Rejected {
                reason: "the settings registry is unavailable".to_owned(),
            };
        };
        let bytes = match read_bounded(&self.path) {
            Ok(Some(bytes)) => bytes,
            // No file yet: the registry defaults (revision zero) apply.
            Ok(None) => {
                return if current == Some(0) {
                    Reload::Unchanged
                } else {
                    Reload::Applied(DaemonSettings::default())
                };
            }
            Err(reason) => return Reload::Rejected { reason },
        };
        let snapshot = match read_only_snapshot(registry, &bytes) {
            Ok(snapshot) => snapshot,
            Err(error) => {
                return Reload::Rejected {
                    reason: error.to_string(),
                };
            }
        };
        if current == Some(snapshot.revision()) {
            return Reload::Unchanged;
        }
        let effective = snapshot.effective();
        let value = |key: &str| {
            effective
                .get_str(key)
                .map(|resolved| resolved.effective().clone())
        };
        let integer = |key: &str, default: u32| match value(key) {
            Some(SettingValue::Integer(number)) => u32::try_from(number).unwrap_or(default),
            _ => default,
        };
        let boolean = |key: &str, default: bool| match value(key) {
            Some(SettingValue::Boolean(flag)) => flag,
            _ => default,
        };
        let defaults = DaemonSettings::default();
        Reload::Applied(DaemonSettings {
            revision: snapshot.revision(),
            fps: integer("playback.fps", defaults.fps),
            battery_fps: integer("power.battery-fps", defaults.battery_fps),
            on_battery: match value("power.on-battery") {
                Some(SettingValue::Text(text)) => match &*text {
                    "continue" => BatteryPolicy::Continue,
                    "static" => BatteryPolicy::Static,
                    "pause" => BatteryPolicy::Pause,
                    _ => BatteryPolicy::Reduce,
                },
                _ => defaults.on_battery,
            },
            pause_on_display_sleep: boolean(
                "power.pause-on-display-sleep",
                defaults.pause_on_display_sleep,
            ),
            pointer_observation: boolean("privacy.pointer-observation", false),
            open_settings: boolean("startup.open-settings", false),
            clicks_everywhere: matches!(
                value("privacy.interaction-scope"),
                Some(SettingValue::Text(text)) if &*text == "global-observed"
            ),
        })
    }
}

fn read_bounded(path: &Path) -> Result<Option<Vec<u8>>, String> {
    use std::io::Read;
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(format!(
                "the settings file cannot be read ({})",
                error.kind()
            ));
        }
    };
    let mut bytes = Vec::new();
    file.take(MAX_SETTINGS_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("the settings file cannot be read ({})", error.kind()))?;
    if bytes.len() as u64 > MAX_SETTINGS_BYTES {
        return Err("the settings file exceeds 1 MiB".to_owned());
    }
    Ok(Some(bytes))
}

#[cfg(windows)]
pub(crate) use native::SettingsWatch;

#[cfg(windows)]
mod native {
    use std::path::Path;

    use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FindCloseChangeNotification,
        FindFirstChangeNotificationW, FindNextChangeNotification,
    };

    /// A change-notification handle on the settings directory, waited on by the run loop.
    pub(crate) struct SettingsWatch {
        handle: HANDLE,
    }

    impl SettingsWatch {
        /// Watches `directory` (created if missing). `None` when the OS refuses a handle; the
        /// daemon then applies settings only on start and on an explicit `settings.reload`.
        pub(crate) fn new(directory: &Path) -> Option<Self> {
            let _ = std::fs::create_dir_all(directory);
            let wide: Vec<u16> = directory
                .as_os_str()
                .encode_wide_lossless()
                .chain(std::iter::once(0))
                .collect();
            let handle = unsafe {
                FindFirstChangeNotificationW(
                    wide.as_ptr(),
                    0,
                    FILE_NOTIFY_CHANGE_LAST_WRITE | FILE_NOTIFY_CHANGE_FILE_NAME,
                )
            };
            (handle != INVALID_HANDLE_VALUE && !handle.is_null()).then_some(Self { handle })
        }

        pub(crate) fn handle(&self) -> HANDLE {
            self.handle
        }

        /// Re-arms the notification after it signalled.
        pub(crate) fn rearm(&self) -> bool {
            unsafe { FindNextChangeNotification(self.handle) != 0 }
        }
    }

    impl Drop for SettingsWatch {
        fn drop(&mut self) {
            unsafe { FindCloseChangeNotification(self.handle) };
        }
    }

    trait EncodeWide {
        fn encode_wide_lossless(&self) -> impl Iterator<Item = u16>;
    }

    impl EncodeWide for std::ffi::OsStr {
        fn encode_wide_lossless(&self) -> impl Iterator<Item = u16> {
            std::os::windows::ffi::OsStrExt::encode_wide(self)
        }
    }
}

#[cfg(test)]
mod settings_tests {
    use super::*;

    fn write(dir: &Path, text: &str) -> PathBuf {
        let path = dir.join("settings.toml");
        std::fs::write(&path, text).unwrap();
        path
    }

    #[test]
    fn a_missing_file_applies_the_defaults_once() {
        let dir = tempfile::tempdir().unwrap();
        let reader = SettingsReader::new(dir.path().join("settings.toml"));
        assert_eq!(
            reader.reload(None),
            Reload::Applied(DaemonSettings::default())
        );
        assert_eq!(reader.reload(Some(0)), Reload::Unchanged);
        assert_eq!(DaemonSettings::default().fps_cap(false), 30);
        assert_eq!(DaemonSettings::default().fps_cap(true), 10);
    }

    #[test]
    fn a_new_revision_is_applied_once_and_invalid_files_keep_the_last_good_values() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(
            dir.path(),
            "schema_version = 2\nrevision = 7\n\n[settings]\n\"playback.fps\" = 24\n\"power.battery-fps\" = 5\n\"power.on-battery\" = \"static\"\n",
        );
        let reader = SettingsReader::new(path.clone());
        let Reload::Applied(settings) = reader.reload(None) else {
            panic!("expected the file to apply: {:?}", reader.reload(None));
        };
        assert_eq!(settings.revision, 7);
        assert_eq!(settings.fps, 24);
        assert_eq!(settings.battery_fps, 5);
        assert_eq!(settings.on_battery, BatteryPolicy::Static);
        assert_eq!(settings.fps_cap(false), 24);
        assert_eq!(
            settings.fps_cap(true),
            0,
            "static on battery presents no animation"
        );
        assert_eq!(settings.summary()["playback.fps"], 24);
        // The same revision again (a write storm of identical content) is not re-applied.
        assert_eq!(reader.reload(Some(7)), Reload::Unchanged);
        write(
            dir.path(),
            "schema_version = 2\nrevision = 8\n\n[settings]\n\"playback.fps\" = 0\n",
        );
        assert!(matches!(reader.reload(Some(7)), Reload::Rejected { .. }));
    }

    #[test]
    fn the_reduce_policy_caps_at_the_lower_of_both_rates() {
        let settings = DaemonSettings {
            fps: 8,
            battery_fps: 10,
            ..DaemonSettings::default()
        };
        assert_eq!(settings.fps_cap(true), 8);
        let continuing = DaemonSettings {
            on_battery: BatteryPolicy::Continue,
            ..DaemonSettings::default()
        };
        assert_eq!(continuing.fps_cap(true), 30);
    }
}
