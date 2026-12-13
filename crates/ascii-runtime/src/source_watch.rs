//! Watch only user-selected local sources and atomically adopt valid replacements.
//!
//! `docs/interaction/refresh-and-live-editing.md` ("Watching local files") requires that only
//! user-selected files or managed library roots are watched, that duplicate, coalesced or
//! mid-write notifications are debounced, and that stable readable bytes are verified, hashed and
//! validated before the active source is replaced. This module implements that policy portably.
//!
//! # Trust model
//!
//! Watcher notifications are *hints*, never bytes or authority. [`SourceWatcher::notify`] performs
//! a lexical, allocation-free scope match and no I/O, so a native callback can call it directly.
//! All file access happens in [`SourceWatcher::poll`] through a [`SourceFs`]:
//!
//! 1. the event is debounced (trailing quiet period capped by `max_wait` from the first event);
//! 2. the selected path is canonicalized again and must still resolve to the path the user
//!    selected, so a symlink or path swap into an unselected file is denied, not followed;
//! 3. the file's [`FileStamp`] must equal the stamp observed one quiet period earlier, and must not
//!    change across the read (re-canonicalized after the read as well);
//! 4. the bytes are bounded by `max_source_bytes`, must be non-empty and are hashed with SHA-256;
//! 5. a [`ReloadJob`] carrying the bytes and a [`ReloadTicket`] is handed to the caller's
//!    validator/decoder, which may run on any thread and take any time;
//! 6. [`SourceWatcher::complete`] adopts the candidate only if the ticket's
//!    [`ReloadContext`] (assignment generation, settings fingerprint, apply revision) is current,
//!    no newer event arrived for that source, the validator accepted it, and every path the
//!    candidate references was already approved by the user (or lies in the same managed library
//!    root). Otherwise nothing is swapped and the caller keeps its last valid frame.
//!
//! Truncated, removed, inaccessible, oversized, unstable or temporarily offline files are
//! reported as [`RetainReason`]s; the last adopted source is never cleared. Offline/missing files
//! are retried with bounded exponential backoff and any later event retries again, so a restored
//! network mount or recreated file is adopted once its bytes are complete and valid.
//!
//! # Bounds
//!
//! Watch scope only grows through explicit calls ([`SourceWatcher::select_file`],
//! [`SourceWatcher::add_library_root`], [`SourceWatcher::track_library_file`]), each bounded by
//! [`SourceWatchLimits`]. An event storm on one source coalesces into one pending entry; at most
//! one current and one superseded job ([`MAX_OUTSTANDING_JOBS`]) can be outstanding per source, and
//! only the job reading the newest event's bytes can be adopted. Events for untracked files under
//! a library root only set one per-root "changed" flag for `rescan-library`.
//!
//! # Immutable packages
//!
//! Imported package directories registered with [`SourceWatcher::protect_package`] are never
//! watched sources: events inside them are ignored with [`IgnoreReason::ImmutablePackage`],
//! selecting or tracking a file inside one fails, and a watched recipe cannot newly reference a
//! packaged path. Changing a packaged recipe requires a new package build with a new content hash.
//!
//! # Residual race
//!
//! Portable `std::fs` cannot open a file relative to a verified handle, so a swap between the
//! post-read canonicalization and the read itself is detected (not prevented) by re-checking
//! afterwards. A native adapter that can open without following reparse points should do so.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};

use ascii_core::Generation;
use sha2::{Digest, Sha256};

use crate::invalidation::SettingsFingerprint;

/// Maximum jobs per source that may be outstanding at once: the current job plus one superseded
/// job whose (always discarded) completion has not yet been returned.
pub const MAX_OUTSTANDING_JOBS: u8 = 2;

/// SHA-256 of stable source bytes.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ContentHash([u8; 32]);

impl ContentHash {
    /// Hashes `bytes` with SHA-256.
    #[must_use]
    pub fn of(bytes: &[u8]) -> Self {
        Self(Sha256::digest(bytes).into())
    }

    /// Wraps an existing SHA-256 digest (for example an imported package's content hash).
    #[must_use]
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// The raw digest.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Display for ContentHash {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(formatter, "{byte:02x}")?;
        }
        Ok(())
    }
}

/// Size and modification time used to decide whether a file stopped changing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FileStamp {
    /// File length in bytes.
    pub len: u64,
    /// Last modification time, when the filesystem reports one.
    pub modified: Option<SystemTime>,
}

/// Explicit filesystem outcome categories.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FsError {
    /// The path does not exist (removed, or not yet recreated).
    NotFound,
    /// Access was denied.
    Denied,
    /// The path is temporarily unreachable (for example an offline network mount).
    Unavailable,
    /// The path exists but is not a regular file.
    NotAFile,
    /// The file exceeds the configured byte limit.
    TooLarge,
}

impl fmt::Display for FsError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::NotFound => "not found",
            Self::Denied => "access denied",
            Self::Unavailable => "temporarily unavailable",
            Self::NotAFile => "not a regular file",
            Self::TooLarge => "exceeds the source byte limit",
        })
    }
}

impl std::error::Error for FsError {}

/// The only filesystem operations the watcher performs. None of them follows a reference.
pub trait SourceFs {
    /// Resolves `path` to its canonical absolute form, following links.
    fn canonicalize(&self, path: &Path) -> Result<PathBuf, FsError>;
    /// Returns the size and modification time of a regular file.
    fn stamp(&self, path: &Path) -> Result<FileStamp, FsError>;
    /// Reads at most `max_bytes` from a regular file; larger files fail with
    /// [`FsError::TooLarge`] after reading at most `max_bytes + 1` bytes.
    fn read(&self, path: &Path, max_bytes: u64) -> Result<Vec<u8>, FsError>;
}

/// [`SourceFs`] backed by `std::fs`.
#[derive(Clone, Copy, Debug, Default)]
pub struct LocalSourceFs;

fn map_io(error: &io::Error) -> FsError {
    match error.kind() {
        io::ErrorKind::NotFound => FsError::NotFound,
        io::ErrorKind::PermissionDenied => FsError::Denied,
        _ => FsError::Unavailable,
    }
}

impl SourceFs for LocalSourceFs {
    fn canonicalize(&self, path: &Path) -> Result<PathBuf, FsError> {
        fs::canonicalize(path).map_err(|error| map_io(&error))
    }

    fn stamp(&self, path: &Path) -> Result<FileStamp, FsError> {
        let metadata = fs::metadata(path).map_err(|error| map_io(&error))?;
        if !metadata.is_file() {
            return Err(FsError::NotAFile);
        }
        Ok(FileStamp {
            len: metadata.len(),
            modified: metadata.modified().ok(),
        })
    }

    fn read(&self, path: &Path, max_bytes: u64) -> Result<Vec<u8>, FsError> {
        let file = fs::File::open(path).map_err(|error| map_io(&error))?;
        let mut bytes = Vec::new();
        file.take(max_bytes.saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(|error| map_io(&error))?;
        if bytes.len() as u64 > max_bytes {
            return Err(FsError::TooLarge);
        }
        Ok(bytes)
    }
}

/// The assignment state a reload was prepared for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReloadContext {
    assignment: Generation,
    settings: SettingsFingerprint,
    apply_revision: u64,
}

impl ReloadContext {
    /// Captures the active assignment generation, committed settings and apply revision.
    #[must_use]
    pub const fn new(
        assignment: Generation,
        settings: SettingsFingerprint,
        apply_revision: u64,
    ) -> Self {
        Self {
            assignment,
            settings,
            apply_revision,
        }
    }

    /// The assignment generation.
    #[must_use]
    pub const fn assignment(&self) -> Generation {
        self.assignment
    }

    /// The committed settings fingerprint.
    #[must_use]
    pub const fn settings(&self) -> SettingsFingerprint {
        self.settings
    }

    /// The Apply revision.
    #[must_use]
    pub const fn apply_revision(&self) -> u64 {
        self.apply_revision
    }

    /// Whether `self` is strictly newer than `current`: a newer assignment generation, or the same
    /// assignment with no older settings/apply revision and at least one newer.
    #[must_use]
    pub fn supersedes(&self, current: &Self) -> bool {
        if self.assignment != current.assignment {
            return self.assignment > current.assignment;
        }
        let settings = self.settings.revision();
        let current_settings = current.settings.revision();
        settings >= current_settings
            && self.apply_revision >= current.apply_revision
            && (settings > current_settings || self.apply_revision > current.apply_revision)
    }
}

/// Watch scope, byte and timing bounds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SourceWatchLimits {
    /// Maximum selected files plus tracked library files.
    pub max_sources: usize,
    /// Maximum managed library roots.
    pub max_roots: usize,
    /// Maximum protected (imported, immutable) package roots.
    pub max_packages: usize,
    /// Maximum bytes read from one source.
    pub max_source_bytes: u64,
    /// Maximum approved or candidate references per source.
    pub max_references: usize,
    /// Quiet period after the latest event, and the stability interval between two probes.
    pub debounce: Duration,
    /// Upper bound from the first pending event to the first probe.
    pub max_wait: Duration,
    /// First retry delay after a missing, inaccessible or offline file.
    pub retry_interval: Duration,
    /// Maximum retry delay after exponential backoff.
    pub max_retry_interval: Duration,
    /// Retries before waiting for the next event.
    pub max_retries: u32,
}

impl Default for SourceWatchLimits {
    fn default() -> Self {
        Self {
            max_sources: 16,
            max_roots: 8,
            max_packages: 64,
            max_source_bytes: 64 * 1024 * 1024,
            max_references: 256,
            debounce: Duration::from_millis(200),
            max_wait: Duration::from_secs(2),
            retry_interval: Duration::from_millis(500),
            max_retry_interval: Duration::from_secs(30),
            max_retries: 8,
        }
    }
}

/// A watched source (selected file or tracked library file).
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct SourceId(u32);

impl SourceId {
    /// The numeric identifier.
    #[must_use]
    pub const fn value(self) -> u32 {
        self.0
    }
}

/// A managed library root.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct RootId(u32);

impl RootId {
    /// The numeric identifier.
    #[must_use]
    pub const fn value(self) -> u32 {
        self.0
    }
}

/// Explicit watch configuration failures. No failure changes the watch scope.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WatchError {
    /// A limit is zero or the timing bounds are inconsistent.
    InvalidConfig,
    /// The path is relative or not normalized (contains `.` or `..`).
    NotNormalized(PathBuf),
    /// The relevant scope limit is reached.
    Limit,
    /// The path is already watched.
    Duplicate,
    /// The path lies inside an imported package, which is immutable.
    ImmutablePackage(ContentHash),
    /// A tracked library file does not resolve inside its library root.
    OutsideRoot,
    /// The library root is not registered.
    UnknownRoot,
    /// A rebind carried a context that is not newer than the current one.
    StaleContext,
    /// The path could not be resolved.
    Fs(FsError),
}

impl fmt::Display for WatchError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig => formatter.write_str("invalid source watch limits"),
            Self::NotNormalized(path) => {
                write!(
                    formatter,
                    "path is not absolute and normalized: {}",
                    path.display()
                )
            }
            Self::Limit => formatter.write_str("source watch limit reached"),
            Self::Duplicate => formatter.write_str("path is already watched"),
            Self::ImmutablePackage(hash) => write!(
                formatter,
                "path is inside imported package {hash}; imported packages are immutable"
            ),
            Self::OutsideRoot => {
                formatter.write_str("file does not resolve inside its library root")
            }
            Self::UnknownRoot => formatter.write_str("unknown library root"),
            Self::StaleContext => formatter.write_str("reload context is not newer than current"),
            Self::Fs(error) => write!(formatter, "cannot resolve path: {error}"),
        }
    }
}

impl std::error::Error for WatchError {}

/// Why an event was not scheduled.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IgnoreReason {
    /// The path is neither a watched source nor inside a managed library root.
    OutsideScope,
    /// The path is inside an imported (immutable) package.
    ImmutablePackage(ContentHash),
}

/// Result of a watcher hint.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NotifyOutcome {
    /// A reload of the source is now pending.
    Scheduled(SourceId),
    /// The event merged into an already pending reload.
    Coalesced(SourceId),
    /// An untracked file under a managed root changed; only the root's rescan flag is set.
    LibraryChanged(RootId),
    /// The event was ignored.
    Ignored(IgnoreReason),
}

/// Why the last valid source is kept.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RetainReason {
    /// The file was removed (or not yet recreated).
    Missing,
    /// Access to the file was denied.
    Inaccessible,
    /// The path is temporarily unreachable (for example an offline network mount).
    Unavailable,
    /// The path is not a regular file.
    NotAFile,
    /// The file exceeds `max_source_bytes`.
    TooLarge,
    /// The file is empty (truncated).
    Truncated,
    /// The validator reported incomplete data (for example a stalled mid-write).
    Incomplete,
    /// The validator rejected the bytes.
    Invalid(String),
}

impl RetainReason {
    fn from_fs(error: FsError) -> Self {
        match error {
            FsError::NotFound => Self::Missing,
            FsError::Denied => Self::Inaccessible,
            FsError::Unavailable => Self::Unavailable,
            FsError::NotAFile => Self::NotAFile,
            FsError::TooLarge => Self::TooLarge,
        }
    }

    const fn retries(&self) -> bool {
        matches!(self, Self::Missing | Self::Inaccessible | Self::Unavailable)
    }
}

impl fmt::Display for RetainReason {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => formatter.write_str("source file is missing"),
            Self::Inaccessible => formatter.write_str("source file is not accessible"),
            Self::Unavailable => formatter.write_str("source path is temporarily unavailable"),
            Self::NotAFile => formatter.write_str("source path is not a regular file"),
            Self::TooLarge => formatter.write_str("source file exceeds the byte limit"),
            Self::Truncated => formatter.write_str("source file is empty"),
            Self::Incomplete => formatter.write_str("source file is incomplete"),
            Self::Invalid(reason) => write!(formatter, "source file is invalid: {reason}"),
        }
    }
}

/// A change the watcher refuses to follow. Denials are explained to the user and never retried
/// until a new event arrives.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DeniedChange {
    /// The selected path now resolves somewhere else (symlink or path swap).
    PathSwapped,
    /// The candidate references a path the user never approved.
    NewReference(PathBuf),
    /// The candidate references a path inside an imported package.
    PackagedReference(ContentHash),
    /// The candidate declares more references than `max_references`.
    TooManyReferences,
}

impl DeniedChange {
    /// A user-facing explanation of the denial and what to do instead.
    #[must_use]
    pub fn explain(&self) -> String {
        match self {
            Self::PathSwapped => "the watched path now resolves to a different file; select the \
                                  new file explicitly to watch it"
                .to_owned(),
            Self::NewReference(path) => format!(
                "the edited source references {}, which was not selected; select it explicitly \
                 or rebuild the package to include it",
                path.display()
            ),
            Self::PackagedReference(hash) => format!(
                "the edited source references imported package {hash}, which is immutable; \
                 rebuild the package to produce a new content hash"
            ),
            Self::TooManyReferences => {
                "the edited source declares more references than the watch limit allows".to_owned()
            }
        }
    }
}

impl fmt::Display for DeniedChange {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.explain())
    }
}

/// The currently adopted source version.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ActiveSource {
    /// Monotonic adoption generation for this source (1 for the first adoption).
    pub generation: u64,
    /// SHA-256 of the adopted bytes.
    pub hash: ContentHash,
}

/// The watcher's view of one source.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SourceCondition {
    /// The adopted source (if any) matches the last stable bytes.
    Current,
    /// An event is pending or a job is outstanding.
    Pending,
    /// The last valid source is kept for this reason.
    Retaining(RetainReason),
    /// The last change was denied.
    Denied(DeniedChange),
}

/// Snapshot of one watched source.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SourceView {
    /// The last adopted version; never cleared by a failed reload.
    pub active: Option<ActiveSource>,
    /// The current condition.
    pub condition: SourceCondition,
    /// Whether a job for this source is in flight.
    pub in_flight: bool,
    /// Jobs not yet returned through [`SourceWatcher::complete`] or [`SourceWatcher::abandon`].
    pub outstanding_jobs: u8,
}

/// Counters for diagnostics and storm tests.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct WatchStats {
    /// Hints received.
    pub events: u64,
    /// Hints merged into an already pending reload.
    pub coalesced: u64,
    /// Hints outside the watch scope or inside an immutable package.
    pub ignored: u64,
    /// Reload jobs issued.
    pub jobs: u64,
    /// Candidates adopted.
    pub adopted: u64,
    /// Completions discarded as stale or superseded.
    pub discarded: u64,
}

/// Captured inputs of one reload job. Return it through [`SourceWatcher::complete`] or
/// [`SourceWatcher::abandon`] so the source's outstanding-job slot is released.
#[derive(Debug, Eq, PartialEq)]
#[must_use = "a reload ticket must be completed or abandoned to release its slot"]
pub struct ReloadTicket {
    id: u64,
    source: SourceId,
    event_seq: u64,
    context: ReloadContext,
    hash: ContentHash,
}

impl ReloadTicket {
    /// The source being reloaded.
    #[must_use]
    pub const fn source(&self) -> SourceId {
        self.source
    }

    /// The context the job was prepared for.
    #[must_use]
    pub const fn context(&self) -> ReloadContext {
        self.context
    }

    /// SHA-256 of the job's bytes.
    #[must_use]
    pub const fn hash(&self) -> ContentHash {
        self.hash
    }
}

/// Stable, hashed bytes ready for validation/decoding by the caller.
#[derive(Debug)]
pub struct ReloadJob {
    ticket: ReloadTicket,
    path: PathBuf,
    bytes: Vec<u8>,
}

impl ReloadJob {
    /// The captured inputs.
    pub const fn ticket(&self) -> &ReloadTicket {
        &self.ticket
    }

    /// The verified canonical path the bytes were read from.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The stable bytes.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Splits the job into its ticket, verified path and bytes.
    pub fn into_parts(self) -> (ReloadTicket, PathBuf, Vec<u8>) {
        (self.ticket, self.path, self.bytes)
    }
}

/// A validator's accepted candidate.
///
/// `references` lists every path the candidate would load, as absolute normalized paths. The
/// validator MUST NOT open them; the watcher decides whether they are permitted.
#[derive(Debug, Eq, PartialEq)]
pub struct ValidatedCandidate<T> {
    /// Paths the candidate references.
    pub references: Vec<PathBuf>,
    /// The decoded/validated replacement the caller swaps in on adoption.
    pub payload: T,
}

/// A validator's rejection.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CandidateError {
    /// The bytes look like a partial write.
    Incomplete,
    /// The bytes are not a valid source.
    Invalid(String),
}

/// An adopted replacement.
#[derive(Debug, Eq, PartialEq)]
pub struct Adoption<T> {
    /// The source replaced.
    pub source: SourceId,
    /// The new adoption generation.
    pub generation: u64,
    /// SHA-256 of the adopted bytes.
    pub hash: ContentHash,
    /// The context the replacement was prepared for (equal to the current context).
    pub context: ReloadContext,
    /// The caller's validated payload; swap it in atomically.
    pub payload: T,
}

/// Why a completion was dropped.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiscardCause {
    /// The assignment, settings or apply revision moved after the job was prepared.
    StaleContext,
    /// A newer event for the source arrived after the job was prepared.
    Superseded,
    /// The source is no longer watched.
    UnknownSource,
}

/// Result of returning a reload job.
#[derive(Debug, Eq, PartialEq)]
pub enum ReloadOutcome<T> {
    /// Swap the payload in now.
    Adopted(Adoption<T>),
    /// Nothing changes; the last valid source is kept.
    Retained(SourceId, RetainReason),
    /// Nothing changes; the change is refused and explained.
    Denied(SourceId, DeniedChange),
    /// Nothing changes; the output is stale.
    Discarded(SourceId, DiscardCause),
}

/// Result of one poll step for one source.
#[derive(Debug)]
pub enum PollOutcome {
    /// Stable bytes are ready to validate.
    Job(ReloadJob),
    /// The file is still changing; another probe is scheduled.
    Settling(SourceId),
    /// The stable bytes equal the active source; nothing to do.
    Unchanged(SourceId),
    /// The last valid source is kept.
    Retained(SourceId, RetainReason),
    /// The change is refused.
    Denied(SourceId, DeniedChange),
}

#[derive(Debug)]
struct WatchedSource {
    selected: PathBuf,
    canonical: PathBuf,
    root: Option<RootId>,
    approved: Vec<PathBuf>,
    active: Option<ActiveSource>,
    condition: SourceCondition,
    event_seq: u64,
    first_event: Option<Duration>,
    due_at: Option<Duration>,
    probe: Option<FileStamp>,
    retries: u32,
    in_flight: Option<(u64, u64)>,
    outstanding: u8,
    rejected: Option<(ContentHash, SourceCondition)>,
}

impl WatchedSource {
    fn clear_pending(&mut self) {
        self.first_event = None;
        self.due_at = None;
        self.probe = None;
        self.retries = 0;
    }
}

#[derive(Debug)]
struct WatchedRoot {
    selected: PathBuf,
    canonical: PathBuf,
    changed: bool,
}

#[derive(Debug)]
struct ProtectedPackage {
    selected: PathBuf,
    canonical: PathBuf,
    hash: ContentHash,
}

/// Debounces watcher hints for user-selected sources and adopts only complete, valid, current
/// replacements. See the module documentation for the protocol.
#[derive(Debug)]
pub struct SourceWatcher {
    limits: SourceWatchLimits,
    context: ReloadContext,
    sources: BTreeMap<SourceId, WatchedSource>,
    roots: BTreeMap<RootId, WatchedRoot>,
    packages: Vec<ProtectedPackage>,
    next_id: u32,
    next_job: u64,
    stats: WatchStats,
}

fn is_normalized(path: &Path) -> bool {
    path.is_absolute()
        && !path
            .components()
            .any(|component| matches!(component, Component::CurDir | Component::ParentDir))
}

fn require_normalized(path: &Path) -> Result<(), WatchError> {
    if is_normalized(path) {
        Ok(())
    } else {
        Err(WatchError::NotNormalized(path.to_path_buf()))
    }
}

impl SourceWatcher {
    /// Creates an empty watcher for one assignment context.
    pub fn new(limits: SourceWatchLimits, context: ReloadContext) -> Result<Self, WatchError> {
        if limits.max_sources == 0
            || limits.max_source_bytes == 0
            || limits.debounce.is_zero()
            || limits.max_wait < limits.debounce
            || limits.retry_interval.is_zero()
            || limits.max_retry_interval < limits.retry_interval
        {
            return Err(WatchError::InvalidConfig);
        }
        Ok(Self {
            limits,
            context,
            sources: BTreeMap::new(),
            roots: BTreeMap::new(),
            packages: Vec::new(),
            next_id: 0,
            next_job: 0,
            stats: WatchStats::default(),
        })
    }

    /// The current reload context.
    #[must_use]
    pub const fn context(&self) -> ReloadContext {
        self.context
    }

    /// Diagnostic counters.
    #[must_use]
    pub const fn stats(&self) -> WatchStats {
        self.stats
    }

    /// Moves to a newer assignment generation, settings revision or apply revision. Every
    /// outstanding job becomes stale and pending events are dropped: an old file event can never
    /// replace the newer assignment.
    pub fn rebind(&mut self, context: ReloadContext) -> Result<(), WatchError> {
        if !context.supersedes(&self.context) {
            return Err(WatchError::StaleContext);
        }
        self.context = context;
        for source in self.sources.values_mut() {
            source.clear_pending();
            source.in_flight = None;
            if source.condition == SourceCondition::Pending {
                source.condition = SourceCondition::Current;
            }
        }
        Ok(())
    }

    fn package_containing(&self, path: &Path) -> Option<ContentHash> {
        self.packages
            .iter()
            .find(|package| {
                path.starts_with(&package.selected) || path.starts_with(&package.canonical)
            })
            .map(|package| package.hash)
    }

    fn allocate_id(&mut self) -> Result<u32, WatchError> {
        let id = self.next_id;
        self.next_id = id.checked_add(1).ok_or(WatchError::Limit)?;
        Ok(id)
    }

    /// Registers an imported package directory as immutable. Existing sources or roots inside it
    /// are rejected.
    pub fn protect_package(
        &mut self,
        fs: &dyn SourceFs,
        root: &Path,
        content_hash: ContentHash,
    ) -> Result<(), WatchError> {
        require_normalized(root)?;
        if self.packages.len() >= self.limits.max_packages {
            return Err(WatchError::Limit);
        }
        let canonical = fs.canonicalize(root).map_err(WatchError::Fs)?;
        let overlaps = self
            .sources
            .values()
            .any(|source| source.canonical.starts_with(&canonical))
            || self
                .roots
                .values()
                .any(|watched| watched.canonical.starts_with(&canonical));
        if overlaps {
            return Err(WatchError::ImmutablePackage(content_hash));
        }
        self.packages.push(ProtectedPackage {
            selected: root.to_path_buf(),
            canonical,
            hash: content_hash,
        });
        Ok(())
    }

    /// Adds a user-managed library root. Untracked changes under it only raise a rescan flag.
    pub fn add_library_root(
        &mut self,
        fs: &dyn SourceFs,
        root: &Path,
    ) -> Result<RootId, WatchError> {
        require_normalized(root)?;
        if self.roots.len() >= self.limits.max_roots {
            return Err(WatchError::Limit);
        }
        let canonical = fs.canonicalize(root).map_err(WatchError::Fs)?;
        if let Some(hash) = self.package_containing(&canonical) {
            return Err(WatchError::ImmutablePackage(hash));
        }
        if self
            .roots
            .values()
            .any(|watched| watched.canonical == canonical)
        {
            return Err(WatchError::Duplicate);
        }
        let id = RootId(self.allocate_id()?);
        self.roots.insert(
            id,
            WatchedRoot {
                selected: root.to_path_buf(),
                canonical,
                changed: false,
            },
        );
        Ok(id)
    }

    fn insert_source(
        &mut self,
        fs: &dyn SourceFs,
        path: &Path,
        root: Option<RootId>,
        approved: Vec<PathBuf>,
    ) -> Result<SourceId, WatchError> {
        require_normalized(path)?;
        for reference in &approved {
            require_normalized(reference)?;
        }
        if approved.len() > self.limits.max_references {
            return Err(WatchError::Limit);
        }
        if self.sources.len() >= self.limits.max_sources {
            return Err(WatchError::Limit);
        }
        let canonical = fs.canonicalize(path).map_err(WatchError::Fs)?;
        if let Some(hash) = self
            .package_containing(path)
            .or_else(|| self.package_containing(&canonical))
        {
            return Err(WatchError::ImmutablePackage(hash));
        }
        if let Some(root_id) = root {
            let watched = self.roots.get(&root_id).ok_or(WatchError::UnknownRoot)?;
            if !canonical.starts_with(&watched.canonical) {
                return Err(WatchError::OutsideRoot);
            }
        }
        if self
            .sources
            .values()
            .any(|source| source.canonical == canonical)
        {
            return Err(WatchError::Duplicate);
        }
        let id = SourceId(self.allocate_id()?);
        self.sources.insert(
            id,
            WatchedSource {
                selected: path.to_path_buf(),
                canonical,
                root,
                approved,
                active: None,
                condition: SourceCondition::Current,
                event_seq: 0,
                first_event: None,
                due_at: None,
                probe: None,
                retries: 0,
                in_flight: None,
                outstanding: 0,
                rejected: None,
            },
        );
        Ok(id)
    }

    /// Watches one user-selected file. `approved_references` are the paths the user approved the
    /// source to load; a later edit may not reference anything else.
    pub fn select_file(
        &mut self,
        fs: &dyn SourceFs,
        path: &Path,
        approved_references: Vec<PathBuf>,
    ) -> Result<SourceId, WatchError> {
        self.insert_source(fs, path, None, approved_references)
    }

    /// Tracks one file inside a managed library root (for example the assigned library item). Its
    /// edits may reference approved paths and paths inside the same root.
    pub fn track_library_file(
        &mut self,
        fs: &dyn SourceFs,
        root: RootId,
        path: &Path,
        approved_references: Vec<PathBuf>,
    ) -> Result<SourceId, WatchError> {
        self.insert_source(fs, path, Some(root), approved_references)
    }

    /// Stops watching a source. Outstanding completions for it are discarded.
    pub fn unwatch(&mut self, source: SourceId) -> bool {
        self.sources.remove(&source).is_some()
    }

    /// Removes a library root and every file tracked under it.
    pub fn remove_library_root(&mut self, root: RootId) -> bool {
        if self.roots.remove(&root).is_none() {
            return false;
        }
        self.sources.retain(|_, source| source.root != Some(root));
        true
    }

    /// A snapshot of one source.
    #[must_use]
    pub fn source(&self, source: SourceId) -> Option<SourceView> {
        self.sources.get(&source).map(|watched| SourceView {
            active: watched.active,
            condition: watched.condition.clone(),
            in_flight: watched.in_flight.is_some(),
            outstanding_jobs: watched.outstanding,
        })
    }

    /// Number of sources with a pending (not yet probed or settling) reload.
    #[must_use]
    pub fn pending_count(&self) -> usize {
        self.sources
            .values()
            .filter(|source| source.due_at.is_some())
            .count()
    }

    /// The earliest time [`Self::poll`] has work.
    #[must_use]
    pub fn next_due(&self) -> Option<Duration> {
        self.sources
            .values()
            .filter_map(|source| source.due_at)
            .min()
    }

    /// Records a watcher hint. Lexical only: no I/O, no allocation, safe in a native callback.
    pub fn notify(&mut self, path: &Path, now: Duration) -> NotifyOutcome {
        self.stats.events += 1;
        if let Some(hash) = self.package_containing(path) {
            self.stats.ignored += 1;
            return NotifyOutcome::Ignored(IgnoreReason::ImmutablePackage(hash));
        }
        let matched = self
            .sources
            .iter()
            .find(|(_, source)| source.selected == path || source.canonical == path)
            .map(|(id, _)| *id);
        if let Some(id) = matched {
            return self.schedule_source(id, now);
        }
        let root = self.roots.iter_mut().find(|(_, root)| {
            path.starts_with(&root.selected) || path.starts_with(&root.canonical)
        });
        if let Some((id, root)) = root {
            if root.changed {
                self.stats.coalesced += 1;
            }
            root.changed = true;
            return NotifyOutcome::LibraryChanged(*id);
        }
        self.stats.ignored += 1;
        NotifyOutcome::Ignored(IgnoreReason::OutsideScope)
    }

    /// Requests a reload of a source as if an event arrived (initial load or user
    /// `reload-source`). Returns `None` for an unknown source.
    pub fn request_reload(&mut self, source: SourceId, now: Duration) -> Option<NotifyOutcome> {
        if !self.sources.contains_key(&source) {
            return None;
        }
        self.stats.events += 1;
        Some(self.schedule_source(source, now))
    }

    fn schedule_source(&mut self, id: SourceId, now: Duration) -> NotifyOutcome {
        let limits = self.limits;
        let Some(source) = self.sources.get_mut(&id) else {
            return NotifyOutcome::Ignored(IgnoreReason::OutsideScope);
        };
        source.event_seq += 1;
        source.retries = 0;
        let first = *source.first_event.get_or_insert(now);
        let mut due = (now + limits.debounce)
            .min(first + limits.max_wait)
            .max(now);
        if let (Some(existing), Some(_)) = (source.due_at, source.probe) {
            // A stability probe is running; an event never shortens its quiet interval.
            due = due.max(existing);
        }
        let was_pending = source.due_at.is_some();
        source.due_at = Some(due);
        source.condition = SourceCondition::Pending;
        if was_pending {
            self.stats.coalesced += 1;
            NotifyOutcome::Coalesced(id)
        } else {
            NotifyOutcome::Scheduled(id)
        }
    }

    /// Drains the per-root "changed" flags raised by untracked library events.
    pub fn take_library_changes(&mut self) -> Vec<RootId> {
        self.roots
            .iter_mut()
            .filter(|(_, root)| root.changed)
            .map(|(id, root)| {
                root.changed = false;
                *id
            })
            .collect()
    }

    /// Performs due probes and reads. Each due source yields at most one outcome.
    pub fn poll(&mut self, fs: &dyn SourceFs, now: Duration) -> Vec<PollOutcome> {
        let due: Vec<SourceId> = self
            .sources
            .iter()
            .filter(|(_, source)| {
                source.due_at.is_some_and(|due| due <= now)
                    && source.outstanding < MAX_OUTSTANDING_JOBS
            })
            .map(|(id, _)| *id)
            .collect();
        let mut outcomes = Vec::with_capacity(due.len());
        for id in due {
            if let Some(outcome) = self.poll_source(fs, id, now) {
                outcomes.push(outcome);
            }
        }
        outcomes
    }

    fn retain(&mut self, id: SourceId, reason: RetainReason, now: Duration) -> PollOutcome {
        let limits = self.limits;
        if let Some(source) = self.sources.get_mut(&id) {
            source.probe = None;
            source.first_event = None;
            if reason.retries() && source.retries < limits.max_retries {
                let shift = source.retries.min(16);
                let delay = limits
                    .retry_interval
                    .saturating_mul(1u32 << shift)
                    .min(limits.max_retry_interval);
                source.retries += 1;
                source.due_at = Some(now + delay);
            } else {
                source.due_at = None;
            }
            source.condition = SourceCondition::Retaining(reason.clone());
        }
        PollOutcome::Retained(id, reason)
    }

    fn settle(&mut self, id: SourceId, stamp: Option<FileStamp>, now: Duration) -> PollOutcome {
        let debounce = self.limits.debounce;
        if let Some(source) = self.sources.get_mut(&id) {
            source.probe = stamp;
            source.due_at = Some(now + debounce);
        }
        PollOutcome::Settling(id)
    }

    fn deny(&mut self, id: SourceId, change: DeniedChange) -> PollOutcome {
        if let Some(source) = self.sources.get_mut(&id) {
            source.clear_pending();
            source.condition = SourceCondition::Denied(change.clone());
        }
        PollOutcome::Denied(id, change)
    }

    fn poll_source(
        &mut self,
        fs: &dyn SourceFs,
        id: SourceId,
        now: Duration,
    ) -> Option<PollOutcome> {
        let max_bytes = self.limits.max_source_bytes;
        let source = self.sources.get(&id)?;
        let selected = source.selected.clone();
        let canonical = source.canonical.clone();
        let previous = source.probe;

        match fs.canonicalize(&selected) {
            Ok(resolved) if resolved == canonical => {}
            Ok(_) => return Some(self.deny(id, DeniedChange::PathSwapped)),
            Err(error) => return Some(self.retain(id, RetainReason::from_fs(error), now)),
        }
        let stamp = match fs.stamp(&canonical) {
            Ok(stamp) => stamp,
            Err(error) => return Some(self.retain(id, RetainReason::from_fs(error), now)),
        };
        if stamp.len > max_bytes {
            return Some(self.retain(id, RetainReason::TooLarge, now));
        }
        if previous != Some(stamp) {
            return Some(self.settle(id, Some(stamp), now));
        }
        let bytes = match fs.read(&canonical, max_bytes) {
            Ok(bytes) => bytes,
            Err(error) => return Some(self.retain(id, RetainReason::from_fs(error), now)),
        };
        let after = fs.stamp(&canonical).ok();
        let resolved_after = fs.canonicalize(&selected).ok();
        if resolved_after.as_ref() != Some(&canonical) {
            return Some(self.deny(id, DeniedChange::PathSwapped));
        }
        if after != Some(stamp) || bytes.len() as u64 != stamp.len {
            return Some(self.settle(id, after, now));
        }
        if bytes.is_empty() {
            return Some(self.retain(id, RetainReason::Truncated, now));
        }
        let hash = ContentHash::of(&bytes);
        let context = self.context;
        let job_id = self.next_job;
        let source = self.sources.get_mut(&id)?;
        if source.active.is_some_and(|active| active.hash == hash) {
            source.clear_pending();
            source.rejected = None;
            source.condition = SourceCondition::Current;
            return Some(PollOutcome::Unchanged(id));
        }
        if let Some((rejected, condition)) = &source.rejected
            && *rejected == hash
        {
            // The same bytes were already rejected; report the same outcome without new work.
            let condition = condition.clone();
            source.clear_pending();
            source.condition = condition.clone();
            return Some(match condition {
                SourceCondition::Denied(change) => PollOutcome::Denied(id, change),
                SourceCondition::Retaining(reason) => PollOutcome::Retained(id, reason),
                SourceCondition::Current | SourceCondition::Pending => PollOutcome::Unchanged(id),
            });
        }
        source.clear_pending();
        source.in_flight = Some((job_id, source.event_seq));
        source.outstanding += 1;
        let ticket = ReloadTicket {
            id: job_id,
            source: id,
            event_seq: source.event_seq,
            context,
            hash,
        };
        self.next_job += 1;
        self.stats.jobs += 1;
        Some(PollOutcome::Job(ReloadJob {
            ticket,
            path: canonical,
            bytes,
        }))
    }

    fn reference_check(
        &self,
        source: &WatchedSource,
        reference: &Path,
    ) -> Result<(), DeniedChange> {
        if !is_normalized(reference) {
            return Err(DeniedChange::NewReference(reference.to_path_buf()));
        }
        if let Some(hash) = self.package_containing(reference) {
            if !source.approved.iter().any(|approved| approved == reference) {
                return Err(DeniedChange::PackagedReference(hash));
            }
            return Ok(());
        }
        if source.approved.iter().any(|approved| approved == reference) {
            return Ok(());
        }
        let in_root = source
            .root
            .and_then(|root| self.roots.get(&root))
            .is_some_and(|root| {
                reference.starts_with(&root.selected) || reference.starts_with(&root.canonical)
            });
        if in_root {
            Ok(())
        } else {
            Err(DeniedChange::NewReference(reference.to_path_buf()))
        }
    }

    /// Returns a job's validation result. The candidate is adopted only when its context and
    /// event are current, it validated, and every reference is permitted.
    pub fn complete<T>(
        &mut self,
        ticket: ReloadTicket,
        result: Result<ValidatedCandidate<T>, CandidateError>,
    ) -> ReloadOutcome<T> {
        let id = ticket.source;
        let context = self.context;
        let Some(source) = self.sources.get_mut(&id) else {
            self.stats.discarded += 1;
            return ReloadOutcome::Discarded(id, DiscardCause::UnknownSource);
        };
        source.outstanding = source.outstanding.saturating_sub(1);
        let current = source.in_flight == Some((ticket.id, ticket.event_seq));
        if current {
            source.in_flight = None;
        }
        if ticket.context != context {
            self.stats.discarded += 1;
            return ReloadOutcome::Discarded(id, DiscardCause::StaleContext);
        }
        if !current || source.event_seq != ticket.event_seq {
            self.stats.discarded += 1;
            return ReloadOutcome::Discarded(id, DiscardCause::Superseded);
        }
        let candidate = match result {
            Ok(candidate) => candidate,
            Err(error) => {
                let reason = match error {
                    CandidateError::Incomplete => RetainReason::Incomplete,
                    CandidateError::Invalid(message) => RetainReason::Invalid(message),
                };
                source.condition = SourceCondition::Retaining(reason.clone());
                source.rejected = Some((ticket.hash, source.condition.clone()));
                return ReloadOutcome::Retained(id, reason);
            }
        };
        let source = &self.sources[&id];
        let denial = if candidate.references.len() > self.limits.max_references {
            Some(DeniedChange::TooManyReferences)
        } else {
            candidate
                .references
                .iter()
                .find_map(|reference| self.reference_check(source, reference).err())
        };
        let source = self.sources.get_mut(&id).expect("source checked above");
        if let Some(change) = denial {
            source.condition = SourceCondition::Denied(change.clone());
            source.rejected = Some((ticket.hash, source.condition.clone()));
            return ReloadOutcome::Denied(id, change);
        }
        let generation = source.active.map_or(1, |active| active.generation + 1);
        source.active = Some(ActiveSource {
            generation,
            hash: ticket.hash,
        });
        source.rejected = None;
        source.condition = SourceCondition::Current;
        self.stats.adopted += 1;
        ReloadOutcome::Adopted(Adoption {
            source: id,
            generation,
            hash: ticket.hash,
            context,
            payload: candidate.payload,
        })
    }

    /// Returns a job that could not be validated (for example its worker was cancelled). The
    /// source is re-probed after one quiet period if the job was current.
    pub fn abandon(&mut self, ticket: ReloadTicket, now: Duration) {
        let debounce = self.limits.debounce;
        if let Some(source) = self.sources.get_mut(&ticket.source) {
            source.outstanding = source.outstanding.saturating_sub(1);
            if source.in_flight == Some((ticket.id, ticket.event_seq)) {
                source.in_flight = None;
                if ticket.context == self.context && source.due_at.is_none() {
                    source.due_at = Some(now + debounce);
                    source.condition = SourceCondition::Pending;
                }
            }
        }
    }
}
