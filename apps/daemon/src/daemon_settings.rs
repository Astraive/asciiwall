// Settings the daemon applies live (APP-001).
//
// The daemon never writes settings. The settings app commits through `SettingsController` and
// the CLI through `asciiwall config`; both replace the same `settings.toml`. The daemon watches
// the config directory with one change notification handle (no polling) and, on a change, reads
// the file once with `read_only_snapshot` (bounded, validated, never migrated on disk). A write
// storm does not re-apply identical settings; manual edits can change values at the same revision.
// A file that does not validate keeps the last good settings, and the rejection is reported to
// clients as `SettingsReloaded { applied: false, reason }`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ascii_config::{ConfigError, Registry, SettingValue, read_only_snapshot, standard_registry};

use crate::visibility::VisibilityRules;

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
    /// CFG-011 `visibility.*`: when windows on top of the wallpaper pause it.
    pub(crate) visibility: VisibilityRules,
    /// CFG-014 `startup.restore-last`: start with the last live scene (otherwise the default).
    pub(crate) restore_last: bool,
    /// CFG-014 `startup.delay-ms`: wait this long after sign-in before probing the shell.
    pub(crate) startup_delay: Duration,
    /// CFG-014 `recovery.max-retries`: failures tolerated per window before safe mode.
    pub(crate) max_retries: u32,
    /// CFG-014 `recovery.window-seconds`: the failure window.
    pub(crate) recovery_window: Duration,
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
            visibility: VisibilityRules::default(),
            restore_last: true,
            startup_delay: Duration::from_millis(1500),
            max_retries: 3,
            recovery_window: Duration::from_secs(300),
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

    /// Failed launches of one assignment (`StartupGuard`) and runtime crashes inside the window
    /// (`CrashPolicy`) tolerated before safe mode. Both count at least one failure: a value of
    /// zero retries still enters safe mode after the first failure instead of before any launch.
    pub(crate) fn crash_threshold(&self) -> u32 {
        self.max_retries
            .clamp(1, ascii_runtime::startup::MAX_CRASH_LOOP_THRESHOLD)
    }

    /// The runtime crash policy (`recovery.max-retries` within `recovery.window-seconds`).
    pub(crate) fn crash_policy(&self) -> ascii_runtime::recovery::CrashPolicy {
        ascii_runtime::recovery::CrashPolicy {
            max_crashes: self.crash_threshold(),
            window_ms: u64::try_from(self.recovery_window.as_millis()).unwrap_or(u64::MAX),
        }
    }

    /// The launch crash-loop policy (`recovery.max-retries` consecutive failed launches).
    pub(crate) fn crash_loop_policy(&self) -> ascii_runtime::startup::CrashLoopPolicy {
        ascii_runtime::startup::CrashLoopPolicy::new(self.crash_threshold())
            .unwrap_or(ascii_runtime::startup::CrashLoopPolicy::DEFAULT)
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
            "visibility.pause-fullscreen": self.visibility.pause_fullscreen,
            "visibility.pause-covered": self.visibility.pause_covered,
            "visibility.covered-threshold": self.visibility.covered_threshold,
            "visibility.resume-threshold": self.visibility.resume_threshold,
            "visibility.pause-delay-ms": duration_ms(self.visibility.pause_delay),
            "visibility.resume-delay-ms": duration_ms(self.visibility.resume_delay),
            "startup.restore-last": self.restore_last,
            "startup.delay-ms": duration_ms(self.startup_delay),
            "recovery.max-retries": self.max_retries,
            "recovery.window-seconds": self.recovery_window.as_secs(),
        })
    }
}

fn duration_ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// Reads and validates settings files against the standard registry.
pub(crate) struct SettingsReader {
    registry: Option<Arc<Registry>>,
    path: PathBuf,
}

/// Result of one reload.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Reload {
    /// The file holds the same revision and daemon settings already applied.
    Unchanged,
    /// New effective settings to apply.
    Applied(DaemonSettings),
    /// The file did not validate; the last good settings stay in effect.
    Rejected { reason: String },
}

impl Reload {
    fn compare(current: Option<&DaemonSettings>, candidate: DaemonSettings) -> Self {
        if current == Some(&candidate) {
            Self::Unchanged
        } else {
            Self::Applied(candidate)
        }
    }
}

impl SettingsReader {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self {
            registry: standard_registry().ok().map(Arc::new),
            path,
        }
    }

    /// Reads the current file. `current` is the settings snapshot already applied.
    pub(crate) fn reload(&self, current: Option<&DaemonSettings>) -> Reload {
        let Some(registry) = self.registry.as_deref() else {
            return Reload::Rejected {
                reason: "the settings registry is unavailable".to_owned(),
            };
        };
        let bytes = match read_bounded(&self.path) {
            Ok(Some(bytes)) => bytes,
            // No file yet: the registry defaults (revision zero) apply.
            Ok(None) => return Reload::compare(current, DaemonSettings::default()),
            Err(reason) => return Reload::Rejected { reason },
        };
        let snapshot = match read_only_snapshot(registry, &bytes) {
            Ok(snapshot) => snapshot,
            Err(error) => {
                // The reason is published over IPC. Parser and registry errors may
                // contain names or values from the local settings file.
                let reason = match error {
                    ConfigError::ReadOnlyFutureSchema { .. } => {
                        "the settings file requires a newer AsciiWall version"
                    }
                    ConfigError::Document(_) => "the settings file format is invalid",
                    _ => "the settings file contains invalid settings",
                };
                return Reload::Rejected {
                    reason: reason.to_owned(),
                };
            }
        };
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
        let number = |key: &str, default: f64| match value(key) {
            Some(SettingValue::Number(number)) if number.is_finite() => number,
            Some(SettingValue::Integer(number)) => number as f64,
            _ => default,
        };
        let millis = |key: &str, default: Duration| match value(key) {
            Some(SettingValue::Integer(number)) => u64::try_from(number)
                .map(Duration::from_millis)
                .unwrap_or(default),
            _ => default,
        };
        let defaults = DaemonSettings::default();
        let rules = defaults.visibility;
        // The registry validates each value's range; the pair must also stay ordered, so a
        // resume threshold at or above the cover threshold falls back to the defaults.
        let covered_threshold = number("visibility.covered-threshold", rules.covered_threshold);
        let resume_threshold = number("visibility.resume-threshold", rules.resume_threshold);
        let (covered_threshold, resume_threshold) = if resume_threshold < covered_threshold {
            (covered_threshold, resume_threshold)
        } else {
            (rules.covered_threshold, rules.resume_threshold)
        };
        let candidate = DaemonSettings {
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
            visibility: VisibilityRules {
                pause_fullscreen: boolean("visibility.pause-fullscreen", rules.pause_fullscreen),
                pause_covered: boolean("visibility.pause-covered", rules.pause_covered),
                covered_threshold,
                resume_threshold,
                pause_delay: millis("visibility.pause-delay-ms", rules.pause_delay),
                resume_delay: millis("visibility.resume-delay-ms", rules.resume_delay),
            },
            restore_last: boolean("startup.restore-last", defaults.restore_last),
            startup_delay: millis("startup.delay-ms", defaults.startup_delay),
            max_retries: integer("recovery.max-retries", defaults.max_retries),
            recovery_window: match value("recovery.window-seconds") {
                Some(SettingValue::Integer(seconds)) => u64::try_from(seconds)
                    .map(Duration::from_secs)
                    .unwrap_or(defaults.recovery_window),
                _ => defaults.recovery_window,
            },
        };
        Reload::compare(current, candidate)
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
        assert_eq!(
            reader.reload(Some(&DaemonSettings::default())),
            Reload::Unchanged
        );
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
        // A write storm of identical content does not re-apply the settings.
        assert_eq!(reader.reload(Some(&settings)), Reload::Unchanged);
        write(
            dir.path(),
            "schema_version = 2\nrevision = 8\n\n[settings]\n\"playback.fps\" = 0\n",
        );
        assert!(matches!(
            reader.reload(Some(&settings)),
            Reload::Rejected { .. }
        ));
    }

    #[test]
    fn same_revision_edits_and_removing_a_revision_zero_file_apply_new_values() {
        let dir = tempfile::tempdir().unwrap();
        let default = DaemonSettings::default();
        let path = write(
            dir.path(),
            "schema_version = 2\nrevision = 0\n\n[settings]\n\"playback.fps\" = 24\n",
        );
        let reader = SettingsReader::new(path.clone());
        let Reload::Applied(settings) = reader.reload(Some(&default)) else {
            panic!("manual edits must apply without needing a revision change");
        };
        assert_eq!(settings.revision, default.revision);
        assert_eq!(settings.fps_cap(false), 24);
        assert_eq!(reader.reload(Some(&settings)), Reload::Unchanged);

        std::fs::remove_file(path).unwrap();
        assert_eq!(reader.reload(Some(&settings)), Reload::Applied(default));
    }

    #[test]
    fn reload_failures_only_publish_safe_reasons() {
        let dir = tempfile::tempdir().unwrap();
        let reader = SettingsReader::new(dir.path().join("settings.toml"));
        for (contents, expected) in [
            (
                "schema_version = 2\nrevision = 8\nprivate-fixture-entry = 1\n",
                "the settings file format is invalid",
            ),
            (
                "schema_version = 2\nrevision = 8\n[settings]\n\"private.fixture.entry\" = 1\n",
                "the settings file contains invalid settings",
            ),
            (
                "schema_version = 999\nrevision = 8\n",
                "the settings file requires a newer AsciiWall version",
            ),
        ] {
            write(dir.path(), contents);
            assert_eq!(
                reader.reload(Some(&DaemonSettings::default())),
                Reload::Rejected {
                    reason: expected.to_owned(),
                }
            );
        }
    }

    #[test]
    fn behaviour_keys_of_cfg_011_and_cfg_014_are_applied() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(
            dir.path(),
            "schema_version = 2\nrevision = 3\n\n[settings]\n\"visibility.pause-fullscreen\" = false\n\"visibility.pause-covered\" = false\n\"visibility.covered-threshold\" = 0.95\n\"visibility.resume-threshold\" = 0.5\n\"visibility.pause-delay-ms\" = 0\n\"visibility.resume-delay-ms\" = 2000\n\"startup.restore-last\" = false\n\"startup.delay-ms\" = 0\n\"recovery.max-retries\" = 5\n\"recovery.window-seconds\" = 60\n",
        );
        let Reload::Applied(settings) = SettingsReader::new(path).reload(None) else {
            panic!("expected the behaviour keys to apply");
        };
        assert!(!settings.visibility.pause_fullscreen);
        assert!(!settings.visibility.pause_covered);
        assert!((settings.visibility.covered_threshold - 0.95).abs() < 1e-9);
        assert!((settings.visibility.resume_threshold - 0.5).abs() < 1e-9);
        assert_eq!(settings.visibility.pause_delay, Duration::ZERO);
        assert_eq!(settings.visibility.resume_delay, Duration::from_secs(2));
        assert!(!settings.restore_last);
        assert_eq!(settings.startup_delay, Duration::ZERO);
        assert_eq!(settings.crash_policy().max_crashes, 5);
        assert_eq!(settings.crash_policy().window_ms, 60_000);
        assert_eq!(settings.summary()["recovery.window-seconds"], 60);
        assert_eq!(settings.summary()["visibility.pause-covered"], false);
    }

    #[test]
    fn defaults_follow_the_settings_reference_and_bad_pairs_fall_back() {
        let defaults = DaemonSettings::default();
        assert_eq!(defaults.visibility, VisibilityRules::default());
        assert!(defaults.restore_last);
        assert_eq!(defaults.startup_delay, Duration::from_millis(1500));
        assert_eq!(defaults.crash_policy().max_crashes, 3);
        assert_eq!(defaults.crash_policy().window_ms, 300_000);
        // Zero retries still lets the first launch run; the first failure enters safe mode.
        let none = DaemonSettings {
            max_retries: 0,
            ..DaemonSettings::default()
        };
        assert_eq!(none.crash_threshold(), 1);
        assert_eq!(
            none.crash_loop_policy(),
            ascii_runtime::startup::CrashLoopPolicy::new(1).unwrap()
        );
        // A resume threshold above the cover threshold is not a usable pair.
        let dir = tempfile::tempdir().unwrap();
        let path = write(
            dir.path(),
            "schema_version = 2\nrevision = 4\n\n[settings]\n\"visibility.covered-threshold\" = 0.6\n\"visibility.resume-threshold\" = 0.9\n",
        );
        match SettingsReader::new(path).reload(None) {
            Reload::Applied(settings) => {
                assert_eq!(settings.visibility, VisibilityRules::default());
            }
            // The registry may reject the inverted pair itself; either way it is not applied.
            Reload::Rejected { .. } => {}
            Reload::Unchanged => panic!("a new revision must be read"),
        }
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
