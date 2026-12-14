//! Persisted local presets (`presets.toml`) with graph validation before resolution
//! (CFG-003 persistence, QA-118 EC-088).
//!
//! The file is a bounded TOML document:
//!
//! ```toml
//! schema_version = 1
//!
//! [[preset]]
//! id = "calm"
//! name = "Calm"
//! version = 1
//! parent = "base"            # optional, one local parent
//! provenance = { base_id = "base", attribution = "Fixture" }   # optional
//! [preset.portable]
//! "conversion.gamma" = 1.25
//! [preset.local]
//! ```
//!
//! [`decode_presets`] checks, in this order and before any value is resolved: size, TOML
//! shape, preset text, duplicate ids, unknown parents, inheritance cycles and the depth
//! bound ([`PresetLibrary::from_presets`]). Only a structurally sound graph is then validated
//! against the registry. A rejected file is never modified or replaced. [`PresetStore::save`]
//! writes atomically (temporary file, `sync_all`, rename), so an interrupted save keeps the
//! previous file.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::document::{decode_scalar, encode_scalar};
use crate::model::{SettingKey, SettingValue};
use crate::preset::{Preset, PresetError, PresetLibrary, Provenance};
use crate::registry::Registry;

/// File name of the preset store inside the configuration directory.
pub const PRESETS_FILE: &str = "presets.toml";
/// Current preset-file schema version.
pub const PRESET_SCHEMA_VERSION: i64 = 1;
/// Largest accepted preset file.
pub const MAX_PRESET_FILE_BYTES: usize = 256 * 1024;
/// Most values one preset section may hold.
pub const MAX_PRESET_VALUES: usize = 512;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Why a preset file was rejected.
#[derive(Clone, Debug, PartialEq)]
pub enum PresetFileError {
    /// Larger than [`MAX_PRESET_FILE_BYTES`].
    TooLarge,
    /// Not UTF-8 TOML.
    InvalidToml,
    /// `schema_version` missing or not supported.
    UnsupportedVersion,
    /// A field has the wrong shape; names the field.
    InvalidField(&'static str),
    /// The preset graph or a preset value was rejected.
    Preset(PresetError),
    /// Reading or writing the file failed.
    Io(io::ErrorKind),
}

impl PresetFileError {
    /// Stable code for logs and CLI JSON.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::TooLarge => "preset.file_too_large",
            Self::InvalidToml => "preset.invalid_toml",
            Self::UnsupportedVersion => "preset.unsupported_version",
            Self::InvalidField(_) => "preset.invalid_field",
            Self::Preset(PresetError::Cycle(_)) => "preset.inheritance_cycle",
            Self::Preset(PresetError::TooDeep(_)) => "preset.inheritance_too_deep",
            Self::Preset(PresetError::UnknownPreset(_)) => "preset.unknown_parent",
            Self::Preset(PresetError::Duplicate(_)) => "preset.duplicate_id",
            Self::Preset(PresetError::LibraryFull) => "preset.too_many",
            Self::Preset(_) => "preset.invalid_value",
            Self::Io(_) => "preset.io",
        }
    }
}

impl std::fmt::Display for PresetFileError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {self:?}", self.code())
    }
}

impl std::error::Error for PresetFileError {}

impl From<PresetError> for PresetFileError {
    fn from(error: PresetError) -> Self {
        Self::Preset(error)
    }
}

/// Decodes and fully validates a preset file. See the module documentation for the order of
/// checks; the inheritance graph is rejected before any value validation or resolution.
///
/// # Errors
///
/// Any [`PresetFileError`] except `Io`.
pub fn decode_presets(registry: &Registry, bytes: &[u8]) -> Result<PresetLibrary, PresetFileError> {
    let presets = parse_presets(bytes)?;
    PresetLibrary::check_graph(&presets)?;
    Ok(PresetLibrary::from_presets(registry, presets)?)
}

/// Parses the file into presets without checking the graph or values.
fn parse_presets(bytes: &[u8]) -> Result<Vec<Preset>, PresetFileError> {
    if bytes.len() > MAX_PRESET_FILE_BYTES {
        return Err(PresetFileError::TooLarge);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| PresetFileError::InvalidToml)?;
    let root: toml::Table = text.parse().map_err(|_| PresetFileError::InvalidToml)?;
    for key in root.keys() {
        if key != "schema_version" && key != "preset" {
            return Err(PresetFileError::InvalidField("root"));
        }
    }
    match root.get("schema_version") {
        Some(toml::Value::Integer(PRESET_SCHEMA_VERSION)) => {}
        _ => return Err(PresetFileError::UnsupportedVersion),
    }
    let entries = match root.get("preset") {
        None => return Ok(Vec::new()),
        Some(toml::Value::Array(entries)) => entries,
        Some(_) => return Err(PresetFileError::InvalidField("preset")),
    };
    entries.iter().map(parse_preset).collect()
}

fn parse_preset(value: &toml::Value) -> Result<Preset, PresetFileError> {
    let table = value
        .as_table()
        .ok_or(PresetFileError::InvalidField("preset"))?;
    for key in table.keys() {
        if !matches!(
            key.as_str(),
            "id" | "name" | "version" | "parent" | "provenance" | "portable" | "local"
        ) {
            return Err(PresetFileError::InvalidField("preset"));
        }
    }
    let text = |field: &'static str| {
        table
            .get(field)
            .and_then(toml::Value::as_str)
            .ok_or(PresetFileError::InvalidField(field))
    };
    let version = table
        .get("version")
        .and_then(toml::Value::as_integer)
        .and_then(|value| u32::try_from(value).ok())
        .ok_or(PresetFileError::InvalidField("version"))?;
    let mut preset = Preset::new(text("id")?, text("name")?, version)?;
    match table.get("parent") {
        None => {}
        Some(toml::Value::String(parent)) => preset = preset.with_parent(parent),
        Some(_) => return Err(PresetFileError::InvalidField("parent")),
    }
    if let Some(provenance) = table.get("provenance") {
        let provenance = provenance
            .as_table()
            .ok_or(PresetFileError::InvalidField("provenance"))?;
        let field = |name: &'static str| {
            provenance
                .get(name)
                .and_then(toml::Value::as_str)
                .ok_or(PresetFileError::InvalidField("provenance"))
        };
        preset = preset.with_provenance(Provenance::new(field("base_id")?, field("attribution")?)?);
    }
    for (section, portable) in [("portable", true), ("local", false)] {
        let Some(values) = table.get(section) else {
            continue;
        };
        let values = values
            .as_table()
            .ok_or(PresetFileError::InvalidField(section))?;
        if values.len() > MAX_PRESET_VALUES {
            return Err(PresetFileError::InvalidField(section));
        }
        for (key, value) in values {
            let key = SettingKey::new(key).map_err(|_| PresetFileError::InvalidField(section))?;
            let value =
                decode_scalar(value.clone()).map_err(|_| PresetFileError::InvalidField(section))?;
            if portable {
                preset.set_portable(key, value);
            } else {
                preset.set_local(key, value);
            }
        }
    }
    Ok(preset)
}

/// Encodes a library as a preset file.
///
/// # Errors
///
/// [`PresetFileError::InvalidField`] for a value TOML cannot represent.
pub fn encode_presets(library: &PresetLibrary) -> Result<Vec<u8>, PresetFileError> {
    let mut root = toml::Table::new();
    root.insert(
        "schema_version".to_owned(),
        toml::Value::Integer(PRESET_SCHEMA_VERSION),
    );
    let mut entries = Vec::new();
    for preset in library.iter() {
        let mut table = toml::Table::new();
        table.insert("id".to_owned(), toml::Value::String(preset.id().to_owned()));
        table.insert(
            "name".to_owned(),
            toml::Value::String(preset.name().to_owned()),
        );
        table.insert(
            "version".to_owned(),
            toml::Value::Integer(i64::from(preset.version())),
        );
        if let Some(parent) = preset.parent() {
            table.insert("parent".to_owned(), toml::Value::String(parent.to_owned()));
        }
        if let Some(provenance) = preset.provenance() {
            let mut value = toml::Table::new();
            value.insert(
                "base_id".to_owned(),
                toml::Value::String(provenance.base_id().to_owned()),
            );
            value.insert(
                "attribution".to_owned(),
                toml::Value::String(provenance.attribution().to_owned()),
            );
            table.insert("provenance".to_owned(), toml::Value::Table(value));
        }
        for (section, values) in [("portable", preset.portable()), ("local", preset.local())] {
            table.insert(
                section.to_owned(),
                toml::Value::Table(encode_values(values)?),
            );
        }
        entries.push(toml::Value::Table(table));
    }
    root.insert("preset".to_owned(), toml::Value::Array(entries));
    toml::to_string(&root)
        .map(String::into_bytes)
        .map_err(|_| PresetFileError::InvalidField("preset"))
}

fn encode_values(
    values: &BTreeMap<SettingKey, SettingValue>,
) -> Result<toml::Table, PresetFileError> {
    values
        .iter()
        .map(|(key, value)| {
            encode_scalar(value)
                .map(|value| (key.as_str().to_owned(), value))
                .map_err(|_| PresetFileError::InvalidField("value"))
        })
        .collect()
}

/// The preset file inside one configuration directory.
#[derive(Clone, Debug)]
pub struct PresetStore {
    path: PathBuf,
}

impl PresetStore {
    /// The store at `<config_dir>/presets.toml`.
    #[must_use]
    pub fn in_dir(config_dir: &Path) -> Self {
        Self {
            path: config_dir.join(PRESETS_FILE),
        }
    }

    /// Path of the preset file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Loads and validates the file; a missing file is an empty library. The file is only
    /// read, never repaired or replaced.
    ///
    /// # Errors
    ///
    /// [`PresetFileError::Io`] and every [`decode_presets`] error.
    pub fn load(&self, registry: &Registry) -> Result<PresetLibrary, PresetFileError> {
        match fs::metadata(&self.path) {
            Ok(meta) if meta.len() > MAX_PRESET_FILE_BYTES as u64 => {
                return Err(PresetFileError::TooLarge);
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(PresetLibrary::default());
            }
            Err(error) => return Err(PresetFileError::Io(error.kind())),
        }
        let bytes = fs::read(&self.path).map_err(|error| PresetFileError::Io(error.kind()))?;
        decode_presets(registry, &bytes)
    }

    /// Atomically replaces the file with `library`.
    ///
    /// # Errors
    ///
    /// [`PresetFileError::Io`] when the write fails (the previous file is kept).
    pub fn save(&self, library: &PresetLibrary) -> Result<(), PresetFileError> {
        let bytes = encode_presets(library)?;
        let dir = self
            .path
            .parent()
            .ok_or(PresetFileError::Io(io::ErrorKind::NotFound))?;
        let temp = dir.join(format!(
            ".{PRESETS_FILE}.tmp-{}-{}",
            std::process::id(),
            TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let written = fs::File::create(&temp).and_then(|mut file| {
            file.write_all(&bytes)?;
            file.sync_all()
        });
        if let Err(error) = written {
            let _ = fs::remove_file(&temp);
            return Err(PresetFileError::Io(error.kind()));
        }
        fs::rename(&temp, &self.path).map_err(|error| {
            let _ = fs::remove_file(&temp);
            PresetFileError::Io(error.kind())
        })
    }
}
