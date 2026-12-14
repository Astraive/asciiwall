//! Manual signed binary update, rollback and data-safe removal policy (REL-007).
//!
//! Scope: explicit, user-initiated replacement of an installed executable from a downloaded
//! candidate. There is no automatic self-update and no network access here. The candidate is
//! only swapped into the install after its SHA-256 matches the expected digest *and* the
//! caller reports a verified detached signature (cryptographic verification belongs to the
//! signing pipeline, REL-004/REL-005, and is not re-implemented here).
//!
//! Replacement is journaled and uses only atomic renames of fully written, hash-checked
//! files, so a crash, cancellation or full disk leaves either the old or the new executable
//! intact. The prior executable is kept as `<exe>.prev`. Config and package compatibility is
//! decided by [`config_access`]: newer-than-supported data is opened read-only and is never
//! rewritten. Package libraries are immutable and are never touched by this module.
//!
//! Removal is planned by [`plan_uninstall`]: owned startup/association entries and owned
//! surfaces only, wallpaper restoration only when the wallpaper is still ours, data classes
//! (settings, cache, library) are prompted separately, original user media is never deleted.

use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

pub const MAX_EXECUTABLE_BYTES: u64 = 2 * 1024 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateError {
    /// Digest is not 64 lowercase hex characters.
    InvalidDigest(String),
    SignatureNotVerified(SignatureState),
    DigestMismatch {
        expected: String,
        actual: String,
    },
    TooLarge(u64),
    /// Installed executable is missing, so there is nothing valid to preserve or replace.
    NoInstalledExecutable,
    NoPreviousExecutable,
    /// The saved prior executable no longer matches its recorded digest.
    PreviousCorrupt,
    Io(String),
    /// Injected fault (disk full while writing).
    DiskFull,
    /// Injected fault (power loss / cancel at a step); on-disk state is left as-is.
    Interrupted(Step),
    /// A journal from an interrupted update exists; call [`recover_interrupted`] first.
    RecoveryRequired,
    /// Install state matches neither the old nor the new executable and cannot be repaired.
    Unrecoverable(String),
}

impl fmt::Display for UpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDigest(d) => write!(f, "invalid SHA-256 {d:?}"),
            Self::SignatureNotVerified(s) => {
                write!(f, "refusing update: signature state is {s:?}, not verified")
            }
            Self::DigestMismatch { expected, actual } => {
                write!(
                    f,
                    "integrity failure: expected sha256 {expected}, got {actual}"
                )
            }
            Self::TooLarge(n) => write!(f, "executable of {n} bytes exceeds the size bound"),
            Self::NoInstalledExecutable => write!(f, "no installed executable to update"),
            Self::NoPreviousExecutable => write!(f, "no recoverable previous executable"),
            Self::PreviousCorrupt => write!(f, "previous executable failed its integrity check"),
            Self::Io(m) => write!(f, "i/o error: {m}"),
            Self::DiskFull => write!(f, "disk full while writing update"),
            Self::Interrupted(s) => write!(f, "update interrupted at {s:?}"),
            Self::RecoveryRequired => {
                write!(
                    f,
                    "interrupted update detected; run recovery before updating"
                )
            }
            Self::Unrecoverable(m) => write!(f, "install state unrecoverable automatically: {m}"),
        }
    }
}

impl std::error::Error for UpdateError {}

fn io(e: std::io::Error) -> UpdateError {
    UpdateError::Io(e.to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignatureState {
    Verified,
    Missing,
    Invalid,
}

/// Points at which the replacement can be interrupted by [`Fault`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    WriteStaged,
    AfterBackup,
    BeforeSwap,
    AfterSwap,
}

/// Test-only fault injection: simulates a full disk or an abrupt stop at a step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    DiskFullWritingStaged,
    CrashAt(Step),
}

pub fn sha256_file(path: &Path) -> Result<String, UpdateError> {
    let mut file = fs::File::open(path).map_err(io)?;
    let len = file.metadata().map_err(io)?.len();
    if len > MAX_EXECUTABLE_BYTES {
        return Err(UpdateError::TooLarge(len));
    }
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).map_err(io)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

fn valid_digest(d: &str) -> bool {
    d.len() == 64
        && d.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn sibling(exe: &Path, suffix: &str) -> PathBuf {
    let mut name = exe
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(suffix);
    exe.with_file_name(name)
}

/// Paths used next to the installed executable.
pub struct Layout {
    pub exe: PathBuf,
    pub staged: PathBuf,
    pub previous: PathBuf,
    pub previous_tmp: PathBuf,
    pub journal: PathBuf,
}

impl Layout {
    pub fn new(exe: &Path) -> Self {
        Self {
            exe: exe.to_path_buf(),
            staged: sibling(exe, ".new"),
            previous: sibling(exe, ".prev"),
            previous_tmp: sibling(exe, ".prev.tmp"),
            journal: sibling(exe, ".update-journal"),
        }
    }
}

/// Copy `src` to `dst` flushed to disk; honours the disk-full fault.
fn copy_durable(src: &Path, dst: &Path, fault: Option<Fault>) -> Result<(), UpdateError> {
    let mut input = fs::File::open(src).map_err(io)?;
    let mut out = fs::File::create(dst).map_err(io)?;
    let mut buf = [0u8; 64 * 1024];
    let mut first = true;
    loop {
        let n = input.read(&mut buf).map_err(io)?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n]).map_err(io)?;
        if first && fault == Some(Fault::DiskFullWritingStaged) {
            // A real full disk leaves a truncated partial file behind.
            out.flush().map_err(io)?;
            return Err(UpdateError::DiskFull);
        }
        first = false;
    }
    out.sync_all().map_err(io)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateReceipt {
    pub old_sha256: String,
    pub new_sha256: String,
    pub previous_path: PathBuf,
}

fn write_journal(layout: &Layout, old: &str, new: &str) -> Result<(), UpdateError> {
    let mut f = fs::File::create(&layout.journal).map_err(io)?;
    write!(f, "old={old}\nnew={new}\n").map_err(io)?;
    f.sync_all().map_err(io)
}

fn read_journal(layout: &Layout) -> Result<Option<(String, String)>, UpdateError> {
    let text = match fs::read_to_string(&layout.journal) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io(e)),
    };
    let mut old = None;
    let mut new = None;
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("old=") {
            old = Some(v.to_string());
        } else if let Some(v) = line.strip_prefix("new=") {
            new = Some(v.to_string());
        }
    }
    match (old, new) {
        (Some(o), Some(n)) if valid_digest(&o) && valid_digest(&n) => Ok(Some((o, n))),
        _ => Err(UpdateError::Unrecoverable("journal is malformed".into())),
    }
}

fn remove_if_exists(path: &Path) -> Result<(), UpdateError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io(e)),
    }
}

/// Replace the installed `exe` with `candidate` after verifying integrity. The prior
/// executable is preserved as `<exe>.prev`. On any error before the final rename the
/// installed executable is byte-identical to what it was.
pub fn apply_update(
    exe: &Path,
    candidate: &Path,
    expected_sha256: &str,
    signature: SignatureState,
    fault: Option<Fault>,
) -> Result<UpdateReceipt, UpdateError> {
    if !valid_digest(expected_sha256) {
        return Err(UpdateError::InvalidDigest(expected_sha256.into()));
    }
    if signature != SignatureState::Verified {
        return Err(UpdateError::SignatureNotVerified(signature));
    }
    let layout = Layout::new(exe);
    if layout.journal.exists() {
        return Err(UpdateError::RecoveryRequired);
    }
    if !exe.is_file() {
        return Err(UpdateError::NoInstalledExecutable);
    }
    // Integrity first: nothing is written until the candidate matches.
    let actual = sha256_file(candidate)?;
    if actual != expected_sha256 {
        return Err(UpdateError::DigestMismatch {
            expected: expected_sha256.into(),
            actual,
        });
    }
    let old_sha = sha256_file(exe)?;

    // Stage and re-verify the staged copy (guards against torn/partial writes).
    if let Err(e) = copy_durable(candidate, &layout.staged, fault) {
        let _ = fs::remove_file(&layout.staged);
        return Err(e);
    }
    if fault == Some(Fault::CrashAt(Step::WriteStaged)) {
        return Err(UpdateError::Interrupted(Step::WriteStaged));
    }
    if sha256_file(&layout.staged)? != expected_sha256 {
        let _ = fs::remove_file(&layout.staged);
        return Err(UpdateError::DigestMismatch {
            expected: expected_sha256.into(),
            actual: "staged copy differs".into(),
        });
    }

    // Preserve the prior executable atomically (temp file then rename).
    copy_durable(exe, &layout.previous_tmp, None)?;
    fs::rename(&layout.previous_tmp, &layout.previous).map_err(io)?;
    write_journal(&layout, &old_sha, expected_sha256)?;
    if fault == Some(Fault::CrashAt(Step::AfterBackup)) {
        return Err(UpdateError::Interrupted(Step::AfterBackup));
    }
    if fault == Some(Fault::CrashAt(Step::BeforeSwap)) {
        return Err(UpdateError::Interrupted(Step::BeforeSwap));
    }
    fs::rename(&layout.staged, exe).map_err(io)?;
    if fault == Some(Fault::CrashAt(Step::AfterSwap)) {
        return Err(UpdateError::Interrupted(Step::AfterSwap));
    }
    remove_if_exists(&layout.journal)?;
    Ok(UpdateReceipt {
        old_sha256: old_sha,
        new_sha256: expected_sha256.into(),
        previous_path: layout.previous,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recovery {
    NothingToRecover,
    /// Swap had completed; journal cleared, new executable kept.
    CompletedForward,
    /// Swap had not happened; staged leftovers removed, old executable untouched.
    RolledBack,
    /// Installed executable was damaged; restored from the verified `.prev`.
    RestoredFromPrevious,
}

/// Resolve an interrupted update left by a crash. Never leaves an install that is neither a
/// complete old nor a complete new executable.
pub fn recover_interrupted(exe: &Path) -> Result<Recovery, UpdateError> {
    let layout = Layout::new(exe);
    let Some((old, new)) = read_journal(&layout)? else {
        // No journal: stray temp files from a crash before the journal are just removed.
        let had = layout.staged.exists() || layout.previous_tmp.exists();
        remove_if_exists(&layout.staged)?;
        remove_if_exists(&layout.previous_tmp)?;
        return Ok(if had {
            Recovery::RolledBack
        } else {
            Recovery::NothingToRecover
        });
    };
    let current = if exe.is_file() {
        Some(sha256_file(exe)?)
    } else {
        None
    };
    let outcome = match current.as_deref() {
        Some(c) if c == new => {
            remove_if_exists(&layout.staged)?;
            Recovery::CompletedForward
        }
        Some(c) if c == old => {
            remove_if_exists(&layout.staged)?;
            Recovery::RolledBack
        }
        _ => {
            if layout.previous.is_file() && sha256_file(&layout.previous)? == old {
                copy_durable(&layout.previous, &layout.staged, None)?;
                fs::rename(&layout.staged, exe).map_err(io)?;
                Recovery::RestoredFromPrevious
            } else {
                return Err(UpdateError::Unrecoverable(
                    "installed executable matches neither old nor new and .prev is unusable".into(),
                ));
            }
        }
    };
    remove_if_exists(&layout.journal)?;
    Ok(outcome)
}

/// Swap the installed executable back to the preserved `<exe>.prev`, verifying it against the
/// expected digest first. The current executable becomes `<exe>.prev` so the operation is
/// reversible. Config and library data are not touched.
pub fn rollback_binary(exe: &Path, previous_sha256: &str) -> Result<(), UpdateError> {
    let layout = Layout::new(exe);
    if layout.journal.exists() {
        return Err(UpdateError::RecoveryRequired);
    }
    if !layout.previous.is_file() {
        return Err(UpdateError::NoPreviousExecutable);
    }
    if !valid_digest(previous_sha256) {
        return Err(UpdateError::InvalidDigest(previous_sha256.into()));
    }
    if sha256_file(&layout.previous)? != previous_sha256 {
        return Err(UpdateError::PreviousCorrupt);
    }
    copy_durable(&layout.previous, &layout.staged, None)?;
    if sha256_file(&layout.staged)? != previous_sha256 {
        let _ = fs::remove_file(&layout.staged);
        return Err(UpdateError::PreviousCorrupt);
    }
    if exe.is_file() {
        copy_durable(exe, &layout.previous_tmp, None)?;
    }
    fs::rename(&layout.staged, exe).map_err(io)?;
    if layout.previous_tmp.is_file() {
        fs::rename(&layout.previous_tmp, &layout.previous).map_err(io)?;
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Access {
    ReadWrite,
    /// Data is newer than this binary understands: load for read, never rewrite or migrate.
    ReadOnly {
        reason: String,
    },
    Reject(String),
}

/// Decide how a binary supporting formats up to `binary_max` may use data at `data_version`.
/// Used for config and package manifests alike; packages are additionally never modified by an
/// executable update.
pub fn config_access(binary_max: u32, data_version: u32) -> Access {
    if binary_max == 0 || data_version == 0 {
        return Access::Reject("format version 0 is not valid".into());
    }
    if data_version <= binary_max {
        Access::ReadWrite
    } else {
        Access::ReadOnly {
            reason: format!(
                "data format {data_version} is newer than supported {binary_max}; not rewritten"
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DowngradePlan {
    /// The binary may always be restored from the verified previous executable.
    pub restore_binary: bool,
    pub config: Access,
    pub packages: Access,
    /// A downgrade never rewrites config or packages.
    pub rewrites_data: bool,
}

pub fn plan_downgrade(
    prev_max_config: u32,
    config_version: u32,
    prev_max_package: u32,
    package_version: u32,
) -> DowngradePlan {
    DowngradePlan {
        restore_binary: true,
        config: config_access(prev_max_config, config_version),
        packages: config_access(prev_max_package, package_version),
        rewrites_data: false,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupEntry {
    pub name: String,
    /// Command or handler target the entry points at.
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallRecord {
    /// Entries this install created (name and the value it wrote).
    pub owned_entries: Vec<StartupEntry>,
    /// Wallpaper identity the app last applied.
    pub applied_wallpaper: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostState {
    pub entries: Vec<StartupEntry>,
    pub current_wallpaper: Option<String>,
    /// Owned worker/surface process ids still alive; stale ones from a crash are absent.
    pub live_owned_processes: Vec<u32>,
    pub app_crashed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DataClass {
    Settings,
    Cache,
    Library,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UninstallPlan {
    pub stop_processes: Vec<u32>,
    pub remove_entries: Vec<String>,
    /// Entries now pointing elsewhere (another app took them over): left alone.
    pub leave_entries: Vec<String>,
    pub restore_wallpaper: bool,
    /// Each class is prompted separately; nothing here is deleted without a yes.
    pub prompts: Vec<DataClass>,
    pub delete_originals: bool,
}

pub fn plan_uninstall(record: &InstallRecord, host: &HostState) -> UninstallPlan {
    let mut remove = Vec::new();
    let mut leave = Vec::new();
    for owned in &record.owned_entries {
        match host.entries.iter().find(|e| e.name == owned.name) {
            Some(found) if found.value == owned.value => remove.push(owned.name.clone()),
            Some(_) => leave.push(owned.name.clone()),
            None => {}
        }
    }
    // Restoration respects ownership: only when the wallpaper is still what we applied.
    let restore = matches!(
        (&record.applied_wallpaper, &host.current_wallpaper),
        (Some(applied), Some(current)) if applied == current
    );
    UninstallPlan {
        stop_processes: host.live_owned_processes.clone(),
        remove_entries: remove,
        leave_entries: leave,
        restore_wallpaper: restore,
        prompts: vec![DataClass::Settings, DataClass::Cache, DataClass::Library],
        delete_originals: false,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeleteError {
    /// Target is, or contains, a referenced original user medium.
    ProtectedOriginal(PathBuf),
    /// Target is not inside the app-owned data root.
    OutsideOwnedRoot(PathBuf),
    Io(String),
}

impl fmt::Display for DeleteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ProtectedOriginal(p) => write!(f, "refusing to delete original media {p:?}"),
            Self::OutsideOwnedRoot(p) => write!(f, "{p:?} is outside the app data root"),
            Self::Io(m) => write!(f, "i/o error: {m}"),
        }
    }
}

impl std::error::Error for DeleteError {}

/// Delete one app-owned data directory the user agreed to remove. Refuses anything outside
/// `owned_root` and any directory that contains or equals a referenced original medium.
pub fn delete_owned_data(
    target: &Path,
    owned_root: &Path,
    referenced_originals: &BTreeSet<PathBuf>,
) -> Result<(), DeleteError> {
    if !target.starts_with(owned_root) {
        return Err(DeleteError::OutsideOwnedRoot(target.to_path_buf()));
    }
    if let Some(p) = referenced_originals
        .iter()
        .find(|o| o.starts_with(target) || target.starts_with(o))
    {
        return Err(DeleteError::ProtectedOriginal(p.clone()));
    }
    match fs::remove_dir_all(target) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(DeleteError::Io(e.to_string())),
    }
}
