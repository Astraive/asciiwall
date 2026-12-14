//! Catalog key operations (SEC-008): authenticated trust roots, key roles,
//! revocation, threshold rotation and root-anchored catalog verification.
//!
//! [`crate::verify_catalog`] checks one catalog against a flat [`TrustStore`].
//! This module decides *which* keys belong in that store. A [`TrustRoot`] is a
//! signed document obtained independently of any catalog host (compiled into
//! the signed application, or reached from such a root through
//! [`TrustRoot::verify_rotation`]). It separates offline root keys, which only
//! approve trust roots, from online catalog keys, which only sign catalogs, and
//! it names the catalog IDs and download origins the namespace may use.
//!
//! Every function here is pure: no clock, network, filesystem or installed
//! package is touched. Callers persist [`CatalogTrustState`] and the current
//! root bytes themselves, and only after verification succeeds.

use std::collections::{BTreeMap, BTreeSet};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::catalog::{self, Catalog, CatalogEntry, RemoteFile};
use crate::error::{Error, ErrorCode};
use crate::trust::{ED25519_SCHEME, Envelope, TrustStore, TrustedCatalog, verify_catalog};

/// Domain separator for trust-root signatures: ASCII `asciiwall-trust-root-v1`
/// followed by one zero byte. Distinct from the catalog domain, so a signature
/// made for one document kind never verifies as the other.
pub const TRUST_ROOT_DOMAIN_SEPARATOR: &[u8] = b"asciiwall-trust-root-v1\0";
/// The only trust-root document version.
pub const TRUST_ROOT_FORMAT_VERSION: &str = "1.0";
/// Trust namespace of production catalogs.
pub const PRODUCTION_NAMESPACE: &str = "org.asciiwall.production";
/// Prefix of every nonproduction (rehearsal, staging, test) namespace.
pub const NONPRODUCTION_NAMESPACE_PREFIX: &str = "org.asciiwall.nonproduction.";
/// Trust-root document byte limit (inclusive).
pub const MAX_TRUST_ROOT_BYTES: usize = 64 * 1024;
/// Root signature-list document byte limit (inclusive).
pub const MAX_ROOT_SIGNATURES_BYTES: usize = 16 * 1024;
/// Maximum signatures in one root signature list.
pub const MAX_ROOT_SIGNATURES: usize = 16;
/// Maximum keys per role.
pub const MAX_KEYS_PER_ROLE: usize = 16;
/// Maximum revoked key IDs carried by one root.
pub const MAX_REVOKED_KEYS: usize = 256;
/// Maximum allowed download origins per root.
pub const MAX_ALLOWED_ORIGINS: usize = 16;
/// Maximum trusted catalog IDs per root.
pub const MAX_TRUSTED_CATALOG_IDS: usize = 16;
/// Longest accepted trust-root validity window (400 days).
pub const MAX_TRUST_ROOT_LIFETIME_SECONDS: i64 = 400 * 86_400;
/// Longest accepted catalog validity window for root-anchored catalogs
/// (31 days). This bounds freeze attacks and offline-revocation exposure.
pub const MAX_CATALOG_LIFETIME_SECONDS: i64 = 31 * 86_400;
/// Tolerated clock skew for a trust root issued in the future.
pub const MAX_CLOCK_SKEW_SECONDS: i64 = 300;

const MAX_NAMESPACE_BYTES: usize = 96;
const EXECUTABLE_EXTENSIONS: &[&str] = &[
    ".exe",
    ".msi",
    ".msix",
    ".msixbundle",
    ".appx",
    ".appinstaller",
    ".dll",
    ".sys",
    ".scr",
    ".com",
    ".bat",
    ".cmd",
    ".ps1",
    ".vbs",
    ".js",
    ".jar",
    ".lnk",
    ".dmg",
    ".pkg",
    ".app",
    ".so",
    ".dylib",
    ".appimage",
    ".deb",
    ".rpm",
    ".sh",
    ".run",
    ".bin",
    ".wasm",
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawKey {
    key_id: String,
    scheme: String,
    public_key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTrustRoot {
    trust_root_version: String,
    namespace: String,
    version: u64,
    issued_at: String,
    expires_at: String,
    catalog_ids: Vec<String>,
    root_keys: Vec<RawKey>,
    root_threshold: usize,
    catalog_keys: Vec<RawKey>,
    revoked_key_ids: Vec<String>,
    allowed_origins: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRootSignatures {
    signatures: Vec<Envelope>,
}

/// Role a key is trusted for. A key ID and a public key appear in one role.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KeyRole {
    /// Offline keys that approve trust-root documents only.
    Root,
    /// Online keys that sign catalogs only.
    Catalog,
}

/// Independently trusted signing policy for one trust namespace.
#[derive(Clone, Debug)]
pub struct TrustRoot {
    namespace: String,
    version: u64,
    issued_at: i64,
    expires_at: i64,
    catalog_ids: BTreeSet<String>,
    root_store: TrustStore,
    root_key_ids: BTreeSet<String>,
    root_threshold: usize,
    catalog_store: TrustStore,
    catalog_key_ids: BTreeSet<String>,
    revoked_key_ids: BTreeSet<String>,
    allowed_origins: BTreeSet<String>,
    digest: [u8; 32],
}

impl TrustRoot {
    /// Loads a root obtained without the catalog host's help: compiled into
    /// the signed application, or a rotation this client already accepted and
    /// persisted. It must name `expected_namespace`, carry a threshold of
    /// signatures by its own root keys, and be valid at `now_unix_seconds`.
    pub fn load_pinned(
        bytes: &[u8],
        signatures: &[u8],
        expected_namespace: &str,
        now_unix_seconds: i64,
    ) -> Result<Self, Error> {
        validate_namespace(expected_namespace, "$")?;
        let root = Self::parse(bytes)?;
        if root.namespace != expected_namespace {
            return Err(Error::new(
                ErrorCode::NamespaceMismatch,
                "$.namespace",
                "trust root belongs to another namespace",
            ));
        }
        let envelopes = parse_root_signatures(signatures)?;
        root.check_root_threshold(bytes, &envelopes, &root.revoked_key_ids, &[&root])?;
        root.ensure_valid_at(now_unix_seconds)?;
        Ok(root)
    }

    /// Verifies the successor of this root. It must keep the namespace, take
    /// the next version, be valid at `now_unix_seconds`, and be signed by a
    /// threshold of this root's root keys **and** a threshold of its own root
    /// keys. Root keys the successor revokes do not count toward either
    /// threshold. This root may itself have expired, so long-offline clients
    /// recover without weakening any check.
    pub fn verify_rotation(
        &self,
        bytes: &[u8],
        signatures: &[u8],
        now_unix_seconds: i64,
    ) -> Result<Self, Error> {
        let next = Self::parse(bytes)?;
        if next.namespace != self.namespace {
            return Err(Error::new(
                ErrorCode::NamespaceMismatch,
                "$.namespace",
                "a trust root cannot move to another namespace",
            ));
        }
        if Some(next.version) != self.version.checked_add(1) {
            return Err(Error::new(
                ErrorCode::RootVersionNotSequential,
                "$.version",
                "successor root must use exactly the next version",
            ));
        }
        let envelopes = parse_root_signatures(signatures)?;
        self.check_root_threshold(bytes, &envelopes, &next.revoked_key_ids, &[self, &next])?;
        next.check_root_threshold(bytes, &envelopes, &next.revoked_key_ids, &[self, &next])?;
        next.ensure_valid_at(now_unix_seconds)?;
        Ok(next)
    }

    fn parse(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() > MAX_TRUST_ROOT_BYTES {
            return Err(Error::new(
                ErrorCode::TrustRootTooLarge,
                "$",
                "trust root exceeds its byte limit",
            ));
        }
        let raw: RawTrustRoot = serde_json::from_slice(bytes).map_err(|_| {
            Error::new(
                ErrorCode::TrustRootMalformed,
                "$",
                "trust root is not a closed JSON object with unique known fields",
            )
        })?;
        if raw.trust_root_version != TRUST_ROOT_FORMAT_VERSION {
            return Err(invalid(
                "$.trust_root_version",
                "unsupported trust root version",
            ));
        }
        validate_namespace(&raw.namespace, "$.namespace")?;
        if raw.version == 0 {
            return Err(invalid("$.version", "root version starts at 1"));
        }
        let issued_at = catalog::parse_utc(&raw.issued_at).ok_or_else(|| {
            Error::new(
                ErrorCode::InvalidTimestamp,
                "$.issued_at",
                "issued_at must be a strict UTC timestamp",
            )
        })?;
        let expires_at = catalog::parse_utc(&raw.expires_at).ok_or_else(|| {
            Error::new(
                ErrorCode::InvalidTimestamp,
                "$.expires_at",
                "expires_at must be a strict UTC timestamp",
            )
        })?;
        if expires_at <= issued_at {
            return Err(Error::new(
                ErrorCode::TimestampOrder,
                "$.expires_at",
                "expires_at must be after issued_at",
            ));
        }
        if expires_at - issued_at > MAX_TRUST_ROOT_LIFETIME_SECONDS {
            return Err(Error::new(
                ErrorCode::LifetimeTooLong,
                "$.expires_at",
                "trust root validity window is too long",
            ));
        }
        if raw.catalog_ids.is_empty() || raw.catalog_ids.len() > MAX_TRUSTED_CATALOG_IDS {
            return Err(invalid("$.catalog_ids", "1..=16 catalog IDs are required"));
        }
        if raw
            .catalog_ids
            .iter()
            .any(|id| id.is_empty() || id.len() > 120 || id.chars().any(char::is_control))
        {
            return Err(invalid(
                "$.catalog_ids",
                "catalog IDs are 1..=120 printable bytes",
            ));
        }
        if raw.revoked_key_ids.len() > MAX_REVOKED_KEYS {
            return Err(invalid("$.revoked_key_ids", "too many revoked key IDs"));
        }
        let revoked_key_ids: BTreeSet<String> = raw.revoked_key_ids.into_iter().collect();
        let mut public_keys = BTreeSet::new();
        let (root_store, root_key_ids) = build_role(
            raw.root_keys,
            "$.root_keys",
            &revoked_key_ids,
            &mut public_keys,
            &BTreeSet::new(),
        )?;
        let (catalog_store, catalog_key_ids) = build_role(
            raw.catalog_keys,
            "$.catalog_keys",
            &revoked_key_ids,
            &mut public_keys,
            &root_key_ids,
        )?;
        if raw.root_threshold == 0 || raw.root_threshold > root_key_ids.len() {
            return Err(invalid(
                "$.root_threshold",
                "root threshold must be between 1 and the number of root keys",
            ));
        }
        if raw.allowed_origins.is_empty() || raw.allowed_origins.len() > MAX_ALLOWED_ORIGINS {
            return Err(invalid(
                "$.allowed_origins",
                "1..=16 allowed origins are required",
            ));
        }
        let mut allowed_origins = BTreeSet::new();
        for origin in raw.allowed_origins {
            if origin_of(&origin).as_deref() != Some(origin.as_str()) {
                return Err(Error::new(
                    ErrorCode::InvalidUrl,
                    "$.allowed_origins",
                    "allowed origins are lowercase https://host[:port] without a path",
                ));
            }
            allowed_origins.insert(origin);
        }
        Ok(Self {
            namespace: raw.namespace,
            version: raw.version,
            issued_at,
            expires_at,
            catalog_ids: raw.catalog_ids.into_iter().collect(),
            root_store,
            root_key_ids,
            root_threshold: raw.root_threshold,
            catalog_store,
            catalog_key_ids,
            revoked_key_ids,
            allowed_origins,
            digest: Sha256::digest(bytes).into(),
        })
    }

    /// Counts distinct valid signatures by this root's non-revoked root keys
    /// over `TRUST_ROOT_DOMAIN_SEPARATOR || bytes` and requires the threshold.
    fn check_root_threshold(
        &self,
        bytes: &[u8],
        envelopes: &[Envelope],
        revoked: &BTreeSet<String>,
        known: &[&TrustRoot],
    ) -> Result<(), Error> {
        let mut valid = BTreeSet::new();
        let mut worst: Option<(u8, Error)> = None;
        let mut note = |rank: u8, error: Error| {
            if worst.as_ref().is_none_or(|(current, _)| rank > *current) {
                worst = Some((rank, error));
            }
        };
        for envelope in envelopes {
            let key_id = envelope.key_id.as_str();
            if revoked.contains(key_id) {
                note(4, revoked_error());
            } else if self.root_key_ids.contains(key_id) {
                match self
                    .root_store
                    .verify_domain(TRUST_ROOT_DOMAIN_SEPARATOR, bytes, envelope)
                {
                    Ok(()) => {
                        valid.insert(key_id);
                    }
                    Err(error) => note(3, error),
                }
            } else if known
                .iter()
                .any(|root| root.catalog_key_ids.contains(key_id))
            {
                note(2, wrong_role_error());
            } else if !known.iter().any(|root| root.root_key_ids.contains(key_id)) {
                note(
                    1,
                    Error::new(
                        ErrorCode::UnknownKey,
                        "$.signatures",
                        "trust root signed by an unknown key",
                    ),
                );
            }
        }
        if valid.len() >= self.root_threshold {
            return Ok(());
        }
        match worst {
            Some((_, error)) if valid.is_empty() => Err(error),
            _ => Err(Error::new(
                ErrorCode::ThresholdNotMet,
                "$.signatures",
                "too few distinct root keys approved this trust root",
            )),
        }
    }

    fn ensure_valid_at(&self, now_unix_seconds: i64) -> Result<(), Error> {
        if now_unix_seconds >= self.expires_at {
            return Err(Error::new(
                ErrorCode::RootExpired,
                "$.expires_at",
                "trust root has expired; obtain a rotation through a trusted path",
            ));
        }
        if self.issued_at > now_unix_seconds.saturating_add(MAX_CLOCK_SKEW_SECONDS) {
            return Err(Error::new(
                ErrorCode::TimestampOrder,
                "$.issued_at",
                "trust root is issued in the future",
            ));
        }
        Ok(())
    }

    pub fn namespace(&self) -> &str {
        &self.namespace
    }

    /// True for every namespace other than [`PRODUCTION_NAMESPACE`].
    pub fn is_nonproduction(&self) -> bool {
        self.namespace != PRODUCTION_NAMESPACE
    }

    pub fn version(&self) -> u64 {
        self.version
    }

    pub fn expires_unix(&self) -> i64 {
        self.expires_at
    }

    pub fn key_role(&self, key_id: &str) -> Option<KeyRole> {
        if self.root_key_ids.contains(key_id) {
            Some(KeyRole::Root)
        } else if self.catalog_key_ids.contains(key_id) {
            Some(KeyRole::Catalog)
        } else {
            None
        }
    }

    pub fn is_revoked(&self, key_id: &str) -> bool {
        self.revoked_key_ids.contains(key_id)
    }

    pub fn trusts_catalog_id(&self, catalog_id: &str) -> bool {
        self.catalog_ids.contains(catalog_id)
    }

    pub fn allowed_origins(&self) -> impl Iterator<Item = &str> {
        self.allowed_origins.iter().map(String::as_str)
    }

    /// SHA-256 of the exact trust-root bytes, for approval records.
    pub fn digest(&self) -> [u8; 32] {
        self.digest
    }
}

/// Highest accepted `(sequence, exact-bytes SHA-256)` per catalog ID. Persist
/// it with the trust root; commit only after [`verify_catalog_with_root`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CatalogTrustState {
    accepted: BTreeMap<String, (u64, [u8; 32])>,
}

impl CatalogTrustState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a verified catalog. The only mutation of the refresh path.
    pub fn commit(&mut self, catalog: &RootedCatalog) {
        let id = catalog.catalog().catalog_id.clone();
        let entry = (catalog.catalog().sequence, catalog.digest);
        let slot = self.accepted.entry(id).or_insert(entry);
        if entry.0 >= slot.0 {
            *slot = entry;
        }
    }

    pub fn accepted_sequence(&self, catalog_id: &str) -> Option<u64> {
        self.accepted.get(catalog_id).map(|(sequence, _)| *sequence)
    }

    /// SHA-256 of the exact bytes accepted at the highest sequence.
    pub fn accepted_digest(&self, catalog_id: &str) -> Option<[u8; 32]> {
        self.accepted.get(catalog_id).map(|(_, digest)| *digest)
    }

    /// `(catalog_id, sequence, digest)` for every accepted catalog.
    pub(crate) fn entries(&self) -> impl Iterator<Item = (&str, u64, [u8; 32])> {
        self.accepted
            .iter()
            .map(|(id, (sequence, digest))| (id.as_str(), *sequence, *digest))
    }

    /// Restores one persisted entry (persistence layer only).
    pub(crate) fn restore(&mut self, catalog_id: String, sequence: u64, digest: [u8; 32]) {
        self.accepted.insert(catalog_id, (sequence, digest));
    }
}

/// A catalog verified against a [`TrustRoot`]: trusted bytes plus origin,
/// catalog-ID, sequence-reuse and lifetime policy.
#[derive(Clone, Debug, PartialEq)]
pub struct RootedCatalog {
    trusted: TrustedCatalog,
    digest: [u8; 32],
    root_version: u64,
}

impl RootedCatalog {
    pub fn trusted(&self) -> &TrustedCatalog {
        &self.trusted
    }

    pub fn catalog(&self) -> &Catalog {
        self.trusted.catalog()
    }

    /// SHA-256 of the exact catalog bytes.
    pub fn digest(&self) -> [u8; 32] {
        self.digest
    }

    /// Version of the trust root that authorized this catalog.
    pub fn root_version(&self) -> u64 {
        self.root_version
    }

    /// Returns the installable entry for `id`/`version` only while the
    /// metadata is fresh. Expired (stale offline) metadata stays browsable but
    /// never authorizes a new remote install.
    pub fn authorize_install(
        &self,
        id: &str,
        version: &str,
        now_unix_seconds: i64,
    ) -> Result<&CatalogEntry, Error> {
        if !self.trusted.allows_remote_install(now_unix_seconds) {
            return Err(Error::new(
                ErrorCode::MetadataNotFresh,
                "$.expires_at",
                "catalog metadata is not fresh; refresh before installing",
            ));
        }
        self.catalog()
            .installable_entries()
            .find(|entry| entry.id == id && entry.version == version)
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::NotInCatalog,
                    "$.entries",
                    "package is not an installable entry of the signed catalog",
                )
            })
    }
}

impl RemoteFile {
    /// Checks downloaded bytes against the signed size and SHA-256 before any
    /// archive or manifest parsing. Passing bytes are still untrusted package
    /// input.
    pub fn verify_bytes(&self, bytes: &[u8]) -> Result<(), Error> {
        if u64::try_from(bytes.len()).ok() != Some(self.size) {
            return Err(Error::new(
                ErrorCode::SizeMismatch,
                "$.size",
                "downloaded size differs from the signed size",
            ));
        }
        let digest = Sha256::digest(bytes);
        let matches = self.sha256.len() == 64
            && digest
                .iter()
                .zip(self.sha256.as_bytes().chunks(2))
                .all(|(byte, pair)| {
                    std::str::from_utf8(pair)
                        .ok()
                        .and_then(|text| u8::from_str_radix(text, 16).ok())
                        == Some(*byte)
                });
        if !matches {
            return Err(Error::new(
                ErrorCode::HashMismatch,
                "$.sha256",
                "downloaded bytes do not match the signed SHA-256",
            ));
        }
        Ok(())
    }
}

/// Verifies catalog bytes and their envelope against a trust root and the
/// client's accepted state.
///
/// Order: root validity, envelope fields, revoked/role checks, then
/// [`crate::verify_catalog`] (exact-byte strict Ed25519 before parsing, schema,
/// rollback) with a store holding only the root's active catalog keys, then
/// catalog-ID, sequence-reuse, lifetime, origin and executable-URL policy.
///
/// Pure: `state` and installed packages are never changed. There is no option
/// to skip a check; a hosting or certificate outage is reported as an error
/// and leaves the previous state in force.
pub fn verify_catalog_with_root(
    root: &TrustRoot,
    state: &CatalogTrustState,
    bytes: &[u8],
    envelope: &Envelope,
    now_unix_seconds: i64,
) -> Result<RootedCatalog, Error> {
    root.ensure_valid_at(now_unix_seconds)?;
    envelope.validate_fields()?;
    if root.is_revoked(&envelope.key_id) {
        return Err(revoked_error());
    }
    if root.root_key_ids.contains(&envelope.key_id) {
        return Err(wrong_role_error());
    }
    let mut store = root.catalog_store.clone();
    for (id, (sequence, _)) in &state.accepted {
        store.set_accepted_sequence(id, *sequence);
    }
    let trusted = verify_catalog(bytes, envelope, &store)?;
    let catalog = trusted.catalog();
    if !root.trusts_catalog_id(&catalog.catalog_id) {
        return Err(Error::new(
            ErrorCode::UnauthorizedCatalog,
            "$.catalog_id",
            "catalog_id is not trusted by the current trust root",
        ));
    }
    let digest: [u8; 32] = Sha256::digest(bytes).into();
    if let Some((sequence, accepted_digest)) = state.accepted.get(&catalog.catalog_id)
        && *sequence == catalog.sequence
        && *accepted_digest != digest
    {
        return Err(Error::new(
            ErrorCode::SequenceReuse,
            "$.sequence",
            "different catalog bytes reuse an accepted sequence",
        ));
    }
    if catalog.expires_unix() - catalog.published_unix() > MAX_CATALOG_LIFETIME_SECONDS {
        return Err(Error::new(
            ErrorCode::LifetimeTooLong,
            "$.expires_at",
            "catalog validity window is too long",
        ));
    }
    for (index, entry) in catalog.entries.iter().enumerate() {
        check_remote(root, &entry.package, index, "package")?;
        if let Some(preview) = &entry.preview {
            check_remote(root, preview, index, "preview")?;
        }
    }
    Ok(RootedCatalog {
        trusted,
        digest,
        root_version: root.version,
    })
}

fn check_remote(
    root: &TrustRoot,
    file: &RemoteFile,
    index: usize,
    field: &str,
) -> Result<(), Error> {
    let location = format!("$.entries[{index}].{field}.url");
    let allowed = origin_of(&file.url).is_some_and(|origin| root.allowed_origins.contains(&origin));
    if !allowed {
        return Err(Error::new(
            ErrorCode::UnauthorizedOrigin,
            location,
            "download origin is not allowed by the trust root",
        ));
    }
    let path = file
        .url
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if EXECUTABLE_EXTENSIONS
        .iter()
        .any(|extension| path.ends_with(extension))
    {
        return Err(Error::new(
            ErrorCode::ExecutableUrl,
            location,
            "catalog entries cannot reference executable code",
        ));
    }
    Ok(())
}

/// `https://authority` in lowercase, when `url` is an https URL without
/// userinfo. Ports are kept: they are part of the origin.
pub(crate) fn origin_of(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = catalog::host_of(url)?;
    let valid = !authority.is_empty()
        && !host.is_empty()
        && authority
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b".-:".contains(&byte));
    valid.then(|| format!("https://{}", authority.to_ascii_lowercase()))
}

fn build_role(
    raw: Vec<RawKey>,
    location: &'static str,
    revoked: &BTreeSet<String>,
    public_keys: &mut BTreeSet<[u8; 32]>,
    other_role: &BTreeSet<String>,
) -> Result<(TrustStore, BTreeSet<String>), Error> {
    if raw.is_empty() || raw.len() > MAX_KEYS_PER_ROLE {
        return Err(invalid(location, "each role needs 1..=16 keys"));
    }
    let mut store = TrustStore::new();
    let mut ids = BTreeSet::new();
    for key in raw {
        if key.scheme != ED25519_SCHEME {
            return Err(Error::new(
                ErrorCode::UnsupportedScheme,
                location,
                "only ed25519 trust keys are supported",
            ));
        }
        let bytes: [u8; 32] = STANDARD
            .decode(key.public_key.as_bytes())
            .ok()
            .and_then(|raw| raw.try_into().ok())
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::InvalidTrustKey,
                    location,
                    "public_key must be padded Base64 of 32 bytes",
                )
            })?;
        store.add_key(&key.key_id, bytes).map_err(|error| Error {
            location: location.into(),
            ..error
        })?;
        if revoked.contains(&key.key_id) {
            return Err(invalid(
                location,
                "a revoked key is still listed as trusted",
            ));
        }
        if other_role.contains(&key.key_id) || !ids.insert(key.key_id) || !public_keys.insert(bytes)
        {
            return Err(invalid(
                location,
                "a key appears only once and in only one role",
            ));
        }
    }
    Ok((store, ids))
}

fn parse_root_signatures(bytes: &[u8]) -> Result<Vec<Envelope>, Error> {
    if bytes.len() > MAX_ROOT_SIGNATURES_BYTES {
        return Err(Error::new(
            ErrorCode::EnvelopeTooLarge,
            "$",
            "root signature list exceeds its byte limit",
        ));
    }
    let raw: RawRootSignatures = serde_json::from_slice(bytes).map_err(|_| {
        Error::new(
            ErrorCode::EnvelopeMalformed,
            "$",
            "root signature list is not a closed JSON object with unique known fields",
        )
    })?;
    if raw.signatures.is_empty() || raw.signatures.len() > MAX_ROOT_SIGNATURES {
        return Err(Error::new(
            ErrorCode::EnvelopeMalformed,
            "$.signatures",
            "root signature list needs 1..=16 signatures",
        ));
    }
    for envelope in &raw.signatures {
        envelope.validate_fields()?;
    }
    Ok(raw.signatures)
}

fn validate_namespace(namespace: &str, location: &'static str) -> Result<(), Error> {
    let suffix_ok = namespace
        .strip_prefix(NONPRODUCTION_NAMESPACE_PREFIX)
        .is_some_and(|suffix| {
            !suffix.is_empty()
                && suffix.bytes().all(|byte| {
                    byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"._-".contains(&byte)
                })
        });
    if namespace.len() <= MAX_NAMESPACE_BYTES && (namespace == PRODUCTION_NAMESPACE || suffix_ok) {
        Ok(())
    } else {
        Err(Error::new(
            ErrorCode::InvalidNamespace,
            location,
            "namespace must be production or org.asciiwall.nonproduction.<name>",
        ))
    }
}

fn invalid(location: &'static str, message: &'static str) -> Error {
    Error::new(ErrorCode::TrustRootInvalid, location, message)
}

fn revoked_error() -> Error {
    Error::new(
        ErrorCode::RevokedKey,
        "$.key_id",
        "the signing key has been revoked",
    )
}

fn wrong_role_error() -> Error {
    Error::new(
        ErrorCode::WrongKeyRole,
        "$.key_id",
        "the key is not trusted for this document kind",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origins_are_lowercase_https_authorities() {
        assert_eq!(
            origin_of("https://Downloads.Example.test:8443/a.asciiwall?x#y").as_deref(),
            Some("https://downloads.example.test:8443")
        );
        for bad in [
            "http://downloads.example.test/a",
            "https://user@downloads.example.test/a",
            "https:///a",
            "https://bad_host.example/a",
        ] {
            assert_eq!(origin_of(bad), None, "{bad}");
        }
    }

    #[test]
    fn namespaces_are_production_or_explicitly_nonproduction() {
        assert!(validate_namespace(PRODUCTION_NAMESPACE, "$").is_ok());
        assert!(validate_namespace("org.asciiwall.nonproduction.rehearsal", "$").is_ok());
        for bad in [
            "",
            "org.asciiwall.nonproduction.",
            "org.asciiwall.staging",
            "Org.asciiwall.production",
        ] {
            assert_eq!(
                validate_namespace(bad, "$").unwrap_err().code,
                ErrorCode::InvalidNamespace
            );
        }
    }

    #[test]
    fn remote_file_bytes_must_match_size_and_hash() {
        let bytes = b"synthetic package";
        let hash: String = Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let file = RemoteFile {
            url: "https://downloads.example.test/a.asciiwall".into(),
            sha256: hash,
            size: bytes.len() as u64,
        };
        assert!(file.verify_bytes(bytes).is_ok());
        assert_eq!(
            file.verify_bytes(b"synthetic packagf").unwrap_err().code,
            ErrorCode::HashMismatch
        );
        assert_eq!(
            file.verify_bytes(b"short").unwrap_err().code,
            ErrorCode::SizeMismatch
        );
    }
}
