//! Platform-aware storage roots and crash-safe local state.
//!
//! Directory inputs are explicit so platform mappings are deterministic in tests. Configuration,
//! install metadata, importer journals, and diagnostics are stored independently; portable exports
//! are filtered before serialization. This module performs filesystem persistence only and does not
//! claim native permission, IPC, or import-extraction behavior.
//!
//! # API and recovery semantics
//!
//! Construct [`DirectoryInputs`] explicitly (or use [`DirectoryInputs::current`]), resolve
//! [`StorageRoots`], and pass them to [`Storage`]. [`Storage::load_registry`] and
//! [`Storage::save_registry`] operate on the single versioned install registry. Config callers own
//! schema validation: [`ValidatedConfig::from_json`] and [`Storage::load_config`] require the caller's
//! validator; [`Storage::save_config`] uses the same validator to decide whether the current file can
//! replace `settings.json.last-good`. Invalid or unparseable current files never overwrite that backup.
//! The `*_with_hook` variants expose [`AtomicWriteStage`] boundaries for deterministic interruption
//! injection.
//!
//! [`ImportJournal`] accepts only staged→verified/abandoned and verified→committed/abandoned
//! transitions. [`ImportJournal::recover`] classifies persisted work without mutating it:
//! staged work must be revalidated, verified work may retry commit, committed work is complete,
//! and abandoned work is eligible for cleanup. [`PortableExport::from_value`] removes local path,
//! display/monitor, permission, application-rule, user/home, and endpoint data; local backups are
//! explicitly labeled nonportable. [`DiagnosticLog`] rotates within [`LogLimits`] and redacts home
//! paths and media-bearing messages by default.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::env;
use std::error::Error;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

const REGISTRY_VERSION: u32 = 1;
const CONFIG_MAX_BYTES: u64 = 8 * 1024 * 1024;
const REGISTRY_MAX_BYTES: u64 = 16 * 1024 * 1024;
const JOURNAL_MAX_BYTES: u64 = 1024 * 1024;
const MAX_IDENTIFIER_BYTES: usize = 128;
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Failure or durability boundaries exposed for deterministic interruption testing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AtomicWriteStage {
    /// The exclusive sibling temporary file has been created.
    TemporaryCreated,
    /// The complete temporary file has been flushed and synced.
    TemporarySynced,
    /// The previous destination has been atomically copied to its backup, when requested.
    BackupReplaced,
    /// The new destination has been atomically installed and its parent synced where supported.
    TargetReplaced,
}

/// Filesystem error, malformed persisted state, or rejected input.
#[derive(Debug)]
pub enum StorageError {
    Io(io::Error),
    Json(serde_json::Error),
    InvalidApplicationId,
    InvalidDirectories(&'static str),
    InvalidRegistry(&'static str),
    InvalidJournal(&'static str),
    InvalidConfiguration(String),
    InvalidStoredState(&'static str),
    InvalidLogLimits,
    UnsupportedVersion { kind: &'static str, version: u32 },
    UnsupportedPlatform,
}

impl fmt::Display for StorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "storage I/O failed: {error}"),
            Self::Json(error) => write!(f, "stored JSON is invalid: {error}"),
            Self::InvalidApplicationId => f.write_str("application identifier is invalid"),
            Self::InvalidDirectories(reason) => write!(f, "storage directories are invalid: {reason}"),
            Self::InvalidRegistry(reason) => write!(f, "install registry is invalid: {reason}"),
            Self::InvalidJournal(reason) => write!(f, "import journal is invalid: {reason}"),
            Self::InvalidStoredState(reason) => write!(f, "stored state is invalid: {reason}"),
            Self::InvalidLogLimits => f.write_str("diagnostic log bounds are invalid"),
            Self::UnsupportedVersion { kind, version } => {
                write!(f, "unsupported {kind} version {version}")
            }
            Self::UnsupportedPlatform => f.write_str("storage roots are unsupported on this platform"),
        }
    }
}

impl Error for StorageError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Json(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for StorageError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<serde_json::Error> for StorageError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}

/// Explicitly injected directory inputs used to resolve platform-specific storage classes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DirectoryInputs {
    /// Linux follows XDG config/data/cache/runtime directories, with the XDG-prescribed home fallbacks.
    Linux {
        home: PathBuf,
        config_home: Option<PathBuf>,
        data_home: Option<PathBuf>,
        cache_home: Option<PathBuf>,
        runtime_dir: Option<PathBuf>,
    },
    /// macOS uses `~/Library/Application Support` and `~/Library/Caches`.
    MacOs { home: PathBuf },
    /// Windows uses roaming AppData for configuration and Local AppData for other local state.
    Windows {
        roaming_app_data: PathBuf,
        local_app_data: PathBuf,
    },
}

impl DirectoryInputs {
    /// Reads the native platform's environment once. Tests should construct a variant directly.
    pub fn current() -> Result<Self, StorageError> {
        #[cfg(target_os = "linux")]
        {
            let home = required_env_path("HOME")?;
            return Ok(Self::Linux {
                home,
                config_home: env_path("XDG_CONFIG_HOME"),
                data_home: env_path("XDG_DATA_HOME"),
                cache_home: env_path("XDG_CACHE_HOME"),
                runtime_dir: env_path("XDG_RUNTIME_DIR"),
            });
        }
        #[cfg(target_os = "macos")]
        {
            return Ok(Self::MacOs {
                home: required_env_path("HOME")?,
            });
        }
        #[cfg(target_os = "windows")]
        {
            return Ok(Self::Windows {
                roaming_app_data: required_env_path("APPDATA")?,
                local_app_data: required_env_path("LOCALAPPDATA")?,
            });
        }
        #[allow(unreachable_code)]
        Err(StorageError::UnsupportedPlatform)
    }
}

fn env_path(name: &str) -> Option<PathBuf> {
    env::var_os(name).map(PathBuf::from)
}

fn required_env_path(name: &str) -> Result<PathBuf, StorageError> {
    env_path(name).ok_or(StorageError::InvalidDirectories("required environment directory is missing"))
}

/// Resolved, distinct storage classes for one application identifier.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StorageRoots {
    pub config: PathBuf,
    pub data: PathBuf,
    pub library: PathBuf,
    pub projects: PathBuf,
    pub catalog: PathBuf,
    pub cache: PathBuf,
    pub staging: PathBuf,
    pub logs: PathBuf,
    pub runtime: PathBuf,
}

impl StorageRoots {
    /// Resolves roots using explicitly supplied platform directories.
    pub fn resolve(app_id: &str, inputs: &DirectoryInputs) -> Result<Self, StorageError> {
        validate_application_id(app_id)?;
        let app = Path::new(app_id);
        let (config, data, cache, runtime) = match inputs {
            DirectoryInputs::Linux {
                home,
                config_home,
                data_home,
                cache_home,
                runtime_dir,
            } => {
                require_absolute(home)?;
                let config_base = choose_xdg(config_home, home.join(".config"));
                let data_base = choose_xdg(data_home, home.join(".local/share"));
                let cache_base = choose_xdg(cache_home, home.join(".cache"));
                let config = config_base.join(app);
                let data = data_base.join(app);
                let cache = cache_base.join(app);
                let runtime = match runtime_dir {
                    Some(path) => {
                        require_absolute(path)?;
                        path.join(app)
                    }
                    None => data.join("runtime"),
                };
                (config, data, cache, runtime)
            }
            DirectoryInputs::MacOs { home } => {
                require_absolute(home)?;
                let support = home.join("Library/Application Support").join(app);
                let caches = home.join("Library/Caches").join(app);
                (
                    support.join("config"),
                    support,
                    caches,
                    home.join("Library/Application Support").join(app).join("runtime"),
                )
            }
            DirectoryInputs::Windows {
                roaming_app_data,
                local_app_data,
            } => {
                require_absolute(roaming_app_data)?;
                require_absolute(local_app_data)?;
                let local = local_app_data.join(app);
                (
                    roaming_app_data.join(app),
                    local.clone(),
                    local.join("cache"),
                    local.join("runtime"),
                )
            }
        };
        let mut roots = Self {
            config,
            data: data.clone(),
            library: data.join("library"),
            projects: data.join("projects"),
            catalog: data.join("catalogs"),
            cache,
            staging: data.join("staging"),
            logs: data.join("logs"),
            runtime,
        };
        let names = ["config", "data", "library", "projects", "catalog", "cache", "staging", "logs", "runtime"];
        let mut identities = [
            normalized_path_identity(&roots.config),
            normalized_path_identity(&roots.data),
            normalized_path_identity(&roots.library),
            normalized_path_identity(&roots.projects),
            normalized_path_identity(&roots.catalog),
            normalized_path_identity(&roots.cache),
            normalized_path_identity(&roots.staging),
            normalized_path_identity(&roots.logs),
            normalized_path_identity(&roots.runtime),
        ];
        for _ in 0..names.len() {
            let mut duplicate_class = None;
            'pairs: for later in 1..identities.len() {
                for earlier in 0..later {
                    if identities[earlier] == identities[later] {
                        duplicate_class = if matches!(names[earlier], "config" | "cache" | "runtime") {
                            Some(names[earlier])
                        } else if matches!(names[later], "config" | "cache" | "runtime") {
                            Some(names[later])
                        } else {
                            return Err(StorageError::InvalidDirectories(
                                "storage classes resolve to the same path",
                            ));
                        };
                        break 'pairs;
                    }
                }
            }
            match duplicate_class {
                Some("config") => {
                    roots.config.push("config");
                    identities[0] = normalized_path_identity(&roots.config);
                }
                Some("cache") => {
                    roots.cache.push("cache");
                    identities[5] = normalized_path_identity(&roots.cache);
                }
                Some("runtime") => {
                    roots.runtime.push("runtime");
                    identities[8] = normalized_path_identity(&roots.runtime);
                }
                Some(_) => {
                    return Err(StorageError::InvalidDirectories(
                        "storage classes resolve to the same path",
                    ));
                }
                None => return Ok(roots),
            }
        }
        Err(StorageError::InvalidDirectories(
            "storage classes could not be separated",
        ))
    }

    /// Creates each storage root. Nested data classes are intentionally separate subdirectories.
    pub fn create_all(&self) -> Result<(), StorageError> {
        for path in [
            &self.config,
            &self.data,
            &self.library,
            &self.projects,
            &self.catalog,
            &self.cache,
            &self.staging,
            &self.logs,
            &self.runtime,
        ] {
            fs::create_dir_all(path)?;
        }
        Ok(())
    }
}

fn choose_xdg(value: &Option<PathBuf>, fallback: PathBuf) -> PathBuf {
    match value {
        Some(path) if path.is_absolute() => path.clone(),
        _ => fallback,
    }
}

fn require_absolute(path: &Path) -> Result<(), StorageError> {
    if path.is_absolute() {
        Ok(())
    } else {
        Err(StorageError::InvalidDirectories("directory input must be absolute"))
    }
}
/// Resolves aliases without creating paths, canonicalizing the longest existing prefix first.
fn normalized_path_identity(path: &Path) -> PathBuf {
    let mut ancestor = path;
    loop {
        if let Ok(mut identity) = fs::canonicalize(ancestor) {
            if let Ok(suffix) = path.strip_prefix(ancestor) {
                append_normalized_components(&mut identity, suffix);
                return normalize_path_identity_case(identity);
            }
        }
        match ancestor.parent() {
            Some(parent) if parent != ancestor => ancestor = parent,
            _ => return normalize_path_identity_case(normalize_path(path)),
        }
    }
}

#[cfg(windows)]
fn normalize_path_identity_case(path: PathBuf) -> PathBuf {
    if path.to_str().is_some() {
        PathBuf::from(path.to_string_lossy().to_lowercase())
    } else {
        path
    }
}

#[cfg(not(windows))]
fn normalize_path_identity_case(path: PathBuf) -> PathBuf {
    path
}

fn normalize_path(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    append_normalized_components(&mut normalized, path);
    normalized
}

fn append_normalized_components(path: &mut PathBuf, suffix: &Path) {
    for component in suffix.components() {
        match component {
            std::path::Component::Prefix(_) => {
                if path.as_os_str().is_empty() {
                    path.push(component.as_os_str());
                }
            }
            std::path::Component::RootDir => path.push(component.as_os_str()),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if path.file_name().is_some() {
                    path.pop();
                }
            }
            std::path::Component::Normal(value) => path.push(value),
        }
    }
}

/// Validates an application/package/transaction identifier before it can become a path component.
pub fn validate_application_id(value: &str) -> Result<(), StorageError> {
    let bytes = value.as_bytes();
    if bytes.is_empty()
        || bytes.len() > MAX_IDENTIFIER_BYTES
        || !bytes[0].is_ascii_alphanumeric()
        || !bytes[bytes.len() - 1].is_ascii_alphanumeric()
        || !bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(*byte, b'.' | b'_' | b'-'))
        || value.split('.').any(str::is_empty)
    {
        return Err(StorageError::InvalidApplicationId);
    }
    let first_component = value.split('.').next().unwrap_or_default().to_ascii_uppercase();
    if matches!(first_component.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ["COM", "LPT"].iter().any(|prefix| {
            first_component
                .strip_prefix(prefix)
                .is_some_and(|suffix| matches!(suffix, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9"))
        })
    {
        return Err(StorageError::InvalidApplicationId);
    }
    Ok(())
}

/// Version-one authoritative install registry persisted as one JSON document.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstallRegistry {
    pub schema_version: u32,
    pub packages: BTreeMap<String, InstallEntry>,
}

impl Default for InstallRegistry {
    fn default() -> Self {
        Self {
            schema_version: REGISTRY_VERSION,
            packages: BTreeMap::new(),
        }
    }
}

/// Portable package identity and path relative to the application's immutable library root.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstallEntry {
    pub package_version: String,
    pub sha256: String,
    pub relative_path: String,
}

impl InstallRegistry {
    /// Rejects unsupported schemas, invalid identifiers, non-SHA-256 hashes, and unsafe paths.
    pub fn validate(&self) -> Result<(), StorageError> {
        if self.schema_version != REGISTRY_VERSION {
            return Err(StorageError::UnsupportedVersion {
                kind: "install registry",
                version: self.schema_version,
            });
        }
        for (package_id, entry) in &self.packages {
            validate_application_id(package_id)?;
            if entry.package_version.is_empty()
                || entry.package_version.len() > 128
                || !entry
                    .package_version
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'+'))
            {
                return Err(StorageError::InvalidRegistry("package version is invalid"));
            }
            if entry.sha256.len() != 64
                || !entry
                    .sha256
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            {
                return Err(StorageError::InvalidRegistry("package digest must be lowercase SHA-256 hex"));
            }
            if !is_safe_relative_path(&entry.relative_path) {
                return Err(StorageError::InvalidRegistry("package path must be normalized and relative"));
            }
        }
        Ok(())
    }
}

fn is_safe_relative_path(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with('/')
        && !value.contains('\\')
        && !value.contains(':')
        && value.split('/').all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && !part.chars().any(char::is_control)
        })
}

/// Configuration JSON that has passed the caller's schema/business validator.
#[derive(Clone, Debug, PartialEq)]
pub struct ValidatedConfig {
    value: Value,
}

impl ValidatedConfig {
    /// Parses JSON, rejects persisted cursor/window histories, then invokes the owning schema validator.
    pub fn from_json<E: fmt::Display>(
        bytes: &[u8],
        validate: impl FnOnce(&Value) -> Result<(), E>,
    ) -> Result<Self, StorageError> {
        if bytes.len() as u64 > CONFIG_MAX_BYTES {
            return Err(StorageError::InvalidConfiguration("configuration exceeds size limit".into()));
        }
        let value: Value = serde_json::from_slice(bytes)?;
        validate_config_safety(&value)?;
        validate(&value).map_err(|error| StorageError::InvalidConfiguration(error.to_string()))?;
        Ok(Self { value })
    }

    /// Returns the validated JSON value without transferring ownership.
    pub fn value(&self) -> &Value {
        &self.value
    }
}

fn validate_config_safety(value: &Value) -> Result<(), StorageError> {
    match value {
        Value::Object(object) => {
            for (key, nested) in object {
                let normalized = normalize_key(key);
                if (normalized.contains("cursor") && normalized.contains("history"))
                    || (normalized.contains("window")
                        && normalized.contains("geometry")
                        && normalized.contains("history"))
                {
                    return Err(StorageError::InvalidConfiguration(
                        "cursor and window geometry histories must not be persisted".into(),
                    ));
                }
                validate_config_safety(nested)?;
            }
        }
        Value::Array(items) => {
            for item in items {
                validate_config_safety(item)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Authoritative local state paths and atomic JSON/configuration operations.
#[derive(Clone, Debug)]
pub struct Storage {
    roots: StorageRoots,
}

impl Storage {
    pub fn new(roots: StorageRoots) -> Self {
        Self { roots }
    }

    pub fn roots(&self) -> &StorageRoots {
        &self.roots
    }

    pub fn registry_path(&self) -> PathBuf {
        self.roots.data.join("install-registry.json")
    }

    pub fn config_path(&self) -> PathBuf {
        self.roots.config.join("settings.json")
    }

    pub fn config_backup_path(&self) -> PathBuf {
        self.roots.config.join("settings.json.last-good")
    }

    /// Reads the sole authoritative registry. A missing file means a new empty installation.
    pub fn load_registry(&self) -> Result<InstallRegistry, StorageError> {
        let bytes = match read_optional_bounded(&self.registry_path(), REGISTRY_MAX_BYTES)? {
            Some(bytes) => bytes,
            None => return Ok(InstallRegistry::default()),
        };
        let registry: InstallRegistry = serde_json::from_slice(&bytes)?;
        registry.validate()?;
        Ok(registry)
    }

    /// Atomically replaces the versioned registry; there is no second authority or backup registry.
    pub fn save_registry(&self, registry: &InstallRegistry) -> Result<(), StorageError> {
        self.save_registry_with_hook(registry, |_| Ok(()))
    }

    /// Registry counterpart of [`Self::save_registry`] with injectable interruption boundaries.
    pub fn save_registry_with_hook(
        &self,
        registry: &InstallRegistry,
        hook: impl FnMut(AtomicWriteStage) -> io::Result<()>,
    ) -> Result<(), StorageError> {
        registry.validate()?;
        let bytes = json_bytes_bounded(registry, REGISTRY_MAX_BYTES)?;
        atomic_replace(&self.registry_path(), &bytes, None, hook)?;
        Ok(())
    }

    /// Loads and validates configuration with the caller-owned schema validator.
    pub fn load_config<E: fmt::Display>(
        &self,
        validate: impl FnOnce(&Value) -> Result<(), E>,
    ) -> Result<Option<ValidatedConfig>, StorageError> {
        let bytes = match read_optional_bounded(&self.config_path(), CONFIG_MAX_BYTES)? {
            Some(bytes) => bytes,
            None => return Ok(None),
        };
        ValidatedConfig::from_json(&bytes, validate).map(Some)
    }

    /// Writes a validated configuration and backs up the previous file only when the caller's
    /// schema validator accepts it.
    pub fn save_config<E>(
        &self,
        config: &ValidatedConfig,
        validate: impl Fn(&Value) -> Result<(), E>,
    ) -> Result<(), StorageError> {
        self.save_config_with_hook(config, validate, |_| Ok(()))
    }

    /// Configuration counterpart of [`Self::save_config`] with injectable interruption boundaries.
    /// Returning an error from `hook` simulates interruption at that boundary; a synced temporary
    /// sibling may remain, while the destination is either the old complete file or the new one.
    pub fn save_config_with_hook<E>(
        &self,
        config: &ValidatedConfig,
        validate: impl Fn(&Value) -> Result<(), E>,
        hook: impl FnMut(AtomicWriteStage) -> io::Result<()>,
    ) -> Result<(), StorageError> {
        let bytes = json_bytes_bounded(&config.value, CONFIG_MAX_BYTES)?;
        let backup_path = self.config_backup_path();
        let validate_backup = |value: &Value| validate(value).is_ok();
        atomic_replace(
            &self.config_path(),
            &bytes,
            Some((&backup_path, &validate_backup)),
            hook,
        )?;
        Ok(())
    }
}

fn json_bytes(value: &impl Serialize) -> Result<Vec<u8>, StorageError> {
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    Ok(bytes)
}

struct BoundedJsonWriter {
    bytes: Vec<u8>,
    max_bytes: usize,
    exceeded: bool,
}

impl BoundedJsonWriter {
    fn new(max_bytes: u64) -> Self {
        Self {
            bytes: Vec::new(),
            max_bytes: usize::try_from(max_bytes).unwrap_or(usize::MAX),
            exceeded: false,
        }
    }
}

impl Write for BoundedJsonWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.bytes.len().saturating_add(bytes.len()) > self.max_bytes {
            self.exceeded = true;
            return Err(io::Error::new(
                io::ErrorKind::Other,
                "serialized document exceeds size limit",
            ));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn json_bytes_bounded(value: &impl Serialize, max_bytes: u64) -> Result<Vec<u8>, StorageError> {
    let mut writer = BoundedJsonWriter::new(max_bytes);
    let result = value.serialize(&mut serde_json::Serializer::pretty(&mut writer));
    if writer.exceeded {
        return Err(StorageError::InvalidStoredState("document exceeds size limit"));
    }
    result?;
    if writer.write_all(b"\n").is_err() {
        return Err(StorageError::InvalidStoredState("document exceeds size limit"));
    }
    Ok(writer.bytes)
}

fn read_optional_bounded(path: &Path, limit: u64) -> Result<Option<Vec<u8>>, StorageError> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(StorageError::InvalidStoredState("document exceeds size limit"));
    }
    Ok(Some(bytes))
}

fn atomic_replace(
    destination: &Path,
    bytes: &[u8],
    backup: Option<(&Path, &dyn Fn(&Value) -> bool)>,
    mut hook: impl FnMut(AtomicWriteStage) -> io::Result<()>,
) -> Result<(), StorageError> {
    let parent = destination
        .parent()
        .ok_or(StorageError::InvalidDirectories("state file has no parent directory"))?;
    fs::create_dir_all(parent)?;
    let (temporary_path, mut temporary) = create_sibling_temp(destination, "state")?;
    hook(AtomicWriteStage::TemporaryCreated)?;
    temporary.write_all(bytes)?;
    temporary.flush()?;
    temporary.sync_all()?;
    drop(temporary);
    hook(AtomicWriteStage::TemporarySynced)?;

    if let Some((backup_path, validate_backup)) = backup {
        if destination.exists() {
            let old_bytes = read_bounded(destination, CONFIG_MAX_BYTES)?;
            let old_config_is_valid = match serde_json::from_slice::<Value>(&old_bytes) {
                Ok(value) => validate_config_safety(&value).is_ok() && validate_backup(&value),
                Err(_) => false,
            };
            if old_config_is_valid {
                atomic_replace(backup_path, &old_bytes, None, |_| Ok(()))?;
                hook(AtomicWriteStage::BackupReplaced)?;
            }
        }
    }
    fs::rename(&temporary_path, destination)?;
    sync_parent_directory(parent)?;
    hook(AtomicWriteStage::TargetReplaced)?;
    Ok(())
}

fn read_bounded(path: &Path, limit: u64) -> Result<Vec<u8>, StorageError> {
    read_optional_bounded(path, limit)?.ok_or_else(|| {
        StorageError::Io(io::Error::new(io::ErrorKind::NotFound, "state file disappeared"))
    })
}

fn create_sibling_temp(destination: &Path, label: &str) -> io::Result<(PathBuf, File)> {
    let parent = destination
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "destination has no parent"))?;
    let name = destination
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "destination has no file name"))?
        .to_string_lossy();
    for _ in 0..32 {
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".{name}.{label}.{}.{sequence}.tmp", std::process::id()));
        match OpenOptions::new().write(true).create_new(true).open(&candidate) {
            Ok(file) => return Ok((candidate, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate a unique sibling state file",
    ))
}

#[cfg(unix)]
fn sync_parent_directory(parent: &Path) -> io::Result<()> {
    File::open(parent)?.sync_all()
}

#[cfg(not(unix))]
fn sync_parent_directory(_parent: &Path) -> io::Result<()> {
    Ok(())
}

/// One importer-owned transaction state, persisted under the staging root.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JournalState {
    Staged,
    Verified,
    Committed,
    Abandoned,
}

/// Versioned record sufficient to classify an interrupted package import.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JournalRecord {
    pub schema_version: u32,
    pub transaction_id: String,
    pub package_id: String,
    pub staging_path: String,
    pub state: JournalState,
}

/// Action required when a process resumes after a transaction interruption.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoveryAction {
    ValidateStaged,
    CommitVerified,
    AlreadyCommitted,
    CleanupAbandoned,
}

/// Durable importer journal with constrained state transitions.
#[derive(Clone, Debug)]
pub struct ImportJournal {
    staging_root: PathBuf,
}

impl ImportJournal {
    pub fn new(staging_root: impl Into<PathBuf>) -> Self {
        Self {
            staging_root: staging_root.into().join("import-journal"),
        }
    }

    /// Starts a transaction in `staged` before extraction/validation proceeds.
    pub fn begin(
        &self,
        transaction_id: &str,
        package_id: &str,
        staging_path: &str,
    ) -> Result<JournalRecord, StorageError> {
        validate_application_id(transaction_id)?;
        validate_application_id(package_id)?;
        if !is_safe_relative_path(staging_path) {
            return Err(StorageError::InvalidJournal("staging path must be normalized and relative"));
        }
        let path = self.record_path(transaction_id)?;
        if path.exists() {
            return Err(StorageError::InvalidJournal("transaction already exists"));
        }
        let record = JournalRecord {
            schema_version: 1,
            transaction_id: transaction_id.to_owned(),
            package_id: package_id.to_owned(),
            staging_path: staging_path.to_owned(),
            state: JournalState::Staged,
        };
        self.write(&path, &record)?;
        Ok(record)
    }

    pub fn load(&self, transaction_id: &str) -> Result<Option<JournalRecord>, StorageError> {
        let path = self.record_path(transaction_id)?;
        let bytes = match read_optional_bounded(&path, JOURNAL_MAX_BYTES)? {
            Some(bytes) => bytes,
            None => return Ok(None),
        };
        let record: JournalRecord = serde_json::from_slice(&bytes)?;
        self.validate_record(transaction_id, &record)?;
        Ok(Some(record))
    }

    /// Persists only staged→verified/abandoned and verified→committed/abandoned transitions.
    pub fn transition(
        &self,
        transaction_id: &str,
        next: JournalState,
    ) -> Result<JournalRecord, StorageError> {
        let mut record = self
            .load(transaction_id)?
            .ok_or(StorageError::InvalidJournal("transaction does not exist"))?;
        let allowed = matches!(
            (record.state, next),
            (JournalState::Staged, JournalState::Verified | JournalState::Abandoned)
                | (JournalState::Verified, JournalState::Committed | JournalState::Abandoned)
        );
        if !allowed {
            return Err(StorageError::InvalidJournal("journal transition is not allowed"));
        }
        record.state = next;
        let path = self.record_path(transaction_id)?;
        self.write(&path, &record)?;
        Ok(record)
    }

    /// Classifies persisted work without silently changing or deleting an interrupted transaction.
    pub fn recover(&self, transaction_id: &str) -> Result<Option<RecoveryAction>, StorageError> {
        Ok(self.load(transaction_id)?.map(|record| match record.state {
            JournalState::Staged => RecoveryAction::ValidateStaged,
            JournalState::Verified => RecoveryAction::CommitVerified,
            JournalState::Committed => RecoveryAction::AlreadyCommitted,
            JournalState::Abandoned => RecoveryAction::CleanupAbandoned,
        }))
    }

    fn record_path(&self, transaction_id: &str) -> Result<PathBuf, StorageError> {
        validate_application_id(transaction_id)?;
        Ok(self.staging_root.join(format!("import-{transaction_id}.json")))
    }

    fn validate_record(&self, transaction_id: &str, record: &JournalRecord) -> Result<(), StorageError> {
        if record.schema_version != 1 {
            return Err(StorageError::UnsupportedVersion {
                kind: "import journal",
                version: record.schema_version,
            });
        }
        if record.transaction_id != transaction_id {
            return Err(StorageError::InvalidJournal("record identifier does not match its file"));
        }
        validate_application_id(&record.package_id)?;
        if !is_safe_relative_path(&record.staging_path) {
            return Err(StorageError::InvalidJournal("staging path is not normalized and relative"));
        }
        Ok(())
    }

    fn write(&self, path: &Path, record: &JournalRecord) -> Result<(), StorageError> {
        self.validate_record(&record.transaction_id, record)?;
        atomic_replace(
            path,
            &json_bytes_bounded(record, JOURNAL_MAX_BYTES)?,
            None,
            |_| Ok(()),
        )?;
        Ok(())
    }
}

/// Portable or explicitly labeled local-backup export.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExportMode {
    Portable,
    NonportableLocalBackup,
}

/// Filtered export payload; local backups are visibly distinguished from portable exports.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PortableExport {
    schema_version: u32,
    mode: &'static str,
    content: Value,
}

impl PortableExport {
    pub fn from_value(value: &Value, mode: ExportMode) -> Self {
        let (label, content) = match mode {
            ExportMode::Portable => ("portable", filter_portable(value).unwrap_or(Value::Null)),
            ExportMode::NonportableLocalBackup => ("nonportable-local-backup", value.clone()),
        };
        Self {
            schema_version: 1,
            mode: label,
            content,
        }
    }

    pub fn schema_version(&self) -> u32 {
        self.schema_version
    }

    pub fn mode(&self) -> &str {
        self.mode
    }

    pub fn content(&self) -> &Value {
        &self.content
    }

    pub fn to_json(&self) -> Result<Vec<u8>, StorageError> {
        json_bytes(self)
    }
}

fn filter_portable(value: &Value) -> Option<Value> {
    match value {
        Value::Object(object) => {
            let mut filtered = serde_json::Map::new();
            for (key, nested) in object {
                if is_nonportable_key(key) {
                    continue;
                }
                if let Some(nested) = filter_portable(nested) {
                    filtered.insert(key.clone(), nested);
                }
            }
            Some(Value::Object(filtered))
        }
        Value::Array(items) => Some(Value::Array(items.iter().filter_map(filter_portable).collect())),
        Value::String(text) if is_machine_local_string(text) => None,
        _ => Some(value.clone()),
    }
}

fn normalize_key(key: &str) -> String {
    key.chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn is_nonportable_key(key: &str) -> bool {
    let key = normalize_key(key);
    key.contains("path")
        || key.contains("monitor")
        || key.contains("display")
        || key.contains("screen")
        || key.contains("permission")
        || key.contains("rule")
        || key.contains("endpoint")
        || key.contains("socket")
        || key.contains("ipc")
        || key.contains("user")
        || key.contains("home")
}

fn is_machine_local_string(value: &str) -> bool {
    if value.contains("://") {
        return true;
    }
    value.split_whitespace().any(|token| {
        let token = token.trim_matches(|character: char| {
            matches!(character, '"' | '\'' | '(' | '[' | '{' | '=' | ',' | ';')
        });
        let bytes = token.as_bytes();
        token.starts_with("~/")
            || token.starts_with('/')
            || token.starts_with("\\\\")
            || token.contains('\\')
            || token.contains("=/")
            || token.contains("=\\")
            || (bytes.len() >= 3
                && bytes[0].is_ascii_alphabetic()
                && bytes[1] == b':'
                && matches!(bytes[2], b'/' | b'\\'))
    })
}

/// Hard caps for the diagnostic log and each individual record.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LogLimits {
    max_file_bytes: usize,
    max_files: usize,
    max_record_bytes: usize,
}

impl LogLimits {
    pub fn new(max_file_bytes: usize, max_files: usize, max_record_bytes: usize) -> Result<Self, StorageError> {
        if max_file_bytes == 0
            || max_files == 0
            || max_files > 16
            || max_record_bytes == 0
            || max_record_bytes > max_file_bytes
        {
            return Err(StorageError::InvalidLogLimits);
        }
        Ok(Self {
            max_file_bytes,
            max_files,
            max_record_bytes,
        })
    }
}

/// Bounded rotating text log that redacts home paths and media filenames by default.
#[derive(Debug)]
pub struct DiagnosticLog {
    directory: PathBuf,
    home: PathBuf,
    limits: LogLimits,
    write_lock: Mutex<()>,
}

impl DiagnosticLog {
    pub fn new(directory: impl Into<PathBuf>, home: impl Into<PathBuf>, limits: LogLimits) -> Self {
        Self {
            directory: directory.into(),
            home: home.into(),
            limits,
            write_lock: Mutex::new(()),
        }
    }
    pub fn append(&self, message: &str) -> Result<(), StorageError> {
        let _guard = self.write_lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        fs::create_dir_all(&self.directory)?;
        self.prune_rotation_files()?;

        let (redaction_input, clipped) =
            bounded_log_input(message, self.limits.max_record_bytes);
        let redact_final_token = clipped;
        let redacted = redact_log_message(redaction_input, &self.home, redact_final_token);
        let max_payload = self.limits.max_record_bytes.saturating_sub(1);
        let redacted = truncate_utf8(&redacted, max_payload);
        let mut record = redacted.into_bytes();
        record.push(b'\n');
        if record.len() > self.limits.max_file_bytes {
            record.truncate(self.limits.max_file_bytes);
            if let Some(last) = record.last_mut() {
                *last = b'\n';
            }
        }
        let path = self.directory.join("runtime.log");
        let existing_len = match fs::metadata(&path) {
            Ok(metadata) => metadata.len() as usize,
            Err(error) if error.kind() == io::ErrorKind::NotFound => 0,
            Err(error) => return Err(error.into()),
        };
        if existing_len.saturating_add(record.len()) > self.limits.max_file_bytes {
            self.rotate(&path)?;
        }
        let mut file = OpenOptions::new().create(true).append(true).open(path)?;
        file.write_all(&record)?;
        file.flush()?;
        Ok(())
    }

    pub fn current_path(&self) -> PathBuf {
        self.directory.join("runtime.log")
    }

    fn rotate(&self, current: &Path) -> Result<(), StorageError> {
        if self.limits.max_files == 1 {
            remove_if_present(current)?;
            return Ok(());
        }
        let oldest = self.directory.join(format!("runtime.log.{}", self.limits.max_files - 1));
        remove_if_present(&oldest)?;
        for index in (2..self.limits.max_files).rev() {
            let source = self.directory.join(format!("runtime.log.{}", index - 1));
            let destination = self.directory.join(format!("runtime.log.{index}"));
            rename_if_present_bounded(&source, &destination, self.limits.max_file_bytes)?;
        }
        rename_if_present_bounded(
            current,
            &self.directory.join("runtime.log.1"),
            self.limits.max_file_bytes,
        )?;
        Ok(())
    }

    fn prune_rotation_files(&self) -> Result<(), StorageError> {
        for entry in fs::read_dir(&self.directory)? {
            let entry = entry?;
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let Some(suffix) = name.strip_prefix("runtime.log.") else {
                continue;
            };
            let Ok(index) = suffix.parse::<usize>() else {
                continue;
            };
            let oversized = entry.metadata()?.len() > self.limits.max_file_bytes as u64;
            if index == 0 || index >= self.limits.max_files || oversized {
                fs::remove_file(entry.path())?;
            }
        }
        Ok(())
    }
}

fn remove_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn rename_if_present_bounded(source: &Path, destination: &Path, limit: usize) -> io::Result<()> {
    match fs::metadata(source) {
        Ok(metadata) if metadata.len() > limit as u64 => remove_if_present(source),
        Ok(_) => fs::rename(source, destination),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}


fn bounded_log_input(message: &str, max_bytes: usize) -> (&str, bool) {
    let input = truncate_utf8(message, max_bytes);
    (input, input.len() != message.len())
}

fn redact_log_message(message: &str, home: &Path, redact_final_token: bool) -> String {
    let mut redacted = message.replace(&['\r', '\n'][..], " ");
    let home_text = home.to_string_lossy();
    if !home_text.is_empty() {
        let slash = home_text.replace('\\', "/");
        let backslash = home_text.replace('/', "\\");
        for variant in [home_text.as_ref(), slash.as_str(), backslash.as_str()] {
            redacted = replace_ascii_case_insensitive(&redacted, variant, "[REDACTED_HOME]");
        }
    }
    if contains_media_extension(&redacted) {
        return "[REDACTED_MEDIA_EVENT]".to_owned();
    }
    let final_token_end = redacted.trim_end_matches(char::is_whitespace).len();
    let mut output = String::with_capacity(redacted.len());
    let mut cursor = 0;
    while cursor < redacted.len() {
        let next_space = redacted[cursor..]
            .find(char::is_whitespace)
            .map(|offset| cursor + offset)
            .unwrap_or(redacted.len());
        let token = &redacted[cursor..next_space];
        if token.contains('/')
            || token.contains('\\')
            || (redact_final_token && final_token_end != 0 && next_space == final_token_end)
        {
            output.push_str("[REDACTED_PATH]");
        } else {
            output.push_str(token);
        }
        if next_space < redacted.len() {
            let whitespace = redacted[next_space..].chars().next().unwrap_or(' ');
            output.push(whitespace);
            cursor = next_space + whitespace.len_utf8();
        } else {
            cursor = redacted.len();
        }
    }
    output
}

fn replace_ascii_case_insensitive(input: &str, needle: &str, replacement: &str) -> String {
    if needle.is_empty() || needle.len() > input.len() {
        return input.to_owned();
    }
    let bytes = input.as_bytes();
    let needle_bytes = needle.as_bytes();
    let mut output = String::with_capacity(input.len());
    let mut copied = 0;
    for (index, _) in input.char_indices() {
        let end = index + needle_bytes.len();
        if index >= copied && end <= bytes.len() && bytes[index..end].eq_ignore_ascii_case(needle_bytes) {
            output.push_str(&input[copied..index]);
            output.push_str(replacement);
            copied = end;
        }
    }
    output.push_str(&input[copied..]);
    output
}

const MEDIA_EXTENSIONS: &[&str] = &[
    ".png", ".jpg", ".jpeg", ".gif", ".webp", ".bmp", ".tif", ".tiff", ".avif",
    ".heic", ".heif", ".svg", ".psd", ".dng", ".raw", ".nef", ".cr2", ".arw",
    ".mp4", ".mov", ".mkv", ".webm", ".avi", ".m4v", ".mpg", ".mpeg", ".wmv",
    ".3gp", ".mts", ".m2ts", ".ts", ".mp3", ".m4a", ".wav", ".flac", ".ogg",
    ".aac", ".aiff", ".opus",
];

fn contains_media_extension(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    MEDIA_EXTENSIONS
        .iter()
        .any(|extension| lower.contains(extension))
}


fn truncate_utf8(value: &str, max_bytes: usize) -> &str {
    if value.len() <= max_bytes {
        return value;
    }
    let mut end = max_bytes;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    &value[..end]
}
#[cfg(test)]
mod tests {
    use super::{bounded_log_input, redact_log_message};
    use std::path::Path;

    #[test]
    fn diagnostic_redaction_receives_bounded_input_and_hides_partial_path_values() {
        let message = format!("path={}", "private".repeat(1024 * 1024));
        let (input, clipped) = bounded_log_input(&message, 32);
        assert_eq!(input.len(), 32);
        assert!(clipped);

        let redact_final_token = clipped
            && input
                .chars()
                .last()
                .is_some_and(|character| !character.is_whitespace());
        assert_eq!(
            redact_log_message(input, Path::new("/home/user"), redact_final_token),
            "[REDACTED_PATH]"
        );
    }
}
