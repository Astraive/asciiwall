//! Streaming extraction of an inspected archive into private staging.
//!
//! Consumes only an [`ArchivePlan`] produced by [`inspect_archive`]; never builds
//! a path from archive content except through the portable-path-validated plan,
//! and writes only plan entries into a fresh [`StagingDir`]. Every output byte is
//! counted as it is produced, so lying headers, bombs and truncated streams stop
//! at the actual byte caps with bounded buffers.
use std::{
    fmt,
    io::{self, BufReader, Read, Seek, SeekFrom, Write},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use flate2::bufread::DeflateDecoder;
use sha2::{Digest, Sha256};

use crate::{
    archive::{
        ArchiveError, ArchiveErrorCode, CompressionMethod, EntryKind, InspectedEntry,
        MANIFEST_PATH, MAX_ARCHIVE_ENTRIES, MAX_ASSET_BYTES, MAX_EXPANDED_BYTES, MAX_FONT_BYTES,
        MAX_PREVIEW_BYTES, inspect_archive, sniff_forbidden_content,
    },
    staging::{Confinement, StagingDir, StagingError, is_disk_full},
    validation::{MAX_MANIFEST_BYTES, MAX_SCENE_BYTES},
};

/// Fixed streaming buffer size; peak buffer use never scales with claimed sizes.
pub const STREAM_BUFFER_BYTES: usize = 64 * 1024;
/// Scene document path inside a package.
pub const SCENE_PATH: &str = "scene.json";
const SNIFF_BYTES: usize = 8;

/// Hard extraction budgets. Defaults are the v1 format budgets.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExtractLimits {
    pub total_expanded_bytes: u64,
    pub entries: usize,
    pub asset_bytes: u64,
    pub manifest_bytes: u64,
    pub scene_bytes: u64,
    pub font_bytes: u64,
    pub preview_bytes: u64,
    pub wall_time: Duration,
}

impl Default for ExtractLimits {
    fn default() -> Self {
        Self {
            total_expanded_bytes: MAX_EXPANDED_BYTES,
            entries: MAX_ARCHIVE_ENTRIES,
            asset_bytes: MAX_ASSET_BYTES,
            manifest_bytes: MAX_MANIFEST_BYTES as u64,
            scene_bytes: MAX_SCENE_BYTES as u64,
            font_bytes: MAX_FONT_BYTES,
            preview_bytes: MAX_PREVIEW_BYTES,
            wall_time: Duration::from_secs(600),
        }
    }
}

impl ExtractLimits {
    fn cap_for(&self, path: &str) -> u64 {
        if path == MANIFEST_PATH {
            self.manifest_bytes
        } else if path == SCENE_PATH {
            self.scene_bytes
        } else if path.starts_with("fonts/") {
            self.font_bytes
        } else if path.starts_with("previews/") {
            self.preview_bytes
        } else {
            self.asset_bytes
        }
    }
}

/// Shared cancellation flag.
#[derive(Clone, Debug, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// Extraction options.
#[derive(Clone, Debug, Default)]
pub struct ExtractOptions {
    pub limits: ExtractLimits,
    pub cancel: CancelToken,
    /// Optional cap on bytes written to staging, modelling a disk quota. Exceeding
    /// it fails as [`ExtractErrorCode::DiskFull`].
    pub staging_quota_bytes: Option<u64>,
}

/// Stable extraction failure codes (`extract.*`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExtractErrorCode {
    /// Preflight inspection refused the archive; see `archive_code`.
    Archive,
    Io,
    Cancelled,
    Timeout,
    DiskFull,
    TooManyEntries,
    ExpandedTooLarge,
    EntryTooLarge,
    /// Actual output differs from the declared size.
    SizeMismatch,
    CrcMismatch,
    InvalidDeflate,
    /// Inflated or stored output sniffed as a nested archive or executable.
    ForbiddenContent,
    /// A staging component was a link, was substituted, or was pre-existing.
    Confinement,
}

impl ExtractErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Archive => "extract.archive",
            Self::Io => "extract.io",
            Self::Cancelled => "extract.cancelled",
            Self::Timeout => "extract.timeout",
            Self::DiskFull => "extract.disk_full",
            Self::TooManyEntries => "extract.too_many_entries",
            Self::ExpandedTooLarge => "extract.expanded_too_large",
            Self::EntryTooLarge => "extract.entry_too_large",
            Self::SizeMismatch => "extract.size_mismatch",
            Self::CrcMismatch => "extract.crc_mismatch",
            Self::InvalidDeflate => "extract.invalid_deflate",
            Self::ForbiddenContent => "extract.forbidden_content",
            Self::Confinement => "extract.confinement",
        }
    }
}

/// Typed extraction failure. Never carries a filesystem path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExtractError {
    pub code: ExtractErrorCode,
    /// Underlying preflight code when `code` is [`ExtractErrorCode::Archive`].
    pub archive_code: Option<ArchiveErrorCode>,
    /// Sanitized entry path or `$`.
    pub location: String,
    pub message: String,
    /// Actual expanded bytes counted before the failure.
    pub bytes_counted: u64,
}

impl fmt::Display for ExtractError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} at {}: {}",
            self.code.as_str(),
            self.location,
            self.message
        )
    }
}

impl std::error::Error for ExtractError {}

fn fail(code: ExtractErrorCode, location: &str, message: &str, bytes: u64) -> ExtractError {
    ExtractError {
        code,
        archive_code: None,
        location: location
            .chars()
            .filter(char::is_ascii_graphic)
            .take(80)
            .collect(),
        message: message.into(),
        bytes_counted: bytes,
    }
}

impl From<ArchiveError> for ExtractError {
    fn from(error: ArchiveError) -> Self {
        Self {
            code: ExtractErrorCode::Archive,
            archive_code: Some(error.code),
            location: error.location,
            message: error.message,
            bytes_counted: 0,
        }
    }
}

fn map_staging(error: StagingError, location: &str, bytes: u64) -> ExtractError {
    match error {
        StagingError::DiskFull => fail(ExtractErrorCode::DiskFull, location, "storage full", bytes),
        StagingError::Substitution(_)
        | StagingError::UntrustedRoot(_)
        | StagingError::NotOwned(_) => fail(
            ExtractErrorCode::Confinement,
            location,
            "staging component is a link, was substituted or is not app-owned",
            bytes,
        ),
        StagingError::Io(e) => fail(ExtractErrorCode::Io, location, &e.to_string(), bytes),
    }
}

/// One staged file in the inventory.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StagedFile {
    pub path: String,
    pub size: u64,
    pub crc32: u32,
    /// Lowercase hex SHA-256 of the bytes actually written.
    pub sha256: String,
}

/// Successful extraction: a trusted staging handle plus its inventory.
#[derive(Debug)]
pub struct StagedPackage {
    staging: StagingDir,
    archive_sha256: String,
    archive_len: u64,
    files: Vec<StagedFile>,
    directories: Vec<String>,
    total_bytes: u64,
}

impl StagedPackage {
    /// Lowercase hex SHA-256 of the external archive bytes.
    pub fn archive_sha256(&self) -> &str {
        &self.archive_sha256
    }
    pub const fn archive_len(&self) -> u64 {
        self.archive_len
    }
    pub fn files(&self) -> &[StagedFile] {
        &self.files
    }
    pub fn directories(&self) -> &[String] {
        &self.directories
    }
    pub const fn total_bytes(&self) -> u64 {
        self.total_bytes
    }
    pub fn confinement(&self) -> Confinement {
        self.staging.confinement()
    }
    pub fn staging_id(&self) -> &str {
        self.staging.id()
    }
    /// Reads an inventoried file (bounded by its recorded size).
    pub fn read(&self, path: &str) -> Option<Vec<u8>> {
        let file = self.files.iter().find(|f| f.path == path)?;
        self.staging.read_file(&file.path, file.size).ok()
    }
    /// Hands the staging handle to the commit step.
    pub(crate) fn into_staging(self) -> StagingDir {
        self.staging
    }
    /// Removes the staging tree (ownership verified first).
    pub fn discard(self) -> Result<(), StagingError> {
        self.staging.discard()
    }
}

struct Guard<'a> {
    started: Instant,
    limits: &'a ExtractLimits,
    cancel: &'a CancelToken,
}

impl Guard<'_> {
    fn check(&self, location: &str, bytes: u64) -> Result<(), ExtractError> {
        if self.cancel.is_cancelled() {
            return Err(fail(
                ExtractErrorCode::Cancelled,
                location,
                "cancelled",
                bytes,
            ));
        }
        if self.started.elapsed() >= self.limits.wall_time {
            return Err(fail(
                ExtractErrorCode::Timeout,
                location,
                "wall-time limit",
                bytes,
            ));
        }
        Ok(())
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

/// Extracts `reader` into a fresh private staging directory under `library_root`.
///
/// On any failure the owned staging tree is removed; existing library content is
/// never touched.
pub fn extract_archive<R: Read + Seek>(
    reader: &mut R,
    library_root: &Path,
    options: &ExtractOptions,
) -> Result<StagedPackage, ExtractError> {
    let guard = Guard {
        started: Instant::now(),
        limits: &options.limits,
        cancel: &options.cancel,
    };
    guard.check("$", 0)?;
    let plan = inspect_archive(reader)?;
    if plan.entries.len() > options.limits.entries {
        return Err(fail(ExtractErrorCode::TooManyEntries, "$", "entry cap", 0));
    }
    if plan.declared_expanded_bytes > options.limits.total_expanded_bytes {
        return Err(fail(
            ExtractErrorCode::ExpandedTooLarge,
            "$",
            "declared expanded bytes exceed the cap",
            0,
        ));
    }
    let archive_sha256 = digest_archive(reader, plan.archive_len, &guard)?;
    let mut staging = StagingDir::create(library_root).map_err(|e| map_staging(e, "$", 0))?;
    match extract_entries(reader, &plan.entries, &mut staging, options, &guard) {
        Ok((files, directories, total_bytes)) => Ok(StagedPackage {
            staging,
            archive_sha256,
            archive_len: plan.archive_len,
            files,
            directories,
            total_bytes,
        }),
        Err(error) => {
            // Removes only the verified app-owned staging tree.
            let _ = staging.discard();
            Err(error)
        }
    }
}

fn digest_archive<R: Read + Seek>(
    reader: &mut R,
    len: u64,
    guard: &Guard<'_>,
) -> Result<String, ExtractError> {
    let io_err = |e: io::Error| fail(ExtractErrorCode::Io, "$", &e.to_string(), 0);
    reader.seek(SeekFrom::Start(0)).map_err(io_err)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0_u8; STREAM_BUFFER_BYTES];
    let mut remaining = len;
    while remaining > 0 {
        guard.check("$", 0)?;
        let want = usize::try_from(remaining.min(buf.len() as u64)).unwrap_or(buf.len());
        let n = reader.read(&mut buf[..want]).map_err(io_err)?;
        if n == 0 {
            return Err(fail(
                ExtractErrorCode::Io,
                "$",
                "archive shrank during import",
                0,
            ));
        }
        hasher.update(&buf[..n]);
        remaining -= n as u64;
    }
    Ok(hex(&hasher.finalize()))
}

type Inventory = (Vec<StagedFile>, Vec<String>, u64);

fn extract_entries<R: Read + Seek>(
    reader: &mut R,
    entries: &[InspectedEntry],
    staging: &mut StagingDir,
    options: &ExtractOptions,
    guard: &Guard<'_>,
) -> Result<Inventory, ExtractError> {
    let mut files = Vec::new();
    let mut directories = Vec::new();
    let mut total = 0_u64;
    let mut written = 0_u64;
    let mut buf = vec![0_u8; STREAM_BUFFER_BYTES];
    for entry in entries {
        guard.check(&entry.path, total)?;
        match entry.kind {
            EntryKind::Directory => {
                let rel = entry.path.trim_end_matches('/');
                staging
                    .create_dirs(rel)
                    .map_err(|e| map_staging(e, rel, total))?;
                directories.push(rel.to_owned());
            }
            EntryKind::File => {
                let staged = extract_file(
                    reader,
                    entry,
                    staging,
                    options,
                    guard,
                    &mut buf,
                    &mut total,
                    &mut written,
                )?;
                files.push(staged);
            }
        }
    }
    Ok((files, directories, total))
}

#[allow(clippy::too_many_arguments)]
fn extract_file<R: Read + Seek>(
    reader: &mut R,
    entry: &InspectedEntry,
    staging: &mut StagingDir,
    options: &ExtractOptions,
    guard: &Guard<'_>,
    buf: &mut [u8],
    total: &mut u64,
    written: &mut u64,
) -> Result<StagedFile, ExtractError> {
    let path = entry.path.as_str();
    let limits = &options.limits;
    let cap = limits.cap_for(path);
    if entry.uncompressed_size > cap {
        return Err(fail(
            ExtractErrorCode::EntryTooLarge,
            path,
            "declared size exceeds role cap",
            *total,
        ));
    }
    let io_err = |e: &io::Error, total: u64| {
        if is_disk_full(e) {
            fail(ExtractErrorCode::DiskFull, path, "storage full", total)
        } else {
            fail(ExtractErrorCode::Io, path, &e.to_string(), total)
        }
    };
    reader
        .seek(SeekFrom::Start(entry.data_offset))
        .map_err(|e| io_err(&e, *total))?;
    let mut out = staging
        .create_file(path)
        .map_err(|e| map_staging(e, path, *total))?;

    let limit = entry.compressed_size;
    let mut source = BufReader::with_capacity(STREAM_BUFFER_BYTES / 2, (&mut *reader).take(limit));
    let mut hasher = Sha256::new();
    let mut crc = crc32fast::Hasher::new();
    let mut head = [0_u8; SNIFF_BYTES];
    let mut head_len = 0_usize;
    let mut produced = 0_u64;
    let allowed = entry.uncompressed_size.min(cap);

    let mut decoder;
    let stream: &mut dyn Read = match entry.method {
        CompressionMethod::Store => &mut source,
        CompressionMethod::Deflate => {
            decoder = DeflateDecoder::new(&mut source);
            &mut decoder
        }
    };
    let inflated = matches!(entry.method, CompressionMethod::Deflate);
    loop {
        guard.check(path, *total)?;
        let n = match stream.read(buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e)
                if inflated
                    && e.kind() != io::ErrorKind::StorageFull
                    && e.raw_os_error().is_none() =>
            {
                return Err(fail(
                    ExtractErrorCode::InvalidDeflate,
                    path,
                    "corrupt or truncated deflate stream",
                    *total,
                ));
            }
            Err(e) => return Err(io_err(&e, *total)),
        };
        let n64 = n as u64;
        // Hard actual-output counters, checked before any byte is written.
        if total
            .checked_add(n64)
            .is_none_or(|t| t > limits.total_expanded_bytes)
        {
            return Err(fail(
                ExtractErrorCode::ExpandedTooLarge,
                path,
                "actual expanded bytes exceed the total cap",
                *total,
            ));
        }
        if produced + n64 > cap {
            return Err(fail(
                ExtractErrorCode::EntryTooLarge,
                path,
                "actual output exceeds the role cap",
                *total,
            ));
        }
        if produced + n64 > allowed {
            return Err(fail(
                ExtractErrorCode::SizeMismatch,
                path,
                "actual output exceeds the declared size",
                *total,
            ));
        }
        if head_len < SNIFF_BYTES {
            let take = (SNIFF_BYTES - head_len).min(n);
            head[head_len..head_len + take].copy_from_slice(&buf[..take]);
            head_len += take;
            if head_len == SNIFF_BYTES && sniff_forbidden_content(&head).is_some() {
                return Err(fail(
                    ExtractErrorCode::ForbiddenContent,
                    path,
                    "nested archive or executable content",
                    *total,
                ));
            }
        }
        if options
            .staging_quota_bytes
            .is_some_and(|quota| written.saturating_add(n64) > quota)
        {
            return Err(fail(
                ExtractErrorCode::DiskFull,
                path,
                "staging quota exhausted",
                *total,
            ));
        }
        out.write_all(&buf[..n]).map_err(|e| io_err(&e, *total))?;
        hasher.update(&buf[..n]);
        crc.update(&buf[..n]);
        produced += n64;
        *total += n64;
        *written += n64;
    }
    if head_len > 0
        && head_len < SNIFF_BYTES
        && sniff_forbidden_content(&head[..head_len]).is_some()
    {
        return Err(fail(
            ExtractErrorCode::ForbiddenContent,
            path,
            "nested archive or executable content",
            *total,
        ));
    }
    if produced != entry.uncompressed_size {
        return Err(fail(
            ExtractErrorCode::SizeMismatch,
            path,
            "actual output differs from the declared size",
            *total,
        ));
    }
    // The compressed record must be consumed exactly.
    if source.buffer().len() as u64 + source.get_ref().limit() != 0 {
        return Err(fail(
            ExtractErrorCode::SizeMismatch,
            path,
            "trailing bytes after the compressed stream",
            *total,
        ));
    }
    let actual_crc = crc.finalize();
    if actual_crc != entry.crc32 {
        return Err(fail(
            ExtractErrorCode::CrcMismatch,
            path,
            "streamed CRC differs from the header",
            *total,
        ));
    }
    out.flush().map_err(|e| io_err(&e, *total))?;
    drop(out);
    Ok(StagedFile {
        path: path.to_owned(),
        size: produced,
        crc32: actual_crc,
        sha256: hex(&hasher.finalize()),
    })
}
