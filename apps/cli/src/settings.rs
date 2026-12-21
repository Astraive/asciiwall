//! Read-only consumption of the shared settings registry for headless commands.
//!
//! `--config` names an application `settings.toml`. It is validated against the same
//! authoritative registry as the controller (`ascii_config::standard_registry`) but is never
//! migrated, repaired or rewritten: the CLI only reads it. Precedence for `convert` is
//! explicit command-line flag, then a value saved in the file, then the built-in default.
//! Keys the file does not set never override anything.

use std::fs::File;
use std::io::Read;
use std::path::Path;

use ascii_config::{
    MAX_CONFIG_BYTES, SettingKey, SettingValue, SettingsSnapshot, parse_rgba8, read_only_snapshot,
    standard_registry,
};
use ascii_core::CancellationToken;

use crate::arguments::{Color, ConvertArgs, Matcher};
use crate::diagnostic::CliError;
use crate::font::{FontLoadError, open_regular_input_file};

const NETWORK_ENABLED: &str = "privacy.network-enabled";
const MATCHER: &str = "conversion.matcher";
const COLOR_MODE: &str = "color.mode";
const FOREGROUND: &str = "color.foreground";
const BACKGROUND: &str = "color.background";

/// Which `convert` options the user typed, so saved values never override them.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ExplicitConvertFlags {
    pub matcher: bool,
    pub color: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum SavedColorMode {
    Mono,
    Source,
    Unsupported,
}

/// Explicitly saved values the headless commands honor.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct SavedSettings {
    network_enabled: Option<bool>,
    matcher: Option<Matcher>,
    color: Option<SavedColorMode>,
    foreground: Option<String>,
    background: Option<String>,
}

impl SavedSettings {
    /// True when the saved preference disables network use. An absent value is not a saved
    /// preference, so it does not change behavior.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn saved_offline(&self) -> bool {
        self.network_enabled == Some(false)
    }

    pub(crate) fn from_bytes(bytes: &[u8]) -> Result<Self, CliError> {
        let registry = standard_registry()
            .map_err(|_| CliError::validation("the settings registry is unavailable"))?;
        let snapshot = read_only_snapshot(&registry, bytes).map_err(|_| {
            CliError::validation(
                "configuration file is invalid, unsupported or needs repair by the application",
            )
        })?;
        Self::from_snapshot(&snapshot)
    }

    fn from_snapshot(snapshot: &SettingsSnapshot) -> Result<Self, CliError> {
        let get = |name: &str| {
            SettingKey::new(name)
                .ok()
                .and_then(|key| snapshot.overrides().get(&key))
        };
        let text = |name: &str| match get(name) {
            Some(SettingValue::Text(value)) => Some(value.clone()),
            _ => None,
        };
        let matcher = match text(MATCHER).as_deref() {
            Some("density") => Some(Matcher::Density),
            Some("structural") => Some(Matcher::Structural),
            _ => None,
        };
        let color = text(COLOR_MODE).map(|mode| match &*mode {
            "monochrome" => SavedColorMode::Mono,
            "source" => SavedColorMode::Source,
            _ => SavedColorMode::Unsupported,
        });
        let opaque_hex = |name: &str| -> Result<Option<String>, CliError> {
            let Some(value) = text(name) else {
                return Ok(None);
            };
            let rgba = parse_rgba8(&value)
                .map_err(|_| CliError::validation("saved color setting is invalid"))?;
            if rgba.alpha != 255 {
                return Err(CliError::validation(
                    "saved convert colors must be opaque; pass --foreground/--background instead",
                ));
            }
            Ok(Some(format!(
                "{:02x}{:02x}{:02x}",
                rgba.red, rgba.green, rgba.blue
            )))
        };
        Ok(Self {
            network_enabled: match get(NETWORK_ENABLED) {
                Some(SettingValue::Boolean(value)) => Some(*value),
                _ => None,
            },
            matcher,
            color,
            foreground: opaque_hex(FOREGROUND)?,
            background: opaque_hex(BACKGROUND)?,
        })
    }

    /// Fills `convert` options the user did not type from the saved values.
    pub(crate) fn apply_to_convert(
        &self,
        request: &mut ConvertArgs,
        explicit: ExplicitConvertFlags,
    ) -> Result<(), CliError> {
        if !explicit.matcher
            && let Some(matcher) = self.matcher
        {
            request.matcher = matcher;
        }
        if !explicit.color {
            match self.color {
                Some(SavedColorMode::Mono) => request.color = Color::Mono,
                Some(SavedColorMode::Source) => request.color = Color::Source,
                Some(SavedColorMode::Unsupported) => {
                    return Err(CliError::validation(
                        "the saved color mode is not supported by convert; pass --color",
                    ));
                }
                None => {}
            }
        }
        if request.color == Color::Mono {
            if request.foreground.is_none() {
                request.foreground.clone_from(&self.foreground);
            }
            if request.background.is_none() {
                request.background.clone_from(&self.background);
            }
        }
        Ok(())
    }
}

/// Reads a bounded settings document from an already opened regular file.
pub(crate) fn read_file(
    file: File,
    cancellation: &CancellationToken,
) -> Result<SavedSettings, CliError> {
    if cancellation.is_cancelled() {
        return Err(CliError::cancelled("configuration load was cancelled"));
    }
    let mut bytes = Vec::new();
    file.take(MAX_CONFIG_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| CliError::io("cannot read configuration file"))?;
    if bytes.len() > MAX_CONFIG_BYTES {
        return Err(CliError::resource(
            "configuration file exceeds the settings size limit",
        ));
    }
    if cancellation.is_cancelled() {
        return Err(CliError::cancelled("configuration load was cancelled"));
    }
    SavedSettings::from_bytes(&bytes)
}

/// Opens and reads the settings file named by `--config` with ordinary path semantics.
pub(crate) fn read_path(
    path: &Path,
    cancellation: &CancellationToken,
) -> Result<SavedSettings, CliError> {
    let (file, _) = open_regular_input_file(path, cancellation).map_err(config_open_error)?;
    read_file(file, cancellation)
}

pub(crate) fn config_open_error(error: FontLoadError) -> CliError {
    match error {
        FontLoadError::Io(error) if error.kind() == std::io::ErrorKind::NotFound => {
            CliError::usage("configuration file was not found")
        }
        FontLoadError::Io(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            CliError::permission("cannot access configuration file")
        }
        FontLoadError::Io(_) => CliError::io("cannot read configuration file"),
        FontLoadError::NotRegularFile => {
            CliError::validation("configuration must be a regular file")
        }
        FontLoadError::TooLarge { .. } => {
            CliError::resource("configuration file exceeds the settings size limit")
        }
        FontLoadError::Engine(ascii_core::Error::Cancelled) => {
            CliError::cancelled("configuration load was cancelled")
        }
        FontLoadError::Engine(_) => CliError::validation("configuration file is invalid"),
    }
}
