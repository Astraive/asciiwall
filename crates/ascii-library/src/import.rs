//! End-to-end local import into the library (PKG-006 + PKG-008 + LIBAPP-001 wiring, QA-114).
//!
//! [`Library::import_archive`] is the one call every front end (CLI, desktop UI service)
//! uses to bring a local archive into the library:
//!
//! 1. The shared importer ([`ascii_package::import_archive_detailed`]) extracts into private
//!    staging, counts actual decompressed output against the caps, validates the manifest,
//!    scene and resources, and commits one content-addressed immutable tree with a single
//!    atomic rename. Any failure before that rename (rejection, cancellation, disk full,
//!    I/O, crash) removes the owned staging tree and installs nothing.
//! 2. The index is consulted under the importer's commit lock through an
//!    [`ascii_package::IdentityGuard`], so the same ID and version with a different archive
//!    hash is refused before the rename, whether it lives in `packages/` or only in the index.
//!    Both checks use the shared `ascii_core` rule ([`ascii_core::PackageRelease::conflict_with`])
//!    and report its [`ReleaseConflict`].
//! 3. The committed receipt is handed to the index ([`Library::install_receipt_with`]). Import
//!    is not Apply: assignments and variants are never changed here.
//!
//! A crash between the commit rename and the index write leaves a committed, verifiable tree
//! that the index does not list yet; [`Library::recover`] removes abandoned owned staging and
//! re-indexes committed trees from their bytes. Existing packages, index entries and
//! assignments are never modified by an interrupted import.

use ascii_core::ReleaseConflict;
use ascii_package::{
    CancelToken, IdentityGuard, ImportDisposition, ImportError, ImportErrorCode, ImportOptions,
    ImportReceipt, RecoveryReport, import_archive_detailed, recover_library, release_descriptor,
};
use std::collections::BTreeMap;
use std::fmt;
use std::io::{Read, Seek};
use std::sync::Arc;

use crate::{
    error::{Error, ErrorCode},
    index::{InstallOptions, Library, LibraryEntry},
    rebuild::RebuildReport,
};

/// A successful library import.
#[derive(Clone, Debug)]
pub struct LibraryImport {
    /// The committed (or deduplicated) receipt.
    pub receipt: ImportReceipt,
    /// Whether this call committed the tree or found the identical tree installed.
    pub disposition: ImportDisposition,
    /// The index entry now describing the package.
    pub entry: LibraryEntry,
}

/// Why a library import did not complete.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LibraryImportError {
    /// Rejected, cancelled or failed before the commit point: nothing was installed and the
    /// private staging tree was removed. Carries the importer's typed error.
    Import(ImportError),
    /// The same ID and version is already installed or indexed with another archive hash.
    /// Nothing was replaced. `conflict` is the shared `ascii_core` verdict when both digests
    /// were readable.
    Conflict {
        conflict: Option<Box<ReleaseConflict>>,
        stored_sha256: Option<String>,
        proposed_sha256: Option<String>,
    },
    /// The tree is committed and verifiable, but recording it in the index failed. The
    /// package is installed and [`Library::recover`] (or [`Library::rebuild`]) indexes it.
    IndexPending {
        receipt: Box<ImportReceipt>,
        error: Error,
    },
}

impl LibraryImportError {
    /// Stable code for logs and CLI JSON.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::Import(error) => error.code.as_str(),
            Self::Conflict { .. } => "library.identity_conflict",
            Self::IndexPending { .. } => "library.index_pending",
        }
    }
}

impl fmt::Display for LibraryImportError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Import(error) => error.fmt(formatter),
            Self::Conflict { .. } => formatter.write_str(
                "library.identity_conflict: same ID and version is already installed with a \
                 different archive hash; nothing was replaced",
            ),
            Self::IndexPending { error, .. } => write!(
                formatter,
                "library.index_pending: package committed but not yet indexed ({error})"
            ),
        }
    }
}

impl std::error::Error for LibraryImportError {}

/// What [`Library::recover`] found and repaired.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LibraryRecovery {
    /// Package-tree recovery (abandoned staging removed, committed and damaged trees).
    pub packages: RecoveryReport,
    /// The index rebuild that followed.
    pub index: RebuildReport,
}

impl Library {
    /// Imports a local archive end to end: shared importer, index identity guard, commit,
    /// index handoff. See the module documentation.
    ///
    /// `options.identity_guard` is replaced by this library's index view; every other
    /// importer option (limits, worker, origin, host, fault hook) is honored.
    ///
    /// # Errors
    ///
    /// [`LibraryImportError::Import`] for any failure before the commit point,
    /// [`LibraryImportError::Conflict`] for a same-identity different-hash archive and
    /// [`LibraryImportError::IndexPending`] when only the index handoff failed.
    pub fn import_archive<R: Read + Seek>(
        &mut self,
        input: &mut R,
        cancel: &CancelToken,
        options: &ImportOptions,
        install: &InstallOptions,
    ) -> Result<LibraryImport, LibraryImportError> {
        let known: BTreeMap<(String, String), String> = self
            .entries
            .iter()
            .map(|(key, entry)| (key.clone(), entry.archive_sha256.clone()))
            .collect();
        let known = Arc::new(known);
        let guard: IdentityGuard = Arc::new(move |id: &str, version: &str| {
            known.get(&(id.to_owned(), version.to_owned())).cloned()
        });
        let mut options = options.clone();
        options.identity_guard = Some(guard);

        let outcome = match import_archive_detailed(input, &self.root, cancel, &options) {
            Ok(outcome) => outcome,
            Err(error) if error.code == ImportErrorCode::IdentityConflict => {
                return Err(self.conflict_from_import(error));
            }
            Err(error) => return Err(LibraryImportError::Import(error)),
        };
        match self.install_receipt_with(outcome.receipt.clone(), install) {
            Ok(entry) => Ok(LibraryImport {
                receipt: outcome.receipt,
                disposition: outcome.disposition,
                entry,
            }),
            Err(error) if error.code == ErrorCode::IdentityConflict => {
                // Another writer indexed the same identity between the guard snapshot and
                // the handoff. The committed tree stays (immutable, rebuildable); the index
                // entry is not replaced.
                Err(self.conflict_for(&outcome.receipt))
            }
            Err(error) => Err(LibraryImportError::IndexPending {
                receipt: Box::new(outcome.receipt),
                error,
            }),
        }
    }

    /// The `ascii_core` release conflict between `receipt` and what the index records for
    /// the same `(id, version)`, if any.
    #[must_use]
    pub fn release_conflict(&self, receipt: &ImportReceipt) -> Option<ReleaseConflict> {
        let stored = self.entries.get(&(
            receipt.metadata.id.clone(),
            receipt.metadata.version.clone(),
        ))?;
        let stored = release_descriptor(&stored.id, &stored.version, &stored.archive_sha256)?;
        stored.conflict_with(receipt.release()?)
    }

    /// Crash recovery for the whole library: removes verified owned abandoned staging,
    /// reports committed and damaged trees (never deleting them) and rebuilds the index so a
    /// tree committed just before a crash is listed. Assignments and variants are untouched.
    /// Call when no import is running.
    ///
    /// # Errors
    ///
    /// [`ErrorCode::IndexIo`] when staging cleanup fails, plus index persistence errors.
    pub fn recover(&mut self) -> Result<LibraryRecovery, Error> {
        let packages = recover_library(&self.root).map_err(|_| {
            Error::new(
                ErrorCode::IndexIo,
                "staging",
                "abandoned staging could not be cleaned",
            )
        })?;
        let index = self.rebuild()?;
        Ok(LibraryRecovery { packages, index })
    }

    fn conflict_from_import(&self, error: ImportError) -> LibraryImportError {
        match error.release_conflict.map(|conflict| *conflict) {
            Some(
                conflict @ ReleaseConflict::ContentDigestChanged {
                    stored, proposed, ..
                },
            ) => LibraryImportError::Conflict {
                conflict: Some(Box::new(conflict)),
                stored_sha256: Some(hex(stored.as_bytes())),
                proposed_sha256: Some(hex(proposed.as_bytes())),
            },
            conflict => LibraryImportError::Conflict {
                conflict: conflict.map(Box::new),
                stored_sha256: None,
                proposed_sha256: None,
            },
        }
    }

    fn conflict_for(&self, receipt: &ImportReceipt) -> LibraryImportError {
        let stored_sha256 = self
            .entries
            .get(&(
                receipt.metadata.id.clone(),
                receipt.metadata.version.clone(),
            ))
            .map(|entry| entry.archive_sha256.clone());
        LibraryImportError::Conflict {
            conflict: self.release_conflict(receipt).map(Box::new),
            stored_sha256,
            proposed_sha256: Some(receipt.archive_sha256.clone()),
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    use fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}
