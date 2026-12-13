//! Offline verification of draft static catalogs (LIBAPP-004).
//!
//! This crate is a pure verifier: it holds no network client, clock, filesystem
//! or persistence. Callers supply bytes, an envelope, a trust store and (for
//! freshness) the current time. Cryptographic trust ([`verify_catalog`]) and
//! freshness ([`TrustedCatalog::freshness`]) are separate decisions. Trust-state
//! persistence belongs to LIBAPP-006 and downloading to LIBAPP-005.
mod catalog;
mod error;
mod trust;

pub use catalog::{
    Catalog, CatalogEntry, Freshness, MAX_CATALOG_BYTES, MAX_CATALOG_ENTRIES,
    MAX_CATALOG_JSON_DEPTH, MAX_REMOTE_SIZE, RemoteFile, SourceKind,
};
pub use error::{Error, ErrorCode};
pub use trust::{
    CATALOG_DOMAIN_SEPARATOR, ED25519_SCHEME, Envelope, MAX_ENVELOPE_BYTES, MAX_KEY_ID_BYTES,
    SIGNATURE_BASE64_BYTES, SIGNATURE_BYTES, TrustStore, TrustedCatalog, verify_catalog,
};
