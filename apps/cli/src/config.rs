//! `asciiwall config get|set|reset|explain|apply` (CLI-005).
//!
//! Every command goes through the shared typed registry and the single settings controller, so
//! the CLI cannot persist anything the application would reject. Writes are one atomic revision:
//! the whole batch is validated first, an optional `--expect-revision` guards against stale
//! writes, and a rejected batch leaves the file byte-for-byte unchanged.

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ascii_config::{
    ConfigError, ControllerStatus, MAX_CONFIG_BYTES, MAX_SETTING_ENTRIES, Registry, SettingChange,
    SettingDescriptor, SettingKey, SettingScope, SettingSource, SettingType, SettingValue,
    SettingsController, SettingsSnapshot, conversion_descriptors, display_descriptors,
    effects_descriptors, export_descriptors, grid_font_descriptors, interaction_descriptors,
    later_control_descriptors, playback_scene, policy_descriptors, privacy_descriptors,
    startup_recovery_diagnostics_descriptors, storage_library_descriptors, ui_descriptors,
};
use ascii_runtime::storage::StorageRoots;
use serde_json::{Map, Value, json};

use crate::arguments::ConfigCommand;
use crate::diagnostic::CliError;
use crate::package::Report;

const SETTINGS_FILE: &str = "settings.toml";
const MAX_BATCH_BYTES: u64 = 1024 * 1024;

/// Builds the registry containing every source-owned settings domain.
pub(crate) fn standard_registry() -> Result<Registry, CliError> {
    let internal = || CliError::io("the settings registry could not be assembled");
    let mut descriptors: Vec<SettingDescriptor> = Vec::new();
    descriptors.extend(conversion_descriptors().map_err(|_| internal())?);
    descriptors.extend(display_descriptors());
    descriptors.extend(effects_descriptors().map_err(|_| internal())?);
    descriptors.extend(export_descriptors());
    descriptors.extend(grid_font_descriptors().map_err(|_| internal())?);
    descriptors.extend(interaction_descriptors());
    descriptors.extend(later_control_descriptors());
    descriptors.extend(playback_scene::descriptors());
    descriptors.extend(policy_descriptors().map_err(|_| internal())?);
    descriptors.extend(privacy_descriptors());
    descriptors.extend(startup_recovery_diagnostics_descriptors());
    descriptors.extend(storage_library_descriptors());
    descriptors.extend(ui_descriptors());
    Registry::new(descriptors).map_err(|_| internal())
}

/// Runs one config subcommand against `--config` or the platform settings path.
pub(crate) fn run(
    command: &ConfigCommand,
    roots: &StorageRoots,
    config: Option<&Path>,
) -> Result<Report, CliError> {
    let path = settings_path(roots, config);
    let registry = Arc::new(standard_registry()?);
    let writes = matches!(
        command,
        ConfigCommand::Set { .. } | ConfigCommand::Reset { .. } | ConfigCommand::Apply { .. }
    );
    if writes
        && let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)
            .map_err(|_| CliError::io("cannot create the settings directory"))?;
    }
    let controller =
        SettingsController::open(&path, Arc::clone(&registry)).map_err(config_error)?;
    let snapshot = controller.snapshot().map_err(config_error)?;
    ensure_readable(&controller)?;
    match command {
        ConfigCommand::Get { key } => get(&registry, &snapshot, key),
        ConfigCommand::Explain { key } => explain(&registry, &snapshot, key),
        ConfigCommand::Set {
            key,
            value,
            expect_revision,
        } => {
            let (key, descriptor) = lookup(&registry, key)?;
            let value = parse_text_value(descriptor, value)?;
            write(
                &controller,
                &snapshot,
                *expect_revision,
                &[(key, SettingChange::Set(value))],
                "config.set",
            )
        }
        ConfigCommand::Reset {
            key,
            expect_revision,
        } => {
            let (key, _) = lookup(&registry, key)?;
            write(
                &controller,
                &snapshot,
                *expect_revision,
                &[(key, SettingChange::Reset)],
                "config.reset",
            )
        }
        ConfigCommand::Apply {
            file,
            expect_revision,
        } => {
            let changes = read_batch(&registry, file)?;
            write(
                &controller,
                &snapshot,
                *expect_revision,
                &changes,
                "config.apply",
            )
        }
    }
}

fn settings_path(roots: &StorageRoots, config: Option<&Path>) -> PathBuf {
    config.map_or_else(|| roots.config.join(SETTINGS_FILE), Path::to_path_buf)
}

/// Reads of a document the controller cannot trust report the state instead of defaults.
fn ensure_readable(controller: &SettingsController) -> Result<(), CliError> {
    match controller.status().map_err(config_error)? {
        ControllerStatus::Ready => Ok(()),
        ControllerStatus::RepairRequired(_) => Err(CliError::dynamic(
            3,
            "config.repair-required",
            "validation",
            "the settings file is invalid and needs an explicit repair before it can be read or changed",
        )),
        ControllerStatus::ReadOnlyFutureSchema { .. } => Err(CliError::dynamic(
            3,
            "config.read-only",
            "validation",
            "the settings file uses a newer schema and is read-only in this build",
        )),
        ControllerStatus::ReadOnlyUnclassifiableDocument(_)
        | ControllerStatus::ReadOnlyRevisionOverflow => Err(CliError::dynamic(
            3,
            "config.read-only",
            "validation",
            "the settings file cannot be classified and is read-only in this build",
        )),
    }
}

fn lookup<'a>(
    registry: &'a Registry,
    key: &str,
) -> Result<(SettingKey, &'a SettingDescriptor), CliError> {
    let unknown = || {
        CliError::dynamic(
            3,
            "config.unknown-key",
            "validation",
            format!("unknown setting key `{}`", printable(key)),
        )
    };
    let parsed = SettingKey::new(key).map_err(|_| unknown())?;
    let descriptor = registry.get(&parsed).ok_or_else(unknown)?;
    Ok((parsed, descriptor))
}

fn printable(text: &str) -> String {
    text.chars().take(128).collect()
}

fn invalid_value(key: &SettingKey, expected: &str) -> CliError {
    CliError::dynamic(
        3,
        "config.invalid-value",
        "validation",
        format!("`{}` expects {expected}", key.as_str()),
    )
}

fn expectation(value_type: &SettingType) -> String {
    match value_type {
        SettingType::Boolean => "true or false".to_owned(),
        SettingType::Integer { min, max } => format!("an integer from {min} to {max}"),
        SettingType::Number { min, max } => format!("a number from {min} to {max}"),
        SettingType::String { max_chars } => format!("text of at most {max_chars} characters"),
        SettingType::Enum { values } => format!(
            "one of: {}",
            values
                .iter()
                .map(AsRef::as_ref)
                .collect::<Vec<&str>>()
                .join(", ")
        ),
    }
}

fn parse_text_value(descriptor: &SettingDescriptor, text: &str) -> Result<SettingValue, CliError> {
    let bad = || invalid_value(descriptor.key(), &expectation(descriptor.value_type()));
    match descriptor.value_type() {
        SettingType::Boolean => match text {
            "true" => Ok(SettingValue::Boolean(true)),
            "false" => Ok(SettingValue::Boolean(false)),
            _ => Err(bad()),
        },
        SettingType::Integer { .. } => text
            .parse::<i64>()
            .map(SettingValue::Integer)
            .map_err(|_| bad()),
        SettingType::Number { .. } => text
            .parse::<f64>()
            .ok()
            .and_then(|number| SettingValue::number(number).ok())
            .ok_or_else(bad),
        SettingType::String { .. } | SettingType::Enum { .. } => Ok(SettingValue::text(text)),
    }
}

fn json_to_value(descriptor: &SettingDescriptor, value: &Value) -> Result<SettingValue, CliError> {
    let bad = || invalid_value(descriptor.key(), &expectation(descriptor.value_type()));
    match (descriptor.value_type(), value) {
        (SettingType::Boolean, Value::Bool(flag)) => Ok(SettingValue::Boolean(*flag)),
        (SettingType::Integer { .. }, Value::Number(number)) => {
            number.as_i64().map(SettingValue::Integer).ok_or_else(bad)
        }
        (SettingType::Number { .. }, Value::Number(number)) => number
            .as_f64()
            .and_then(|number| SettingValue::number(number).ok())
            .ok_or_else(bad),
        (SettingType::String { .. } | SettingType::Enum { .. }, Value::String(text)) => {
            Ok(SettingValue::text(text))
        }
        _ => Err(bad()),
    }
}

fn value_json(value: &SettingValue) -> Value {
    match value {
        SettingValue::Boolean(flag) => json!(flag),
        SettingValue::Integer(number) => json!(number),
        SettingValue::Number(number) => json!(number),
        SettingValue::Text(text) => json!(text.as_ref()),
    }
}

fn value_text(value: &SettingValue) -> String {
    match value {
        SettingValue::Boolean(flag) => flag.to_string(),
        SettingValue::Integer(number) => number.to_string(),
        SettingValue::Number(number) => number.to_string(),
        SettingValue::Text(text) => text.to_string(),
    }
}

fn source_name(source: Option<SettingSource>) -> &'static str {
    match source {
        None => "default",
        Some(SettingSource::Package) => "package",
        Some(SettingSource::Preset) => "preset",
        Some(SettingSource::Assignment) => "assignment",
        Some(SettingSource::Application) => "application",
        Some(SettingSource::Session) => "session",
    }
}

const fn scope_name(scope: SettingScope) -> &'static str {
    match scope {
        SettingScope::P => "portable",
        SettingScope::A => "application",
        SettingScope::O => "output",
        SettingScope::S => "session",
    }
}

fn type_json(value_type: &SettingType) -> Value {
    match value_type {
        SettingType::Boolean => json!({"kind": "boolean"}),
        SettingType::Integer { min, max } => json!({"kind": "integer", "min": min, "max": max}),
        SettingType::Number { min, max } => json!({"kind": "number", "min": min, "max": max}),
        SettingType::String { max_chars } => json!({"kind": "string", "max_chars": max_chars}),
        SettingType::Enum { values } => json!({
            "kind": "enum",
            "values": values.iter().map(AsRef::as_ref).collect::<Vec<&str>>(),
        }),
    }
}

fn get(registry: &Registry, snapshot: &SettingsSnapshot, key: &str) -> Result<Report, CliError> {
    let (key, _) = lookup(registry, key)?;
    let resolved = snapshot
        .effective()
        .get(&key)
        .ok_or_else(|| CliError::io("the settings snapshot does not contain a registered key"))?;
    let effective = resolved.effective();
    Ok(Report {
        command: "config.get",
        human: format!("{}\n", value_text(effective)),
        json: json!({
            "key": key.as_str(),
            "value": value_json(effective),
            "source": source_name(resolved.source()),
            "revision": snapshot.revision(),
        }),
    })
}

fn explain(
    registry: &Registry,
    snapshot: &SettingsSnapshot,
    key: &str,
) -> Result<Report, CliError> {
    let (key, descriptor) = lookup(registry, key)?;
    let resolved = snapshot
        .effective()
        .get(&key)
        .ok_or_else(|| CliError::io("the settings snapshot does not contain a registered key"))?;
    let saved = snapshot.overrides().get(&key);
    let constraint = resolved
        .constraint_reason()
        .map(|reason| format!("{reason:?}"));
    let persistable = descriptor.scope() != SettingScope::S;
    let mut human = format!("{}\n", key.as_str());
    human.push_str(&format!(
        "  accepts: {}\n",
        expectation(descriptor.value_type())
    ));
    human.push_str(&format!("  scope: {}\n", scope_name(descriptor.scope())));
    human.push_str(&format!(
        "  default: {}\n",
        value_text(descriptor.default())
    ));
    human.push_str(&format!(
        "  saved: {}\n",
        saved.map_or_else(|| "(none)".to_owned(), value_text)
    ));
    human.push_str(&format!(
        "  effective: {} (source: {})\n",
        value_text(resolved.effective()),
        source_name(resolved.source())
    ));
    if let Some(reason) = &constraint {
        human.push_str(&format!("  constrained by: {reason}\n"));
    }
    if !persistable {
        human.push_str("  session-only: cannot be saved\n");
    }
    human.push_str(&format!("  revision: {}\n", snapshot.revision()));
    Ok(Report {
        command: "config.explain",
        human,
        json: json!({
            "key": key.as_str(),
            "type": type_json(descriptor.value_type()),
            "scope": scope_name(descriptor.scope()),
            "phase": format!("{:?}", descriptor.phase()).to_lowercase(),
            "capability": descriptor.capability(),
            "invalidation": format!("{:?}", descriptor.invalidation()).to_lowercase(),
            "default": value_json(descriptor.default()),
            "saved": saved.map(value_json),
            "requested": value_json(resolved.requested()),
            "effective": value_json(resolved.effective()),
            "source": source_name(resolved.source()),
            "constraint": constraint,
            "persistable": persistable,
            "revision": snapshot.revision(),
        }),
    })
}

fn write(
    controller: &SettingsController,
    current: &SettingsSnapshot,
    expect_revision: Option<u64>,
    changes: &[(SettingKey, SettingChange)],
    command: &'static str,
) -> Result<Report, CliError> {
    let expected = expect_revision.unwrap_or_else(|| current.revision());
    let published = controller
        .apply_batch(expected, changes)
        .map_err(config_error)?;
    let changed = published.revision() != current.revision();
    Ok(Report {
        command,
        human: format!(
            "{} setting(s) applied; revision {}\n",
            changes.len(),
            published.revision()
        ),
        json: json!({
            "applied": changes.len(),
            "changed": changed,
            "previous_revision": current.revision(),
            "revision": published.revision(),
        }),
    })
}

/// Reads and fully validates a batch before the controller sees any of it.
fn read_batch(
    registry: &Registry,
    file: &Path,
) -> Result<Vec<(SettingKey, SettingChange)>, CliError> {
    let io_error = |_: std::io::Error| CliError::io("cannot read the batch file");
    let handle = File::open(file).map_err(io_error)?;
    let metadata = handle.metadata().map_err(io_error)?;
    if !metadata.is_file() {
        return Err(CliError::validation(
            "the batch file must be a regular file",
        ));
    }
    if metadata.len() > MAX_BATCH_BYTES.min(MAX_CONFIG_BYTES as u64 * 4) {
        return Err(CliError::resource("the batch file exceeds the size limit"));
    }
    let mut bytes = Vec::new();
    handle
        .take(MAX_BATCH_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(io_error)?;
    if bytes.len() as u64 > MAX_BATCH_BYTES {
        return Err(CliError::resource("the batch file exceeds the size limit"));
    }
    let document: Value = serde_json::from_slice(&bytes).map_err(|_| {
        CliError::dynamic(
            3,
            "config.invalid-batch",
            "validation",
            "the batch file must be a JSON object of key/value pairs",
        )
    })?;
    let Value::Object(entries) = document else {
        return Err(CliError::dynamic(
            3,
            "config.invalid-batch",
            "validation",
            "the batch file must be a JSON object of key/value pairs",
        ));
    };
    batch_changes(registry, &entries)
}

fn batch_changes(
    registry: &Registry,
    entries: &Map<String, Value>,
) -> Result<Vec<(SettingKey, SettingChange)>, CliError> {
    if entries.len() > MAX_SETTING_ENTRIES {
        return Err(CliError::resource("the batch has too many entries"));
    }
    let mut changes = Vec::with_capacity(entries.len());
    for (name, value) in entries {
        let (key, descriptor) = lookup(registry, name)?;
        let change = if value.is_null() {
            SettingChange::Reset
        } else {
            SettingChange::Set(json_to_value(descriptor, value)?)
        };
        changes.push((key, change));
    }
    Ok(changes)
}

/// Maps controller failures to stable codes without echoing document contents or paths.
pub(crate) fn config_error(error: ConfigError) -> CliError {
    match error {
        ConfigError::Conflict { expected, current } => {
            let mut error = CliError::conflict(
                "config.revision-conflict",
                format!("expected revision {expected} but the stored revision is {current}"),
            );
            error.result = Some(json!({"expected": expected, "current": current}));
            error
        }
        ConfigError::ExternalModification { current } => {
            let mut error = CliError::conflict(
                "config.external-modification",
                format!("the settings file changed while it was open; current revision {current}"),
            );
            error.result = Some(json!({"current": current}));
            error
        }
        ConfigError::UnknownSetting(key) => CliError::dynamic(
            3,
            "config.unknown-key",
            "validation",
            format!("unknown setting key `{}`", printable(key.as_str())),
        ),
        ConfigError::InvalidPersistentValue { key, violation } => CliError::dynamic(
            3,
            "config.invalid-value",
            "validation",
            format!("`{}` rejected the value: {violation}", key.as_str()),
        ),
        ConfigError::SessionSettingCannotPersist(key) => CliError::dynamic(
            3,
            "config.session-only",
            "validation",
            format!("`{}` is session-only and cannot be saved", key.as_str()),
        ),
        ConfigError::DuplicateBatchKey(key) => CliError::dynamic(
            3,
            "config.duplicate-key",
            "validation",
            format!("`{}` appears twice in one batch", key.as_str()),
        ),
        ConfigError::Resolution(_) | ConfigError::Registry(_) => CliError::dynamic(
            3,
            "config.invalid-batch",
            "validation",
            "the requested combination of settings is not valid; nothing was written",
        ),
        ConfigError::Document(_) => CliError::dynamic(
            3,
            "config.invalid-document",
            "validation",
            "the settings file is not a valid settings document",
        ),
        ConfigError::ReadOnlyFutureSchema { .. }
        | ConfigError::ReadOnlyUnclassifiableDocument
        | ConfigError::RepairRequired
        | ConfigError::NotRepairable
        | ConfigError::NoBackup
        | ConfigError::InvalidBackupVersion(_) => CliError::dynamic(
            3,
            "config.read-only",
            "validation",
            "the settings file cannot be changed in its current state",
        ),
        ConfigError::Storage(_) | ConfigError::RevisionOverflow | ConfigError::LockPoisoned => {
            CliError::io("the settings file could not be read or written; nothing was changed")
        }
    }
}
