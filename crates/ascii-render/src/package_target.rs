//! Portable `.asciiwall` package [`ExportProducer`] (VID-014 delegating to PKG-009/PKG-010).
//!
//! The export transaction never renames a folder or a video into a package. Instead
//! [`PackageExportProducer`] hands the reviewed [`PackageSource`] to the package crate:
//!
//! 1. `ascii_package::build_package` plans the dependency closure from manifest references
//!    (PKG-009: rights, license texts, private-setting redaction, size budget) and builds the
//!    deterministic `ascii-package-zip-v1` archive with the final manifest (PKG-010).
//! 2. The archive bytes are written into the transaction's staging file on the destination
//!    filesystem, so they inherit its size limit, cancellation and no-clobber rules.
//! 3. Before publication `ascii_package::verify_package_archive` rehashes the staged file,
//!    reads its entry inventory back and runs the library's own import validator against a
//!    private library root beside the destination (removed afterwards).
//!
//! Only after all three steps does `commit::export` publish; every failure leaves an existing
//! destination unchanged and removes the staging file and the verification root.

use std::cell::RefCell;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ascii_core::CancellationToken;
use ascii_package::{
    BuiltPackage, CancelToken, EditabilityLoss, ExportPurpose, ImportOptions, PACKER_VERSION,
    PackContents, PackError, PackErrorCode, PackOptions, PackageDigest, PackageSource, Review,
    SourceMode, TOOLCHAIN_PROFILE, build_package, verify_package_archive,
};
use sha2::{Digest, Sha256};

use crate::commit::{
    ExportProducer, ExportSink, ProduceError, ProducedMetadata, TargetKind, ValidationReport,
};

/// Bytes written to staging per write call, so cancellation is observed between chunks.
const WRITE_CHUNK: usize = 64 * 1024;
/// How often the package crate's cancel token follows the export token.
const CANCEL_POLL: Duration = Duration::from_millis(5);

/// `.asciiwall` output of a reviewed package source through the shared package crates.
pub struct PackageExportProducer<'a> {
    source: &'a PackageSource,
    contents: &'a dyn PackContents,
    options: PackOptions,
    scratch_parent: PathBuf,
    import_options: ImportOptions,
    built: RefCell<Option<BuiltPackage>>,
    verified: RefCell<Option<PackageDigest>>,
}

impl<'a> PackageExportProducer<'a> {
    /// Creates a producer for `destination`. The import validator's private library root is
    /// created in the destination's directory, so verification runs on the same filesystem
    /// as staging. `contents` supplies the bytes of planned files only.
    #[must_use]
    pub fn new(
        source: &'a PackageSource,
        contents: &'a dyn PackContents,
        options: PackOptions,
        destination: &Path,
    ) -> Self {
        let scratch_parent = destination
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
        Self {
            source,
            contents,
            options,
            scratch_parent,
            import_options: ImportOptions::default(),
            built: RefCell::new(None),
            verified: RefCell::new(None),
        }
    }

    /// Uses `options` for the pre-publication import validation (for example the restricted
    /// resource worker a host also uses for installs). The default validates with the
    /// in-process bounded decoders.
    #[must_use]
    pub fn with_import_options(mut self, options: ImportOptions) -> Self {
        self.import_options = options;
        self
    }

    /// The PKG-010 package receipt (entries, licenses, redacted keys) once the staged archive
    /// passed import validation. It describes committed output only when `commit::export`
    /// also returned a receipt: a later publication failure (a lost no-clobber race, a
    /// refused rename) does not clear it.
    #[must_use]
    pub fn package_digest(&self) -> Option<PackageDigest> {
        self.verified.borrow().clone()
    }

    /// The PKG-009 review the archive was built from, once it was built.
    #[must_use]
    pub fn review(&self) -> Option<Review> {
        self.built
            .borrow()
            .as_ref()
            .map(|built| built.review().clone())
    }
}

/// Runs `work` with a package-crate cancel token that follows `cancel`.
fn with_package_cancel<T>(cancel: &CancellationToken, work: impl FnOnce(&CancelToken) -> T) -> T {
    let token = CancelToken::new();
    if cancel.is_cancelled() {
        token.cancel();
    }
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !done.load(Ordering::Acquire) {
                if cancel.is_cancelled() {
                    token.cancel();
                    return;
                }
                std::thread::sleep(CANCEL_POLL);
            }
        });
        let result = work(&token);
        done.store(true, Ordering::Release);
        result
    })
}

fn produce_error(error: PackError) -> ProduceError {
    match error.code {
        PackErrorCode::Cancelled => ProduceError::Cancelled,
        PackErrorCode::DiskFull => ProduceError::Io(io::Error::new(
            io::ErrorKind::StorageFull,
            error.message.clone(),
        )),
        _ => ProduceError::Failed(Box::new(error)),
    }
}

const fn source_mode_name(mode: SourceMode) -> &'static str {
    match mode {
        SourceMode::Original => "original",
        SourceMode::Baked => "baked",
    }
}

/// Digest of everything that determines the archive: packer profile, choices and the final
/// entry inventory (which includes the manifest's own hash).
fn spec_digest(options: &PackOptions, built: &BuiltPackage) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"asciiwall-package-export-v1\0");
    hasher.update(PACKER_VERSION.as_bytes());
    hasher.update(b"\0");
    hasher.update(TOOLCHAIN_PROFILE.as_bytes());
    hasher.update(b"\0");
    hasher.update([
        u8::from(options.purpose == ExportPurpose::Portable),
        u8::from(options.source_mode == SourceMode::Baked),
        u8::from(options.include_font),
        u8::from(options.include_preview),
        u8::from(options.include_fallback),
    ]);
    hasher.update(options.max_total_bytes.to_le_bytes());
    for entry in built.entries() {
        hasher.update(entry.path.as_bytes());
        hasher.update(b"\0");
        hasher.update(entry.sha256.as_bytes());
        hasher.update(entry.size.to_le_bytes());
    }
    hasher.finalize().into()
}

fn limitations(built: &BuiltPackage) -> Vec<String> {
    let review = built.review();
    let mut notes = vec![review.rights_disclosure.clone()];
    notes.extend(review.warnings.iter().cloned());
    match review.editability_loss {
        EditabilityLoss::None => {}
        EditabilityLoss::AsciiClip => notes.push(
            "The package source is a baked ASCII clip: the glyph grid and timing are kept, \
             original source detail and scene controls are not."
                .to_owned(),
        ),
        EditabilityLoss::RenderedVideo => notes.push(
            "The package source is a baked rendered video: editable glyphs and scene controls \
             cannot be reconstructed."
                .to_owned(),
        ),
    }
    if !built.excluded_settings().is_empty() {
        notes.push(format!(
            "Private settings were not exported (keys only): {}.",
            built.excluded_settings().join(", ")
        ));
    }
    notes.push(
        "Machine-specific permissions, monitor assignments and app rules are never part of a \
         portable package."
            .to_owned(),
    );
    notes.push(format!(
        "The archive is rebuilt by {PACKER_VERSION} ({TOOLCHAIN_PROFILE}); bytes reproduce for \
         the same files, resolved settings and packer profile only, so its SHA-256 can differ \
         from an archive built by another packer for the same id and version."
    ));
    notes.push("Planning and export are local; nothing is uploaded.".to_owned());
    notes
}

impl ExportProducer for PackageExportProducer<'_> {
    fn target(&self) -> TargetKind {
        TargetKind::Package
    }

    fn produce(
        &self,
        out: &mut dyn ExportSink,
        cancel: &CancellationToken,
    ) -> Result<ProducedMetadata, ProduceError> {
        *self.verified.borrow_mut() = None;
        let built = with_package_cancel(cancel, |token| {
            build_package(self.source, self.contents, &self.options, token)
        })
        .map_err(produce_error)?;
        for chunk in built.bytes().chunks(WRITE_CHUNK) {
            if cancel.is_cancelled() {
                return Err(ProduceError::Cancelled);
            }
            out.write_all(chunk).map_err(ProduceError::Io)?;
        }
        let review = built.review();
        let metadata = ProducedMetadata {
            source_digest: spec_digest(&self.options, &built),
            font_fingerprint: None,
            grid: None,
            algorithm: format!(
                "PKG-009 portable plan ({} source, {} entries, licenses {}) packed by PKG-010 \
                 {TOOLCHAIN_PROFILE}",
                source_mode_name(review.source_mode),
                built.entries().len(),
                review.licenses.join(", ")
            ),
            backend: format!("{PACKER_VERSION} deterministic archive writer"),
            limitations: limitations(&built),
        };
        *self.built.borrow_mut() = Some(built);
        Ok(metadata)
    }

    fn validate(
        &self,
        file: &mut File,
        _metadata: &ProducedMetadata,
        cancel: &CancellationToken,
    ) -> Result<ValidationReport, String> {
        let built = self.built.borrow();
        let built = built
            .as_ref()
            .ok_or("the package was not built before validation")?;
        let digest = with_package_cancel(cancel, |token| {
            verify_package_archive(
                file,
                built,
                &self.scratch_parent,
                token,
                &self.import_options,
            )
        })
        .map_err(|error| error.to_string())?;
        let detail = format!(
            "archive SHA-256 {} ({} bytes) rehashed; {} entries read back; manifest, assets, \
             licenses and resources accepted by the library import validator",
            digest.sha256,
            digest.size,
            digest.entries.len()
        );
        *self.verified.borrow_mut() = Some(digest);
        Ok(ValidationReport {
            reader: "ascii-package import validator",
            detail,
        })
    }
}
