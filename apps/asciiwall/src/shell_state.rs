// Persisted desktop shell preferences (UIX-001).
//
// One small per-user JSON record under the data root keeps what the user chose across launches:
// the last scene package they applied and whether the offline first-run explanation was already
// shown. What closing the controls does is the `ui.close-behavior` setting in the settings file
// (UIX-002 Settings page), not part of this record, so it has exactly one source of truth. The
// record is bounded, strictly validated and replaced atomically. A missing, oversized, malformed
// or newer record is never trusted: it reads as the defaults (the safe built-in scene, first
// run), and a later save replaces it.

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

/// File name under the storage data root.
pub(crate) const SHELL_STATE_FILE: &str = "desktop-shell.json";
/// Record format written by this build.
pub(crate) const SHELL_STATE_VERSION: u64 = 1;
/// Upper bound of a record read from disk.
pub(crate) const MAX_SHELL_STATE_BYTES: u64 = 4 * 1024;
/// Upper bound of a persisted package identifier.
pub(crate) const MAX_SCENE_PACKAGE_BYTES: usize = 128;

/// What closing the controls window does: the effective `ui.close-behavior` setting
/// (`background` or `quit`), mirrored into `ascii_ui::shell::CloseBehavior`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum ClosePreference {
    /// Hide the controls; the wallpaper keeps running and the tray icon reopens them.
    #[default]
    KeepRunning,
    /// Stop the wallpaper and exit.
    Quit,
}

impl ClosePreference {
    /// The preference for the effective `ui.close-behavior`; an unreadable settings file keeps
    /// the safe default, which never stops the wallpaper on an accidental close.
    pub(crate) fn from_setting(behavior: Option<ascii_config::CloseBehavior>) -> Self {
        match behavior {
            Some(ascii_config::CloseBehavior::Quit) => Self::Quit,
            Some(ascii_config::CloseBehavior::Background) | None => Self::KeepRunning,
        }
    }
}

/// Why a record on disk was not used.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ShellStateIssue {
    /// No record yet: a clean first launch.
    Missing,
    Unreadable,
    TooLarge,
    Malformed,
    /// Written by a newer build; left untouched until this build saves.
    NewerVersion,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct ShellState {
    /// Package of the last scene the user applied (`scene.<name>` or an installed library id).
    pub(crate) scene: Option<String>,
    /// The offline first-run explanation was shown and acknowledged.
    pub(crate) first_run_completed: bool,
}

/// A loaded record and, when the defaults were used instead, why.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct LoadedShellState {
    pub(crate) state: ShellState,
    pub(crate) issue: Option<ShellStateIssue>,
}

impl LoadedShellState {
    /// No usable record existed: this launch is a clean first run.
    #[cfg(test)]
    pub(crate) fn is_first_run(&self) -> bool {
        !self.state.first_run_completed
    }
}

/// Valid persisted package identifiers: bounded, lowercase ASCII words separated by `.` or `-`.
pub(crate) fn valid_scene_package(package: &str) -> bool {
    !package.is_empty()
        && package.len() <= MAX_SCENE_PACKAGE_BYTES
        && package.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || b".-_".contains(&byte)
        })
        && !package.starts_with(['.', '-'])
        && !package.contains("..")
}

impl ShellState {
    fn to_json(&self) -> String {
        let mut record = json!({
            "version": SHELL_STATE_VERSION,
            "first_run_completed": self.first_run_completed,
        });
        if let Some(scene) = self
            .scene
            .as_deref()
            .filter(|scene| valid_scene_package(scene))
        {
            record["scene"] = Value::String(scene.to_owned());
        }
        record.to_string()
    }

    fn from_json(bytes: &[u8]) -> Result<Self, ShellStateIssue> {
        let value: Value = serde_json::from_slice(bytes).map_err(|_| ShellStateIssue::Malformed)?;
        let object: &Map<String, Value> = value.as_object().ok_or(ShellStateIssue::Malformed)?;
        match object.get("version").and_then(Value::as_u64) {
            Some(SHELL_STATE_VERSION) => {}
            Some(version) if version > SHELL_STATE_VERSION => {
                return Err(ShellStateIssue::NewerVersion);
            }
            _ => return Err(ShellStateIssue::Malformed),
        }
        for key in object.keys() {
            if !matches!(key.as_str(), "version" | "scene" | "first_run_completed") {
                return Err(ShellStateIssue::Malformed);
            }
        }
        let scene = match object.get("scene") {
            None => None,
            Some(Value::String(scene)) if valid_scene_package(scene) => Some(scene.clone()),
            Some(_) => return Err(ShellStateIssue::Malformed),
        };
        let first_run_completed = object
            .get("first_run_completed")
            .and_then(Value::as_bool)
            .ok_or(ShellStateIssue::Malformed)?;
        Ok(Self {
            scene,
            first_run_completed,
        })
    }
}

/// The record file of one storage location.
#[derive(Clone, Debug)]
pub(crate) struct ShellStateFile {
    path: PathBuf,
}

impl ShellStateFile {
    pub(crate) fn at(path: PathBuf) -> Self {
        Self { path }
    }

    pub(crate) fn in_data_root(data: &Path) -> Self {
        Self::at(data.join(SHELL_STATE_FILE))
    }

    #[cfg(test)]
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Loads the record. Anything but a valid current record yields the defaults and the issue.
    pub(crate) fn load(&self) -> LoadedShellState {
        let defaults = |issue| LoadedShellState {
            state: ShellState::default(),
            issue: Some(issue),
        };
        let file = match fs::File::open(&self.path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return defaults(ShellStateIssue::Missing);
            }
            Err(_) => return defaults(ShellStateIssue::Unreadable),
        };
        let mut bytes = Vec::new();
        if file
            .take(MAX_SHELL_STATE_BYTES + 1)
            .read_to_end(&mut bytes)
            .is_err()
        {
            return defaults(ShellStateIssue::Unreadable);
        }
        if bytes.len() as u64 > MAX_SHELL_STATE_BYTES {
            return defaults(ShellStateIssue::TooLarge);
        }
        match ShellState::from_json(&bytes) {
            Ok(state) => LoadedShellState { state, issue: None },
            Err(issue) => defaults(issue),
        }
    }

    /// Replaces the record atomically (write a sibling, then rename over the old record).
    pub(crate) fn save(&self, state: &ShellState) -> io::Result<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let staging = self.path.with_extension("json.tmp");
        fs::write(&staging, state.to_json())?;
        fs::rename(&staging, &self.path).inspect_err(|_| {
            let _ = fs::remove_file(&staging);
        })
    }
}

#[cfg(test)]
mod shell_state_tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "asciiwall-shell-state-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_clean_profile_is_a_first_run_with_safe_defaults() {
        let dir = temp_dir("clean");
        let loaded = ShellStateFile::in_data_root(&dir.join("missing-root")).load();
        assert_eq!(loaded.issue, Some(ShellStateIssue::Missing));
        assert!(loaded.is_first_run());
        assert_eq!(loaded.state.scene, None);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn the_last_scene_and_first_run_round_trip_atomically() {
        let dir = temp_dir("round-trip");
        let file = ShellStateFile::in_data_root(&dir.join("data"));
        let state = ShellState {
            scene: Some("org.asciiwall.library.event-horizon".to_owned()),
            first_run_completed: true,
        };
        file.save(&state).unwrap();
        assert!(!file.path().with_extension("json.tmp").exists());
        let loaded = file.load();
        assert_eq!(loaded.issue, None);
        assert_eq!(loaded.state, state);
        assert!(!loaded.is_first_run());
        // A second save replaces the record in place.
        let next = ShellState {
            scene: Some("scene.event-horizon".to_owned()),
            ..state
        };
        file.save(&next).unwrap();
        assert_eq!(file.load().state, next);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn damaged_or_foreign_records_are_never_trusted() {
        let dir = temp_dir("damaged");
        let file = ShellStateFile::in_data_root(&dir);
        let cases: [(&[u8], ShellStateIssue); 8] = [
            (b"not json", ShellStateIssue::Malformed),
            (b"[]", ShellStateIssue::Malformed),
            (
                br#"{"version":2,"first_run_completed":true}"#,
                ShellStateIssue::NewerVersion,
            ),
            (
                br#"{"first_run_completed":true}"#,
                ShellStateIssue::Malformed,
            ),
            (
                br#"{"version":1,"close_behavior":"quit","first_run_completed":true}"#,
                ShellStateIssue::Malformed,
            ),
            (
                br#"{"version":1,"scene":"..\\..\\evil","first_run_completed":true}"#,
                ShellStateIssue::Malformed,
            ),
            (
                br#"{"version":1,"scene":"scene.wave","first_run_completed":true,"extra":1}"#,
                ShellStateIssue::Malformed,
            ),
            (
                br#"{"version":1,"scene":"Scene.Wave","first_run_completed":true}"#,
                ShellStateIssue::Malformed,
            ),
        ];
        for (bytes, issue) in cases {
            fs::write(file.path(), bytes).unwrap();
            let loaded = file.load();
            assert_eq!(
                loaded.issue,
                Some(issue),
                "{}",
                String::from_utf8_lossy(bytes)
            );
            assert_eq!(loaded.state, ShellState::default());
        }
        fs::write(file.path(), vec![b' '; MAX_SHELL_STATE_BYTES as usize + 1]).unwrap();
        assert_eq!(file.load().issue, Some(ShellStateIssue::TooLarge));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn package_identifiers_are_bounded_plain_words() {
        for valid in [
            "scene.particles",
            "org.asciiwall.library.event-horizon",
            "a_b-1",
        ] {
            assert!(valid_scene_package(valid), "{valid}");
        }
        let long = "a".repeat(MAX_SCENE_PACKAGE_BYTES + 1);
        for invalid in [
            "",
            ".hidden",
            "-x",
            "a..b",
            "a/b",
            "a\\b",
            "A",
            "a b",
            long.as_str(),
        ] {
            assert!(!valid_scene_package(invalid), "{invalid}");
        }
        // An invalid scene is dropped on save rather than written.
        let state = ShellState {
            scene: Some("a/b".to_owned()),
            ..ShellState::default()
        };
        assert!(!state.to_json().contains("scene"));
    }

    #[test]
    fn the_close_preference_follows_the_setting_and_defaults_to_keep_running() {
        use ascii_config::CloseBehavior;
        assert_eq!(
            ClosePreference::from_setting(Some(CloseBehavior::Quit)),
            ClosePreference::Quit
        );
        assert_eq!(
            ClosePreference::from_setting(Some(CloseBehavior::Background)),
            ClosePreference::KeepRunning
        );
        assert_eq!(
            ClosePreference::from_setting(None),
            ClosePreference::KeepRunning
        );
    }
}
