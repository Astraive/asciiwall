//! `--preset NAME` for `preview` and `benchmark`: named presets from the shared CFG-003 store.
//!
//! Presets live in `presets.toml` in the local configuration directory (`<data-root>/config`
//! with `--data-root`). The file is read only, through [`PresetStore`] and the standard
//! settings registry, so the CLI accepts exactly the preset graphs and values the application
//! accepts: unknown parents, cycles, excess depth and out-of-range values are rejected before
//! anything is converted. Inheritance is resolved by the library ([`PresetLibrary::flatten`]).
//!
//! Only the settings a command really applies take effect; every other key of the resolved
//! preset is reported back as `ignored` rather than silently dropped. Explicit command-line
//! flags win over preset values.

use std::collections::BTreeMap;

use ascii_config::{
    PresetFileError, PresetLibrary, PresetStore, SettingKey, SettingValue, standard_registry,
};
use ascii_convert::{GlyphRepertoire, GlyphRepertoirePreset};
use ascii_runtime::storage::StorageRoots;
use serde_json::{Value, json};

use crate::diagnostic::CliError;

/// Setting keys a preset may set for `preview` and `benchmark`.
const APPLIED_KEYS: [&str; 3] = ["grid.columns", "charset.mode", "charset.custom"];
/// Bound on the number of preset ids echoed in an unknown-preset error.
const MAX_LISTED_PRESETS: usize = 32;

/// The settings one resolved preset contributes to a command.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct AppliedPreset {
    pub id: String,
    pub name: String,
    pub version: u32,
    /// Grid width from `grid.columns`.
    pub columns: Option<u32>,
    /// Glyph repertoire from `charset.mode` / `charset.custom`; `None` keeps the command's
    /// default ASCII density ramp (`charset.mode = "ascii"` or no charset setting).
    pub repertoire: Option<String>,
    /// Keys of the resolved preset this command does not apply, sorted.
    pub ignored: Vec<String>,
}

impl AppliedPreset {
    /// Machine-readable description for JSON results and recipes.
    pub fn json(&self) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "version": self.version,
            "columns": self.columns,
            "repertoire_glyphs": self.repertoire.as_ref().map(|glyphs| glyphs.chars().count()),
            "ignored": self.ignored,
        })
    }
}

/// Loads `id` from the preset store of `roots` and extracts what the command applies.
pub(crate) fn load(roots: &StorageRoots, id: &str) -> Result<AppliedPreset, CliError> {
    let registry = standard_registry()
        .map_err(|_| CliError::io("the settings registry could not be assembled"))?;
    let library = PresetStore::in_dir(&roots.config)
        .load(&registry)
        .map_err(store_error)?;
    resolve(&library, id)
}

/// Resolves `id` in an already validated library.
pub(crate) fn resolve(library: &PresetLibrary, id: &str) -> Result<AppliedPreset, CliError> {
    let Some(preset) = library.get(id) else {
        return Err(unknown_preset(library, id));
    };
    let flat = library
        .flatten(id)
        .map_err(|_| CliError::validation("the preset inheritance chain is invalid"))?;
    // Local-assignment values override portable ones, matching the shared resolver's order.
    let mut values: BTreeMap<SettingKey, SettingValue> = flat.portable;
    values.extend(flat.local);

    let mut applied = AppliedPreset {
        id: preset.id().to_owned(),
        name: preset.name().to_owned(),
        version: preset.version(),
        columns: None,
        repertoire: None,
        ignored: values
            .keys()
            .map(SettingKey::as_str)
            .filter(|key| !APPLIED_KEYS.contains(key))
            .map(str::to_owned)
            .collect(),
    };
    let get = |name: &str| {
        values
            .iter()
            .find(|(key, _)| key.as_str() == name)
            .map(|(_, value)| value)
    };
    if let Some(value) = get("grid.columns") {
        let SettingValue::Integer(columns) = value else {
            return Err(CliError::validation(
                "preset grid.columns is not an integer",
            ));
        };
        applied.columns = Some(
            u32::try_from(*columns)
                .ok()
                .filter(|columns| *columns > 0)
                .ok_or_else(|| CliError::validation("preset grid.columns is out of range"))?,
        );
    }
    let text = |name: &str| match get(name) {
        Some(SettingValue::Text(text)) => Ok(Some(text.to_string())),
        Some(_) => Err(CliError::validation("preset charset setting is not text")),
        None => Ok(None),
    };
    let mode = text("charset.mode")?;
    let custom = text("charset.custom")?;
    applied.repertoire = match mode.as_deref() {
        Some("custom") => Some(custom.unwrap_or_else(|| DEFAULT_CUSTOM.to_owned())),
        Some("blocks") => Some(curated(GlyphRepertoirePreset::BlockElements)?),
        Some("braille") => Some(curated(GlyphRepertoirePreset::BraillePatterns)?),
        Some("ascii") | None => {
            if custom.is_some() {
                // `charset.custom` only takes effect with `charset.mode = "custom"`.
                applied.ignored.push("charset.custom".to_owned());
                applied.ignored.sort();
            }
            None
        }
        Some(_) => return Err(CliError::validation("preset charset.mode is not supported")),
    };
    if let Some(glyphs) = &applied.repertoire {
        GlyphRepertoire::new(glyphs)
            .map_err(|_| CliError::validation("the preset glyph repertoire is invalid"))?;
    }
    Ok(applied)
}

/// Registry default of `charset.custom`, used when a preset selects custom mode only.
const DEFAULT_CUSTOM: &str = " .:-=+*#%@";

fn curated(preset: GlyphRepertoirePreset) -> Result<String, CliError> {
    Ok(GlyphRepertoire::from_preset(preset)
        .map_err(|_| CliError::validation("the curated repertoire is unavailable"))?
        .characters()
        .iter()
        .collect())
}

fn unknown_preset(library: &PresetLibrary, id: &str) -> CliError {
    let available: Vec<&str> = library
        .iter()
        .map(ascii_config::Preset::id)
        .take(MAX_LISTED_PRESETS)
        .collect();
    let listed = if available.is_empty() {
        "no presets are saved".to_owned()
    } else {
        format!("available presets: {}", available.join(", "))
    };
    let shown = crate::diagnostic::strip_terminal_controls(id);
    let mut error = CliError::dynamic(
        3,
        "cli.preset-unknown",
        "validation",
        format!("preset \"{shown}\" does not exist; {listed}"),
    );
    error.result = Some(json!({ "available_presets": available }));
    error
}

fn store_error(error: PresetFileError) -> CliError {
    match error {
        PresetFileError::Io(std::io::ErrorKind::PermissionDenied) => {
            CliError::permission("cannot read the preset file")
        }
        PresetFileError::Io(_) => CliError::io("cannot read the preset file"),
        PresetFileError::TooLarge => {
            CliError::resource("the preset file exceeds the preset size limit")
        }
        other => CliError::dynamic(
            3,
            other.code(),
            "validation",
            "the preset file is invalid; it was left unchanged",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ascii_config::decode_presets;

    fn library(text: &str) -> PresetLibrary {
        decode_presets(&standard_registry().unwrap(), text.as_bytes()).unwrap()
    }

    #[test]
    fn inherited_columns_and_custom_charset_apply_and_other_keys_are_reported() {
        let library = library(
            r#"schema_version = 1
[[preset]]
id = "base"
name = "Base"
version = 1
[preset.portable]
"grid.columns" = 64
"conversion.gamma" = 1.25
[[preset]]
id = "fine"
name = "Fine"
version = 3
parent = "base"
[preset.portable]
"charset.mode" = "custom"
"charset.custom" = " .#"
"#,
        );
        let applied = resolve(&library, "fine").unwrap();
        assert_eq!(applied.columns, Some(64));
        assert_eq!(applied.repertoire.as_deref(), Some(" .#"));
        assert_eq!(applied.ignored, ["conversion.gamma"]);
        assert_eq!(applied.version, 3);
    }

    #[test]
    fn ascii_mode_keeps_the_default_ramp_and_reports_an_unused_custom_charset() {
        let library = library(
            r#"schema_version = 1
[[preset]]
id = "plain"
name = "Plain"
version = 1
[preset.portable]
"charset.custom" = " .#"
"#,
        );
        let applied = resolve(&library, "plain").unwrap();
        assert_eq!(applied.repertoire, None);
        assert_eq!(applied.ignored, ["charset.custom"]);
    }

    #[test]
    fn blocks_mode_uses_the_curated_block_repertoire() {
        let library = library(
            r#"schema_version = 1
[[preset]]
id = "blocks"
name = "Blocks"
version = 1
[preset.portable]
"charset.mode" = "blocks"
"#,
        );
        let glyphs = resolve(&library, "blocks").unwrap().repertoire.unwrap();
        assert_eq!(glyphs.chars().count(), 32);
        assert!(
            glyphs
                .chars()
                .all(|glyph| ('\u{2580}'..='\u{259f}').contains(&glyph))
        );
    }

    #[test]
    fn unknown_preset_lists_the_saved_ids() {
        let library = library(
            "schema_version = 1\n[[preset]]\nid = \"calm\"\nname = \"Calm\"\nversion = 1\n",
        );
        let error = resolve(&library, "loud").unwrap_err();
        assert_eq!(error.exit, 3);
        assert_eq!(error.code, "cli.preset-unknown");
        assert!(error.message.contains("available presets: calm"));
        assert_eq!(error.result.unwrap()["available_presets"], json!(["calm"]));
    }
}
