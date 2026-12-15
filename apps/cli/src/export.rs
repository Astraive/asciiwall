//! CLI integration of the transactional export pipeline (VID-014): hardened publication
//! backend, failure mapping and receipt rendering for `convert`, `bake` and `package export`
//! file outputs.

use std::fs::File;
use std::io;
use std::path::Path;

use ascii_core::CancellationToken;
use ascii_package::PackError;
use ascii_render::commit::{
    CommitError, Committer, ExportAdmission, ExportFailure, ExportProducer, ExportReceipt,
    ExportRequest, FailureReason, TargetKind,
};
use ascii_render::{ExportError, PngExportError, SequenceExportError, VideoExportError};

use crate::diagnostic::CliError;
use crate::output::{PublishError, publish_file};

/// Output ceiling for a single committed export.
pub(crate) const MAX_EXPORT_BYTES: u64 = 512 * 1024 * 1024;

/// Publishes through the CLI's hardened path (Windows offline handle pinning when prepared).
pub(crate) struct CliCommitter<'a> {
    #[cfg(windows)]
    prepared: Option<&'a crate::windows_path::PreparedOutput>,
    #[cfg(not(windows))]
    _marker: std::marker::PhantomData<&'a ()>,
}

impl CliCommitter<'_> {
    #[cfg(windows)]
    pub(crate) fn new(prepared: Option<&crate::windows_path::PreparedOutput>) -> CliCommitter<'_> {
        CliCommitter { prepared }
    }

    #[cfg(not(windows))]
    pub(crate) fn new() -> CliCommitter<'static> {
        CliCommitter {
            _marker: std::marker::PhantomData,
        }
    }
}

fn commit_error(error: PublishError) -> CommitError {
    match error {
        PublishError::Cancelled => CommitError::Cancelled,
        PublishError::DestinationExists => CommitError::DestinationExists,
        PublishError::NoClobberUnsupported => CommitError::NoClobberUnsupported,
        PublishError::Io(error) => CommitError::Io(error),
    }
}

impl Committer for CliCommitter<'_> {
    fn commit(
        &self,
        destination: &Path,
        overwrite: bool,
        cancel: &CancellationToken,
        write: &mut dyn FnMut(&mut File) -> io::Result<()>,
    ) -> Result<(), CommitError> {
        #[cfg(windows)]
        if let Some(prepared) = self.prepared {
            return prepared
                .publish(overwrite, cancel, |file| write(file))
                .map_err(commit_error);
        }
        publish_file(destination, overwrite, cancel, |file| write(file)).map_err(commit_error)
    }

    fn guarantee(&self) -> &'static str {
        if cfg!(windows) {
            "handle-relative owner-only staging on the destination filesystem, published with an \
atomic replace or no-clobber rename; filesystems without atomic rename are not covered"
        } else {
            "private staging on the destination filesystem, published with an atomic \
rename/no-clobber link where the filesystem supports it; unsupported no-clobber fails closed"
        }
    }
}

/// Runs one export transaction with the CLI's limits.
pub(crate) fn run_export(
    producer: &dyn ExportProducer,
    committer: &dyn Committer,
    destination: &Path,
    overwrite: bool,
    cancellation: &CancellationToken,
) -> Result<ExportReceipt, ExportFailure> {
    // A CLI process runs exactly one export; long-lived hosts share one gate across requests.
    let admission = ExportAdmission::new(1);
    ascii_render::commit::export(
        &ExportRequest {
            destination: destination.to_owned(),
            overwrite,
            producer,
            committer,
            admission: &admission,
            max_output_bytes: MAX_EXPORT_BYTES,
        },
        cancellation,
    )
}

pub(crate) fn failure_error(failure: ExportFailure) -> CliError {
    let package = failure.target == TargetKind::Package;
    match failure.reason {
        FailureReason::Busy => CliError::resource("too many concurrent exports are running"),
        FailureReason::Cancelled if package => {
            CliError::cancelled("package export was cancelled; nothing was published")
        }
        FailureReason::Cancelled => {
            CliError::cancelled("conversion was cancelled before output publication")
        }
        FailureReason::UnsupportedTarget(_) => {
            CliError::validation("requested export target is not supported")
        }
        FailureReason::DestinationExists => {
            CliError::usage("output already exists; use --overwrite to replace it")
        }
        FailureReason::NoClobberUnsupported => {
            CliError::io("destination filesystem does not support atomic no-clobber publication")
        }
        FailureReason::OutputTooLarge(_) => {
            CliError::resource("export output exceeds the configured size limit")
        }
        FailureReason::Producer(error) => match error.downcast::<PngExportError>() {
            Ok(png) => crate::png_export_error(*png),
            Err(error) => {
                if let Some(pack) = error.downcast_ref::<PackError>() {
                    crate::package::pack_export_error(pack)
                } else if let Some(export) = error.downcast_ref::<ExportError>() {
                    crate::export_error(*export)
                } else if let Some(video) = error.downcast_ref::<VideoExportError>() {
                    video_error(video)
                } else if let Some(sequence) = error.downcast_ref::<SequenceExportError>() {
                    match sequence {
                        SequenceExportError::Frame(error) => crate::core_error(*error),
                        SequenceExportError::GridChanged { .. } => {
                            CliError::validation("a converted frame changed the exported grid")
                        }
                        SequenceExportError::Clip(_) => {
                            CliError::io("cannot write ascii-clip output")
                        }
                    }
                } else {
                    CliError::io("cannot produce conversion output")
                }
            }
        },
        FailureReason::Validation(why) if package => CliError::dynamic(
            3,
            "pack.verification_failed",
            "validation",
            format!(
                "the exported package failed import validation before publication; nothing was \
                 committed: {}",
                crate::diagnostic::strip_terminal_controls(&why)
            ),
        ),
        FailureReason::Validation(_) => {
            CliError::graphics("exported output failed pre-commit validation")
        }
        FailureReason::Io(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            CliError::permission("cannot write conversion output")
        }
        FailureReason::Io(error) if package && error.kind() == io::ErrorKind::StorageFull => {
            CliError::dynamic(
                8,
                "pack.disk_full",
                "io",
                "not enough space for the package; nothing was published",
            )
        }
        FailureReason::Io(_) if package => CliError::io("cannot write package output"),
        FailureReason::Io(_) => CliError::io("cannot write conversion output"),
    }
}

fn video_error(error: &VideoExportError) -> CliError {
    match error {
        VideoExportError::Canceled => {
            CliError::cancelled("export was cancelled before output publication")
        }
        VideoExportError::Capability(capability) => {
            CliError::capability_detail(capability.to_string(), None)
        }
        VideoExportError::BudgetDenied { .. } | VideoExportError::InFlightLimit(_) => {
            CliError::resource("video export exceeds configured memory limits")
        }
        VideoExportError::Source(_) => CliError::graphics("cannot render video frames"),
        VideoExportError::InvalidPixelFormat(_) | VideoExportError::Encoder(_) => {
            CliError::graphics("the video encoder rejected the rendered frames")
        }
        VideoExportError::Validation(_) => {
            CliError::graphics("exported output failed pre-commit validation")
        }
        VideoExportError::Target(_) => CliError::io("cannot write video output"),
    }
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}

/// Complete machine-readable receipt for `--json` status.
pub(crate) fn receipt_json(receipt: &ExportReceipt) -> serde_json::Value {
    serde_json::json!({
        "outcome": "committed",
        "target": receipt.target.name(),
        "path": receipt.target_path.to_string_lossy(),
        "source_digest_sha256": hex(&receipt.source_digest),
        "output_digest_sha256": hex(&receipt.output_digest),
        "output_bytes": receipt.output_bytes,
        "font_fingerprint": receipt.font_fingerprint.map(|f| hex(&f)),
        "grid": receipt.grid.map(|(columns, rows)| serde_json::json!({"columns": columns, "rows": rows})),
        "algorithm": receipt.algorithm,
        "backend": receipt.backend,
        "elapsed_ms": u64::try_from(receipt.elapsed.as_millis()).unwrap_or(u64::MAX),
        "validation": {
            "passed": true,
            "reader": receipt.validation.reader,
            "detail": receipt.validation.detail,
        },
        "replaced_existing": receipt.replaced_existing,
        "commit_guarantee": receipt.commit_guarantee,
        "limitations": receipt.limitations,
    })
}
