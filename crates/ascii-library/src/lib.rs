//! Offline verification of draft static catalogs (LIBAPP-004).
//!
//! This crate is a pure verifier: it holds no network client, clock, filesystem
//! or persistence. Callers supply bytes, an envelope, a trust store and (for
//! freshness) the current time. Cryptographic trust ([`verify_catalog`]) and
//! freshness ([`TrustedCatalog::freshness`]) are separate decisions. Trust-state
//! persistence belongs to LIBAPP-006 and downloading to LIBAPP-005.
//! Trust roots, key roles, revocation, rotation and root-anchored catalog
//! policy ([`verify_catalog_with_root`]) are SEC-008.
mod catalog;
mod error;
mod trust;
mod trust_root;

pub use catalog::{
    Catalog, CatalogEntry, Freshness, MAX_CATALOG_BYTES, MAX_CATALOG_ENTRIES,
    MAX_CATALOG_JSON_DEPTH, MAX_REMOTE_SIZE, RemoteFile, SourceKind,
};
pub use error::{Error, ErrorCode};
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
