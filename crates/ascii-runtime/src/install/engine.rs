//! Per-user install, upgrade and uninstall engine (REL-003, REL-007).
//!
//! The engine works on a real filesystem and on injected ports for the registry and for processes,
//! so it runs unchanged against a temporary directory, an in-memory or private-hive registry and a
//! mock process table in tests.
//!
//! # Install
//!
//! 1. The payload is fully verified first ([`super::payload::verify_payload`]).
//! 2. Files are copied into a sibling staging directory and re-hashed after the copy.
//! 3. The install record — every file and every registry value about to be written, with the value
//!    each one replaced — is written into the staging directory *before* any registry write, so an
//!    interrupted install can always be undone.
//! 4. The staging directory replaces the install root with one rename (an upgrade first stops the
//!    owned processes and keeps the old tree until the new one is in place).
//! 5. Registry values are written: the Apps & Features entry always, the association and the
//!    sign-in entry only with [`Consent`]. A failed write rolls every earlier write back.
//!
//! # Uninstall
//!
//! Owned processes are asked to close, then terminated after a bounded wait; if one cannot be
//! stopped nothing is removed. Registry values are removed only when they still hold exactly what
//! the installer wrote (a value another application took over is left, and a replaced association
//! is restored). Settings, managed library and cache are removed only on separate explicit choices
//! ([`UninstallChoices`]), never a directory containing a referenced original. Only files listed in
//! the record are deleted; unknown files in the install root are kept.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::{Digest, Sha256};

use super::payload::{
    Architecture, DAEMON_EXE, InventoryFile, LEGACY_DESKTOP_EXE, MAX_PAYLOAD_FILE_BYTES,
    PayloadTrust, REQUIRED_FILES, SETUP_EXE, VerifiedPayload, hex, safe_relative_path, sha256_file,
};
use super::registry::{RegistryError, RegistryPort, RegistryValue};
use super::surfaces::{
    Surface, SurfaceValue, UninstallEntryFacts, association_keys, association_values,
    autostart_values, uninstall_entry_keys, uninstall_entry_values,
};
use crate::local_data::{Removal, UninstallChoices, UninstallPlan};
use crate::storage::StorageRoots;

/// Install record file inside the install root.
pub const RECORD_FILE: &str = "install-record.json";
/// Record schema.
pub const RECORD_SCHEMA: u32 = 1;
/// Upper bound on the record document.
pub const MAX_RECORD_BYTES: u64 = 2 * 1024 * 1024;
/// Startup crash-loop state kept beside the data root; removed with the startup entry.
pub const STARTUP_GUARD_FILE: &str = "startup-guard.json";
/// Default wait for an owned process to close before it is terminated.
pub const DEFAULT_STOP_TIMEOUT: Duration = Duration::from_secs(5);
/// Upper bound on owned processes handled in one stop pass.
pub const MAX_OWNED_PROCESSES: usize = 64;

/// The user's explicit choices for optional shell surfaces. Both default to *no*; the only way to
/// grant one is [`Consent::from_user_choices`], called with what the user picked in a prompt or on
/// the command line.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Consent {
    association: bool,
    autostart: bool,
}

impl Consent {
    /// Records the user's explicit answers.
    #[must_use]
    pub const fn from_user_choices(association: bool, autostart: bool) -> Self {
        Self {
            association,
            autostart,
        }
    }

    /// Whether the `.asciiwall` association was granted.
    #[must_use]
    pub const fn association(self) -> bool {
        self.association
    }

    /// Whether the sign-in startup entry was granted.
    #[must_use]
    pub const fn autostart(self) -> bool {
        self.autostart
    }
}

/// One registry value the install owns, with the value it replaced.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct OwnedValue {
    /// Owning surface.
    pub surface: Surface,
    /// Per-user key path.
    pub key: String,
    /// Value name.
    pub name: String,
    /// Exact value written.
    pub value: RegistryValue,
    /// Value present before the first install wrote this one (restored on uninstall).
    #[serde(default)]
    pub previous: Option<RegistryValue>,
}

/// One installed file.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct InstalledFile {
    /// Root-relative `/`-separated path.
    pub path: String,
    /// SHA-256 written.
    pub sha256: String,
    /// Size written.
    pub bytes: u64,
}

/// What an install owns. Written before any registry change.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstallRecord {
    /// Must equal [`RECORD_SCHEMA`].
    pub schema_version: u32,
    /// Installed version.
    pub app_version: String,
    /// Installed architecture.
    pub architecture: Architecture,
    /// How the payload was trusted.
    pub trust: PayloadTrust,
    /// Whether the binaries carry production signatures.
    pub signed: bool,
    /// SHA-256 of the payload inventory bytes.
    pub inventory_sha256: String,
    /// Consent recorded for optional surfaces.
    pub consent: Consent,
    /// Installed files.
    pub files: Vec<InstalledFile>,
    /// Owned registry values.
    pub registry: Vec<OwnedValue>,
}

impl InstallRecord {
    /// Reads a bounded record from `root`.
    ///
    /// # Errors
    ///
    /// Returns [`InstallError::RecordUnreadable`] for missing, oversized or malformed records.
    pub fn load(root: &Path) -> Result<Self, InstallError> {
        let path = root.join(RECORD_FILE);
        let unreadable = |detail: String| InstallError::RecordUnreadable(detail);
        let metadata = fs::symlink_metadata(&path).map_err(|e| unreadable(e.to_string()))?;
        if !metadata.is_file() || metadata.len() > MAX_RECORD_BYTES {
            return Err(unreadable("record is not a bounded regular file".into()));
        }
        let bytes = fs::read(&path).map_err(|e| unreadable(e.to_string()))?;
        let record: Self = serde_json::from_slice(&bytes).map_err(|e| unreadable(e.to_string()))?;
        if record.schema_version != RECORD_SCHEMA {
            return Err(unreadable(format!(
                "unsupported record schema {}",
                record.schema_version
            )));
        }
        for file in &record.files {
            safe_relative_path(&file.path)
                .map_err(|_| unreadable(format!("unsafe recorded path {}", file.path)))?;
        }
        Ok(record)
    }

    /// The conservative record used when the real one is missing or damaged: the well-known
    /// binaries and every surface value this root would have written, with nothing to restore.
    /// Uninstall still removes only exact matches, so this cannot remove a foreign entry.
    #[must_use]
    pub fn reconstructed(root: &Path) -> Self {
        let desktop = root.join(DAEMON_EXE);
        let legacy = root.join(LEGACY_DESKTOP_EXE);
        let setup = root.join(SETUP_EXE);
        let mut values = Vec::new();
        // A root installed before APP-001 wrote its values against the old executable name;
        // both spellings are candidates and only exact matches are ever removed.
        for exe in [&desktop, &legacy] {
            values.extend(association_values(exe).unwrap_or_default());
            values.extend(autostart_values(exe).unwrap_or_default());
        }
        // Only the entries whose content does not depend on version or size can be matched.
        values.extend(
            uninstall_entry_values(&UninstallEntryFacts {
                root,
                setup_exe: &setup,
                desktop_exe: &desktop,
                version: "",
                size_kib: 0,
            })
            .unwrap_or_default()
            .into_iter()
            .filter(|value| !matches!(value.name.as_str(), "DisplayVersion" | "EstimatedSize")),
        );
        Self {
            schema_version: RECORD_SCHEMA,
            app_version: String::new(),
            architecture: Architecture::current().unwrap_or(Architecture::X86_64),
            trust: PayloadTrust::UnsignedDevelopment,
            signed: false,
            inventory_sha256: String::new(),
            consent: Consent::default(),
            files: REQUIRED_FILES
                .iter()
                .chain(&[LEGACY_DESKTOP_EXE])
                .map(|path| InstalledFile {
                    path: (*path).to_owned(),
                    sha256: String::new(),
                    bytes: 0,
                })
                .collect(),
            registry: values.into_iter().map(|v| owned(v, None)).collect(),
        }
    }

    fn write_to(&self, root: &Path) -> Result<(), InstallError> {
        let mut text = serde_json::to_string_pretty(self)
            .map_err(|e| InstallError::Io(format!("serialize record: {e}")))?;
        text.push('\n');
        let staging = root.join(format!("{RECORD_FILE}.tmp"));
        write_synced(&staging, text.as_bytes()).map_err(|e| io_error("write record", &e))?;
        fs::rename(&staging, root.join(RECORD_FILE)).map_err(|e| io_error("commit record", &e))
    }
}

fn owned(value: SurfaceValue, previous: Option<RegistryValue>) -> OwnedValue {
    OwnedValue {
        surface: value.surface,
        key: value.key,
        name: value.name,
        value: value.value,
        previous,
    }
}

/// A process whose image lies inside the install root.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OwnedProcess {
    /// Process id.
    pub pid: u32,
    /// Full image path.
    pub image: PathBuf,
}

/// Typed process-port failure.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProcessError(pub String);

impl fmt::Display for ProcessError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "process operation failed: {}", self.0)
    }
}

impl std::error::Error for ProcessError {}

/// Process operations the engine needs to stop owned workers and surfaces.
pub trait ProcessPort {
    /// Processes of the current user whose image path is inside `root`.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessError`] when the process table cannot be read.
    fn owned_processes(&mut self, root: &Path) -> Result<Vec<OwnedProcess>, ProcessError>;
    /// Asks `pid` to close normally (for the desktop app this runs its own surface teardown).
    /// Returns whether a close request was delivered.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessError`] on platform failure.
    fn request_close(&mut self, pid: u32) -> Result<bool, ProcessError>;
    /// Waits up to `timeout` for `pid` to exit; returns whether it exited.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessError`] on platform failure.
    fn wait_exit(&mut self, pid: u32, timeout: Duration) -> Result<bool, ProcessError>;
    /// Terminates `pid`.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessError`] on platform failure.
    fn terminate(&mut self, pid: u32) -> Result<(), ProcessError>;
}

/// How one owned process was stopped.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StopOutcome {
    /// Closed after a normal close request.
    Closed,
    /// Did not close in time (or had no window) and was terminated.
    Terminated,
}

/// One stopped process.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct StoppedProcess {
    /// Process id.
    pub pid: u32,
    /// Image path.
    pub image: PathBuf,
    /// How it stopped.
    pub outcome: StopOutcome,
}

/// Typed install and uninstall failures.
#[derive(Debug, Eq, PartialEq)]
pub enum InstallError {
    /// The install root is not an absolute path or is unsuitable.
    InvalidRoot(String),
    /// The install root holds files that are not an AsciiWall install.
    RootNotEmpty(PathBuf),
    /// The payload lies inside the install root.
    PayloadInsideRoot,
    /// A file failed to copy or verify; the install root is unchanged.
    CopyFailed(String),
    /// An owned process could not be stopped; nothing was removed or replaced.
    ProcessStillRunning(u32),
    /// The process table could not be read.
    Process(ProcessError),
    /// A registry write failed; earlier writes were rolled back.
    Registry(RegistryError),
    /// The install record is missing or damaged.
    RecordUnreadable(String),
    /// A path in the install executable cannot be quoted.
    UnquotablePath,
    /// Filesystem failure.
    Io(String),
}

impl fmt::Display for InstallError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRoot(detail) => write!(formatter, "invalid install folder: {detail}"),
            Self::RootNotEmpty(path) => write!(
                formatter,
                "{} already contains files that are not an AsciiWall install",
                path.display()
            ),
            Self::PayloadInsideRoot => {
                formatter.write_str("the payload folder is inside the install folder")
            }
            Self::CopyFailed(detail) => write!(formatter, "copy failed: {detail}"),
            Self::ProcessStillRunning(pid) => write!(
                formatter,
                "AsciiWall process {pid} could not be stopped; nothing was changed"
            ),
            Self::Process(error) => error.fmt(formatter),
            Self::Registry(error) => error.fmt(formatter),
            Self::RecordUnreadable(detail) => write!(formatter, "install record: {detail}"),
            Self::UnquotablePath => formatter.write_str("install path cannot be quoted"),
            Self::Io(detail) => write!(formatter, "i/o error: {detail}"),
        }
    }
}

impl std::error::Error for InstallError {}

impl From<RegistryError> for InstallError {
    fn from(error: RegistryError) -> Self {
        Self::Registry(error)
    }
}

impl From<ProcessError> for InstallError {
    fn from(error: ProcessError) -> Self {
        Self::Process(error)
    }
}

fn io_error(context: &str, error: &io::Error) -> InstallError {
    InstallError::Io(format!("{context}: {error}"))
}

fn write_synced(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = File::create(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// Copies `src` to `dst` while hashing, syncs it, and checks size and digest.
fn copy_verified(src: &Path, dst: &Path, expected: &InventoryFile) -> Result<(), InstallError> {
    let fail = |detail: String| InstallError::CopyFailed(format!("{}: {detail}", expected.path));
    let mut input = File::open(src).map_err(|e| fail(e.to_string()))?;
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent).map_err(|e| fail(e.to_string()))?;
    }
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dst)
        .map_err(|e| fail(e.to_string()))?;
    let mut digest = Sha256::new();
    let mut buffer = vec![0_u8; 1 << 16];
    let mut total = 0_u64;
    loop {
        let read = input.read(&mut buffer).map_err(|e| fail(e.to_string()))?;
        if read == 0 {
            break;
        }
        total = total.saturating_add(read as u64);
        if total > MAX_PAYLOAD_FILE_BYTES {
            return Err(fail("exceeds size bound".into()));
        }
        digest.update(&buffer[..read]);
        output
            .write_all(&buffer[..read])
            .map_err(|e| fail(e.to_string()))?;
    }
    output.sync_all().map_err(|e| fail(e.to_string()))?;
    drop(output);
    // The source may have changed after verification; the copy is what gets installed.
    let (written, bytes) =
        sha256_file(dst, MAX_PAYLOAD_FILE_BYTES).map_err(|e| fail(e.to_string()))?;
    if hex(&digest.finalize()) != expected.sha256
        || written != expected.sha256
        || bytes != expected.bytes
    {
        return Err(fail("bytes changed during copy".into()));
    }
    Ok(())
}

fn sibling(root: &Path, suffix: &str) -> Result<PathBuf, InstallError> {
    let name = root
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| InstallError::InvalidRoot("install folder has no UTF-8 name".into()))?;
    let parent = root
        .parent()
        .ok_or_else(|| InstallError::InvalidRoot("install folder has no parent".into()))?;
    Ok(parent.join(format!(".{name}.{suffix}")))
}

fn remove_tree_if_exists(path: &Path) -> Result<(), InstallError> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(io_error("remove leftover", &error)),
    }
}

fn is_inside(path: &Path, root: &Path) -> bool {
    let fold = |p: &Path| {
        let text = p.to_string_lossy().replace('/', "\\");
        let text = text.trim_end_matches('\\').to_owned();
        if cfg!(windows) {
            text.to_lowercase()
        } else {
            text
        }
    };
    let path = fold(path);
    let root = fold(root);
    path == root || path.starts_with(&format!("{root}\\")) || path.starts_with(&format!("{root}/"))
}

/// Stops every owned process in `root` other than `exclude_pid`: a close request first, then
/// termination after `timeout`.
///
/// # Errors
///
/// Returns [`InstallError::ProcessStillRunning`] when one survives termination.
pub fn stop_owned_processes(
    processes: &mut dyn ProcessPort,
    root: &Path,
    exclude_pid: Option<u32>,
    timeout: Duration,
) -> Result<Vec<StoppedProcess>, InstallError> {
    let mut owned = processes.owned_processes(root)?;
    owned.retain(|process| Some(process.pid) != exclude_pid && is_inside(&process.image, root));
    owned.truncate(MAX_OWNED_PROCESSES);
    let mut stopped = Vec::new();
    for process in &owned {
        processes.request_close(process.pid)?;
    }
    for process in owned {
        let outcome = if processes.wait_exit(process.pid, timeout)? {
            StopOutcome::Closed
        } else {
            processes.terminate(process.pid)?;
            if !processes.wait_exit(process.pid, timeout)? {
                return Err(InstallError::ProcessStillRunning(process.pid));
            }
            StopOutcome::Terminated
        };
        stopped.push(StoppedProcess {
            pid: process.pid,
            image: process.image,
            outcome,
        });
    }
    Ok(stopped)
}

/// Install options.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InstallOptions {
    /// Wait for owned processes to close before terminating them (upgrade).
    pub stop_timeout: Duration,
    /// This process, never stopped.
    pub self_pid: Option<u32>,
}

impl Default for InstallOptions {
    fn default() -> Self {
        Self {
            stop_timeout: DEFAULT_STOP_TIMEOUT,
            self_pid: Some(std::process::id()),
        }
    }
}

/// Result of a successful install.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct InstallReport {
    /// Install root.
    pub root: PathBuf,
    /// Whether an earlier install was replaced.
    pub upgraded: bool,
    /// Processes stopped for the upgrade.
    pub stopped: Vec<StoppedProcess>,
    /// Files installed.
    pub files: usize,
    /// Registry values written.
    pub registry_values: usize,
    /// Whether the association changed (the shell should be notified).
    pub associations_changed: bool,
    /// Consent applied.
    pub consent: Consent,
    /// Payload trust.
    pub trust: PayloadTrust,
}

fn desired_values(
    root: &Path,
    payload: &VerifiedPayload,
    consent: Consent,
) -> Result<Vec<SurfaceValue>, InstallError> {
    let desktop = root.join(DAEMON_EXE);
    let setup = root.join(SETUP_EXE);
    let size_kib = u32::try_from(payload.installed_bytes().div_ceil(1024)).unwrap_or(u32::MAX);
    let mut values = uninstall_entry_values(&UninstallEntryFacts {
        root,
        setup_exe: &setup,
        desktop_exe: &desktop,
        version: payload.version(),
        size_kib,
    })
    .ok_or(InstallError::UnquotablePath)?;
    if consent.association() {
        values.extend(association_values(&desktop).ok_or(InstallError::UnquotablePath)?);
    }
    if consent.autostart() {
        values.extend(autostart_values(&desktop).ok_or(InstallError::UnquotablePath)?);
    }
    Ok(values)
}

fn same_slot(a: &OwnedValue, key: &str, name: &str) -> bool {
    a.key.eq_ignore_ascii_case(key) && a.name.eq_ignore_ascii_case(name)
}

/// Installs or upgrades the verified `payload` into `root` for the current user.
///
/// # Errors
///
/// Returns [`InstallError`]; on error the previous install (or absence of one) is preserved and
/// every registry write made by this call is rolled back.
pub fn install(
    payload: &VerifiedPayload,
    root: &Path,
    consent: Consent,
    registry: &mut dyn RegistryPort,
    processes: &mut dyn ProcessPort,
    options: &InstallOptions,
) -> Result<InstallReport, InstallError> {
    if !root.is_absolute() {
        return Err(InstallError::InvalidRoot(
            "install folder must be absolute".into(),
        ));
    }
    if is_inside(&payload.dir, root) {
        return Err(InstallError::PayloadInsideRoot);
    }
    let previous = match fs::symlink_metadata(root) {
        Ok(meta) if meta.is_dir() => {
            let empty = fs::read_dir(root)
                .map_err(|e| io_error("read install folder", &e))?
                .next()
                .is_none();
            if empty {
                None
            } else {
                match InstallRecord::load(root) {
                    Ok(record) => Some(record),
                    Err(_) => return Err(InstallError::RootNotEmpty(root.to_path_buf())),
                }
            }
        }
        Ok(_) => {
            return Err(InstallError::InvalidRoot(
                "install path is not a folder".into(),
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(io_error("inspect install folder", &error)),
    };

    // Capture what each desired value replaces. An upgrade inherits the original `previous` so a
    // reinstall never records its own earlier value as foreign.
    let desired = desired_values(root, payload, consent)?;
    let mut owned_values = Vec::with_capacity(desired.len());
    for value in desired {
        let inherited = previous.as_ref().and_then(|record| {
            record
                .registry
                .iter()
                .find(|old| same_slot(old, &value.key, &value.name))
                .map(|old| old.previous.clone())
        });
        let previous_value = match inherited {
            Some(previous_value) => previous_value,
            None => match registry.get(&value.key, &value.name)? {
                Some(current) if current == value.value => None,
                other => other,
            },
        };
        owned_values.push(owned(value, previous_value));
    }

    let record = InstallRecord {
        schema_version: RECORD_SCHEMA,
        app_version: payload.version().to_owned(),
        architecture: payload.inventory.architecture,
        trust: payload.trust,
        signed: payload.inventory.signed,
        inventory_sha256: payload.inventory_sha256.clone(),
        consent,
        files: payload
            .installable_files()
            .map(|file| InstalledFile {
                path: file.path.clone(),
                sha256: file.sha256.clone(),
                bytes: file.bytes,
            })
            .collect(),
        registry: owned_values,
    };

    // Stage and verify every file next to the root, then write the record into the stage.
    let staging = sibling(root, "staging")?;
    remove_tree_if_exists(&staging)?;
    fs::create_dir_all(&staging).map_err(|e| io_error("create staging", &e))?;
    let staged = (|| {
        for file in payload.installable_files() {
            let relative = safe_relative_path(&file.path)
                .map_err(|e| InstallError::CopyFailed(e.to_string()))?;
            copy_verified(&payload.dir.join(&relative), &staging.join(&relative), file)?;
        }
        record.write_to(&staging)
    })();
    if let Err(error) = staged {
        let _ = fs::remove_dir_all(&staging);
        return Err(error);
    }

    // Swap the staged tree in.
    let mut stopped = Vec::new();
    let retired = sibling(root, "previous")?;
    if previous.is_some() {
        stopped =
            match stop_owned_processes(processes, root, options.self_pid, options.stop_timeout) {
                Ok(stopped) => stopped,
                Err(error) => {
                    let _ = fs::remove_dir_all(&staging);
                    return Err(error);
                }
            };
        remove_tree_if_exists(&retired)?;
        if let Err(error) = fs::rename(root, &retired) {
            let _ = fs::remove_dir_all(&staging);
            return Err(io_error("retire previous install", &error));
        }
    } else if root.exists() {
        // An empty folder the user picked.
        fs::remove_dir(root).map_err(|e| io_error("replace empty install folder", &e))?;
    }
    if let Some(parent) = root.parent() {
        fs::create_dir_all(parent).map_err(|e| io_error("create install parent", &e))?;
    }
    if let Err(error) = fs::rename(&staging, root) {
        if previous.is_some() {
            let _ = fs::rename(&retired, root);
        }
        let _ = fs::remove_dir_all(&staging);
        return Err(io_error("commit install", &error));
    }

    // Registry: remove values an earlier install owned that this one no longer wants (consent
    // withdrawn), then write the desired ones; roll back on any failure.
    let restore_files = |error: InstallError| {
        let _ = fs::remove_dir_all(root);
        if previous.is_some() {
            let _ = fs::rename(&retired, root);
        }
        error
    };
    let mut journal: Vec<(String, String, Option<RegistryValue>)> = Vec::new();
    let mut apply = || -> Result<(), InstallError> {
        if let Some(old) = &previous {
            for stale in old.registry.iter().filter(|old| {
                !record
                    .registry
                    .iter()
                    .any(|new| same_slot(new, &old.key, &old.name))
            }) {
                let current = registry.get(&stale.key, &stale.name)?;
                if current.as_ref() == Some(&stale.value) {
                    journal.push((stale.key.clone(), stale.name.clone(), current));
                    restore_or_delete(registry, stale)?;
                }
            }
        }
        for value in &record.registry {
            let current = registry.get(&value.key, &value.name)?;
            journal.push((value.key.clone(), value.name.clone(), current));
            registry.set(&value.key, &value.name, &value.value)?;
            if registry.get(&value.key, &value.name)?.as_ref() != Some(&value.value) {
                return Err(InstallError::Registry(RegistryError::Platform(
                    "value did not read back as written".into(),
                )));
            }
        }
        Ok(())
    };
    if let Err(error) = apply() {
        for (key, name, before) in journal.into_iter().rev() {
            let _ = match before {
                Some(value) => registry.set(&key, &name, &value),
                None => registry.delete_value(&key, &name).map(|_| ()),
            };
        }
        return Err(restore_files(error));
    }
    if previous.is_some() {
        let _ = fs::remove_dir_all(&retired);
    }
    let associations_changed = record
        .registry
        .iter()
        .any(|value| value.surface == Surface::Association)
        || previous.as_ref().is_some_and(|old| {
            old.registry
                .iter()
                .any(|value| value.surface == Surface::Association)
        });
    Ok(InstallReport {
        root: root.to_path_buf(),
        upgraded: previous.is_some(),
        stopped,
        files: record.files.len(),
        registry_values: record.registry.len(),
        associations_changed,
        consent,
        trust: payload.trust,
    })
}

fn restore_or_delete(
    registry: &mut dyn RegistryPort,
    value: &OwnedValue,
) -> Result<(), InstallError> {
    match &value.previous {
        Some(previous) if !matches!(previous, RegistryValue::Unsupported) => {
            registry.set(&value.key, &value.name, previous)?;
        }
        _ => {
            registry.delete_value(&value.key, &value.name)?;
        }
    }
    Ok(())
}

/// Uninstall request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UninstallRequest {
    /// Install root.
    pub root: PathBuf,
    /// Separate data-retention choices; every removal defaults to keep.
    pub choices: UninstallChoices,
    /// The user's storage roots, when known.
    pub storage: Option<StorageRoots>,
    /// Originals referenced by the library; directories containing them are never deleted.
    pub referenced_originals: Vec<PathBuf>,
    /// The running uninstaller, when it lives inside the root.
    pub self_exe: Option<PathBuf>,
    /// Where a running uninstaller inside the root is moved so the root can be removed.
    pub retire_dir: Option<PathBuf>,
    /// This process, never stopped.
    pub self_pid: Option<u32>,
    /// Wait for owned processes to close before terminating them.
    pub stop_timeout: Duration,
}

/// What happened to one owned registry value.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ValueOutcome {
    /// Still ours: deleted.
    Removed,
    /// Still ours: the value it replaced was put back.
    Restored,
    /// Already absent.
    Absent,
    /// Another application changed it: left alone.
    LeftForeign,
}

/// One registry outcome.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct ValueReport {
    /// Surface.
    pub surface: Surface,
    /// Key path.
    pub key: String,
    /// Value name.
    pub name: String,
    /// Outcome.
    pub outcome: ValueOutcome,
}

/// Result of an uninstall.
#[derive(Clone, Debug, Default, Eq, PartialEq, serde::Serialize)]
pub struct UninstallReport {
    /// Whether the record was missing or damaged and a conservative one was used.
    pub record_reconstructed: bool,
    /// Processes stopped.
    pub stopped: Vec<StoppedProcess>,
    /// Registry outcomes.
    pub registry: Vec<ValueReport>,
    /// Data directories removed on the user's explicit choice.
    pub data_removed: Vec<PathBuf>,
    /// Data directories kept because a referenced original lies inside.
    pub data_protected: Vec<PathBuf>,
    /// Installed files removed.
    pub files_removed: usize,
    /// Files in the root that were not installed by AsciiWall and were kept.
    pub foreign_files_kept: Vec<PathBuf>,
    /// The running uninstaller's new location, if it was moved out of the root.
    pub retired_self: Option<PathBuf>,
    /// Whether the install root itself was removed.
    pub root_removed: bool,
    /// Whether the association changed (the shell should be notified).
    pub associations_changed: bool,
    /// Whether the user's static wallpaper was modified (always `false`: the uninstaller never
    /// sets a wallpaper; the desktop app's own close path handles its surfaces).
    pub wallpaper_modified: bool,
}

/// Uninstalls the per-user install at `request.root`.
///
/// # Errors
///
/// Returns [`InstallError`]. When an owned process cannot be stopped nothing is removed.
pub fn uninstall(
    request: &UninstallRequest,
    registry: &mut dyn RegistryPort,
    processes: &mut dyn ProcessPort,
) -> Result<UninstallReport, InstallError> {
    let root = &request.root;
    if !root.is_absolute() {
        return Err(InstallError::InvalidRoot(
            "install folder must be absolute".into(),
        ));
    }
    let mut report = UninstallReport::default();
    let record = match InstallRecord::load(root) {
        Ok(record) => record,
        Err(_) => {
            report.record_reconstructed = true;
            InstallRecord::reconstructed(root)
        }
    };

    // 1. Stop owned workers and surfaces (active app). A crashed app simply has none left.
    report.stopped = stop_owned_processes(processes, root, request.self_pid, request.stop_timeout)?;

    // 2. Owned registry values, exact matches only.
    for value in &record.registry {
        let current = registry.get(&value.key, &value.name)?;
        let outcome = match current {
            None => ValueOutcome::Absent,
            Some(current) if current == value.value => {
                restore_or_delete(registry, value)?;
                if value
                    .previous
                    .as_ref()
                    .is_some_and(|p| !matches!(p, RegistryValue::Unsupported))
                {
                    ValueOutcome::Restored
                } else {
                    ValueOutcome::Removed
                }
            }
            Some(_) => ValueOutcome::LeftForeign,
        };
        if value.surface == Surface::Association
            && matches!(outcome, ValueOutcome::Removed | ValueOutcome::Restored)
        {
            report.associations_changed = true;
        }
        report.registry.push(ValueReport {
            surface: value.surface,
            key: value.key.clone(),
            name: value.name.clone(),
            outcome,
        });
    }
    for key in association_keys().iter().chain(&uninstall_entry_keys()) {
        registry.delete_key_if_empty(key)?;
    }

    // 3. Startup state is part of the startup entry, so it always goes; data only by choice.
    if let Some(storage) = &request.storage {
        match fs::remove_file(storage.data.join(STARTUP_GUARD_FILE)) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(io_error("remove startup state", &error)),
        }
        let plan = UninstallPlan::build(storage, request.choices, &request.referenced_originals);
        // Delete deepest first so a nested class is counted before its parent goes.
        let mut removals: Vec<&Removal> = plan.removals.iter().collect();
        removals.sort_by_key(|removal| std::cmp::Reverse(removal.path.components().count()));
        for removal in removals {
            if removal.path.exists() {
                fs::remove_dir_all(&removal.path)
                    .map_err(|e| io_error("remove data folder", &e))?;
                report.data_removed.push(removal.path.clone());
            }
        }
        report.data_protected = plan.protected.into_iter().map(|p| p.path).collect();
    }

    // 4. Installed files, record last.
    for file in &record.files {
        let Ok(relative) = safe_relative_path(&file.path) else {
            continue;
        };
        let path = root.join(relative);
        if request
            .self_exe
            .as_ref()
            .is_some_and(|exe| same_file_path(exe, &path))
        {
            if let Some(dir) = &request.retire_dir {
                let target = dir.join(format!(
                    "asciiwall-setup-retired-{}.exe",
                    request.self_pid.unwrap_or(0)
                ));
                let _ = fs::remove_file(&target);
                if fs::rename(&path, &target).is_ok() {
                    report.retired_self = Some(target);
                    report.files_removed += 1;
                }
            }
            continue;
        }
        match fs::remove_file(&path) {
            Ok(()) => report.files_removed += 1,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(io_error("remove installed file", &error)),
        }
    }
    for leftover in [RECORD_FILE.to_owned(), format!("{RECORD_FILE}.tmp")] {
        let _ = fs::remove_file(root.join(leftover));
    }
    report.foreign_files_kept = prune_empty_dirs(root);
    report.root_removed = !root.exists();
    Ok(report)
}

fn same_file_path(a: &Path, b: &Path) -> bool {
    is_inside(a, b) && is_inside(b, a)
}

/// Removes empty directories under and including `root`, returning files that remain.
fn prune_empty_dirs(root: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, kept: &mut Vec<PathBuf>, depth: usize) {
        if depth > 32 {
            return;
        }
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                match entry.file_type() {
                    Ok(kind) if kind.is_dir() => walk(&path, kept, depth + 1),
                    _ => kept.push(path),
                }
            }
        }
        let _ = fs::remove_dir(dir);
    }
    let mut kept = Vec::new();
    if root.is_dir() {
        walk(root, &mut kept, 0);
    }
    kept.sort();
    kept
}
