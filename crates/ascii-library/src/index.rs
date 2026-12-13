//! Local immutable library index (LIBAPP-001).
//!
//! [`Library`] keeps rebuildable search metadata over package trees that
//! `ascii-package` already committed. It is never authority over package bytes:
//! nothing here writes, renames or deletes anything under `packages/`, and the
//! whole index can be regenerated from the committed trees ([`Library::rebuild`]).
//!
//! # Storage
//!
//! One versioned JSON file, `<library>/.index/library-index.json`, written
//! atomically (temporary file, `sync_all`, rename over the old file) while holding
//! `<library>/.index/index.lock`. Every mutation re-reads the file under the lock,
//! so concurrent writers in several processes serialize and never lose each
//! other's entries. A stray temporary file left by a crash is ignored. A missing
//! file or a corrupt one (the latter is first set aside as `*.corrupt`) is
//! rebuilt from the committed trees on [`Library::open`]; a file written by a
//! newer schema is refused and left untouched.
//!
//! # Identity
//!
//! One entry per immutable `(id, version)`. Replaying an identical receipt returns
//! the stored entry without re-hashing. The same ID and version with another
//! archive hash is [`ErrorCode::IdentityConflict`]: the existing entry is neither
//! overwritten nor hidden. Receipts are accepted only when the installed tree is
//! committed under `packages/<sha256>` and verifies byte-for-byte; a receipt for a
//! staging path or a tree that was never committed is refused.
//!
//! # Separate states
//!
//! Stored validity ([`Validity`]), activation compatibility
//! (`CompatibilitySummary`) and trust (`ImportTrust`) are independent fields. An
//! unsupported package stays listed and inspectable; a safety-valid package with
//! no verified publisher is labelled `unverified`. A package ID or asset hash is
//! never an author trust assertion.
//!
//! No network, clock, account or catalog host is involved: callers supply the
//! coarse last-use day themselves, and the index is never sent anywhere.

use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read, Write as _},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

use ascii_package::{
    CompatibilitySummary, ImportReceipt, ImportTrust, LibraryRoot, verify_installed,
};
use serde::{Deserialize, Serialize};

use crate::{
    error::{Error, ErrorCode},
    variants::{ActivationGuard, Changes, OVERLAY_FILE, Overlay, load_overlay},
};

/// Current index schema version (independent of the package format versions).
pub const INDEX_SCHEMA_VERSION: u32 = 1;
/// Folder inside the library root that holds the index and its lock.
pub const INDEX_DIR: &str = ".index";
/// Index file name inside [`INDEX_DIR`].
pub const INDEX_FILE: &str = "library-index.json";
/// Byte limit of the index file (inclusive).
pub const MAX_INDEX_BYTES: usize = 16 * 1024 * 1024;
/// Most entries one index holds.
pub const MAX_INDEX_ENTRIES: usize = 20_000;
/// Most tags per entry.
pub const MAX_TAGS: usize = 32;
/// Longest tag in bytes.
pub const MAX_TAG_BYTES: usize = 64;

const LOCK_FILE: &str = "index.lock";
const CORRUPT_FILE: &str = "library-index.json.corrupt";
const TEMP_PREFIX: &str = "library-index.json.tmp-";
const PACKAGES_DIR: &str = "packages";
const RECEIPT_VERSION: u32 = 1;
const LOCK_STALE: Duration = Duration::from_secs(60);
const LOCK_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_QUERY_TEXT_BYTES: usize = 256;
const MAX_ORIGINAL_PATH_BYTES: usize = 1024;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Whether the package passed safety validation. Only committed receipts are
/// indexed, so the stored value is always [`Validity::SafetyValid`]; it is a
/// separate field so UI and CLI never fold validity into compatibility or trust.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Validity {
    SafetyValid,
}

/// Who owns the package bytes behind an entry.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Ownership {
    /// The immutable tree under `packages/` is the only copy and the app owns it.
    ManagedCopy,
    /// The user's original file is the source; removing the entry never touches it.
    ReferencedOriginal,
}

/// One indexed immutable package. Search metadata only.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LibraryEntry {
    pub id: String,
    pub version: String,
    pub archive_sha256: String,
    pub name: String,
    pub license: String,
    /// Library-relative managed install location (`packages/<sha256>`).
    pub location: String,
    pub ownership: Ownership,
    /// Referenced-original path chosen by the user; `None` for managed copies.
    pub original_path: Option<String>,
    /// The managed tree or the referenced original is gone. Never silently refetched.
    pub source_missing: bool,
    pub source_kind: String,
    pub source_origin: String,
    pub tags: Vec<String>,
    pub validity: Validity,
    pub compatibility: CompatibilitySummary,
    pub trust: ImportTrust,
    pub provenance_claimed: bool,
    pub claimed_authors: Vec<String>,
    /// Coarse last-use day (days since the Unix epoch) supplied by the caller.
    pub last_used_day: Option<u32>,
}

impl LibraryEntry {
    /// Exact pin consumers store: `(id, version, archive_sha256)`.
    #[must_use]
    pub fn pin(&self) -> (&str, &str, &str) {
        (&self.id, &self.version, &self.archive_sha256)
    }
}

/// Result ordering of [`Library::search`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SortKey {
    #[default]
    Name,
    Id,
    SourceKind,
    /// Most recently used first when descending; never-used entries sort last.
    LastUsed,
}

/// Local search, filter and sort request. Every field narrows the result.
#[derive(Clone, Debug, Default)]
pub struct LibraryQuery {
    /// Case-insensitive substring of name, ID or a tag.
    pub text: Option<String>,
    /// All listed tags must be present.
    pub tags: Vec<String>,
    pub source_kind: Option<String>,
    /// Exact activation compatibility state, e.g. `supported`.
    pub activation: Option<String>,
    pub ownership: Option<Ownership>,
    pub hide_missing: bool,
    pub sort: SortKey,
    pub descending: bool,
}

/// Stages of an index write, for failure injection in tests.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IndexPhase {
    /// The new index is serialized; nothing is on disk yet.
    Serialized,
    /// The temporary file is complete and synced; the old index is still current.
    TempWritten,
}

/// What an injected hook asks the writer to do.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IndexFault {
    Continue,
    /// Fail this write as if the process was cancelled or storage failed.
    Fail,
}

/// Failure-injection hook (test and diagnostics only).
pub type IndexHook = Arc<dyn Fn(IndexPhase) -> IndexFault + Send + Sync>;

/// Outcome of rebuilding the index from committed trees.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RebuildReport {
    pub indexed: usize,
    /// Trees whose bytes no longer match their receipt; left untouched and not indexed.
    pub damaged: usize,
    /// Trees whose ID and version collide with an already indexed other hash.
    pub conflicting: usize,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct IndexFileData {
    schema_version: u32,
    entries: Vec<LibraryEntry>,
}

pub(crate) type Entries = BTreeMap<(String, String), LibraryEntry>;

enum Loaded {
    Missing,
    Found(Entries),
    Corrupt,
}

/// A local library: committed packages plus a rebuildable metadata index.
pub struct Library {
    pub(crate) root: LibraryRoot,
    pub(crate) entries: Entries,
    pub(crate) guard: Option<ActivationGuard>,
    hook: Option<IndexHook>,
    rebuilt_on_open: bool,
    lock_timeout: Duration,
}

impl std::fmt::Debug for Library {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Library")
            .field("entries", &self.entries.len())
            .field("rebuilt_on_open", &self.rebuilt_on_open)
            .finish_non_exhaustive()
    }
}

pub(crate) fn err(code: ErrorCode, location: &str, message: &'static str) -> Error {
    Error::new(code, location, message)
}

pub(crate) fn io_err(location: &str) -> Error {
    err(ErrorCode::IndexIo, location, "index input/output failure")
}

pub(crate) fn is_digest(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn valid_tag(tag: &str) -> bool {
    !tag.is_empty()
        && tag.len() <= MAX_TAG_BYTES
        && tag
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

fn normalize_tags(tags: &[String]) -> Result<Vec<String>, Error> {
    if tags.len() > MAX_TAGS {
        return Err(err(ErrorCode::TagInvalid, "$.tags", "too many tags"));
    }
    let mut out: Vec<String> = Vec::with_capacity(tags.len());
    for tag in tags {
        if !valid_tag(tag) {
            return Err(err(
                ErrorCode::TagInvalid,
                "$.tags",
                "tags are 1-64 bytes of a-z, 0-9, '-' or '_'",
            ));
        }
        out.push(tag.clone());
    }
    out.sort();
    out.dedup();
    Ok(out)
}

fn index_dir(root: &LibraryRoot) -> PathBuf {
    root.path().join(INDEX_DIR)
}

fn is_plain_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
}

/// Removes the lock file when dropped, also on early returns and panics.
struct IndexLock {
    path: PathBuf,
}

impl IndexLock {
    fn acquire(dir: &Path, timeout: Duration) -> Result<Self, Error> {
        let path = dir.join(LOCK_FILE);
        let start = Instant::now();
        loop {
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(_) => return Ok(Self { path }),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::AlreadyExists | io::ErrorKind::PermissionDenied
                    ) =>
                {
                    // PermissionDenied: Windows reports a lock file another writer is
                    // deleting (delete-pending) this way; retry like a held lock.
                    let stale = fs::metadata(&path)
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|t| SystemTime::now().duration_since(t).ok())
                        .is_some_and(|age| age > LOCK_STALE);
                    if stale {
                        let _ = fs::remove_file(&path);
                        continue;
                    }
                    if start.elapsed() >= timeout {
                        return Err(err(
                            ErrorCode::IndexLocked,
                            "lock",
                            "another writer holds the index lock",
                        ));
                    }
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => return Err(io_err("lock")),
            }
        }
    }
}

impl Drop for IndexLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn validate_entry(entry: &LibraryEntry) -> Result<(), Error> {
    let bad = |message: &'static str| err(ErrorCode::IndexCorrupt, "entry", message);
    if entry.id.is_empty() || entry.version.is_empty() || !is_digest(&entry.archive_sha256) {
        return Err(bad("entry identity is malformed"));
    }
    if entry.location != format!("{PACKAGES_DIR}/{}", entry.archive_sha256) {
        return Err(bad("entry location is not its committed tree"));
    }
    match (entry.ownership, &entry.original_path) {
        (Ownership::ManagedCopy, None) | (Ownership::ReferencedOriginal, Some(_)) => {}
        _ => return Err(bad("ownership and original path disagree")),
    }
    normalize_tags(&entry.tags).map_err(|_| bad("entry tags are invalid"))?;
    Ok(())
}

fn parse_index(bytes: &[u8]) -> Result<Loaded, Error> {
    if bytes.len() > MAX_INDEX_BYTES {
        return Ok(Loaded::Corrupt);
    }
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return Ok(Loaded::Corrupt);
    };
    // A newer schema is refused rather than treated as corrupt: it must not be rebuilt over.
    if let Some(version) = value.get("schema_version").and_then(|v| v.as_u64())
        && version > u64::from(INDEX_SCHEMA_VERSION)
    {
        return Err(err(
            ErrorCode::IndexVersion,
            "$.schema_version",
            "index was written by a newer schema",
        ));
    }
    let Ok(data) = serde_json::from_value::<IndexFileData>(value) else {
        return Ok(Loaded::Corrupt);
    };
    if data.schema_version != INDEX_SCHEMA_VERSION || data.entries.len() > MAX_INDEX_ENTRIES {
        return Ok(Loaded::Corrupt);
    }
    let mut map = Entries::new();
    for entry in data.entries {
        if validate_entry(&entry).is_err() {
            return Ok(Loaded::Corrupt);
        }
        let key = (entry.id.clone(), entry.version.clone());
        if map.insert(key, entry).is_some() {
            return Ok(Loaded::Corrupt);
        }
    }
    Ok(Loaded::Found(map))
}

fn load_index(dir: &Path) -> Result<Loaded, Error> {
    let path = dir.join(INDEX_FILE);
    let meta = match fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Loaded::Missing),
        Err(_) => return Err(io_err("index")),
    };
    if !meta.is_file() || meta.len() > MAX_INDEX_BYTES as u64 {
        return Ok(Loaded::Corrupt);
    }
    let mut bytes = Vec::new();
    fs::File::open(&path)
        .and_then(|f| f.take(MAX_INDEX_BYTES as u64 + 1).read_to_end(&mut bytes))
        .map_err(|_| io_err("index"))?;
    parse_index(&bytes)
}

fn entry_from_receipt(
    receipt: &ImportReceipt,
    ownership: Ownership,
    original_path: Option<String>,
    tags: Vec<String>,
) -> LibraryEntry {
    let meta = &receipt.metadata;
    LibraryEntry {
        id: meta.id.clone(),
        version: meta.version.clone(),
        archive_sha256: receipt.archive_sha256.clone(),
        name: meta.name.clone(),
        license: meta.license.clone(),
        location: receipt.location.clone(),
        ownership,
        original_path,
        source_missing: false,
        source_kind: meta.source_kind.clone(),
        source_origin: meta.source_origin.clone(),
        tags,
        validity: Validity::SafetyValid,
        compatibility: meta.compatibility.clone(),
        trust: meta.trust,
        provenance_claimed: meta.provenance_claimed,
        claimed_authors: meta.claimed_authors.clone(),
        last_used_day: None,
    }
}

/// Only the committed `packages/<sha256>` location is ever indexed.
fn check_receipt_shape(receipt: &ImportReceipt) -> Result<(), Error> {
    if receipt.location.starts_with(".staging") || receipt.location.contains("/.staging") {
        return Err(err(
            ErrorCode::StagedReceipt,
            "$.location",
            "receipt points into private staging, which is never installed",
        ));
    }
    if receipt.receipt_version != RECEIPT_VERSION
        || !is_digest(&receipt.archive_sha256)
        || receipt.metadata.id.is_empty()
        || receipt.metadata.version.is_empty()
    {
        return Err(err(
            ErrorCode::ReceiptInvalid,
            "$",
            "receipt version, digest or identity is invalid",
        ));
    }
    if receipt.location != format!("{PACKAGES_DIR}/{}", receipt.archive_sha256) {
        return Err(err(
            ErrorCode::ReceiptInvalid,
            "$.location",
            "receipt location is not its content-addressed tree",
        ));
    }
    Ok(())
}

/// Options for [`Library::install_receipt_with`].
#[derive(Clone, Debug)]
pub struct InstallOptions {
    pub tags: Vec<String>,
    pub ownership: Ownership,
    /// Required for (and only valid with) [`Ownership::ReferencedOriginal`].
    pub original_path: Option<String>,
}

impl Default for InstallOptions {
    fn default() -> Self {
        Self {
            tags: Vec::new(),
            ownership: Ownership::ManagedCopy,
            original_path: None,
        }
    }
}

impl Library {
    /// Opens the library at `root`, creating the index folder. A missing or
    /// corrupt index is rebuilt from the committed trees (see [`Self::rebuilt_on_open`]).
    ///
    /// # Errors
    ///
    /// Returns [`ErrorCode::IndexVersion`] for an index written by a newer schema,
    /// [`ErrorCode::IndexLocked`] if a writer holds the lock past the timeout and
    /// [`ErrorCode::IndexIo`] for storage failures.
    pub fn open(root: LibraryRoot) -> Result<Self, Error> {
        Self::open_with(root, None, LOCK_TIMEOUT)
    }

    /// Like [`Self::open`] with a failure-injection hook and lock timeout.
    ///
    /// # Errors
    ///
    /// Same as [`Self::open`].
    pub fn open_with(
        root: LibraryRoot,
        hook: Option<IndexHook>,
        lock_timeout: Duration,
    ) -> Result<Self, Error> {
        let dir = index_dir(&root);
        match fs::create_dir(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(_) => return Err(io_err("index dir")),
        }
        if !is_plain_dir(&dir) {
            return Err(err(
                ErrorCode::IndexIo,
                "index dir",
                "index folder is not a plain directory",
            ));
        }
        let mut library = Self {
            root,
            entries: Entries::new(),
            guard: None,
            hook,
            rebuilt_on_open: false,
            lock_timeout,
        };
        let _lock = IndexLock::acquire(&dir, lock_timeout)?;
        match load_index(&dir)? {
            Loaded::Found(entries) => library.entries = entries,
            Loaded::Missing => {
                let (entries, report) = library.scan_committed(&Entries::new());
                library.entries = entries;
                library.write_index(&library.entries)?;
                library.rebuilt_on_open = report.indexed + report.damaged + report.conflicting > 0;
            }
            Loaded::Corrupt => {
                let _ = fs::remove_file(dir.join(CORRUPT_FILE));
                fs::rename(dir.join(INDEX_FILE), dir.join(CORRUPT_FILE))
                    .map_err(|_| io_err("index"))?;
                let (entries, _) = library.scan_committed(&Entries::new());
                library.entries = entries;
                library.write_index(&library.entries)?;
                library.rebuilt_on_open = true;
            }
        }
        Ok(library)
    }

    /// `true` when [`Self::open`] had to regenerate the index from package bytes.
    #[must_use]
    pub fn rebuilt_on_open(&self) -> bool {
        self.rebuilt_on_open
    }

    /// The library root this index describes.
    #[must_use]
    pub fn root(&self) -> &LibraryRoot {
        &self.root
    }

    /// Number of indexed packages.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// `true` when nothing is indexed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// All entries ordered by ID then version.
    #[must_use]
    pub fn entries(&self) -> Vec<LibraryEntry> {
        self.entries.values().cloned().collect()
    }

    /// The entry for an exact `(id, version)`; never the "latest" version.
    #[must_use]
    pub fn get(&self, id: &str, version: &str) -> Option<&LibraryEntry> {
        self.entries.get(&(id.to_owned(), version.to_owned()))
    }

    /// Indexes a committed, validated import receipt as a managed copy.
    ///
    /// Idempotent: an identical replay returns the stored entry without touching
    /// the index or re-hashing package bytes. Import is not Apply; assignments are
    /// never changed here.
    ///
    /// # Errors
    ///
    /// [`ErrorCode::StagedReceipt`] / [`ErrorCode::ReceiptInvalid`] for a receipt that is
    /// not a committed one, [`ErrorCode::ReceiptNotCommitted`] when the tree is absent
    /// or differs from the receipt, [`ErrorCode::IdentityConflict`] for the same ID and
    /// version with another hash, plus the persistence errors of [`Self::open`].
    pub fn install_receipt(&mut self, receipt: ImportReceipt) -> Result<LibraryEntry, Error> {
        self.install_receipt_with(receipt, &InstallOptions::default())
    }

    /// [`Self::install_receipt`] with tags and ownership.
    ///
    /// # Errors
    ///
    /// As [`Self::install_receipt`], plus [`ErrorCode::TagInvalid`].
    pub fn install_receipt_with(
        &mut self,
        receipt: ImportReceipt,
        options: &InstallOptions,
    ) -> Result<LibraryEntry, Error> {
        check_receipt_shape(&receipt)?;
        let tags = normalize_tags(&options.tags)?;
        let original_path = match (options.ownership, &options.original_path) {
            (Ownership::ManagedCopy, None) => None,
            (Ownership::ReferencedOriginal, Some(path))
                if !path.is_empty() && path.len() <= MAX_ORIGINAL_PATH_BYTES =>
            {
                Some(path.clone())
            }
            _ => {
                return Err(err(
                    ErrorCode::ReceiptInvalid,
                    "$.original_path",
                    "a referenced original needs a bounded path and a managed copy has none",
                ));
            }
        };
        let candidate = entry_from_receipt(&receipt, options.ownership, original_path, tags);
        let key = (candidate.id.clone(), candidate.version.clone());
        let root = self.root.clone();
        self.mutate(|entries| {
            if let Some(existing) = entries.get(&key) {
                if existing.archive_sha256 != candidate.archive_sha256 {
                    return Err(err(
                        ErrorCode::IdentityConflict,
                        "$.version",
                        "same ID and version already indexed with a different archive hash",
                    ));
                }
                if same_receipt_fields(existing, &candidate) {
                    return Ok((existing.clone(), false));
                }
            } else if entries.len() >= MAX_INDEX_ENTRIES {
                return Err(err(
                    ErrorCode::TooManyEntries,
                    "$",
                    "index entry limit reached",
                ));
            }
            let verified = verify_installed(&root, &receipt.archive_sha256).map_err(|_| {
                err(
                    ErrorCode::ReceiptNotCommitted,
                    "$.location",
                    "no committed tree matches the receipt",
                )
            })?;
            if verified != receipt {
                return Err(err(
                    ErrorCode::ReceiptNotCommitted,
                    "$",
                    "receipt differs from the committed receipt",
                ));
            }
            let mut stored = candidate.clone();
            if let Some(old) = entries.get(&key) {
                // Refresh receipt-derived fields only; user metadata survives.
                stored.tags.clone_from(&old.tags);
                stored.ownership = old.ownership;
                stored.original_path.clone_from(&old.original_path);
                stored.last_used_day = old.last_used_day;
            }
            entries.insert(key.clone(), stored.clone());
            Ok((stored, true))
        })
    }

    /// Sets the tags of one entry (replacing the previous set).
    ///
    /// # Errors
    ///
    /// [`ErrorCode::TagInvalid`], [`ErrorCode::EntryNotFound`] and persistence errors.
    pub fn set_tags(
        &mut self,
        id: &str,
        version: &str,
        tags: &[String],
    ) -> Result<LibraryEntry, Error> {
        let tags = normalize_tags(tags)?;
        let key = (id.to_owned(), version.to_owned());
        self.mutate(|entries| {
            let entry = entries.get_mut(&key).ok_or_else(not_found)?;
            entry.tags = tags;
            Ok((entry.clone(), true))
        })
    }

    /// Records a coarse last-use day (days since the Unix epoch). Never lowers it.
    ///
    /// # Errors
    ///
    /// [`ErrorCode::EntryNotFound`] and persistence errors.
    pub fn mark_used(&mut self, id: &str, version: &str, day: u32) -> Result<(), Error> {
        let key = (id.to_owned(), version.to_owned());
        self.mutate(|entries| {
            let entry = entries.get_mut(&key).ok_or_else(not_found)?;
            if entry.last_used_day.is_none_or(|old| day > old) {
                entry.last_used_day = Some(day);
                Ok(((), true))
            } else {
                Ok(((), false))
            }
        })
    }

    /// Re-checks every entry's source: a missing managed tree or referenced original
    /// is flagged (never refetched, never deleted). Returns how many entries changed.
    ///
    /// # Errors
    ///
    /// Persistence errors.
    pub fn refresh_sources(&mut self) -> Result<usize, Error> {
        let root = self.root.path().to_path_buf();
        self.mutate(|entries| {
            let mut changed = 0;
            for entry in entries.values_mut() {
                let present = match entry.ownership {
                    Ownership::ManagedCopy => root.join(&entry.location).is_dir(),
                    Ownership::ReferencedOriginal => entry
                        .original_path
                        .as_deref()
                        .is_some_and(|p| Path::new(p).exists()),
                };
                if entry.source_missing == present {
                    entry.source_missing = !present;
                    changed += 1;
                }
            }
            Ok((changed, changed > 0))
        })
    }

    /// Re-verifies one entry's installed bytes against its committed receipt.
    ///
    /// # Errors
    ///
    /// [`ErrorCode::EntryNotFound`] or [`ErrorCode::ReceiptNotCommitted`] when the
    /// tree was edited, truncated or removed. Nothing is repaired or deleted.
    pub fn verify_entry(&self, id: &str, version: &str) -> Result<(), Error> {
        let entry = self.get(id, version).ok_or_else(not_found)?;
        verify_installed(&self.root, &entry.archive_sha256)
            .map(|_| ())
            .map_err(|_| {
                err(
                    ErrorCode::ReceiptNotCommitted,
                    "tree",
                    "installed bytes no longer match the committed receipt",
                )
            })
    }

    /// Regenerates the index from the committed trees, keeping tags, ownership and
    /// last-use data of entries whose identity and hash are unchanged. Package bytes
    /// are only read.
    ///
    /// # Errors
    ///
    /// Persistence errors; on failure the previous index file stays in place.
    pub fn rebuild(&mut self) -> Result<RebuildReport, Error> {
        let dir = index_dir(&self.root);
        let _lock = IndexLock::acquire(&dir, self.lock_timeout)?;
        let previous = match load_index(&dir)? {
            Loaded::Found(entries) => entries,
            Loaded::Missing | Loaded::Corrupt => self.entries.clone(),
        };
        let (entries, report) = self.scan_committed(&previous);
        self.write_index(&entries)?;
        self.entries = entries;
        Ok(report)
    }

    /// Local search over the in-memory index: no network, no account.
    ///
    /// # Errors
    ///
    /// [`ErrorCode::QueryInvalid`] for an over-long search text, [`ErrorCode::TagInvalid`]
    /// for a malformed tag filter.
    pub fn search(&self, query: &LibraryQuery) -> Result<Vec<LibraryEntry>, Error> {
        if query
            .text
            .as_ref()
            .is_some_and(|t| t.len() > MAX_QUERY_TEXT_BYTES)
        {
            return Err(err(
                ErrorCode::QueryInvalid,
                "$.text",
                "search text too long",
            ));
        }
        if query.tags.len() > MAX_TAGS || query.tags.iter().any(|t| !valid_tag(t)) {
            return Err(err(ErrorCode::TagInvalid, "$.tags", "invalid tag filter"));
        }
        let needle = query.text.as_ref().map(|t| t.to_lowercase());
        let mut out: Vec<LibraryEntry> = self
            .entries
            .values()
            .filter(|e| {
                needle.as_ref().is_none_or(|n| {
                    e.name.to_lowercase().contains(n.as_str())
                        || e.id.to_lowercase().contains(n.as_str())
                        || e.tags.iter().any(|t| t.contains(n.as_str()))
                }) && query.tags.iter().all(|t| e.tags.contains(t))
                    && query
                        .source_kind
                        .as_ref()
                        .is_none_or(|k| &e.source_kind == k)
                    && query
                        .activation
                        .as_ref()
                        .is_none_or(|a| &e.compatibility.activation == a)
                    && query.ownership.is_none_or(|o| e.ownership == o)
                    && !(query.hide_missing && e.source_missing)
            })
            .cloned()
            .collect();
        out.sort_by(|a, b| {
            let ordering = match query.sort {
                SortKey::Name => (a.name.to_lowercase(), &a.id, &a.version).cmp(&(
                    b.name.to_lowercase(),
                    &b.id,
                    &b.version,
                )),
                SortKey::Id => (&a.id, &a.version).cmp(&(&b.id, &b.version)),
                SortKey::SourceKind => {
                    (&a.source_kind, &a.id, &a.version).cmp(&(&b.source_kind, &b.id, &b.version))
                }
                SortKey::LastUsed => a
                    .last_used_day
                    .cmp(&b.last_used_day)
                    .then_with(|| (&a.id, &a.version).cmp(&(&b.id, &b.version))),
            };
            if query.descending {
                ordering.reverse()
            } else {
                ordering
            }
        });
        Ok(out)
    }

    /// Loads the freshest on-disk entries under the held lock, rebuilding from the
    /// committed trees when the file is missing or corrupt. Returns `(entries, rebuilt)`.
    fn load_locked(&mut self, dir: &Path) -> Result<(Entries, bool), Error> {
        match load_index(dir)? {
            Loaded::Found(entries) => Ok((entries, false)),
            Loaded::Missing | Loaded::Corrupt => {
                // Rebuildable: start from the committed trees, keeping what we know.
                let previous = self.entries.clone();
                if matches!(load_index(dir)?, Loaded::Corrupt) {
                    let _ = fs::remove_file(dir.join(CORRUPT_FILE));
                    fs::rename(dir.join(INDEX_FILE), dir.join(CORRUPT_FILE))
                        .map_err(|_| io_err("index"))?;
                }
                Ok((self.scan_committed(&previous).0, true))
            }
        }
    }

    /// Read-modify-write under the cross-process lock. The closure sees the freshest
    /// on-disk state and returns `(result, changed)`; only a change is persisted.
    fn mutate<R>(
        &mut self,
        apply: impl FnOnce(&mut Entries) -> Result<(R, bool), Error>,
    ) -> Result<R, Error> {
        let dir = index_dir(&self.root);
        let _lock = IndexLock::acquire(&dir, self.lock_timeout)?;
        let (mut entries, rebuilt) = self.load_locked(&dir)?;
        let (result, changed) = apply(&mut entries)?;
        if changed || rebuilt {
            self.write_index(&entries)?;
        }
        self.entries = entries;
        Ok(result)
    }

    /// Like [`Self::mutate`] but the closure also sees the variant/assignment overlay
    /// (LIBAPP-002), so a dependency check and the change it guards share one lock.
    /// The index is persisted before the overlay; `after_commit` runs under the lock
    /// once both are durable (used to delete an owned tree only after its entry is gone).
    pub(crate) fn mutate_overlay<R>(
        &mut self,
        apply: impl FnOnce(&mut Entries, &mut Overlay) -> Result<(R, Changes), Error>,
        after_commit: impl FnOnce(&mut R),
    ) -> Result<R, Error> {
        let dir = index_dir(&self.root);
        let _lock = IndexLock::acquire(&dir, self.lock_timeout)?;
        let (mut entries, rebuilt) = self.load_locked(&dir)?;
        let mut overlay = load_overlay(&dir)?;
        let (mut result, changes) = apply(&mut entries, &mut overlay)?;
        // Index first: a failure between the two writes leaves variants without their
        // base (recoverable, the tree is kept) rather than a base that lost its variants.
        if changes.index || rebuilt {
            self.write_index(&entries)?;
        }
        self.entries = entries;
        if changes.overlay {
            self.write_overlay(&overlay)?;
        }
        after_commit(&mut result);
        Ok(result)
    }

    /// Fresh read of the overlay under the lock (never cached across calls).
    pub(crate) fn read_overlay(&self) -> Result<Overlay, Error> {
        let dir = index_dir(&self.root);
        let _lock = IndexLock::acquire(&dir, self.lock_timeout)?;
        load_overlay(&dir)
    }

    fn write_overlay(&self, overlay: &Overlay) -> Result<(), Error> {
        let bytes = overlay.to_bytes()?;
        self.fault(IndexPhase::Serialized)?;
        self.write_atomic(OVERLAY_FILE, &bytes)
    }

    /// Builds entries from every verified committed tree; read-only on package bytes.
    fn scan_committed(&self, previous: &Entries) -> (Entries, RebuildReport) {
        let mut report = RebuildReport::default();
        let mut entries = Entries::new();
        let packages = self.root.path().join(PACKAGES_DIR);
        let mut names: Vec<String> = fs::read_dir(&packages)
            .map(|rd| {
                rd.flatten()
                    .filter_map(|e| e.file_name().into_string().ok())
                    .filter(|n| is_digest(n))
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        for name in names {
            let Ok(receipt) = verify_installed(&self.root, &name) else {
                report.damaged += 1;
                continue;
            };
            if check_receipt_shape(&receipt).is_err() || entries.len() >= MAX_INDEX_ENTRIES {
                report.damaged += 1;
                continue;
            }
            let key = (
                receipt.metadata.id.clone(),
                receipt.metadata.version.clone(),
            );
            if entries.contains_key(&key) {
                report.conflicting += 1;
                continue;
            }
            let kept = previous
                .get(&key)
                .filter(|old| old.archive_sha256 == receipt.archive_sha256);
            let entry = match kept {
                Some(old) => {
                    let mut e = entry_from_receipt(
                        &receipt,
                        old.ownership,
                        old.original_path.clone(),
                        old.tags.clone(),
                    );
                    e.last_used_day = old.last_used_day;
                    e
                }
                None => entry_from_receipt(&receipt, Ownership::ManagedCopy, None, Vec::new()),
            };
            entries.insert(key, entry);
            report.indexed += 1;
        }
        (entries, report)
    }

    /// Atomic replace: temp file in the same folder, `sync_all`, rename. A failure at
    /// any point leaves the previous index file untouched.
    fn write_index(&self, entries: &Entries) -> Result<(), Error> {
        let data = IndexFileData {
            schema_version: INDEX_SCHEMA_VERSION,
            entries: entries.values().cloned().collect(),
        };
        let bytes = serde_json::to_vec_pretty(&data).map_err(|_| io_err("serialize"))?;
        if bytes.len() > MAX_INDEX_BYTES {
            return Err(err(
                ErrorCode::IndexTooLarge,
                "$",
                "index would exceed its size limit",
            ));
        }
        self.fault(IndexPhase::Serialized)?;
        self.write_atomic(INDEX_FILE, &bytes)
    }

    fn write_atomic(&self, name: &str, bytes: &[u8]) -> Result<(), Error> {
        let dir = index_dir(&self.root);
        let temp = dir.join(format!(
            "{TEMP_PREFIX}{}-{}",
            std::process::id(),
            TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let written = fs::File::create(&temp).and_then(|mut file| {
            file.write_all(bytes)?;
            file.sync_all()
        });
        if written.is_err() {
            let _ = fs::remove_file(&temp);
            return Err(io_err("temp"));
        }
        if let Err(e) = self.fault(IndexPhase::TempWritten) {
            let _ = fs::remove_file(&temp);
            return Err(e);
        }
        if fs::rename(&temp, dir.join(name)).is_err() {
            let _ = fs::remove_file(&temp);
            return Err(io_err("index"));
        }
        Ok(())
    }

    fn fault(&self, phase: IndexPhase) -> Result<(), Error> {
        match self.hook.as_ref().map(|hook| hook(phase)) {
            Some(IndexFault::Fail) => Err(err(
                ErrorCode::IndexIo,
                "index",
                "index write cancelled; previous index kept",
            )),
            _ => Ok(()),
        }
    }
}

pub(crate) fn not_found() -> Error {
    err(ErrorCode::EntryNotFound, "$", "no such indexed package")
}

/// Receipt-derived fields only; tags, ownership and use data are user metadata.
fn same_receipt_fields(stored: &LibraryEntry, candidate: &LibraryEntry) -> bool {
    let mut probe = candidate.clone();
    probe.tags.clone_from(&stored.tags);
    probe.ownership = stored.ownership;
    probe.original_path.clone_from(&stored.original_path);
    probe.last_used_day = stored.last_used_day;
    probe.source_missing = stored.source_missing;
    &probe == stored
}
