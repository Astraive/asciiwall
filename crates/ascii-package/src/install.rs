//! Immutable package commit with identity, conflict and rollback receipts (PKG-008).
//!
//! [`import_archive`] composes the earlier phases (preflight, private staging, streamed
//! integrity, manifest/scene semantics, restricted-resource validation) and only then
//! commits. Nothing here applies artwork, changes assignments, indexes the library or
//! touches the network; the library index stays rebuildable from the committed trees.
//!
//! # Layout
//!
//! ```text
//! <library>/.staging/<id>/        private, app-owned staging (PKG-006)
//! <library>/.locks/commit.lock    short critical section around the commit
//! <library>/packages/<sha256>/    immutable committed tree, content addressed by the
//!                                 SHA-256 of the complete archive
//!   manifest.json, assets/...     the extracted package bytes
//!   ASCIIWALL-RECEIPT.json        the receipt, written before the tree is renamed
//! ```
//!
//! The receipt filename contains upper-case letters, which no portable package path may
//! contain, so an archive can never collide with or forge it.
//!
//! # Linearization point
//!
//! The commit is the single atomic directory rename `.staging/<id>` to
//! `packages/<sha256>` performed while holding the commit lock. The receipt is part of
//! the renamed tree, so a tree is visible if and only if its receipt is. Before the
//! rename every failure (cancellation, disk full, I/O, hook-injected fault) removes the
//! owned staging tree and installs nothing. After the rename the import is committed:
//! cancellation and later (index handoff) failures can no longer fail it and the caller
//! receives the committed receipt. The rename never replaces a non-empty directory, so
//! existing package bytes are never overwritten, also across processes.
//!
//! # Identity
//!
//! The same ID, version and archive hash is a deduplication and returns the stored
//! receipt after re-verifying the installed bytes against it (a corrupt or user-edited
//! tree is never trusted as a cached result and is never replaced). The same ID and
//! version with a different hash is an `import.identity_conflict`; a local variant must
//! be re-identified with a new ID or version before import. Distinct versions coexist.
//! The decision is made by the shared `ascii_core` release-identity rule: both trees are
//! mapped to [`PackageRelease`] descriptors ([`release_descriptor`]) and
//! [`PackageRelease::conflict_with`] must return no conflict; the resulting
//! [`ReleaseConflict`] is attached to the error as `release_conflict`.
//!
//! # Receipt integration
//!
//! The library index (LIBAPP-001) consumes an [`ImportReceipt`] through
//! `Library::install_receipt(&receipt)`. The handoff is idempotent: the receipt names the
//! committed location, pin (`id`, `version`, `archive_sha256`) and inventory, and
//! [`verify_installed`] replays the verification. A crash between commit and handoff is
//! repaired by [`recover_library`], which reports every committed tree so the index can be
//! rebuilt from package bytes. Import is not Apply; assignments are untouched.

use std::{
    collections::BTreeSet,
    fmt, fs,
    io::{self, Read, SeekFrom},
    path::{Path, PathBuf},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use ascii_core::{ContentDigest, PackageId, PackageRelease, PackageVersion, ReleaseConflict};
use ascii_media::{MediaOrigin, ReadSeek};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    AssetInventory, CancelToken, ErrorKind, ExtractError, ExtractErrorCode, ExtractOptions,
    HostProfile, InProcessDecoder, InventoryEntry, MANIFEST_PATH, Manifest, PackageFacts,
    ResourceOptions, ResourceWorker, Scene, Source, StagedPackage, StagingDir, StagingError, Trust,
    cleanup_abandoned_staging, evaluate_compatibility, extract_archive, validate_graph,
    validate_manifest, validate_scene, validate_scene_features, validate_scene_source_refs,
    validate_staged_resources,
};

/// Name of the receipt inside a committed tree (never a valid portable package path).
pub const RECEIPT_FILE: &str = "ASCIIWALL-RECEIPT.json";
const PACKAGES_DIR: &str = "packages";
const LOCKS_DIR: &str = ".locks";
const LOCK_FILE: &str = "commit.lock";
const MAX_RECEIPT_BYTES: u64 = 4 * 1024 * 1024;
const LOCK_TIMEOUT: Duration = Duration::from_secs(30);
const HASH_BUFFER: usize = 64 * 1024;
const MAX_DISPLAY_CHARS: usize = 200;
const MAX_REASONS: usize = 16;

/// Ordered validation and commit phases; also the fault-injection points.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImportPhase {
    /// Outer archive digest computed.
    Preflight,
    /// Archive extracted into private staging with streamed integrity checks.
    Staged,
    /// Manifest, scene and restricted-resource validation passed.
    Validated,
    /// Commit lock held; the next step is the atomic rename.
    BeforeCommit,
    /// The rename succeeded: the import is committed.
    AfterCommit,
    /// The receipt is ready for the library index handoff.
    IndexHandoff,
}

impl ImportPhase {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Preflight => "preflight",
            Self::Staged => "stage",
            Self::Validated => "validate",
            Self::BeforeCommit => "before-commit",
            Self::AfterCommit => "commit",
            Self::IndexHandoff => "index-handoff",
        }
    }
}

/// A fault a [`ImportHook`] can inject at a phase.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FaultAction {
    Continue,
    /// Behaves as if the caller cancelled at this point.
    Cancel,
    DiskFull,
    Io,
}

/// Test and diagnostics hook invoked at each [`ImportPhase`]. Faults injected at
/// `AfterCommit` and `IndexHandoff` cannot undo a committed import and are ignored.
pub type ImportHook = Arc<dyn Fn(ImportPhase) -> FaultAction + Send + Sync>;

/// Read-only view of an external release store (for example the library index) consulted
/// under the commit lock just before the commit rename. Given a manifest `(id, version)`
/// it returns the archive SHA-256 the store already records for that exact identity, if
/// any. A different digest is an [`ImportErrorCode::IdentityConflict`] decided by the
/// shared `ascii_core` rule, so a store entry is never silently replaced either.
pub type IdentityGuard = Arc<dyn Fn(&str, &str) -> Option<String> + Send + Sync>;

/// Stable import failure codes (`import.*`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImportErrorCode {
    Cancelled,
    Io,
    DiskFull,
    /// Preflight or extraction refused the archive; `location` carries the sub-code.
    Archive,
    Manifest,
    Scene,
    /// SDK-010: a scene 1.4 program failed the verifier or the budget preflight in staging;
    /// the message names the program.
    Program,
    Resources,
    /// Same ID and version already installed with a different archive hash.
    IdentityConflict,
    /// An installed tree does not match its receipt.
    InstalledCorrupt,
    /// The archive changed while it was being read.
    SourceChanged,
    Confinement,
    /// The commit lock could not be acquired in time.
    Locked,
    /// The library root is not a plain directory.
    UntrustedRoot,
}

impl ImportErrorCode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cancelled => "import.cancelled",
            Self::Io => "import.io",
            Self::DiskFull => "import.disk_full",
            Self::Archive => "import.archive",
            Self::Manifest => "import.manifest",
            Self::Scene => "import.scene",
            Self::Program => "import.program",
            Self::Resources => "import.resources",
            Self::IdentityConflict => "import.identity_conflict",
            Self::InstalledCorrupt => "import.installed_corrupt",
            Self::SourceChanged => "import.source_changed",
            Self::Confinement => "import.confinement",
            Self::Locked => "import.locked",
            Self::UntrustedRoot => "import.untrusted_root",
        }
    }

    /// Fixed, user-facing next step.
    #[must_use]
    pub const fn action(self) -> &'static str {
        match self {
            Self::Cancelled => "Start the import again when ready.",
            Self::Io => "Check that the file and the library folder are readable, then retry.",
            Self::DiskFull => "Free disk space and retry; the library was not changed.",
            Self::Archive => "The file is not a valid package; obtain a new copy.",
            Self::Manifest | Self::Scene => {
                "The package is invalid; ask its author for a corrected version."
            }
            Self::Program => {
                "A scene program failed verification; the package was not installed and the \
                 current wallpaper is unchanged. Ask its author for a corrected version."
            }
            Self::Resources => "A packaged file failed validation; the package was not installed.",
            Self::IdentityConflict => {
                "A different package already uses this ID and version; keep the installed one \
                 or re-identify the new package with a new ID or version."
            }
            Self::InstalledCorrupt => {
                "The installed copy is damaged; remove it from the library, then import again."
            }
            Self::SourceChanged => "The file changed while reading; copy it locally and retry.",
            Self::Confinement => "The library folder was modified during import; retry.",
            Self::Locked => "Another import is finishing; retry shortly.",
            Self::UntrustedRoot => "Choose a regular, non-linked library folder.",
        }
    }
}

/// Typed import failure: stable code, bounded display-escaped location and message, and a
/// fixed next action. Never carries a filesystem path or package-controlled text.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ImportError {
    pub code: ImportErrorCode,
    pub location: String,
    pub message: String,
    pub action: &'static str,
    /// For [`ImportErrorCode::IdentityConflict`]: the stored and proposed release
    /// descriptors that the shared `ascii_core` identity rule found in conflict.
    pub release_conflict: Option<Box<ReleaseConflict>>,
}

impl fmt::Display for ImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} at {}: {} ({})",
            self.code.as_str(),
            self.location,
            self.message,
            self.action
        )
    }
}

impl std::error::Error for ImportError {}

fn bounded(text: &str, max: usize) -> String {
    text.chars()
        .filter(|c| c.is_ascii_graphic() || *c == ' ')
        .take(max)
        .collect()
}

fn err(code: ImportErrorCode, location: &str, message: &str) -> ImportError {
    ImportError {
        code,
        location: bounded(location, 80),
        message: bounded(message, 160),
        action: code.action(),
        release_conflict: None,
    }
}

fn io_err(error: &io::Error, location: &str) -> ImportError {
    if crate::staging::is_disk_full(error) {
        err(ImportErrorCode::DiskFull, location, "storage full")
    } else {
        err(ImportErrorCode::Io, location, "input/output failure")
    }
}

impl From<ExtractError> for ImportError {
    fn from(error: ExtractError) -> Self {
        let code = match error.code {
            ExtractErrorCode::Cancelled => ImportErrorCode::Cancelled,
            ExtractErrorCode::DiskFull => ImportErrorCode::DiskFull,
            ExtractErrorCode::Io => ImportErrorCode::Io,
            ExtractErrorCode::Confinement => ImportErrorCode::Confinement,
            _ => ImportErrorCode::Archive,
        };
        let sub = error.archive_code.map_or_else(
            || error.code.as_str().to_owned(),
            |archive| archive.as_str().to_owned(),
        );
        err(code, &sub, &error.message)
    }
}

impl From<StagingError> for ImportError {
    fn from(error: StagingError) -> Self {
        match error {
            StagingError::DiskFull => err(ImportErrorCode::DiskFull, "$", "storage full"),
            StagingError::Io(e) => io_err(&e, "$"),
            StagingError::UntrustedRoot(_) => {
                err(ImportErrorCode::UntrustedRoot, "$", "library root rejected")
            }
            _ => err(
                ImportErrorCode::Confinement,
                "$",
                "staging component was substituted or is not app-owned",
            ),
        }
    }
}

/// Escapes control, bidirectional-override and invisible formatting characters and bounds
/// the length so package-controlled text is safe to display.
#[must_use]
pub fn display_safe(text: &str) -> String {
    let mut out = String::new();
    for (count, c) in text.chars().enumerate() {
        if count >= MAX_DISPLAY_CHARS {
            out.push('\u{2026}');
            break;
        }
        let invisible = c.is_control()
            || matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}');
        if invisible {
            out.push_str(&format!("\\u{{{:04x}}}", c as u32));
        } else {
            out.push(c);
        }
    }
    out
}

/// A trusted library root directory.
#[derive(Clone, Debug)]
pub struct LibraryRoot {
    path: PathBuf,
}

impl LibraryRoot {
    /// Opens an existing library folder; a link or non-directory is refused.
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, ImportError> {
        let path = path.into();
        let meta = fs::symlink_metadata(&path)
            .map_err(|_| err(ImportErrorCode::UntrustedRoot, "$", "library root missing"))?;
        if !meta.is_dir() || is_link(&meta) {
            return Err(err(
                ImportErrorCode::UntrustedRoot,
                "$",
                "library root is not a plain directory",
            ));
        }
        Ok(Self { path })
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn packages(&self) -> PathBuf {
        self.path.join(PACKAGES_DIR)
    }

    pub(crate) fn package_dir(&self, sha256: &str) -> PathBuf {
        self.packages().join(sha256)
    }
}

fn is_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_type().is_symlink() || meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

/// Trust label of an imported package. Import can never establish verified authorship:
/// safety validation and publisher identity are separate questions.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ImportTrust {
    Unverified,
}

/// Compatibility reported separately from safety and trust. The reasons are the debug
/// names of the compatibility algorithm's reasons, bounded and ASCII.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CompatibilitySummary {
    /// `false` when no host profile was supplied; the other fields are then empty.
    pub evaluated: bool,
    pub stored: String,
    pub activation: String,
    pub reasons: Vec<String>,
}

/// Safe pre-import metadata: display-escaped and bounded. Author names are claims only.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PackageMetadata {
    pub id: String,
    pub version: String,
    pub name: String,
    pub claimed_authors: Vec<String>,
    /// `local-file`: a user-selected local archive. No remote fetch ever occurs.
    pub source_origin: String,
    /// `scene`, `image`, `video`, `ascii-clip` or `rendered-video`.
    pub source_kind: String,
    pub archive_size: u64,
    pub license: String,
    pub required_capabilities: Vec<String>,
    pub optional_capabilities: Vec<String>,
    pub compatibility: CompatibilitySummary,
    pub trust: ImportTrust,
    /// The manifest declares provenance (derivation) claims; they are not verified.
    pub provenance_claimed: bool,
}

impl PackageMetadata {
    /// Label for the import panel: the author is a claim, never a verified identity.
    #[must_use]
    pub fn author_label(&self) -> String {
        format!(
            "Claimed author (unverified): {}",
            if self.claimed_authors.is_empty() {
                "none".to_owned()
            } else {
                self.claimed_authors.join(", ")
            }
        )
    }
}

/// One file of the committed inventory.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReceiptFile {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

/// Deterministic record of a committed import. Contains no timestamps or local paths, so
/// every caller importing the same archive receives an equal receipt.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ImportReceipt {
    pub receipt_version: u32,
    /// Lowercase hex SHA-256 of the complete external archive; never stored in the manifest.
    pub archive_sha256: String,
    pub metadata: PackageMetadata,
    /// Library-relative location of the immutable tree.
    pub location: String,
    pub files: Vec<ReceiptFile>,
    /// Isolation reported by the resource worker (`confined`, `reduced-isolation`, ...).
    pub resource_isolation: String,
    pub decoded_bytes: u64,
    pub worker_calls: u32,
    pub confinement: String,
    /// Phases completed, in order.
    pub phase_trace: Vec<String>,
}

impl ImportReceipt {
    /// The `ascii_core` release descriptor of this committed tree; see
    /// [`release_descriptor`]. `None` only for a receipt whose digest is not 64 hex digits.
    #[must_use]
    pub fn release(&self) -> Option<PackageRelease> {
        release_descriptor(
            &self.metadata.id,
            &self.metadata.version,
            &self.archive_sha256,
        )
    }

    /// The exact installed identity assignments pin.
    #[must_use]
    pub fn pin(&self) -> (&str, &str, &str) {
        (
            &self.metadata.id,
            &self.metadata.version,
            &self.archive_sha256,
        )
    }
}

/// Whether the call installed the tree or found it already installed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImportDisposition {
    Installed,
    /// Identical ID, version and hash was already committed (or won a concurrent race).
    Deduplicated,
}

/// A receipt and how it was obtained.
#[derive(Clone, Debug)]
pub struct ImportOutcome {
    pub receipt: ImportReceipt,
    pub disposition: ImportDisposition,
}

/// Import configuration. The defaults validate with the in-process bounded decoders for
/// a user-selected local file and evaluate no host compatibility.
#[derive(Clone)]
pub struct ImportOptions {
    pub extract: ExtractOptions,
    pub resources: ResourceOptions,
    pub worker: Arc<dyn ResourceWorker>,
    pub origin: MediaOrigin,
    /// Host profile for the separately reported compatibility summary.
    pub host: Option<Arc<HostProfile>>,
    pub hook: Option<ImportHook>,
    /// External store consulted for identity conflicts before the commit rename.
    pub identity_guard: Option<IdentityGuard>,
    pub lock_timeout: Duration,
}

impl Default for ImportOptions {
    fn default() -> Self {
        Self {
            extract: ExtractOptions::default(),
            resources: ResourceOptions::default(),
            worker: Arc::new(InProcessDecoder::new()),
            origin: MediaOrigin::Trusted,
            host: None,
            hook: None,
            identity_guard: None,
            lock_timeout: LOCK_TIMEOUT,
        }
    }
}

struct Run<'a> {
    cancel: &'a CancelToken,
    options: &'a ImportOptions,
}

impl Run<'_> {
    fn check(&self) -> Result<(), ImportError> {
        if self.cancel.is_cancelled() {
            return Err(err(ImportErrorCode::Cancelled, "$", "import cancelled"));
        }
        Ok(())
    }

    /// Calls the hook; returns an error for faults that may still abort the import.
    fn phase(&self, phase: ImportPhase) -> Result<(), ImportError> {
        let action = self
            .options
            .hook
            .as_ref()
            .map_or(FaultAction::Continue, |hook| hook(phase));
        match action {
            FaultAction::Continue => Ok(()),
            FaultAction::Cancel => {
                self.cancel.cancel();
                Err(err(ImportErrorCode::Cancelled, phase.as_str(), "cancelled"))
            }
            FaultAction::DiskFull => Err(err(
                ImportErrorCode::DiskFull,
                phase.as_str(),
                "storage full",
            )),
            FaultAction::Io => Err(err(
                ImportErrorCode::Io,
                phase.as_str(),
                "input/output failure",
            )),
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    use fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

fn is_digest(name: &str) -> bool {
    name.len() == 64
        && name
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Streams the complete archive through SHA-256 outside the archive.
fn outer_digest(input: &mut dyn ReadSeek, run: &Run<'_>) -> Result<(String, u64), ImportError> {
    let at = |e: io::Error| io_err(&e, "$");
    let len = input.seek(SeekFrom::End(0)).map_err(at)?;
    input.seek(SeekFrom::Start(0)).map_err(at)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0_u8; HASH_BUFFER];
    let mut remaining = len;
    while remaining > 0 {
        run.check()?;
        let want = usize::try_from(remaining.min(buf.len() as u64)).unwrap_or(buf.len());
        let n = input.read(&mut buf[..want]).map_err(at)?;
        if n == 0 {
            return Err(err(
                ImportErrorCode::SourceChanged,
                "$",
                "archive shrank during import",
            ));
        }
        hasher.update(&buf[..n]);
        remaining -= n as u64;
    }
    Ok((hex(&hasher.finalize()), len))
}

fn manifest_err(error: &crate::Error) -> ImportError {
    let code = if matches!(error.kind, ErrorKind::UnsupportedSceneVersion) {
        ImportErrorCode::Scene
    } else {
        ImportErrorCode::Manifest
    };
    err(code, &error.location, &format!("{:?}", error.kind))
}

fn source_kind(manifest: &Manifest) -> &'static str {
    match manifest.source {
        Source::Scene { .. } => "scene",
        Source::Image { .. } => "image",
        Source::Video { .. } => "video",
        Source::AsciiClip { .. } => "ascii-clip",
        Source::RenderedVideo { .. } => "rendered-video",
    }
}

fn capability_names(list: &[crate::Capability]) -> Vec<String> {
    list.iter()
        .filter_map(|c| serde_json::to_value(c).ok())
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect()
}

fn compatibility(
    options: &ImportOptions,
    manifest: &Manifest,
    scene: Option<&Scene>,
    sha: &str,
) -> CompatibilitySummary {
    let Some(host) = &options.host else {
        return CompatibilitySummary {
            evaluated: false,
            stored: String::new(),
            activation: String::new(),
            reasons: Vec::new(),
        };
    };
    let mut facts = PackageFacts::from_manifest(manifest, scene, sha);
    // Resource validation already decoded the declared fallback image.
    facts.fallback_validated = facts.fallback_path.is_some();
    let report = evaluate_compatibility(&facts, host, Trust::Unverified);
    CompatibilitySummary {
        evaluated: true,
        stored: format!("{:?}", report.stored).to_ascii_lowercase(),
        activation: format!("{:?}", report.activation).to_ascii_lowercase(),
        reasons: report
            .reasons
            .iter()
            .take(MAX_REASONS)
            .map(|r| bounded(&format!("{r:?}"), 120))
            .collect(),
    }
}

struct Prepared {
    staged: StagedPackage,
    receipt: ImportReceipt,
}

/// Runs every safety phase up to (not including) the commit. On failure the owned staging
/// tree has already been removed.
fn prepare(
    input: &mut dyn ReadSeek,
    target: &LibraryRoot,
    run: &Run<'_>,
    digest: &str,
    len: u64,
) -> Result<Prepared, ImportError> {
    let mut trace = vec!["preflight".to_owned(), "digest".to_owned()];
    let mut extract_options = run.options.extract.clone();
    extract_options.cancel = run.cancel.clone();
    let staged = extract_archive(&mut &mut *input, target.path(), &extract_options)?;
    if staged.archive_sha256() != digest || staged.archive_len() != len {
        let _ = staged.discard();
        return Err(err(
            ImportErrorCode::SourceChanged,
            "$",
            "archive changed while it was being read",
        ));
    }
    trace.push(ImportPhase::Staged.as_str().to_owned());
    match validate_staged(staged, run, digest, trace) {
        Ok(prepared) => Ok(prepared),
        Err((error, staged)) => {
            if let Some(staged) = staged {
                let _ = staged.discard();
            }
            Err(error)
        }
    }
}

type StagedFailure = (ImportError, Option<StagedPackage>);

// The staged package must travel with the error so the caller can discard it.
#[allow(clippy::result_large_err)]
fn validate_staged(
    staged: StagedPackage,
    run: &Run<'_>,
    digest: &str,
    mut trace: Vec<String>,
) -> Result<Prepared, StagedFailure> {
    if let Err(e) = run.phase(ImportPhase::Staged).and_then(|()| run.check()) {
        return Err((e, Some(staged)));
    }
    let Some(manifest_bytes) = staged.read(MANIFEST_PATH) else {
        return Err((
            err(ImportErrorCode::Manifest, "$", "manifest missing"),
            Some(staged),
        ));
    };
    let mut inventory = AssetInventory::default();
    for file in staged.files() {
        if file.path != MANIFEST_PATH {
            inventory.assets.insert(
                file.path.clone(),
                InventoryEntry {
                    size: file.size,
                    sha256: file.sha256.clone(),
                },
            );
        }
    }
    inventory.directories = staged.directories().iter().cloned().collect();
    let validated = match validate_manifest(&manifest_bytes, &inventory) {
        Ok(v) => v,
        Err(e) => return Err((manifest_err(&e), Some(staged))),
    };
    trace.push("manifest".to_owned());

    let scene = if let Source::Scene { path } = &validated.manifest.source {
        match load_scene(&staged, path, &validated.manifest) {
            Ok(scene) => {
                trace.push("scene".to_owned());
                Some(scene)
            }
            Err(e) => return Err((e, Some(staged))),
        }
    } else {
        None
    };

    // Metadata is derived before the manifest moves into resource validation.
    let manifest = validated.manifest.clone();
    let mut resource_options = run.options.resources.clone();
    resource_options.cancel = run.cancel.clone();
    let (staged, resources) = match validate_staged_resources(
        staged,
        validated,
        scene.as_ref(),
        &run.options.worker,
        run.options.origin,
        &resource_options,
    ) {
        Ok(ok) => ok,
        Err(e) => {
            // The staged package was already discarded by the validator.
            let code = if e.code == crate::ResourceErrorCode::Cancelled {
                ImportErrorCode::Cancelled
            } else {
                ImportErrorCode::Resources
            };
            return Err((err(code, &e.location, e.code.as_str()), None));
        }
    };
    trace.push("resources".to_owned());
    if let Err(e) = run.phase(ImportPhase::Validated).and_then(|()| run.check()) {
        return Err((e, Some(staged)));
    }

    let receipt = ImportReceipt {
        receipt_version: 1,
        archive_sha256: digest.to_owned(),
        metadata: PackageMetadata {
            id: display_safe(&manifest.id),
            version: display_safe(&manifest.version),
            name: display_safe(&manifest.name),
            claimed_authors: manifest
                .authors
                .iter()
                .map(|a| display_safe(&a.name))
                .collect(),
            source_origin: "local-file".to_owned(),
            source_kind: source_kind(&manifest).to_owned(),
            archive_size: staged.archive_len(),
            license: display_safe(&manifest.license),
            required_capabilities: capability_names(&manifest.capabilities.required),
            optional_capabilities: capability_names(&manifest.capabilities.optional),
            compatibility: compatibility(run.options, &manifest, scene.as_ref(), digest),
            trust: ImportTrust::Unverified,
            provenance_claimed: manifest.provenance.is_some(),
        },
        location: format!("{PACKAGES_DIR}/{digest}"),
        files: staged
            .files()
            .iter()
            .map(|f| ReceiptFile {
                path: f.path.clone(),
                size: f.size,
                sha256: f.sha256.clone(),
            })
            .collect(),
        resource_isolation: format!("{:?}", resources.evidence.isolation).to_ascii_lowercase(),
        decoded_bytes: resources.evidence.decoded_bytes,
        worker_calls: resources.evidence.worker_calls,
        confinement: staged.confinement().primitive().to_owned(),
        phase_trace: {
            trace.push("commit".to_owned());
            trace
        },
    };
    Ok(Prepared { staged, receipt })
}

fn load_scene(
    staged: &StagedPackage,
    path: &str,
    manifest: &Manifest,
) -> Result<Scene, ImportError> {
    let bytes = staged
        .read(path)
        .ok_or_else(|| err(ImportErrorCode::Scene, "$.source", "scene file missing"))?;
    let scene = validate_scene(&bytes).map_err(|e| {
        if e.kind == crate::ErrorKind::ProgramRejected {
            // The verifier's message names the program and ends with its stable code.
            err(ImportErrorCode::Program, &e.location, &e.message)
        } else {
            err(
                ImportErrorCode::Scene,
                &e.location,
                &format!("{:?}", e.kind),
            )
        }
    })?;
    validate_graph(&scene).map_err(|_| err(ImportErrorCode::Scene, "$.nodes", "invalid graph"))?;
    validate_scene_source_refs(&scene, manifest).map_err(|_| {
        err(
            ImportErrorCode::Scene,
            "$.nodes",
            "unresolved source reference",
        )
    })?;
    validate_scene_features(&scene, manifest)
        .map_err(|_| err(ImportErrorCode::Scene, "$", "undeclared engine feature"))?;
    Ok(scene)
}

#[cfg(windows)]
fn lock_contended(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::AlreadyExists | io::ErrorKind::PermissionDenied
    ) || matches!(error.raw_os_error(), Some(5 | 32 | 80))
}

/// The returned file keeps the commit lock until close, even on process abort.
fn acquire_commit_lock(target: &LibraryRoot, run: &Run<'_>) -> Result<fs::File, ImportError> {
    let dir = target.path().join(LOCKS_DIR);
    match fs::create_dir(&dir) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(io_err(&e, "lock")),
    }
    let meta = fs::symlink_metadata(&dir).map_err(|e| io_err(&e, "lock"))?;
    if is_link(&meta) || !meta.is_dir() {
        return Err(err(
            ImportErrorCode::Confinement,
            "lock",
            "lock folder is not a plain directory",
        ));
    }

    let path = dir.join(LOCK_FILE);
    let started = Instant::now();
    run.check()?;
    match fs::symlink_metadata(&path) {
        Ok(meta) if !is_link(&meta) && meta.is_file() => {}
        Ok(_) => {
            return Err(err(
                ImportErrorCode::Confinement,
                "lock",
                "commit lock is not a regular file",
            ));
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        // An exclusive Windows handle can prevent inspecting the file. The
        // create-new open below still cannot open an existing file or link.
        #[cfg(windows)]
        Err(e) if lock_contended(&e) => {}
        Err(e) => return Err(io_err(&e, "lock")),
    }

    let mut options = fs::OpenOptions::new();
    options.write(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // GENERIC_WRITE | DELETE, no sharing, FILE_FLAG_DELETE_ON_CLOSE.
        options
            .create_new(true)
            .access_mode(0x4000_0000 | 0x0001_0000)
            .share_mode(0)
            .custom_flags(0x0400_0000);
    }
    #[cfg(not(windows))]
    let file = options
        // Keep the inode: unlinking would let callers lock different files.
        .create(true)
        .truncate(false)
        .open(&path)
        .map_err(|e| io_err(&e, "lock"))?;

    loop {
        #[cfg(windows)]
        match options.open(&path) {
            Ok(file) => return Ok(file),
            Err(e) if lock_contended(&e) => {}
            Err(e) => return Err(io_err(&e, "lock")),
        }
        #[cfg(not(windows))]
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(fs::TryLockError::WouldBlock) => {}
            Err(fs::TryLockError::Error(e)) => return Err(io_err(&e, "lock")),
        }

        if started.elapsed() >= run.options.lock_timeout {
            return Err(err(ImportErrorCode::Locked, "lock", "commit lock busy"));
        }
        thread::sleep(Duration::from_millis(5));
        run.check()?;
    }
}

fn read_receipt(dir: &Path) -> Result<ImportReceipt, ImportError> {
    let corrupt = |what: &str| err(ImportErrorCode::InstalledCorrupt, "receipt", what);
    let path = dir.join(RECEIPT_FILE);
    let meta = fs::symlink_metadata(&path).map_err(|_| corrupt("receipt missing"))?;
    if is_link(&meta) || !meta.is_file() || meta.len() > MAX_RECEIPT_BYTES {
        return Err(corrupt("receipt is not a plain bounded file"));
    }
    let bytes = fs::read(&path).map_err(|_| corrupt("receipt unreadable"))?;
    serde_json::from_slice(&bytes).map_err(|_| corrupt("receipt is malformed"))
}

fn hash_file(path: &Path, expected: u64) -> io::Result<String> {
    let mut hasher = Sha256::new();
    let mut file = fs::File::open(path)?;
    let mut buf = vec![0_u8; HASH_BUFFER];
    let mut total = 0_u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > expected {
            return Err(io::Error::other("file grew"));
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex(&hasher.finalize()))
}

fn walk(dir: &Path, prefix: &str, out: &mut BTreeSet<String>) -> Result<(), ImportError> {
    let corrupt = |what: &str| err(ImportErrorCode::InstalledCorrupt, "tree", what);
    for entry in fs::read_dir(dir).map_err(|_| corrupt("directory unreadable"))? {
        let entry = entry.map_err(|_| corrupt("directory unreadable"))?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| corrupt("non-UTF-8 entry"))?;
        let rel = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let meta = fs::symlink_metadata(entry.path()).map_err(|_| corrupt("entry unreadable"))?;
        if is_link(&meta) {
            return Err(corrupt("link inside installed tree"));
        }
        if meta.is_dir() {
            walk(&entry.path(), &rel, out)?;
        } else if meta.is_file() {
            out.insert(rel);
        } else {
            return Err(corrupt("special file inside installed tree"));
        }
    }
    Ok(())
}

/// Loads the receipt of the committed tree for `archive_sha256` and re-verifies every
/// inventoried byte against it. A tree that was edited, truncated, extended or replaced
/// is reported as `import.installed_corrupt` and is never trusted as a cached result.
/// Replaying a complete receipt is idempotent and writes nothing.
pub fn verify_installed(
    target: &LibraryRoot,
    archive_sha256: &str,
) -> Result<ImportReceipt, ImportError> {
    if !is_digest(archive_sha256) {
        return Err(err(
            ImportErrorCode::InstalledCorrupt,
            "$",
            "invalid digest",
        ));
    }
    let dir = target.package_dir(archive_sha256);
    let meta = fs::symlink_metadata(&dir)
        .map_err(|_| err(ImportErrorCode::InstalledCorrupt, "tree", "not installed"))?;
    if is_link(&meta) || !meta.is_dir() {
        return Err(err(
            ImportErrorCode::InstalledCorrupt,
            "tree",
            "installed location is not a plain directory",
        ));
    }
    let receipt = read_receipt(&dir)?;
    if receipt.archive_sha256 != archive_sha256 {
        return Err(err(
            ImportErrorCode::InstalledCorrupt,
            "receipt",
            "receipt digest does not match its location",
        ));
    }
    let mut present = BTreeSet::new();
    walk(&dir, "", &mut present)?;
    present.remove(RECEIPT_FILE);
    let expected: BTreeSet<&str> = receipt.files.iter().map(|f| f.path.as_str()).collect();
    if present.len() != expected.len() || !present.iter().all(|p| expected.contains(p.as_str())) {
        return Err(err(
            ImportErrorCode::InstalledCorrupt,
            "tree",
            "file set differs from the receipt",
        ));
    }
    for file in &receipt.files {
        let path = dir.join(&file.path);
        match hash_file(&path, file.size) {
            Ok(hash) if hash == file.sha256 => {}
            _ => {
                return Err(err(
                    ImportErrorCode::InstalledCorrupt,
                    "tree",
                    "installed bytes differ from the receipt",
                ));
            }
        }
        if fs::metadata(&path).map(|m| m.len()).ok() != Some(file.size) {
            return Err(err(
                ImportErrorCode::InstalledCorrupt,
                "tree",
                "installed size differs from the receipt",
            ));
        }
    }
    Ok(receipt)
}

const PACKAGE_ID_DOMAIN: &[u8] = b"asciiwall/package-id/v1\0";
const PACKAGE_VERSION_DOMAIN: &[u8] = b"asciiwall/package-version/v1\0";

/// Maps a package's manifest identity and archive digest onto the fixed-width
/// `ascii_core` release descriptor used by the shared immutability rule
/// ([`PackageRelease::conflict_with`]).
///
/// * `PackageId` is the first 16 bytes of `SHA-256("asciiwall/package-id/v1\0" || id)`.
/// * `PackageVersion` is a stable 32-bit key: the first 4 bytes (big endian) of
///   `SHA-256("asciiwall/package-version/v1\0" || id || "\0" || version)`. It is an
///   equality key for one package's version string, not a semantic-version ordering.
/// * `ContentDigest` is the SHA-256 of the complete archive.
///
/// The all-zero values reserved by `ascii_core` are remapped to one, so every valid
/// input yields a descriptor. Returns `None` when `archive_sha256` is not 64 lowercase
/// hex digits.
#[must_use]
pub fn release_descriptor(id: &str, version: &str, archive_sha256: &str) -> Option<PackageRelease> {
    if !is_digest(archive_sha256) {
        return None;
    }
    let mut digest = [0u8; 32];
    for (index, slot) in digest.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&archive_sha256[index * 2..index * 2 + 2], 16).ok()?;
    }
    let id_hash = Sha256::new()
        .chain_update(PACKAGE_ID_DOMAIN)
        .chain_update(id.as_bytes())
        .finalize();
    let mut id_bytes = [0u8; 16];
    id_bytes.copy_from_slice(&id_hash[..16]);
    if id_bytes == [0; 16] {
        id_bytes[15] = 1;
    }
    let version_hash = Sha256::new()
        .chain_update(PACKAGE_VERSION_DOMAIN)
        .chain_update(id.as_bytes())
        .chain_update([0])
        .chain_update(version.as_bytes())
        .finalize();
    let version_key = u32::from_be_bytes([
        version_hash[0],
        version_hash[1],
        version_hash[2],
        version_hash[3],
    ])
    .max(1);
    Some(PackageRelease::new(
        PackageId::new(id_bytes).ok()?,
        PackageVersion::new(version_key).ok()?,
        ContentDigest::new(digest),
    ))
}

/// Finds a committed package with the same ID and version but another archive hash.
/// The verdict comes from [`PackageRelease::conflict_with`] over both descriptors.
fn find_identity_conflict(
    target: &LibraryRoot,
    receipt: &ImportReceipt,
) -> Result<(), ImportError> {
    let Ok(entries) = fs::read_dir(target.packages()) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !is_digest(&name) || name == receipt.archive_sha256 {
            continue;
        }
        let Ok(other) = read_receipt(&entry.path()) else {
            continue;
        };
        if other.archive_sha256 != name
            || other.metadata.id != receipt.metadata.id
            || other.metadata.version != receipt.metadata.version
        {
            continue;
        }
        let (Some(stored), Some(proposed)) = (other.release(), receipt.release()) else {
            continue;
        };
        if let Some(conflict) = stored.conflict_with(proposed) {
            let mut error = err(
                ImportErrorCode::IdentityConflict,
                "$.version",
                "same ID and version with a different archive hash",
            );
            error.release_conflict = Some(Box::new(conflict));
            return Err(error);
        }
    }
    Ok(())
}

/// Applies the caller's [`IdentityGuard`] with the same release-identity rule.
fn check_identity_guard(guard: &IdentityGuard, receipt: &ImportReceipt) -> Result<(), ImportError> {
    let Some(stored_sha) = guard(&receipt.metadata.id, &receipt.metadata.version) else {
        return Ok(());
    };
    let conflict_error = |conflict: Option<ReleaseConflict>| {
        let mut error = err(
            ImportErrorCode::IdentityConflict,
            "$.version",
            "same ID and version already recorded with a different archive hash",
        );
        error.release_conflict = conflict.map(Box::new);
        error
    };
    let stored = release_descriptor(&receipt.metadata.id, &receipt.metadata.version, &stored_sha);
    match (stored, receipt.release()) {
        (Some(stored), Some(proposed)) => match stored.conflict_with(proposed) {
            None => Ok(()),
            conflict => Err(conflict_error(conflict)),
        },
        // An unreadable stored digest cannot be proven equal: refuse rather than replace.
        _ => Err(conflict_error(None)),
    }
}

fn ensure_packages_dir(target: &LibraryRoot) -> Result<(), ImportError> {
    let dir = target.packages();
    match fs::create_dir(&dir) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(io_err(&e, "packages")),
    }
    let meta = fs::symlink_metadata(&dir).map_err(|e| io_err(&e, "packages"))?;
    if is_link(&meta) || !meta.is_dir() {
        return Err(err(
            ImportErrorCode::Confinement,
            "packages",
            "packages folder is not a plain directory",
        ));
    }
    Ok(())
}

/// Imports a local archive and returns only the receipt. See [`import_archive_detailed`].
pub fn import_archive(
    input: &mut dyn ReadSeek,
    target: &LibraryRoot,
    cancel: &CancelToken,
) -> Result<ImportReceipt, ImportError> {
    import_archive_detailed(input, target, cancel, &ImportOptions::default())
        .map(|outcome| outcome.receipt)
}

/// Validates then commits `input` as an immutable package. See the module documentation
/// for the linearization point and identity rules. Never applies artwork, changes
/// assignments, indexes the library or uses the network.
pub fn import_archive_detailed(
    input: &mut dyn ReadSeek,
    target: &LibraryRoot,
    cancel: &CancelToken,
    options: &ImportOptions,
) -> Result<ImportOutcome, ImportError> {
    let run = Run { cancel, options };
    run.check()?;
    let (digest, len) = outer_digest(input, &run)?;
    run.phase(ImportPhase::Preflight)?;

    // Skip repeated decoding only when the prior install still verifies against its receipt.
    if target.package_dir(&digest).exists() {
        let receipt = verify_installed(target, &digest)?;
        return Ok(ImportOutcome {
            receipt,
            disposition: ImportDisposition::Deduplicated,
        });
    }

    let prepared = prepare(input, target, &run, &digest, len)?;
    commit(target, &run, prepared)
}

fn commit(
    target: &LibraryRoot,
    run: &Run<'_>,
    prepared: Prepared,
) -> Result<ImportOutcome, ImportError> {
    let Prepared { staged, receipt } = prepared;
    let mut staging = staged.into_staging();
    match commit_inner(target, run, &receipt, &mut staging) {
        Ok(disposition) => {
            let _ = run.phase(ImportPhase::IndexHandoff);
            let receipt = if disposition == ImportDisposition::Deduplicated {
                verify_installed(target, &receipt.archive_sha256)?
            } else {
                receipt
            };
            Ok(ImportOutcome {
                receipt,
                disposition,
            })
        }
        Err(error) => {
            // Removes only the verified owned staging tree; nothing was installed.
            let _ = staging.discard();
            Err(error)
        }
    }
}

fn commit_inner(
    target: &LibraryRoot,
    run: &Run<'_>,
    receipt: &ImportReceipt,
    staging: &mut StagingDir,
) -> Result<ImportDisposition, ImportError> {
    let json = serde_json::to_vec_pretty(receipt).map_err(|_| {
        err(
            ImportErrorCode::Io,
            "receipt",
            "receipt could not be encoded",
        )
    })?;
    {
        use io::Write as _;
        let mut file = staging.create_file(RECEIPT_FILE)?;
        file.write_all(&json)
            .and_then(|()| file.sync_all())
            .map_err(|e| io_err(&e, "receipt"))?;
    }
    ensure_packages_dir(target)?;
    let _lock = acquire_commit_lock(target, run)?;
    run.phase(ImportPhase::BeforeCommit)?;
    run.check()?;

    let dest = target.package_dir(&receipt.archive_sha256);
    if dest.exists() {
        // Lost a race with an identical import: its tree is the one immutable install.
        verify_installed(target, &receipt.archive_sha256)?;
        return Ok(ImportDisposition::Deduplicated);
    }
    find_identity_conflict(target, receipt)?;
    if let Some(guard) = &run.options.identity_guard {
        check_identity_guard(guard, receipt)?;
    }
    // Linearization point: after this rename the import is committed.
    staging.commit_rename(&dest).map_err(|e| match e {
        StagingError::Io(io) => io_err(&io, "commit"),
        other => ImportError::from(other),
    })?;
    let _ = run.phase(ImportPhase::AfterCommit);
    Ok(ImportDisposition::Installed)
}

/// Runs every safety phase and reports safe pre-import metadata without committing
/// anything; the staging tree is removed afterwards.
pub fn preview_archive(
    input: &mut dyn ReadSeek,
    target: &LibraryRoot,
    cancel: &CancelToken,
    options: &ImportOptions,
) -> Result<PackageMetadata, ImportError> {
    let run = Run { cancel, options };
    run.check()?;
    let (digest, len) = outer_digest(input, &run)?;
    let prepared = prepare(input, target, &run, &digest, len)?;
    let _ = prepared.staged.discard();
    Ok(prepared.receipt.metadata)
}

/// Result of [`recover_library`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RecoveryReport {
    /// Digests of committed trees that verify against their receipts.
    pub committed: Vec<String>,
    /// Digests of trees that exist but fail verification. Never modified or removed.
    pub damaged: Vec<String>,
    /// Verified owned abandoned staging directories that were removed.
    pub abandoned_staging_removed: usize,
}

/// Crash recovery: distinguishes committed trees (receipt present and verified) from
/// incomplete owned staging. Only verified owned abandoned staging is removed; committed
/// and damaged package trees are reported, never deleted. Call when no import is running.
pub fn recover_library(target: &LibraryRoot) -> Result<RecoveryReport, ImportError> {
    let mut report = RecoveryReport {
        abandoned_staging_removed: cleanup_abandoned_staging(target.path())?,
        ..RecoveryReport::default()
    };
    if let Ok(entries) = fs::read_dir(target.packages()) {
        for entry in entries.flatten() {
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if !is_digest(&name) {
                continue;
            }
            if verify_installed(target, &name).is_ok() {
                report.committed.push(name);
            } else {
                report.damaged.push(name);
            }
        }
    }
    report.committed.sort();
    report.damaged.sort();
    Ok(report)
}
