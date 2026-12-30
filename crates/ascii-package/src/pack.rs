//! Deterministic portable packer with atomic output (PKG-010).
//!
//! [`pack`] turns a reviewed [`PackageSource`] into a `.asciiwall` ZIP archive.
//!
//! # Deterministic archive profile (`ascii-package-zip-v1`)
//!
//! * Entries are the planned files plus exactly one root `manifest.json`, sorted
//!   bytewise by portable path. No directory records are written.
//! * Fixed DOS timestamp (1980-01-01 00:00:00), `version made by` Unix/2.0, fixed
//!   regular-file mode `0644`, no comments, no data descriptors, no ZIP64.
//! * Compression is DEFLATE level 6 from the pinned `flate2` `rust_backend`
//!   (miniz_oxide) build, or Stored when that is not smaller. The manifest entry
//!   carries a private extra field recording the packer version and profile.
//! * The manifest is serialized after every asset's final bytes were hashed, with a
//!   fixed key order and sorted settings. It has no timestamps and never contains
//!   the archive's own hash; the outer SHA-256 lives only in the [`PackageDigest`]
//!   receipt.
//!
//! Byte-level archive reproducibility holds for the same source bytes, resolved
//! settings, and packer/toolchain profile. It says nothing about cell-frame or
//! raster/encoder/GPU reproducibility: a package may embed a previously built
//! artifact that cannot be regenerated bit-identically on another toolchain.
//!
//! # Atomic output
//!
//! The archive is written to an exclusively created sibling temp file, closed,
//! hashed, and re-validated by the import validator before it is published. An
//! existing target is replaced only with explicit overwrite; link or reparse-point
//! targets are refused. Cancellation, disk-full, validation failure and refusal
//! preserve the prior target and remove only temp data this call created.
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use flate2::Compression;
use flate2::write::DeflateEncoder;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::archive::{
    MANIFEST_PATH, MAX_ARCHIVE_BYTES, MAX_ARCHIVE_ENTRIES, MAX_ASSET_BYTES, inspect_archive,
    validate_portable_path,
};
use crate::export::{
    BakedKind, ExportBlock, ExportPlan, ExportPurpose, PackOptions, PackageSource, Review, Role,
    SourceMode, plan_export,
};
use crate::extract::CancelToken;
use crate::install::{ImportOptions, LibraryRoot, preview_archive};
use crate::manifest::{Asset, Source};
use crate::validation::MAX_MANIFEST_BYTES;

/// Recorded packer identity and deterministic profile name.
pub const PACKER_VERSION: &str = concat!("ascii-package/", env!("CARGO_PKG_VERSION"));
pub const TOOLCHAIN_PROFILE: &str = "ascii-package-zip-v1; deflate-6 flate2-1.1.11 miniz_oxide";
const DEFLATE_LEVEL: u32 = 6;
const DOS_DATE: u16 = 0x0021;
const MADE_BY: u16 = 0x0314;
const FILE_ATTR: u32 = 0o100_644 << 16;
const EXTRA_ID: u16 = 0x5741;
const WRITE_CHUNK: usize = 64 * 1024;

/// Stable packer failure codes (`pack.*`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PackErrorCode {
    /// The export plan has blocking reasons; see [`PackError::blocks`].
    Blocked,
    /// Only a `Portable` plan may be published as `.asciiwall`.
    NotPortable,
    /// A planned file's bytes could not be read from the content provider.
    ContentUnavailable,
    /// Entry count, asset, manifest, or archive size budget exceeded.
    OverBudget,
    /// Output path is not a usable file path in an existing directory.
    InvalidOutput,
    /// Target exists and overwrite was not requested.
    OverwriteRefused,
    /// Target is a symlink, reparse point, or not a regular file.
    UnsafeTarget,
    Cancelled,
    DiskFull,
    Io,
    /// The post-pack import validation rejected the archive; nothing was published.
    VerificationFailed,
}

impl PackErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Blocked => "pack.blocked",
            Self::NotPortable => "pack.not_portable",
            Self::ContentUnavailable => "pack.content_unavailable",
            Self::OverBudget => "pack.over_budget",
            Self::InvalidOutput => "pack.invalid_output",
            Self::OverwriteRefused => "pack.overwrite_refused",
            Self::UnsafeTarget => "pack.unsafe_target",
            Self::Cancelled => "pack.cancelled",
            Self::DiskFull => "pack.disk_full",
            Self::Io => "pack.io",
            Self::VerificationFailed => "pack.verification_failed",
        }
    }
}

/// Typed packer failure.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PackError {
    pub code: PackErrorCode,
    pub message: String,
    /// Export-plan blocks when `code` is [`PackErrorCode::Blocked`].
    pub blocks: Vec<ExportBlock>,
}

impl fmt::Display for PackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for PackError {}

fn fail(code: PackErrorCode, message: impl Into<String>) -> PackError {
    PackError {
        code,
        message: message.into(),
        blocks: Vec::new(),
    }
}

fn io_error(context: &str, error: &io::Error) -> PackError {
    let code = if error.kind() == io::ErrorKind::StorageFull {
        PackErrorCode::DiskFull
    } else {
        PackErrorCode::Io
    };
    fail(code, format!("{context}: {}", error.kind()))
}

/// Supplies the final bytes of planned files. The packer only ever asks for
/// paths that are in the reviewed plan, never for neighbouring files.
pub trait PackContents {
    fn read(&self, path: &str) -> io::Result<Vec<u8>>;
}

impl PackContents for BTreeMap<String, Vec<u8>> {
    fn read(&self, path: &str) -> io::Result<Vec<u8>> {
        self.get(path)
            .cloned()
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
    }
}

/// Reads plan files from a creator directory. Only validated portable relative
/// paths resolve, and a link or non-regular file is refused.
#[derive(Clone, Debug)]
pub struct DirContents {
    root: PathBuf,
}

impl DirContents {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }
}

impl PackContents for DirContents {
    fn read(&self, path: &str) -> io::Result<Vec<u8>> {
        if validate_portable_path(path.as_bytes()).is_err() {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        let full = path
            .split('/')
            .fold(self.root.clone(), |base, part| base.join(part));
        let meta = fs::symlink_metadata(&full)?;
        if !meta.is_file() || is_link_or_reparse(&meta) {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        fs::read(full)
    }
}

/// Per-call controls that are not part of the reviewed plan.
#[derive(Clone, Debug, Default)]
pub struct PackControl {
    /// Replace an existing regular-file target (`--overwrite` / UI confirmation).
    pub overwrite: bool,
    pub cancel: CancelToken,
    /// Optional cap on archive bytes written, modelling a disk quota.
    pub quota_bytes: Option<u64>,
}

/// One archived entry's final size and hash.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PackedEntry {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

/// Machine-readable receipt for the build pipeline and CLI consumers. The outer
/// hash is stored here and in catalogs, never inside the archive.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PackageDigest {
    /// SHA-256 of the closed archive bytes, lowercase hex.
    pub sha256: String,
    pub size: u64,
    pub package_id: String,
    pub package_version: String,
    pub packer_version: String,
    pub toolchain_profile: String,
    /// Sorted entries including `manifest.json`.
    pub entries: Vec<PackedEntry>,
    /// Distinct declared licenses, sorted.
    pub licenses: Vec<String>,
    pub excluded_settings: Vec<String>,
    /// Always true: the independent import validator accepted this archive.
    pub validated: bool,
}

impl PackageDigest {
    /// Stable JSON receipt.
    pub fn to_json(&self) -> String {
        let entries: Vec<_> = self
            .entries
            .iter()
            .map(|e| json!({"path": e.path, "size": e.size, "sha256": e.sha256}))
            .collect();
        let value = json!({
            "schema": "asciiwall.pack-receipt/1",
            "sha256": self.sha256,
            "size": self.size,
            "package": {"id": self.package_id, "version": self.package_version},
            "packer": {"version": self.packer_version, "toolchain_profile": self.toolchain_profile},
            "entries": entries,
            "licenses": self.licenses,
            "excluded_settings": self.excluded_settings,
            "validated": self.validated,
        });
        value.to_string()
    }
}

fn hex(bytes: &[u8]) -> String {
    use fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn is_link_or_reparse(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Packs with default controls (no overwrite, no cancellation).
pub fn pack(
    source: &PackageSource,
    contents: &dyn PackContents,
    output: &Path,
    options: &PackOptions,
) -> Result<PackageDigest, PackError> {
    pack_controlled(source, contents, output, options, &PackControl::default())
}

/// Packs `source` to `output`; see the module documentation for the guarantees.
pub fn pack_controlled(
    source: &PackageSource,
    contents: &dyn PackContents,
    output: &Path,
    options: &PackOptions,
    control: &PackControl,
) -> Result<PackageDigest, PackError> {
    check_cancel(control)?;
    let target = check_target(output, control)?;
    let built = build_package(source, contents, options, &control.cancel)?;
    check_cancel(control)?;
    publish(&built, &target, control)
}

/// A complete, deterministic PKG-010 archive held in memory and not yet published.
///
/// [`build_package`] produces it from a reviewed [`PackageSource`]; a host that owns its own
/// staging and publication (the VID-014 export transaction) writes [`Self::bytes`] to staging
/// and then calls [`verify_package_archive`] on the staged file before publishing it.
#[derive(Clone, Debug)]
pub struct BuiltPackage {
    bytes: Vec<u8>,
    sha256: String,
    entries: Vec<PackedEntry>,
    package_id: String,
    package_version: String,
    licenses: Vec<String>,
    excluded_settings: Vec<String>,
    review: Review,
}

impl BuiltPackage {
    /// The archive bytes.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// SHA-256 of [`Self::bytes`], lowercase hex.
    pub fn sha256(&self) -> &str {
        &self.sha256
    }

    /// Sorted entries including `manifest.json`.
    pub fn entries(&self) -> &[PackedEntry] {
        &self.entries
    }

    /// The PKG-009 review the archive was built from (licenses, rights, editability loss).
    pub fn review(&self) -> &Review {
        &self.review
    }

    /// Setting keys (never values) redacted as private.
    pub fn excluded_settings(&self) -> &[String] {
        &self.excluded_settings
    }

    fn digest(&self, validated: bool) -> PackageDigest {
        PackageDigest {
            sha256: self.sha256.clone(),
            size: self.bytes.len() as u64,
            package_id: self.package_id.clone(),
            package_version: self.package_version.clone(),
            packer_version: PACKER_VERSION.to_owned(),
            toolchain_profile: TOOLCHAIN_PROFILE.to_owned(),
            entries: self.entries.clone(),
            licenses: self.licenses.clone(),
            excluded_settings: self.excluded_settings.clone(),
            validated,
        }
    }
}

/// Plans (PKG-009) and builds (PKG-010) a portable archive without touching any output path.
///
/// # Errors
/// [`PackErrorCode::Blocked`] with every export block, [`PackErrorCode::NotPortable`] for a
/// local-backup plan, [`PackErrorCode::Cancelled`], or a content/budget failure.
pub fn build_package(
    source: &PackageSource,
    contents: &dyn PackContents,
    options: &PackOptions,
    cancel: &CancelToken,
) -> Result<BuiltPackage, PackError> {
    check_token(cancel)?;
    let plan = plan_export(source, options).map_err(|blocks| PackError {
        code: PackErrorCode::Blocked,
        message: format!("export plan has {} blocking reason(s)", blocks.len()),
        blocks,
    })?;
    if plan.purpose != ExportPurpose::Portable {
        return Err(fail(
            PackErrorCode::NotPortable,
            "only a portable plan may be published as .asciiwall",
        ));
    }
    build_archive(source, &plan, contents, options, cancel)
}

/// Verifies a closed archive file against the build it should hold, before publication.
///
/// The file is rehashed (length and SHA-256 must equal [`BuiltPackage::sha256`]), its entry
/// inventory is read back with the archive inspector, and the same import validator a library
/// install uses ([`preview_archive`]) runs against a private library root created inside
/// `scratch_parent` (which should be on the destination filesystem) and removed afterwards.
///
/// # Errors
/// [`PackErrorCode::VerificationFailed`] when any check rejects the file,
/// [`PackErrorCode::Cancelled`] or an I/O failure.
pub fn verify_package_archive(
    file: &mut File,
    built: &BuiltPackage,
    scratch_parent: &Path,
    cancel: &CancelToken,
    options: &ImportOptions,
) -> Result<PackageDigest, PackError> {
    let reject = |what: &str| fail(PackErrorCode::VerificationFailed, what.to_owned());
    check_token(cancel)?;
    file.seek(SeekFrom::Start(0))
        .map_err(|e| io_error("cannot rewind output", &e))?;
    let (sha256, size) = hash_reader(file, cancel)?;
    if size != built.bytes.len() as u64 || sha256 != built.sha256 {
        return Err(reject("written archive differs from the built bytes"));
    }
    file.seek(SeekFrom::Start(0))
        .map_err(|e| io_error("cannot rewind output", &e))?;
    let plan = inspect_archive(file)
        .map_err(|e| reject(&format!("archive inspection failed: {}", e.code.as_str())))?;
    let actual: Vec<&str> = plan.entries.iter().map(|e| e.path.as_str()).collect();
    let expected: Vec<&str> = built.entries.iter().map(|e| e.path.as_str()).collect();
    if actual != expected {
        return Err(reject("archive entry inventory differs from the plan"));
    }
    check_token(cancel)?;
    let mut owned = Owned {
        file: None,
        dir: None,
    };
    let dir = create_scratch_dir(scratch_parent, &built.package_id)?;
    owned.dir = Some(dir.clone());
    let root = LibraryRoot::open(&dir)
        .map_err(|e| reject(&format!("verification root rejected: {}", e.code.as_str())))?;
    file.seek(SeekFrom::Start(0))
        .map_err(|e| io_error("cannot rewind output", &e))?;
    preview_archive(file, &root, cancel, options).map_err(|e| {
        if cancel.is_cancelled() {
            fail(PackErrorCode::Cancelled, "pack cancelled")
        } else {
            reject(&format!("import validation failed: {}", e.code.as_str()))
        }
    })?;
    drop(owned);
    Ok(built.digest(true))
}

fn check_cancel(control: &PackControl) -> Result<(), PackError> {
    check_token(&control.cancel)
}

fn check_token(cancel: &CancelToken) -> Result<(), PackError> {
    if cancel.is_cancelled() {
        Err(fail(PackErrorCode::Cancelled, "pack cancelled"))
    } else {
        Ok(())
    }
}

struct Target {
    path: PathBuf,
    parent: PathBuf,
    name: String,
}

/// Validates the output location. A link or reparse-point target is never
/// followed or replaced through; the policy is to refuse it.
fn check_target(output: &Path, control: &PackControl) -> Result<Target, PackError> {
    let name = output
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty() && !n.contains(['/', '\\']))
        .ok_or_else(|| {
            fail(
                PackErrorCode::InvalidOutput,
                "output needs a UTF-8 file name",
            )
        })?
        .to_owned();
    let parent = match output.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let pmeta = fs::symlink_metadata(&parent).map_err(|_| {
        fail(
            PackErrorCode::InvalidOutput,
            "output directory does not exist",
        )
    })?;
    if !pmeta.is_dir() {
        return Err(fail(
            PackErrorCode::InvalidOutput,
            "output parent is not a directory",
        ));
    }
    check_existing(output, control)?;
    Ok(Target {
        path: output.to_path_buf(),
        parent,
        name,
    })
}

fn check_existing(output: &Path, control: &PackControl) -> Result<(), PackError> {
    match fs::symlink_metadata(output) {
        Ok(meta) => {
            if is_link_or_reparse(&meta) {
                return Err(fail(
                    PackErrorCode::UnsafeTarget,
                    "output target is a symlink or reparse point",
                ));
            }
            if !meta.is_file() {
                return Err(fail(
                    PackErrorCode::UnsafeTarget,
                    "output target is not a regular file",
                ));
            }
            if !control.overwrite {
                return Err(fail(
                    PackErrorCode::OverwriteRefused,
                    "output exists; overwrite was not confirmed",
                ));
            }
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io_error("cannot inspect output target", &e)),
    }
}

fn build_archive(
    source: &PackageSource,
    plan: &ExportPlan,
    contents: &dyn PackContents,
    options: &PackOptions,
    cancel: &CancelToken,
) -> Result<BuiltPackage, PackError> {
    if plan.files.len() + 1 > MAX_ARCHIVE_ENTRIES {
        return Err(fail(PackErrorCode::OverBudget, "too many archive entries"));
    }
    // 1. Final asset bytes first; actual size and hash govern the manifest.
    let mut manifest = source.manifest.clone();
    let mut media: BTreeMap<&str, &str> = source
        .files
        .iter()
        .map(|f| (f.path.as_str(), f.media_type.as_str()))
        .collect();
    if let Some(baked) = &source.baked {
        media.insert(baked.file.path.as_str(), baked.file.media_type.as_str());
    }
    let mut payloads: Vec<(String, Vec<u8>)> = Vec::with_capacity(plan.files.len() + 1);
    let mut assets = Vec::with_capacity(plan.files.len());
    let mut total: u64 = 0;
    for file in &plan.files {
        check_token(cancel)?;
        let data = contents.read(&file.path).map_err(|e| {
            fail(
                PackErrorCode::ContentUnavailable,
                format!("cannot read planned file {}: {}", file.path, e.kind()),
            )
        })?;
        let size = data.len() as u64;
        if size > MAX_ASSET_BYTES {
            return Err(fail(
                PackErrorCode::OverBudget,
                "asset exceeds the v1 budget",
            ));
        }
        total = total.saturating_add(size);
        if total > options.max_total_bytes {
            return Err(fail(
                PackErrorCode::OverBudget,
                "actual bytes exceed the export budget",
            ));
        }
        let Some(media_type) = media.get(file.path.as_str()) else {
            return Err(fail(
                PackErrorCode::ContentUnavailable,
                "planned file has no source record",
            ));
        };
        assets.push(Asset {
            path: file.path.clone(),
            media_type: (*media_type).to_owned(),
            sha256: sha256_hex(&data),
            size,
            license: file.license.clone(),
            attribution: file.attribution.clone(),
        });
        payloads.push((file.path.clone(), data));
    }

    // 2. Final manifest from the reviewed plan: redacted settings, chosen source.
    manifest.assets = assets;
    manifest.settings = plan.settings.clone();
    if options.source_mode == SourceMode::Baked
        && let Some(file) = plan.files.iter().find(|f| f.role == Role::BakedSource)
        && let Some(baked) = &source.baked
    {
        let path = file.path.clone();
        manifest.source = match baked.kind {
            BakedKind::RenderedVideo => Source::RenderedVideo { path },
            BakedKind::AsciiClip => Source::AsciiClip { path },
        };
    }
    if !plan.files.iter().any(|f| f.role == Role::Preview) {
        manifest.preview = None;
    }
    if !plan.files.iter().any(|f| f.role == Role::Fallback) {
        manifest.fallback = None;
    }
    if !plan.files.iter().any(|f| f.role == Role::Font) {
        manifest.font = None;
    }
    let mut manifest_bytes = serde_json::to_vec_pretty(&manifest)
        .map_err(|_| fail(PackErrorCode::Io, "manifest serialization failed"))?;
    manifest_bytes.push(b'\n');
    if manifest_bytes.len() > MAX_MANIFEST_BYTES {
        return Err(fail(
            PackErrorCode::OverBudget,
            "manifest exceeds its budget",
        ));
    }
    payloads.push((MANIFEST_PATH.to_owned(), manifest_bytes));
    payloads.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));

    let entries: Vec<PackedEntry> = payloads
        .iter()
        .map(|(path, data)| PackedEntry {
            path: path.clone(),
            size: data.len() as u64,
            sha256: sha256_hex(data),
        })
        .collect();
    let mut seen = BTreeSet::new();
    for entry in &entries {
        if validate_portable_path(entry.path.as_bytes()).is_err()
            || !seen.insert(entry.path.to_ascii_lowercase())
        {
            return Err(fail(
                PackErrorCode::InvalidOutput,
                "final entry inventory has an invalid or colliding path",
            ));
        }
    }

    // 3. Archive bytes.
    let bytes = write_zip(&payloads)?;
    if bytes.len() as u64 > MAX_ARCHIVE_BYTES {
        return Err(fail(PackErrorCode::OverBudget, "archive exceeds 1 GiB"));
    }
    check_token(cancel)?;
    Ok(BuiltPackage {
        sha256: sha256_hex(&bytes),
        bytes,
        entries,
        package_id: manifest.id.clone(),
        package_version: manifest.version.clone(),
        licenses: plan.review.licenses.clone(),
        excluded_settings: plan.excluded_settings.clone(),
        review: plan.review.clone(),
    })
}

fn p16(v: &mut Vec<u8>, x: u16) {
    v.extend_from_slice(&x.to_le_bytes());
}

fn p32(v: &mut Vec<u8>, x: u32) {
    v.extend_from_slice(&x.to_le_bytes());
}

fn zip_u32(len: usize) -> Result<u32, PackError> {
    u32::try_from(len).map_err(|_| fail(PackErrorCode::OverBudget, "entry exceeds ZIP32 limits"))
}

fn deflate(data: &[u8]) -> Result<Vec<u8>, PackError> {
    let mut enc = DeflateEncoder::new(Vec::new(), Compression::new(DEFLATE_LEVEL));
    enc.write_all(data)
        .and_then(|()| enc.finish())
        .map_err(|e| io_error("compression failed", &e))
}

fn extra_for(path: &str) -> Vec<u8> {
    if path != MANIFEST_PATH {
        return Vec::new();
    }
    let text = format!("{PACKER_VERSION}; {TOOLCHAIN_PROFILE}");
    let mut extra = Vec::new();
    p16(&mut extra, EXTRA_ID);
    p16(&mut extra, u16::try_from(text.len()).unwrap_or(0));
    extra.extend_from_slice(text.as_bytes());
    extra
}

fn write_zip(payloads: &[(String, Vec<u8>)]) -> Result<Vec<u8>, PackError> {
    struct Rec {
        offset: u32,
        crc: u32,
        method: u16,
        csize: u32,
        usize_: u32,
        extra: Vec<u8>,
    }
    let mut out: Vec<u8> = Vec::new();
    let mut recs = Vec::with_capacity(payloads.len());
    for (path, data) in payloads {
        let compressed = deflate(data)?;
        let (method, body): (u16, &[u8]) = if compressed.len() < data.len() {
            (8, &compressed)
        } else {
            (0, data)
        };
        let rec = Rec {
            offset: zip_u32(out.len())?,
            crc: crc32fast::hash(data),
            method,
            csize: zip_u32(body.len())?,
            usize_: zip_u32(data.len())?,
            extra: extra_for(path),
        };
        p32(&mut out, 0x0403_4b50);
        p16(&mut out, 20);
        p16(&mut out, 0);
        p16(&mut out, method);
        p16(&mut out, 0);
        p16(&mut out, DOS_DATE);
        p32(&mut out, rec.crc);
        p32(&mut out, rec.csize);
        p32(&mut out, rec.usize_);
        p16(&mut out, path.len() as u16);
        p16(&mut out, rec.extra.len() as u16);
        out.extend_from_slice(path.as_bytes());
        out.extend_from_slice(&rec.extra);
        out.extend_from_slice(body);
        recs.push(rec);
    }
    let cd_offset = zip_u32(out.len())?;
    for ((path, _), rec) in payloads.iter().zip(&recs) {
        p32(&mut out, 0x0201_4b50);
        p16(&mut out, MADE_BY);
        p16(&mut out, 20);
        p16(&mut out, 0);
        p16(&mut out, rec.method);
        p16(&mut out, 0);
        p16(&mut out, DOS_DATE);
        p32(&mut out, rec.crc);
        p32(&mut out, rec.csize);
        p32(&mut out, rec.usize_);
        p16(&mut out, path.len() as u16);
        p16(&mut out, rec.extra.len() as u16);
        p16(&mut out, 0);
        p16(&mut out, 0);
        p16(&mut out, 0);
        p32(&mut out, FILE_ATTR);
        p32(&mut out, rec.offset);
        out.extend_from_slice(path.as_bytes());
        out.extend_from_slice(&rec.extra);
    }
    let cd_size = zip_u32(out.len() - cd_offset as usize)?;
    let count = u16::try_from(recs.len())
        .map_err(|_| fail(PackErrorCode::OverBudget, "too many archive entries"))?;
    p32(&mut out, 0x0605_4b50);
    p16(&mut out, 0);
    p16(&mut out, 0);
    p16(&mut out, count);
    p16(&mut out, count);
    p32(&mut out, cd_size);
    p32(&mut out, cd_offset);
    p16(&mut out, 0);
    Ok(out)
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Removes the owned temp file and verification directory unless disarmed.
struct Owned {
    file: Option<PathBuf>,
    dir: Option<PathBuf>,
}

impl Drop for Owned {
    fn drop(&mut self) {
        if let Some(dir) = self.dir.take() {
            let _ = fs::remove_dir_all(dir);
        }
        if let Some(file) = self.file.take() {
            let _ = fs::remove_file(file);
        }
    }
}

fn unique_suffix() -> String {
    let n = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    format!("{}-{nanos:08x}-{n}", std::process::id())
}

fn create_temp(target: &Target, owned: &mut Owned) -> Result<File, PackError> {
    for _ in 0..16 {
        let path = target
            .parent
            .join(format!(".{}.{}.pack-tmp", target.name, unique_suffix()));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => {
                owned.file = Some(path);
                return Ok(file);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(io_error("cannot create temporary output", &e)),
        }
    }
    Err(fail(
        PackErrorCode::Io,
        "cannot find an unused temporary name",
    ))
}

fn write_temp(file: &mut File, bytes: &[u8], control: &PackControl) -> Result<(), PackError> {
    let mut written: u64 = 0;
    for chunk in bytes.chunks(WRITE_CHUNK) {
        check_cancel(control)?;
        written += chunk.len() as u64;
        if control.quota_bytes.is_some_and(|quota| written > quota) {
            return Err(fail(PackErrorCode::DiskFull, "disk quota exceeded"));
        }
        file.write_all(chunk)
            .map_err(|e| io_error("write failed", &e))?;
    }
    file.sync_all().map_err(|e| io_error("sync failed", &e))
}

fn hash_reader(file: &mut File, cancel: &CancelToken) -> Result<(String, u64), PackError> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; WRITE_CHUNK];
    let mut len = 0u64;
    loop {
        check_token(cancel)?;
        let n = file
            .read(&mut buf)
            .map_err(|e| io_error("cannot read output", &e))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        len += n as u64;
    }
    Ok((hex(&hasher.finalize()), len))
}

fn publish(
    built: &BuiltPackage,
    target: &Target,
    control: &PackControl,
) -> Result<PackageDigest, PackError> {
    let mut owned = Owned {
        file: None,
        dir: None,
    };
    let mut temp = create_temp(target, &mut owned)?;
    write_temp(&mut temp, &built.bytes, control)?;
    drop(temp);
    let temp_path = owned.file.clone().unwrap_or_default();

    // The archive is closed: the outer digest covers exactly the on-disk bytes, and the
    // import validator accepts it before anything is published.
    let mut closed = File::open(&temp_path).map_err(|e| io_error("cannot reopen output", &e))?;
    let digest = verify_package_archive(
        &mut closed,
        built,
        &target.parent,
        &control.cancel,
        &ImportOptions::default(),
    )?;
    drop(closed);
    check_cancel(control)?;

    // Re-check the target immediately before replacing it.
    check_existing(&target.path, control)?;
    if control.overwrite {
        fs::rename(&temp_path, &target.path).map_err(|e| io_error("cannot publish output", &e))?;
        owned.file = None;
    } else {
        // Atomic no-clobber publish: hard_link fails if the target appeared.
        match fs::hard_link(&temp_path, &target.path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                return Err(fail(
                    PackErrorCode::OverwriteRefused,
                    "output appeared during packing; overwrite was not confirmed",
                ));
            }
            Err(_) => {
                if fs::symlink_metadata(&target.path).is_ok() {
                    return Err(fail(
                        PackErrorCode::OverwriteRefused,
                        "output appeared during packing; overwrite was not confirmed",
                    ));
                }
                fs::rename(&temp_path, &target.path)
                    .map_err(|e| io_error("cannot publish output", &e))?;
                owned.file = None;
            }
        }
    }
    Ok(digest)
}

/// Creates the private verification library root inside `parent`.
fn create_scratch_dir(parent: &Path, hint: &str) -> Result<PathBuf, PackError> {
    let safe: String = hint
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .take(64)
        .collect();
    for _ in 0..16 {
        let dir = parent.join(format!(".{safe}.{}.verify", unique_suffix()));
        match fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(io_error("cannot create verification root", &e)),
        }
    }
    Err(fail(
        PackErrorCode::Io,
        "cannot find an unused verification directory name",
    ))
}
