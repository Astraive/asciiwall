//! Offline verification of draft static catalogs (LIBAPP-004) and persisted
//! trust state (LIBAPP-006).
//!
//! Verification is pure: no network client, clock or filesystem. Callers supply
//! bytes, an envelope, a trust store and (for freshness) the current time.
//! Cryptographic trust ([`verify_catalog`]) and freshness
//! ([`TrustedCatalog::freshness`]) are separate decisions. The only I/O is
//! [`TrustStateStore`] (atomic trust-state file in a caller-chosen directory,
//! LIBAPP-006); downloading belongs to LIBAPP-005.
//! The local immutable library index (LIBAPP-001, [`Library`]) is rebuildable
//! search metadata over committed package trees; see `docs/library/local-index.md`.
//! Local variants, exact version pins and safe deletion (LIBAPP-002) are
//! [`Variant`]/[`Assignment`] state next to the index; see `docs/library/local-index.md`.
//! End-to-end local import ([`Library::import_archive`]) and crash recovery
//! ([`Library::recover`]) join the shared importer to the index; see `import.rs`.
//! Trust roots, key roles, revocation, rotation and root-anchored catalog
//! policy ([`verify_catalog_with_root`]) are SEC-008.
mod catalog;
#[cfg(feature = "online-catalog")]
mod download;
mod error;
mod import;
mod index;
mod persist;
mod rebuild;
mod trust;
mod trust_root;
mod variants;

pub use catalog::{
    Catalog, CatalogEntry, Freshness, MAX_CATALOG_BYTES, MAX_CATALOG_ENTRIES,
    MAX_CATALOG_JSON_DEPTH, MAX_REMOTE_SIZE, RemoteFile, SourceKind,
};
#[cfg(feature = "online-catalog")]
pub use download::{
    CacheRecord, CancelToken, Consent, ConsentPrompt, DownloadPolicy, Downloader, Fetched,
    MAX_PREVIEW_BYTES, MAX_PREVIEW_DECODED_PIXELS, MAX_PREVIEW_DIMENSION, NETWORK_DISCLOSURE,
    PreviewFormat, PreviewImage, Request, Response, Transport, TransportError, inspect_preview,
};
pub use error::{Error, ErrorCode};
pub use import::{LibraryImport, LibraryImportError, LibraryRecovery};
pub use index::{
    INDEX_DIR, INDEX_FILE, INDEX_SCHEMA_VERSION, IndexFault, IndexHook, IndexPhase, InstallOptions,
    Library, LibraryEntry, LibraryQuery, MAX_INDEX_BYTES, MAX_INDEX_ENTRIES, MAX_TAG_BYTES,
    MAX_TAGS, Ownership, SortKey, Validity,
};
pub use persist::{
    CatalogStatus, LoadedTrust, MAX_ACCEPTED_CATALOGS, MAX_RECOVERY_REASON_BYTES,
    MAX_RECOVERY_RECEIPTS, MAX_RECOVERY_WINDOW_SECONDS, MAX_ROOT_CHAIN, MAX_TRUST_STATE_BYTES,
    MIN_RECOVERY_REASON_BYTES, RecoveryKind, RecoveryReceipt, RecoveryRequest, TRUST_STATE_FILE,
    TRUST_STATE_SCHEMA_VERSION, TrustStateStore,
};
pub use rebuild::{MAX_REPORT_ITEMS, RebuildItem, RebuildReport, RebuildStatus};
pub use trust::{
    CATALOG_DOMAIN_SEPARATOR, ED25519_SCHEME, Envelope, MAX_ENVELOPE_BYTES, MAX_KEY_ID_BYTES,
    SIGNATURE_BASE64_BYTES, SIGNATURE_BYTES, TrustStore, TrustedCatalog, verify_catalog,
};
pub use trust_root::{
    CatalogTrustState, KeyRole, MAX_ALLOWED_ORIGINS, MAX_CATALOG_LIFETIME_SECONDS,
    MAX_CLOCK_SKEW_SECONDS, MAX_KEYS_PER_ROLE, MAX_REVOKED_KEYS, MAX_ROOT_SIGNATURES,
    MAX_ROOT_SIGNATURES_BYTES, MAX_TRUST_ROOT_BYTES, MAX_TRUST_ROOT_LIFETIME_SECONDS,
    MAX_TRUSTED_CATALOG_IDS, NONPRODUCTION_NAMESPACE_PREFIX, PRODUCTION_NAMESPACE, RootedCatalog,
    TRUST_ROOT_DOMAIN_SEPARATOR, TRUST_ROOT_FORMAT_VERSION, TrustRoot, verify_catalog_with_root,
};
pub use variants::{
    ActivationGuard, Assignment, Dependency, MAX_ASSIGNMENTS, MAX_OVERLAY_BYTES,
    MAX_OVERLAY_ENTRIES, MAX_OVERLAY_VALUE_BYTES, MAX_VARIANT_BACKUPS, MAX_VARIANTS, MissingSource,
    OVERLAY_FILE, OVERLAY_SCHEMA_VERSION, RemovalReport, RemoveOptions, RemoveOutcome,
    RepairAction, TreeDisposition, Variant, VariantBackup, VariantProvenance,
};
