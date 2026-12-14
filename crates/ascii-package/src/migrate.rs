//! Provenance-preserving package migration (PKG-011).
//!
//! A migration never edits an installed tree. It reads one verified immutable install,
//! builds a *new* archive whose manifest records the exact base (`id`, `version`,
//! archive SHA-256) and a human-readable change note, and installs that archive through
//! the normal importer. The derived variant therefore appears only after the same
//! validation as any import, under a different version string and archive hash.
//!
//! # Honest registry
//!
//! The draft format has no historical versions to migrate from. [`MigrationRegistry`]
//! lists the versions this build understands on three independent axes (package format,
//! scene, clip) and defines **no transform steps**: the only implemented pathway is the
//! identity derivation of an already supported package into a new local variant. Any
//! other version (newer or older) is reported as [`UnsupportedVersion`] and is never
//! guessed, downgraded or fabricated by rewriting a version string. Real transforms are
//! added only together with fixtures for a defined source format.
//!
//! # What a migration will not do
//!
//! It cannot invent missing media, recover editable glyphs from baked video, widen
//! capabilities or fetch anything: the derived manifest clones the base capabilities,
//! every asset is read from the verified local tree, and no network code exists here.
//! [`MigrationRequest::BakedToEditable`] is refused as a destructive/impossible
//! conversion with an explicit explanation.
//!
//! # Overrides and failure
//!
//! User overrides are not package content. When supplied they are first backed up to a
//! separate file under `<library>/migrations/backups/`, then carried over unchanged
//! beside the receipt (never written into the package). A failed or cancelled run leaves
//! the base install, the override backup and the caller's active pin untouched, and the
//! error reports whether the base still verifies. The migration never changes any
//! assignment; the caller keeps its exact pin until it deliberately re-pins.
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::export::{PackOptions, PackageSource, Redistribution, SourceFile};
use crate::extract::{CancelToken, SCENE_PATH};
use crate::install::{
    FaultAction, ImportDisposition, ImportError, ImportErrorCode, ImportOptions, ImportReceipt,
    LibraryRoot, import_archive_detailed, verify_installed,
};
use crate::manifest::{Manifest, Provenance};
use crate::pack::{PackContents, PackControl, PackErrorCode, pack_controlled};

/// Version of the migration receipt layout.
pub const MIGRATION_RECEIPT_VERSION: u32 = 1;

const MIGRATIONS_DIR: &str = "migrations";
const BACKUPS_DIR: &str = "backups";
const MAX_CHANGES_CHARS: usize = 2000;
const MAX_VERSION_CHARS: usize = 80;
const MAX_INSPECT_BYTES: u64 = 16 * 1024 * 1024;

static SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// One independently versioned axis of a package.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum VersionAxis {
    Format,
    Scene,
    Clip,
}

impl VersionAxis {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Format => "format",
            Self::Scene => "scene",
            Self::Clip => "clip",
        }
    }
}

/// The version strings a package declares, one per axis. `None` means the package does
/// not declare that axis (a non-scene package has no scene version; the draft clip
/// payload carries no version field).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SourceVersions {
    pub format: String,
    pub scene: Option<String>,
    pub clip: Option<String>,
}

/// Why a declared version cannot be migrated.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UnsupportedReason {
    /// Newer than the newest version this build supports. Never downgraded.
    NewerThanSupported,
    /// Not newer, but no transform is defined for it (the draft has no history).
    NoMigrationDefined,
    /// Not a `major.minor` version.
    Malformed,
}

impl UnsupportedReason {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NewerThanSupported => "newer-than-supported",
            Self::NoMigrationDefined => "no-migration-defined",
            Self::Malformed => "malformed-version",
        }
    }
}

/// A precise unsupported-version result.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UnsupportedVersion {
    pub axis: VersionAxis,
    /// The declared version, sanitized for display.
    pub found: String,
    /// Versions this build supports on that axis.
    pub supported: Vec<String>,
    pub reason: UnsupportedReason,
}

impl fmt::Display for UnsupportedVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} version {} is {} (supported: {})",
            self.axis.as_str(),
            self.found,
            self.reason.as_str(),
            if self.supported.is_empty() {
                "none".to_owned()
            } else {
                self.supported.join(", ")
            }
        )
    }
}

/// Result of checking declared versions against the registry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Assessment {
    /// Every declared axis is supported: the identity derivation applies.
    Supported,
    /// At least one axis is unsupported. Nothing is converted.
    Unsupported(Vec<UnsupportedVersion>),
}

/// Explicit table of supported versions per axis. There are deliberately no transform
/// steps: see the module documentation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MigrationRegistry {
    format: Vec<String>,
    scene: Vec<String>,
    clip: Vec<String>,
}

impl MigrationRegistry {
    /// The registry of this build: format 1.0, scenes 1.0 to 1.4, and no clip version
    /// (the draft defines none).
    #[must_use]
    pub fn draft() -> Self {
        Self {
            format: vec!["1.0".into()],
            scene: vec![
                "1.0".into(),
                "1.1".into(),
                "1.2".into(),
                "1.3".into(),
                "1.4".into(),
            ],
            clip: Vec::new(),
        }
    }

    /// Registry with explicit supported lists (used by tests and future hosts).
    #[must_use]
    pub fn with_supported(format: &[&str], scene: &[&str], clip: &[&str]) -> Self {
        let own = |list: &[&str]| list.iter().map(|v| (*v).to_owned()).collect();
        Self {
            format: own(format),
            scene: own(scene),
            clip: own(clip),
        }
    }

    #[must_use]
    pub fn supported(&self, axis: VersionAxis) -> &[String] {
        match axis {
            VersionAxis::Format => &self.format,
            VersionAxis::Scene => &self.scene,
            VersionAxis::Clip => &self.clip,
        }
    }

    /// Checks each declared axis independently.
    #[must_use]
    pub fn assess(&self, versions: &SourceVersions) -> Assessment {
        let mut bad = Vec::new();
        let axes = [
            (VersionAxis::Format, Some(versions.format.as_str())),
            (VersionAxis::Scene, versions.scene.as_deref()),
            (VersionAxis::Clip, versions.clip.as_deref()),
        ];
        for (axis, declared) in axes {
            let Some(found) = declared else { continue };
            let list = self.supported(axis);
            if list.iter().any(|v| v == found) {
                continue;
            }
            bad.push(UnsupportedVersion {
                axis,
                found: crate::install::display_safe(found),
                supported: list.to_vec(),
                reason: classify(found, list),
            });
        }
        if bad.is_empty() {
            Assessment::Supported
        } else {
            Assessment::Unsupported(bad)
        }
    }
}

impl Default for MigrationRegistry {
    fn default() -> Self {
        Self::draft()
    }
}

fn parse_pair(text: &str) -> Option<(u64, u64)> {
    let (a, b) = text.split_once('.')?;
    let num = |s: &str| {
        (!s.is_empty() && s.len() <= 9 && s.bytes().all(|c| c.is_ascii_digit()))
            .then(|| s.parse::<u64>().ok())
            .flatten()
    };
    Some((num(a)?, num(b)?))
}

fn classify(found: &str, supported: &[String]) -> UnsupportedReason {
    let Some(found) = parse_pair(found) else {
        return UnsupportedReason::Malformed;
    };
    let newest = supported.iter().filter_map(|v| parse_pair(v)).max();
    match newest {
        Some(max) if found > max => UnsupportedReason::NewerThanSupported,
        None => UnsupportedReason::NewerThanSupported,
        Some(_) => UnsupportedReason::NoMigrationDefined,
    }
}

/// Reads the declared versions from raw manifest (and optional scene) JSON without full
/// validation, so a newer unsupported package can still be reported precisely.
pub fn inspect_versions(
    manifest_json: &[u8],
    scene_json: Option<&[u8]>,
) -> Result<SourceVersions, MigrationError> {
    let malformed = |what: &str| MigrationError::new(MigrationErrorCode::Malformed, what);
    let manifest: Value =
        serde_json::from_slice(manifest_json).map_err(|_| malformed("manifest is not JSON"))?;
    let format = manifest
        .get("format_version")
        .and_then(Value::as_str)
        .ok_or_else(|| malformed("manifest has no format_version"))?
        .to_owned();
    let scene = match scene_json {
        Some(bytes) => {
            let value: Value =
                serde_json::from_slice(bytes).map_err(|_| malformed("scene is not JSON"))?;
            Some(
                value
                    .get("scene_version")
                    .and_then(Value::as_str)
                    .ok_or_else(|| malformed("scene has no scene_version"))?
                    .to_owned(),
            )
        }
        None => None,
    };
    Ok(SourceVersions {
        format,
        scene,
        clip: None,
    })
}

/// What the caller asks for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MigrationRequest {
    /// Derive a new local variant of a supported package (the implemented pathway).
    Derive,
    /// Turn a baked/rendered source into editable glyph data. Never possible: refused.
    BakedToEditable,
}

/// Stable migration failure codes (`migrate.*`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MigrationErrorCode {
    /// A declared version is unsupported; see [`MigrationError::unsupported`].
    Unsupported,
    /// The requested conversion destroys information or cannot exist.
    Destructive,
    /// The base install is missing, damaged or fails verification.
    SourceUnavailable,
    /// A declared asset is not present in the base tree; media is never invented.
    MissingMedia,
    /// The export plan or packer refused the derived package.
    Blocked,
    /// The input could not be read as a package manifest or scene.
    Malformed,
    /// The derived version string would exceed the manifest limit.
    VersionTooLong,
    /// The normal importer rejected the derived archive; nothing was installed.
    ValidationFailed,
    Cancelled,
    DiskFull,
    Io,
}

impl MigrationErrorCode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unsupported => "migrate.unsupported",
            Self::Destructive => "migrate.destructive",
            Self::SourceUnavailable => "migrate.source_unavailable",
            Self::MissingMedia => "migrate.missing_media",
            Self::Blocked => "migrate.blocked",
            Self::Malformed => "migrate.malformed",
            Self::VersionTooLong => "migrate.version_too_long",
            Self::ValidationFailed => "migrate.validation_failed",
            Self::Cancelled => "migrate.cancelled",
            Self::DiskFull => "migrate.disk_full",
            Self::Io => "migrate.io",
        }
    }

    /// The single recommended next step shown to the user.
    #[must_use]
    pub const fn action(self) -> &'static str {
        match self {
            Self::Unsupported => {
                "Update AsciiWall or obtain a package in a supported version; nothing was converted."
            }
            Self::Destructive => {
                "Editable glyphs cannot be recovered from baked video; keep the baked package or obtain the original."
            }
            Self::SourceUnavailable => "Re-import or repair the base package, then retry.",
            Self::MissingMedia => "Obtain the original media; migration cannot invent it.",
            Self::Blocked => "Review the listed reason and fix the package source.",
            Self::Malformed => "Re-import the package from a trusted source.",
            Self::VersionTooLong => "Shorten the base version string.",
            Self::ValidationFailed => "The base package is unchanged; no variant was created.",
            Self::Cancelled => "Nothing changed; retry when ready.",
            Self::DiskFull => "Free disk space and retry; nothing changed.",
            Self::Io => "Retry; nothing changed.",
        }
    }
}

/// Typed migration failure.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MigrationError {
    pub code: MigrationErrorCode,
    pub message: String,
    pub action: &'static str,
    /// Precise per-axis results when `code` is [`MigrationErrorCode::Unsupported`].
    pub unsupported: Vec<UnsupportedVersion>,
    /// After a failed run: whether the base install still verifies byte for byte.
    pub source_intact: Option<bool>,
    /// The override backup written before the failure, if any. Always preserved.
    pub override_backup: Option<PathBuf>,
}

impl MigrationError {
    fn new(code: MigrationErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: crate::install::display_safe(&message.into()),
            action: code.action(),
            unsupported: Vec::new(),
            source_intact: None,
            override_backup: None,
        }
    }
}

impl fmt::Display for MigrationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for MigrationError {}

fn io_error(context: &str, error: &io::Error) -> MigrationError {
    let code = if crate::staging::is_disk_full(error) {
        MigrationErrorCode::DiskFull
    } else {
        MigrationErrorCode::Io
    };
    MigrationError::new(code, format!("{context}: {}", error.kind()))
}

fn from_import(error: &ImportError) -> MigrationError {
    let code = match error.code {
        ImportErrorCode::Cancelled => MigrationErrorCode::Cancelled,
        ImportErrorCode::DiskFull => MigrationErrorCode::DiskFull,
        ImportErrorCode::Io => MigrationErrorCode::Io,
        _ => MigrationErrorCode::ValidationFailed,
    };
    MigrationError::new(code, error.to_string())
}

/// Ordered points of a run; also the fault-injection points.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MigrationPhase {
    /// Base verified and versions assessed; nothing written yet.
    Planned,
    /// The override backup is durable.
    OverridesBackedUp,
    /// The derived archive exists in the private work directory.
    Packed,
}

/// Test and diagnostics hook invoked at each [`MigrationPhase`].
pub type MigrationHook = Arc<dyn Fn(MigrationPhase) -> FaultAction + Send + Sync>;

/// User overrides, kept outside package contents: setting key to override value.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct OverrideSet(pub BTreeMap<String, Value>);

/// Per-call configuration.
#[derive(Clone)]
pub struct MigrationOptions {
    /// Passed to the normal importer that validates and installs the derived archive.
    pub import: ImportOptions,
    pub cancel: CancelToken,
    pub hook: Option<MigrationHook>,
    /// The caller's overrides for the base package, backed up before any other write.
    pub overrides: Option<OverrideSet>,
    /// Optional cap on derived-archive bytes, modelling a disk quota.
    pub quota_bytes: Option<u64>,
}

impl Default for MigrationOptions {
    fn default() -> Self {
        Self {
            import: ImportOptions::default(),
            cancel: CancelToken::new(),
            hook: None,
            overrides: None,
            quota_bytes: None,
        }
    }
}

/// Record of a completed migration.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MigrationReceipt {
    pub receipt_version: u32,
    /// Exact base identity: id, version, archive SHA-256. Never mutated.
    pub base_id: String,
    pub base_version: String,
    pub base_archive_sha256: String,
    /// The separately identified, normally validated derived install.
    pub derived: ImportReceipt,
    pub disposition: ImportDisposition,
    /// Human-readable change note written into the derived manifest provenance.
    pub changes: String,
    /// Registry steps applied (empty for the identity derivation).
    pub steps: Vec<String>,
    /// Paths whose bytes are identical in base and derived (hashes preserved).
    pub unchanged_files: Vec<String>,
    /// Paths that differ or exist on one side only (the manifest, at minimum).
    pub changed_files: Vec<String>,
    /// `(path, sha256)` of the license files in the derived install.
    pub license_inventory: Vec<(String, String)>,
    /// Backup written before migration, if overrides were supplied.
    pub override_backup: Option<PathBuf>,
    /// Overrides carried over unchanged, kept outside the package.
    pub migrated_overrides: Option<OverrideSet>,
}

struct Lazy<'a> {
    dir: PathBuf,
    files: BTreeMap<&'a str, (u64, &'a str)>,
}

impl PackContents for Lazy<'_> {
    fn read(&self, path: &str) -> io::Result<Vec<u8>> {
        let (size, hash) = self
            .files
            .get(path)
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        let full = path.split('/').fold(self.dir.clone(), |p, c| p.join(c));
        let meta = fs::symlink_metadata(&full)?;
        if !meta.is_file() || meta.file_type().is_symlink() || meta.len() != *size {
            return Err(io::Error::from(io::ErrorKind::InvalidData));
        }
        let bytes = fs::read(&full)?;
        if sha256_hex(&bytes) != *hash {
            return Err(io::Error::from(io::ErrorKind::InvalidData));
        }
        Ok(bytes)
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    use fmt::Write as _;
    let mut out = String::with_capacity(64);
    for b in Sha256::digest(bytes) {
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn read_tree_file(
    dir: &Path,
    receipt: &ImportReceipt,
    path: &str,
) -> Result<Vec<u8>, MigrationError> {
    let entry = receipt
        .files
        .iter()
        .find(|f| f.path == path)
        .ok_or_else(|| {
            MigrationError::new(MigrationErrorCode::Malformed, "file not inventoried")
        })?;
    if entry.size > MAX_INSPECT_BYTES {
        return Err(MigrationError::new(
            MigrationErrorCode::Malformed,
            "file too large to inspect",
        ));
    }
    Lazy {
        dir: dir.to_path_buf(),
        files: BTreeMap::from([(path, (entry.size, entry.sha256.as_str()))]),
    }
    .read(path)
    .map_err(|e| {
        MigrationError::new(
            MigrationErrorCode::SourceUnavailable,
            format!("cannot read installed file: {}", e.kind()),
        )
    })
}

struct WorkDir(PathBuf);

impl Drop for WorkDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn variant_version(base: &str, sha: &str) -> Result<String, MigrationError> {
    let core = base.split_once('+').map_or(base, |(c, _)| c);
    let tag = &sha[..12.min(sha.len())];
    let joined = if core.contains('-') {
        format!("{core}.migrated.{tag}")
    } else {
        format!("{core}-migrated.{tag}")
    };
    if joined.len() > MAX_VERSION_CHARS {
        return Err(MigrationError::new(
            MigrationErrorCode::VersionTooLong,
            "derived version exceeds the manifest limit",
        ));
    }
    Ok(joined)
}

fn fault(options: &MigrationOptions, phase: MigrationPhase) -> Result<(), MigrationError> {
    if options.cancel.is_cancelled() {
        return Err(MigrationError::new(
            MigrationErrorCode::Cancelled,
            "migration cancelled",
        ));
    }
    match options.hook.as_ref().map(|h| h(phase)) {
        None | Some(FaultAction::Continue) => Ok(()),
        Some(FaultAction::Cancel) => Err(MigrationError::new(
            MigrationErrorCode::Cancelled,
            "migration cancelled",
        )),
        Some(FaultAction::DiskFull) => Err(MigrationError::new(
            MigrationErrorCode::DiskFull,
            "storage full",
        )),
        Some(FaultAction::Io) => Err(MigrationError::new(
            MigrationErrorCode::Io,
            "input/output failure",
        )),
    }
}

fn backup_overrides(
    library: &LibraryRoot,
    base_sha: &str,
    overrides: &OverrideSet,
) -> Result<PathBuf, MigrationError> {
    let dir = library
        .path()
        .join(MIGRATIONS_DIR)
        .join(BACKUPS_DIR)
        .join(base_sha);
    fs::create_dir_all(&dir).map_err(|e| io_error("backup directory", &e))?;
    let bytes = serde_json::to_vec_pretty(&overrides.0)
        .map_err(|_| MigrationError::new(MigrationErrorCode::Io, "overrides not encodable"))?;
    for n in 0_u32..10_000 {
        let target = dir.join(format!("overrides-{n:04}.json"));
        let temp = dir.join(format!("overrides-{n:04}.json.tmp"));
        if target.exists() {
            continue;
        }
        let written = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .and_then(|mut f| f.write_all(&bytes).and_then(|()| f.sync_all()));
        if let Err(e) = written {
            let _ = fs::remove_file(&temp);
            if e.kind() == io::ErrorKind::AlreadyExists {
                continue;
            }
            return Err(io_error("override backup", &e));
        }
        if let Err(e) = fs::rename(&temp, &target) {
            let _ = fs::remove_file(&temp);
            return Err(io_error("override backup", &e));
        }
        return Ok(target);
    }
    Err(MigrationError::new(
        MigrationErrorCode::Io,
        "too many override backups",
    ))
}

/// Derives a new local variant of the installed package `base_sha256`.
///
/// The base tree is only read. On any failure no variant exists, the base still
/// verifies, any override backup is kept, and no assignment or permission changed.
pub fn migrate_installed(
    library: &LibraryRoot,
    base_sha256: &str,
    request: MigrationRequest,
    registry: &MigrationRegistry,
    options: &MigrationOptions,
) -> Result<MigrationReceipt, MigrationError> {
    if request == MigrationRequest::BakedToEditable {
        return Err(MigrationError::new(
            MigrationErrorCode::Destructive,
            "editable glyph data cannot be recovered from baked video",
        ));
    }
    let mut backup = None;
    match run(library, base_sha256, registry, options, &mut backup) {
        Ok(receipt) => Ok(receipt),
        Err(mut error) => {
            error.source_intact = Some(verify_installed(library, base_sha256).is_ok());
            error.override_backup = backup;
            Err(error)
        }
    }
}

fn run(
    library: &LibraryRoot,
    base_sha: &str,
    registry: &MigrationRegistry,
    options: &MigrationOptions,
    backup: &mut Option<PathBuf>,
) -> Result<MigrationReceipt, MigrationError> {
    let base = verify_installed(library, base_sha)
        .map_err(|e| MigrationError::new(MigrationErrorCode::SourceUnavailable, e.to_string()))?;
    let dir = library.package_dir(base_sha);

    let manifest_bytes = read_tree_file(&dir, &base, crate::archive::MANIFEST_PATH)?;
    let manifest: Manifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|_| MigrationError::new(MigrationErrorCode::Malformed, "manifest unreadable"))?;
    let scene_bytes = if base.files.iter().any(|f| f.path == SCENE_PATH) {
        Some(read_tree_file(&dir, &base, SCENE_PATH)?)
    } else {
        None
    };
    let versions = inspect_versions(&manifest_bytes, scene_bytes.as_deref())?;
    if let Assessment::Unsupported(list) = registry.assess(&versions) {
        let mut error = MigrationError::new(
            MigrationErrorCode::Unsupported,
            list.iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("; "),
        );
        error.unsupported = list;
        return Err(error);
    }

    // Media is never invented: every declared asset must exist in the verified tree.
    let inventory: BTreeMap<&str, (u64, &str)> = base
        .files
        .iter()
        .map(|f| (f.path.as_str(), (f.size, f.sha256.as_str())))
        .collect();
    for asset in &manifest.assets {
        if !inventory.contains_key(asset.path.as_str()) {
            return Err(MigrationError::new(
                MigrationErrorCode::MissingMedia,
                format!("declared asset {} is not installed", asset.path),
            ));
        }
    }
    fault(options, MigrationPhase::Planned)?;

    if let Some(overrides) = &options.overrides {
        *backup = Some(backup_overrides(library, base_sha, overrides)?);
    }
    fault(options, MigrationPhase::OverridesBackedUp)?;

    let version = variant_version(&manifest.version, base_sha)?;
    let changes = change_note(&manifest, &base, &version);
    let mut derived = manifest.clone();
    derived.version = version;
    derived.provenance = Some(Provenance {
        base_id: manifest.id.clone(),
        base_version: manifest.version.clone(),
        base_sha256: Some(base_sha.to_owned()),
        changes: changes.clone(),
    });

    let files = manifest
        .assets
        .iter()
        .map(|a| SourceFile {
            path: a.path.clone(),
            media_type: a.media_type.clone(),
            size: a.size,
            sha256: a.sha256.clone(),
            license: a.license.clone(),
            attribution: a.attribution.clone(),
            redistribution: Redistribution::Approved,
            available: true,
        })
        .collect();
    let mut license_texts = BTreeMap::new();
    if let Some(first) = manifest.license_files.first() {
        for asset in &manifest.assets {
            if asset.license.starts_with("LicenseRef-") {
                license_texts.insert(asset.license.clone(), first.clone());
            }
        }
    }
    let source = PackageSource {
        manifest: derived,
        files,
        scene_refs: manifest.assets.iter().map(|a| a.path.clone()).collect(),
        baked: None,
        license_texts,
    };

    let work = library.path().join(MIGRATIONS_DIR).join(format!(
        "work-{}-{}",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::SeqCst)
    ));
    fs::create_dir_all(&work).map_err(|e| io_error("work directory", &e))?;
    let work = WorkDir(work);
    let archive_path = work.0.join("derived.asciiwall");
    let contents = Lazy {
        dir: dir.clone(),
        files: inventory,
    };
    let control = PackControl {
        overwrite: false,
        cancel: options.cancel.clone(),
        quota_bytes: options.quota_bytes,
    };
    pack_controlled(
        &source,
        &contents,
        &archive_path,
        &PackOptions::default(),
        &control,
    )
    .map_err(|e| {
        let code = match e.code {
            PackErrorCode::Cancelled => MigrationErrorCode::Cancelled,
            PackErrorCode::DiskFull => MigrationErrorCode::DiskFull,
            PackErrorCode::Io | PackErrorCode::InvalidOutput => MigrationErrorCode::Io,
            PackErrorCode::ContentUnavailable => MigrationErrorCode::SourceUnavailable,
            _ => MigrationErrorCode::Blocked,
        };
        let mut message = e.to_string();
        for block in &e.blocks {
            message.push_str(&format!("; {}: {}", block.path, block.message));
        }
        MigrationError::new(code, message)
    })?;
    fault(options, MigrationPhase::Packed)?;

    let mut archive = fs::File::open(&archive_path).map_err(|e| io_error("derived archive", &e))?;
    let outcome = import_archive_detailed(&mut archive, library, &options.cancel, &options.import)
        .map_err(|e| from_import(&e))?;
    drop(archive);

    let after: BTreeMap<&str, &str> = outcome
        .receipt
        .files
        .iter()
        .map(|f| (f.path.as_str(), f.sha256.as_str()))
        .collect();
    let before: BTreeMap<&str, &str> = base
        .files
        .iter()
        .map(|f| (f.path.as_str(), f.sha256.as_str()))
        .collect();
    let mut unchanged = Vec::new();
    let mut changed = BTreeSet::new();
    for (path, hash) in &before {
        if after.get(path) == Some(hash) {
            unchanged.push((*path).to_owned());
        } else {
            changed.insert((*path).to_owned());
        }
    }
    for path in after.keys() {
        if !before.contains_key(path) {
            changed.insert((*path).to_owned());
        }
    }
    let license_inventory = manifest
        .license_files
        .iter()
        .filter_map(|p| after.get(p.as_str()).map(|h| (p.clone(), (*h).to_owned())))
        .collect();

    Ok(MigrationReceipt {
        receipt_version: MIGRATION_RECEIPT_VERSION,
        base_id: manifest.id,
        base_version: manifest.version,
        base_archive_sha256: base_sha.to_owned(),
        derived: outcome.receipt,
        disposition: outcome.disposition,
        changes,
        steps: Vec::new(),
        unchanged_files: unchanged,
        changed_files: changed.into_iter().collect(),
        license_inventory,
        override_backup: backup.clone(),
        migrated_overrides: options.overrides.clone(),
    })
}

fn change_note(manifest: &Manifest, base: &ImportReceipt, version: &str) -> String {
    let mut note = format!(
        "Local derived variant {version} of {} {} (archive {}). Identity derivation: \
         no format, scene or clip transform was applied; assets, licenses and \
         capabilities are unchanged; only version and provenance differ.",
        manifest.id, manifest.version, base.archive_sha256
    );
    if let Some(previous) = &manifest.provenance {
        note.push_str(&format!(
            " Base was itself derived from {} {}.",
            previous.base_id, previous.base_version
        ));
    }
    note.chars().take(MAX_CHANGES_CHARS).collect()
}
