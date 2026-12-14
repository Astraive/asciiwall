//! Transactional, cancellable export commits and complete receipts (VID-014).
//!
//! [`export`] runs one [`ExportProducer`] into private staging on the destination filesystem,
//! validates the finished bytes with the target's own reader, and only then publishes them
//! through a [`Committer`]. Any failure, cancellation or validation mismatch leaves an existing
//! destination byte-for-byte unchanged and removes owned staging files. Success is reported
//! only by an [`ExportReceipt`]; failures are an [`ExportFailure`] that never claims success.
//!
//! # Replacement guarantees
//!
//! [`LocalCommitter`] stages with `tempfile` beside the destination and publishes with the
//! platform rename: on Windows `MoveFileExW` (replace-existing for overwrite, fail-if-exists for
//! no-clobber), on POSIX `rename(2)` / `link(2)`. Replacement is atomic only when the filesystem
//! implements these operations atomically; network, FAT-class and some overlay filesystems may
//! expose a window in which a crash leaves the old or new file but never a mix we can detect.
//! A no-clobber commit that the filesystem cannot perform fails closed
//! ([`CommitError::NoClobberUnsupported`]) instead of overwriting. Hosts with stronger
//! handle-bound publication (the CLI) supply their own [`Committer`].

use std::cell::Cell;
use std::error::Error as StdError;
use std::fmt;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use ascii_core::CancellationToken;
use sha2::{Digest, Sha256};

/// The artifact kinds an export request can name.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TargetKind {
    /// Plain text rows.
    Text,
    /// Text rows with SGR colors.
    Ansi,
    /// A still PNG image.
    Png,
    /// An ASCII clip (VID-012 container).
    Clip,
    /// A rendered video file.
    Video,
    /// A portable `.asciiwall` package (delegated to the package crates).
    Package,
    /// Vector output; intentionally disabled until a safe outlined/raster design exists.
    Svg,
}

impl TargetKind {
    /// Stable lowercase name used in receipts and CLI status.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Text => "txt",
            Self::Ansi => "ansi",
            Self::Png => "png",
            Self::Clip => "ascii-clip",
            Self::Video => "video",
            Self::Package => "package",
            Self::Svg => "svg",
        }
    }

    /// Whether any producer may be committed for this kind. SVG is always disabled.
    #[must_use]
    pub const fn is_enabled(self) -> bool {
        !matches!(self, Self::Svg)
    }
}

/// Failure while staging or publishing; the destination is unchanged unless a commit succeeded.
#[derive(Debug)]
pub enum CommitError {
    /// Cancellation was observed before publication.
    Cancelled,
    /// The destination exists and overwrite was not requested (checked atomically at commit).
    DestinationExists,
    /// The filesystem cannot perform an atomic no-clobber publish.
    NoClobberUnsupported,
    /// Staging, flushing or publishing failed (for example disk full or a rename error).
    Io(io::Error),
}

impl fmt::Display for CommitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => f.write_str("export cancelled before publication"),
            Self::DestinationExists => f.write_str("output destination already exists"),
            Self::NoClobberUnsupported => {
                f.write_str("destination filesystem cannot publish without replacing")
            }
            Self::Io(error) => write!(f, "output publication failed: {error}"),
        }
    }
}

impl StdError for CommitError {}

/// Writes a staged artifact and atomically publishes it on the destination filesystem.
pub trait Committer {
    /// Stages beside `destination`, runs `write` against the staged file (which must also have
    /// validated it), then publishes. On every error the staged file is removed and an existing
    /// destination is left unchanged.
    ///
    /// # Errors
    /// Returns [`CommitError`] when staging, `write`, or publication fails.
    fn commit(
        &self,
        destination: &Path,
        overwrite: bool,
        cancel: &CancellationToken,
        write: &mut dyn FnMut(&mut File) -> io::Result<()>,
    ) -> Result<(), CommitError>;

    /// Human-readable statement of what this committer guarantees, recorded in receipts.
    fn guarantee(&self) -> &'static str;
}

/// Same-directory `tempfile` staging with platform rename publication.
#[derive(Clone, Copy, Debug, Default)]
pub struct LocalCommitter;

impl Committer for LocalCommitter {
    fn commit(
        &self,
        destination: &Path,
        overwrite: bool,
        cancel: &CancellationToken,
        write: &mut dyn FnMut(&mut File) -> io::Result<()>,
    ) -> Result<(), CommitError> {
        if cancel.is_cancelled() {
            return Err(CommitError::Cancelled);
        }
        let parent = destination
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let mut staging = tempfile::Builder::new()
            .prefix(".asciiwall-export-")
            .tempfile_in(parent)
            .map_err(CommitError::Io)?;
        let io_or_cancel = |error: io::Error| {
            if cancel.is_cancelled() {
                CommitError::Cancelled
            } else {
                CommitError::Io(error)
            }
        };
        write(staging.as_file_mut()).map_err(io_or_cancel)?;
        staging.as_file_mut().flush().map_err(io_or_cancel)?;
        staging.as_file().sync_all().map_err(io_or_cancel)?;
        let published = cancel
            .commit_if_not_cancelled(|| {
                if overwrite {
                    staging
                        .persist(destination)
                        .map(|_| ())
                        .map_err(|e| e.error)
                } else {
                    staging
                        .persist_noclobber(destination)
                        .map(|_| ())
                        .map_err(|e| e.error)
                }
            })
            .map_err(|_| CommitError::Cancelled)?;
        published.map_err(|error| match error.kind() {
            io::ErrorKind::AlreadyExists => CommitError::DestinationExists,
            io::ErrorKind::Unsupported => CommitError::NoClobberUnsupported,
            _ => CommitError::Io(error),
        })
    }

    fn guarantee(&self) -> &'static str {
        "staged beside the destination and published with the platform rename; atomic only where \
the filesystem's rename is atomic, no-clobber fails closed"
    }
}

/// Bounded concurrent-export admission: a request that cannot be admitted fails immediately.
#[derive(Debug)]
pub struct ExportAdmission {
    limit: usize,
    active: AtomicUsize,
}

/// Holds one admission slot until dropped.
#[derive(Debug)]
pub struct ExportPermit<'a> {
    admission: &'a ExportAdmission,
}

impl ExportAdmission {
    /// Creates a gate admitting at most `limit` simultaneous exports (minimum one).
    #[must_use]
    pub const fn new(limit: usize) -> Self {
        Self {
            limit: if limit == 0 { 1 } else { limit },
            active: AtomicUsize::new(0),
        }
    }

    /// Exports currently admitted.
    #[must_use]
    pub fn active(&self) -> usize {
        self.active.load(Ordering::Acquire)
    }

    /// Tries to take a slot without blocking.
    #[must_use]
    pub fn try_admit(&self) -> Option<ExportPermit<'_>> {
        let mut current = self.active.load(Ordering::Acquire);
        loop {
            if current >= self.limit {
                return None;
            }
            match self.active.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Some(ExportPermit { admission: self }),
                Err(observed) => current = observed,
            }
        }
    }
}

impl Drop for ExportPermit<'_> {
    fn drop(&mut self) {
        self.admission.active.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Facts a producer reports about what it wrote.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ProducedMetadata {
    /// Digest of the source and the full export specification.
    pub source_digest: [u8; 32],
    /// Fingerprint of the glyph table (font, raster size, repertoire) when one applies.
    pub font_fingerprint: Option<[u8; 32]>,
    /// Character grid `(columns, rows)` when one applies.
    pub grid: Option<(u32, u32)>,
    /// Conversion/rendering algorithm identity.
    pub algorithm: String,
    /// Actual codec, renderer or backend identity.
    pub backend: String,
    /// Target-specific losses and caveats disclosed to the user.
    pub limitations: Vec<String>,
}

/// Why a producer did not finish.
#[derive(Debug)]
pub enum ProduceError {
    /// Cancellation was observed.
    Cancelled,
    /// Writing the staged file failed (for example disk full).
    Io(io::Error),
    /// The encoder/renderer/serializer failed; the original error is preserved.
    Failed(Box<dyn StdError + Send + Sync>),
}

/// What the target's own reader confirmed about the finished file.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ValidationReport {
    /// The reader used, for example `utf-8 grid reader` or `png decoder`.
    pub reader: &'static str,
    /// What was verified.
    pub detail: String,
}

/// Seekable staging sink handed to producers. Containers whose index or header is written after
/// their payload (ASCII clips) seek back and may reread what they wrote; every byte still lands
/// in the same staged file, under the same size limit and cancellation checks.
pub trait ExportSink: Read + Write + Seek {}

impl<T: Read + Write + Seek + ?Sized> ExportSink for T {}

/// One export target implementation. `produce` writes the complete artifact; `validate`
/// reopens it with the target's reader before anything is published.
pub trait ExportProducer {
    /// The artifact kind produced.
    fn target(&self) -> TargetKind;

    /// Writes the complete artifact to `out` (positioned at its start), polling `cancel`.
    ///
    /// # Errors
    /// Returns [`ProduceError`] when serialization, encoding or writing fails.
    fn produce(
        &self,
        out: &mut dyn ExportSink,
        cancel: &CancellationToken,
    ) -> Result<ProducedMetadata, ProduceError>;

    /// Reads the finished file back from its start and verifies it.
    ///
    /// # Errors
    /// Returns a description of the mismatch; nothing is committed.
    fn validate(
        &self,
        file: &mut File,
        metadata: &ProducedMetadata,
        cancel: &CancellationToken,
    ) -> Result<ValidationReport, String>;
}

/// A request to export one artifact to one destination.
pub struct ExportRequest<'a> {
    /// Final destination path.
    pub destination: PathBuf,
    /// Replace an existing destination. Never implicit: the caller must opt in explicitly.
    pub overwrite: bool,
    /// Target implementation.
    pub producer: &'a dyn ExportProducer,
    /// Publication backend.
    pub committer: &'a dyn Committer,
    /// Concurrent-export gate.
    pub admission: &'a ExportAdmission,
    /// Upper bound on the staged artifact size in bytes.
    pub max_output_bytes: u64,
}

/// Evidence that a complete, validated artifact was committed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExportReceipt {
    /// Where the artifact was committed.
    pub target_path: PathBuf,
    /// Artifact kind.
    pub target: TargetKind,
    /// Digest of the source and export specification.
    pub source_digest: [u8; 32],
    /// SHA-256 of the committed bytes.
    pub output_digest: [u8; 32],
    /// Committed length in bytes.
    pub output_bytes: u64,
    /// Glyph-table fingerprint when one applies.
    pub font_fingerprint: Option<[u8; 32]>,
    /// Character grid when one applies.
    pub grid: Option<(u32, u32)>,
    /// Algorithm identity.
    pub algorithm: String,
    /// Actual codec/renderer/backend identity.
    pub backend: String,
    /// Wall time from admission to commit.
    pub elapsed: Duration,
    /// Target-reader validation that passed before the commit.
    pub validation: ValidationReport,
    /// Whether an existing destination was replaced.
    pub replaced_existing: bool,
    /// Platform replacement guarantee that applied.
    pub commit_guarantee: &'static str,
    /// Disclosed losses and caveats.
    pub limitations: Vec<String>,
}

/// Terminal state of a non-committed export.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FailureOutcome {
    /// The export stopped on request.
    Canceled,
    /// The export failed or was refused.
    Failed,
}

/// Why an export was not committed.
#[derive(Debug)]
pub enum FailureReason {
    /// The concurrent-export limit was reached.
    Busy,
    /// Cancellation was observed.
    Cancelled,
    /// The target kind has no enabled producer.
    UnsupportedTarget(TargetKind),
    /// The destination exists and overwrite was not requested.
    DestinationExists,
    /// Atomic no-clobber publication is unavailable.
    NoClobberUnsupported,
    /// The staged artifact exceeded `max_output_bytes`.
    OutputTooLarge(u64),
    /// The producer failed; the original error is preserved.
    Producer(Box<dyn StdError + Send + Sync>),
    /// The completed output failed its target reader.
    Validation(String),
    /// Writing, flushing, or publishing failed.
    Io(io::Error),
}

/// An export that committed nothing. It is itself the failure/canceled receipt.
#[derive(Debug)]
pub struct ExportFailure {
    /// `Canceled` or `Failed`; never success.
    pub outcome: FailureOutcome,
    /// Cause.
    pub reason: FailureReason,
    /// Requested destination.
    pub target_path: PathBuf,
    /// Requested kind.
    pub target: TargetKind,
    /// Time spent before stopping.
    pub elapsed: Duration,
    /// Always `false`: failures never commit partial output.
    pub committed: bool,
    /// Whether the destination existed before and is guaranteed unchanged.
    pub existing_output_preserved: bool,
}

impl fmt::Display for ExportFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let what = self.target.name();
        match &self.reason {
            FailureReason::Busy => write!(f, "{what} export refused: too many concurrent exports"),
            FailureReason::Cancelled => write!(f, "{what} export canceled; nothing was committed"),
            FailureReason::UnsupportedTarget(kind) => {
                write!(
                    f,
                    "{} export is not supported; nothing was committed",
                    kind.name()
                )
            }
            FailureReason::DestinationExists => {
                write!(f, "{what} output exists; explicit overwrite is required")
            }
            FailureReason::NoClobberUnsupported => {
                write!(
                    f,
                    "{what} export needs atomic no-clobber publication, which is unavailable"
                )
            }
            FailureReason::OutputTooLarge(limit) => {
                write!(f, "{what} export exceeded the {limit}-byte output limit")
            }
            FailureReason::Producer(error) => write!(f, "{what} export failed: {error}"),
            FailureReason::Validation(why) => {
                write!(
                    f,
                    "{what} output failed validation: {why}; nothing was committed"
                )
            }
            FailureReason::Io(error) => write!(f, "{what} export failed: {error}"),
        }
    }
}

impl StdError for ExportFailure {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match &self.reason {
            FailureReason::Producer(error) => Some(error.as_ref()),
            FailureReason::Io(error) => Some(error),
            _ => None,
        }
    }
}

struct StagingSink<'f> {
    file: &'f mut File,
    cancel: &'f CancellationToken,
    limit: u64,
    position: u64,
    exceeded: &'f Cell<bool>,
}

impl Write for StagingSink<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.cancel.is_cancelled() {
            return Err(io::Error::other("export cancelled"));
        }
        let end = self.position.saturating_add(buf.len() as u64);
        if end > self.limit {
            self.exceeded.set(true);
            return Err(io::Error::other("export output limit exceeded"));
        }
        let count = self.file.write(buf)?;
        self.position += count as u64;
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl Read for StagingSink<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancel.is_cancelled() {
            return Err(io::Error::other("export cancelled"));
        }
        let count = self.file.read(buf)?;
        self.position += count as u64;
        Ok(count)
    }
}

impl Seek for StagingSink<'_> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.position = self.file.seek(position)?;
        Ok(self.position)
    }
}

/// Hashes the staged file from its start, polling cancellation per block.
fn digest_staged(file: &mut File, cancel: &CancellationToken) -> io::Result<([u8; 32], u64)> {
    file.seek(SeekFrom::Start(0))?;
    let mut hasher = Sha256::new();
    let mut total = 0_u64;
    let mut block = vec![0_u8; 64 * 1024];
    loop {
        if cancel.is_cancelled() {
            return Err(io::Error::other("export cancelled"));
        }
        let count = file.read(&mut block)?;
        if count == 0 {
            return Ok((hasher.finalize().into(), total));
        }
        hasher.update(&block[..count]);
        total += count as u64;
    }
}

/// Runs one export transaction.
///
/// # Errors
/// Returns an [`ExportFailure`] (never a success receipt) when admission is refused, the
/// target is unsupported, the destination exists without `overwrite`, production, validation
/// or publication fails, or `cancel` is signalled. In every such case the destination keeps its
/// previous bytes and owned staging files are removed.
pub fn export(
    request: &ExportRequest<'_>,
    cancel: &CancellationToken,
) -> Result<ExportReceipt, ExportFailure> {
    let started = Instant::now();
    let target = request.producer.target();
    let existed_before = request.destination.exists();
    let fail = |outcome, reason| ExportFailure {
        outcome,
        reason,
        target_path: request.destination.clone(),
        target,
        elapsed: started.elapsed(),
        committed: false,
        existing_output_preserved: existed_before,
    };
    let failed = |reason| fail(FailureOutcome::Failed, reason);
    let canceled = || fail(FailureOutcome::Canceled, FailureReason::Cancelled);

    if cancel.is_cancelled() {
        return Err(canceled());
    }
    if !target.is_enabled() {
        return Err(failed(FailureReason::UnsupportedTarget(target)));
    }
    let Some(_permit) = request.admission.try_admit() else {
        return Err(failed(FailureReason::Busy));
    };
    if !request.overwrite && existed_before {
        return Err(failed(FailureReason::DestinationExists));
    }

    let exceeded = Cell::new(false);
    let mut produced: Option<(ProducedMetadata, [u8; 32], u64, ValidationReport)> = None;
    let mut producer_failure: Option<ProduceError> = None;
    let mut validation_failure: Option<String> = None;
    let committed = request.committer.commit(
        &request.destination,
        request.overwrite,
        cancel,
        &mut |file| {
            let mut sink = StagingSink {
                file,
                cancel,
                limit: request.max_output_bytes,
                position: 0,
                exceeded: &exceeded,
            };
            let metadata = match request.producer.produce(&mut sink, cancel) {
                Ok(metadata) => metadata,
                Err(error) => {
                    producer_failure = Some(error);
                    return Err(io::Error::other("export production failed"));
                }
            };
            sink.flush()?;
            if cancel.is_cancelled() {
                return Err(io::Error::other("export cancelled"));
            }
            let staged_length = file.metadata()?.len();
            if staged_length > request.max_output_bytes {
                exceeded.set(true);
                return Err(io::Error::other("export output limit exceeded"));
            }
            let (digest, written) = digest_staged(file, cancel)?;
            if written != staged_length {
                validation_failure = Some("staged length changed while hashing".to_owned());
                return Err(io::Error::other("export validation failed"));
            }
            file.seek(SeekFrom::Start(0))?;
            match request.producer.validate(file, &metadata, cancel) {
                Ok(report) => {
                    produced = Some((metadata, digest, written, report));
                    Ok(())
                }
                Err(why) => {
                    validation_failure = Some(why);
                    Err(io::Error::other("export validation failed"))
                }
            }
        },
    );

    match committed {
        Ok(()) => {}
        Err(CommitError::Cancelled) => return Err(canceled()),
        Err(error) => {
            if cancel.is_cancelled() {
                return Err(canceled());
            }
            if exceeded.get() {
                return Err(failed(FailureReason::OutputTooLarge(
                    request.max_output_bytes,
                )));
            }
            return Err(match (producer_failure, validation_failure, error) {
                (Some(ProduceError::Cancelled), _, _) => canceled(),
                (Some(ProduceError::Io(error)), _, _) => failed(FailureReason::Io(error)),
                (Some(ProduceError::Failed(error)), _, _) => failed(FailureReason::Producer(error)),
                (None, Some(why), _) => failed(FailureReason::Validation(why)),
                (None, None, CommitError::DestinationExists) => {
                    failed(FailureReason::DestinationExists)
                }
                (None, None, CommitError::NoClobberUnsupported) => {
                    failed(FailureReason::NoClobberUnsupported)
                }
                (None, None, CommitError::Io(error)) => failed(FailureReason::Io(error)),
                (None, None, CommitError::Cancelled) => canceled(),
            });
        }
    }

    let (metadata, output_digest, output_bytes, validation) = produced
        .ok_or_else(|| failed(FailureReason::Validation("no validated output".to_owned())))?;
    Ok(ExportReceipt {
        target_path: request.destination.clone(),
        target,
        source_digest: metadata.source_digest,
        output_digest,
        output_bytes,
        font_fingerprint: metadata.font_fingerprint,
        grid: metadata.grid,
        algorithm: metadata.algorithm,
        backend: metadata.backend,
        elapsed: started.elapsed(),
        validation,
        replaced_existing: existed_before,
        commit_guarantee: request.committer.guarantee(),
        limitations: metadata.limitations,
    })
}

/// Reads the whole staged file in bounded chunks, never holding more than `limit` bytes.
pub(crate) fn read_bounded(
    file: &mut File,
    limit: u64,
    cancel: &CancellationToken,
) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    let mut chunk = [0_u8; 16 * 1024];
    loop {
        if cancel.is_cancelled() {
            return Err("validation cancelled".to_owned());
        }
        let count = file
            .read(&mut chunk)
            .map_err(|e| format!("cannot reread output: {e}"))?;
        if count == 0 {
            return Ok(bytes);
        }
        if bytes.len() as u64 + count as u64 > limit {
            return Err("output exceeds the validation limit".to_owned());
        }
        bytes.extend_from_slice(&chunk[..count]);
    }
}
