//! Persisted catalog trust state, freshness status and advanced recovery
//! (LIBAPP-006).
//!
//! [`TrustStateStore`] keeps one versioned JSON file in a caller-chosen
//! directory. It holds the accepted trust-root rotation chain, the highest
//! accepted `(sequence, SHA-256)` per catalog ID and an append-only list of
//! recovery receipts. It is deliberately separate from any catalog cache:
//! deleting or replacing cached catalogs never touches it, so the rollback
//! floor survives restarts, cache deletion and key rotation.
//!
//! Writes are atomic (temporary file, `sync_all`, rename over the old file) and
//! guarded by a generation counter: a snapshot loaded before another writer
//! committed cannot overwrite the newer state, so a stale in-memory copy can
//! never lower the floor. A torn or corrupt file is an error, never an empty
//! state; the only way past it is the explicit, audited
//! [`TrustStateStore::reset_corrupt`].
//!
//! Nothing here reads a clock, opens a socket or touches installed artwork:
//! callers pass `now`, and package storage is outside this module.

use std::collections::BTreeSet;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};

use crate::catalog::{CatalogEntry, Freshness};
use crate::error::{Error, ErrorCode};
use crate::trust_root::{CatalogTrustState, RootedCatalog, TrustRoot};

/// Current persisted trust-state schema version.
pub const TRUST_STATE_SCHEMA_VERSION: u32 = 1;
/// File name inside the store directory.
pub const TRUST_STATE_FILE: &str = "catalog-trust-state.json";
/// Byte limit of the trust-state file (inclusive).
pub const MAX_TRUST_STATE_BYTES: usize = 2 * 1024 * 1024;
/// Most accepted rotations kept after the application's pinned root.
pub const MAX_ROOT_CHAIN: usize = 8;
/// Most accepted catalog IDs kept.
pub const MAX_ACCEPTED_CATALOGS: usize = 64;
/// Most recovery receipts kept (the audit log is never truncated).
pub const MAX_RECOVERY_RECEIPTS: usize = 256;
/// Longest recovery reason in bytes.
pub const MAX_RECOVERY_REASON_BYTES: usize = 256;
/// Shortest recovery reason in bytes.
pub const MIN_RECOVERY_REASON_BYTES: usize = 8;
/// Longest validity of one install-recovery receipt (24 hours).
pub const MAX_RECOVERY_WINDOW_SECONDS: i64 = 86_400;

const TEMP_FILE: &str = "catalog-trust-state.json.tmp";
const CORRUPT_FILE: &str = "catalog-trust-state.json.corrupt";

/// Decision about one cached or fetched catalog. Cryptographic states are
/// never reported as freshness states.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CatalogStatus {
    /// Verified and inside the first half of its validity window.
    Fresh,
    /// Verified and unexpired, but past half its validity window: refresh due.
    Stale,
    /// Verified but past `expires_at`: browsable with a warning, no new
    /// remote installs.
    Expired,
    /// Verified but dated in the future: the device clock may be wrong.
    NotYetPublished,
    /// Lower sequence, or different bytes at an accepted sequence.
    Rollback,
    /// Signed by a key the current trust root revokes.
    Revoked,
    /// Failed verification, or not authorized by the current trust root.
    Unverified,
}

impl CatalogStatus {
    /// Classifies a verified catalog under the current trust root.
    pub fn of_catalog(root: &TrustRoot, catalog: &RootedCatalog, now_unix_seconds: i64) -> Self {
        let trusted = catalog.trusted();
        if root.is_revoked(trusted.key_id()) {
            return Self::Revoked;
        }
        if !root.trusts_catalog_id(&catalog.catalog().catalog_id) {
            return Self::Unverified;
        }
        match trusted.freshness(now_unix_seconds) {
            Freshness::Expired => Self::Expired,
            Freshness::NotYetPublished => Self::NotYetPublished,
            Freshness::Fresh => {
                let window = catalog.catalog().expires_unix() - catalog.catalog().published_unix();
                let age = now_unix_seconds - catalog.catalog().published_unix();
                if age >= window / 2 {
                    Self::Stale
                } else {
                    Self::Fresh
                }
            }
        }
    }

    /// Classifies a rejected refresh.
    pub fn from_rejection(error: &Error) -> Self {
        match error.code {
            ErrorCode::Rollback | ErrorCode::SequenceReuse => Self::Rollback,
            ErrorCode::RevokedKey => Self::Revoked,
            _ => Self::Unverified,
        }
    }

    /// Whether the catalog contents may be shown to the user.
    pub fn browsable(self) -> bool {
        matches!(
            self,
            Self::Fresh | Self::Stale | Self::Expired | Self::NotYetPublished
        )
    }

    /// Whether a new remote install is allowed without recovery.
    pub fn allows_new_install(self) -> bool {
        matches!(self, Self::Fresh | Self::Stale)
    }

    /// Stable string for logs and UI mapping.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fresh => "fresh",
            Self::Stale => "stale",
            Self::Expired => "expired",
            Self::NotYetPublished => "not_yet_published",
            Self::Rollback => "rollback",
            Self::Revoked => "revoked",
            Self::Unverified => "unverified",
        }
    }

    /// Fixed user-facing warning, if the state needs one. No catalog text.
    pub const fn warning(self) -> Option<&'static str> {
        match self {
            Self::Fresh => None,
            Self::Stale => Some("Catalog is due for a refresh."),
            Self::Expired => Some(
                "Catalog metadata has expired. You can browse it, but new downloads are blocked \
                 until it is refreshed. Installed wallpapers are not affected.",
            ),
            Self::NotYetPublished => Some(
                "Catalog is dated in the future; check the device clock. New downloads are blocked.",
            ),
            Self::Rollback => Some("Catalog is older than one already accepted and was refused."),
            Self::Revoked => Some("Catalog was signed by a revoked key and was refused."),
            Self::Unverified => Some("Catalog could not be verified and was refused."),
        }
    }
}

/// What an advanced recovery receipt permits. No kind disables signature or
/// TLS validation, lowers a rollback floor or marks metadata current.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryKind {
    /// Offline or failed refresh: allow new installs from a verified but
    /// expired catalog of one catalog ID for a bounded window.
    ExpiredMetadataInstall,
    /// The device clock is untrusted: as above, and also for a verified
    /// catalog dated in the future.
    ClockUntrusted,
    /// The trust-state file was corrupt and was replaced (see
    /// [`TrustStateStore::reset_corrupt`]). Not requestable by
    /// [`TrustStateStore::record_recovery`].
    StateReset,
}

impl RecoveryKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ExpiredMetadataInstall => "expired_metadata_install",
            Self::ClockUntrusted => "clock_untrusted",
            Self::StateReset => "state_reset",
        }
    }
}

/// Local audit evidence of one explicit advanced recovery action.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RecoveryReceipt {
    pub id: u64,
    pub kind: RecoveryKind,
    /// Scope: the one catalog ID the receipt applies to (`None` for a state
    /// reset, which applies to the whole store).
    pub catalog_id: Option<String>,
    /// User-visible reason entered by the user.
    pub reason: String,
    pub granted_at: i64,
    /// End of the receipt's effect; equals `granted_at` for a state reset.
    pub valid_until: i64,
    /// Version of the trust root in force when granted.
    pub root_version: u64,
}

impl RecoveryReceipt {
    fn covers(&self, catalog_id: &str, freshness: Freshness, now: i64) -> bool {
        let state_fits = match self.kind {
            RecoveryKind::ExpiredMetadataInstall => freshness == Freshness::Expired,
            RecoveryKind::ClockUntrusted => freshness != Freshness::Fresh,
            RecoveryKind::StateReset => false,
        };
        state_fits
            && self.catalog_id.as_deref() == Some(catalog_id)
            && now >= self.granted_at
            && now < self.valid_until
    }
}

/// A user's request for an install-recovery receipt.
#[derive(Clone, Debug)]
pub struct RecoveryRequest {
    pub kind: RecoveryKind,
    pub catalog_id: String,
    pub reason: String,
    /// Window in seconds, `1..=`[`MAX_RECOVERY_WINDOW_SECONDS`].
    pub duration_seconds: i64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct RootLink {
    accepted_at: i64,
    root: String,
    signatures: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct AcceptedCatalog {
    catalog_id: String,
    sequence: u64,
    sha256: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct StateFile {
    schema_version: u32,
    generation: u64,
    namespace: String,
    next_receipt_id: u64,
    root_chain: Vec<RootLink>,
    accepted: Vec<AcceptedCatalog>,
    receipts: Vec<RecoveryReceipt>,
}

/// Trust state in memory, as loaded from a [`TrustStateStore`].
///
/// Mutations go through the store, which persists before changing memory.
#[derive(Clone, Debug)]
pub struct LoadedTrust {
    root: TrustRoot,
    generation: u64,
    namespace: String,
    next_receipt_id: u64,
    chain: Vec<RootLink>,
    catalogs: CatalogTrustState,
    receipts: Vec<RecoveryReceipt>,
}

impl LoadedTrust {
    /// The trust root in force (the pinned root plus accepted rotations).
    pub fn root(&self) -> &TrustRoot {
        &self.root
    }

    /// Accepted sequences, for [`crate::verify_catalog_with_root`].
    pub fn catalogs(&self) -> &CatalogTrustState {
        &self.catalogs
    }

    /// Recovery receipts, oldest first.
    pub fn receipts(&self) -> &[RecoveryReceipt] {
        &self.receipts
    }

    /// Number of successful commits to the file (0 for a never-saved state).
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Classifies a verified catalog under the root in force.
    pub fn status(&self, catalog: &RootedCatalog, now_unix_seconds: i64) -> CatalogStatus {
        CatalogStatus::of_catalog(&self.root, catalog, now_unix_seconds)
    }

    /// Returns the installable entry for `id`/`version`.
    ///
    /// Revoked keys and retired catalog IDs never authorize. Fresh metadata
    /// authorizes as usual; expired or future-dated metadata authorizes only
    /// while a matching unexpired recovery receipt exists. Signatures, hashes
    /// and origins were already enforced when `catalog` was verified.
    pub fn authorize_install<'a>(
        &self,
        catalog: &'a RootedCatalog,
        id: &str,
        version: &str,
        now_unix_seconds: i64,
    ) -> Result<&'a CatalogEntry, Error> {
        match self.status(catalog, now_unix_seconds) {
            CatalogStatus::Revoked => {
                return Err(Error::new(
                    ErrorCode::RevokedKey,
                    "$.key_id",
                    "catalog key is revoked by the current trust root",
                ));
            }
            CatalogStatus::Unverified => {
                return Err(Error::new(
                    ErrorCode::UnauthorizedCatalog,
                    "$.catalog_id",
                    "catalog_id is not trusted by the current trust root",
                ));
            }
            _ => {}
        }
        match catalog.authorize_install(id, version, now_unix_seconds) {
            Err(error) if error.code == ErrorCode::MetadataNotFresh => {
                let covered = self.receipts.iter().any(|receipt| {
                    receipt.covers(
                        &catalog.catalog().catalog_id,
                        catalog.trusted().freshness(now_unix_seconds),
                        now_unix_seconds,
                    )
                });
                if !covered {
                    return Err(error);
                }
                catalog
                    .catalog()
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
            other => other,
        }
    }

    fn to_file(&self) -> StateFile {
        StateFile {
            schema_version: TRUST_STATE_SCHEMA_VERSION,
            generation: self.generation,
            namespace: self.namespace.clone(),
            next_receipt_id: self.next_receipt_id,
            root_chain: self.chain.clone(),
            accepted: self
                .catalogs
                .entries()
                .map(|(id, sequence, digest)| AcceptedCatalog {
                    catalog_id: id.to_owned(),
                    sequence,
                    sha256: hex(&digest),
                })
                .collect(),
            receipts: self.receipts.clone(),
        }
    }
}

/// Atomic, versioned trust-state file in one directory.
#[derive(Clone, Debug)]
pub struct TrustStateStore {
    dir: PathBuf,
}

impl TrustStateStore {
    /// `dir` must be a trust-state directory kept apart from catalog caches
    /// and package storage; it is created on first save.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn path(&self) -> PathBuf {
        self.dir.join(TRUST_STATE_FILE)
    }

    /// Loads the state and re-derives the root in force from the application's
    /// `pinned` root by replaying accepted rotations (each re-verified against
    /// the root before it). A missing file is a first run and yields a fresh
    /// state at `pinned`; a leftover temporary file from an interrupted write
    /// is ignored. Corrupt, oversized, future-schema or foreign-namespace
    /// files are errors and are never replaced here.
    ///
    /// Rotations at or below the pinned root's version are dropped, so a newer
    /// application release that embeds a later root supersedes them.
    pub fn load(&self, pinned: &TrustRoot) -> Result<LoadedTrust, Error> {
        let Some(file) = self.read_file()? else {
            return Ok(LoadedTrust {
                root: pinned.clone(),
                generation: 0,
                namespace: pinned.namespace().to_owned(),
                next_receipt_id: 1,
                chain: Vec::new(),
                catalogs: CatalogTrustState::new(),
                receipts: Vec::new(),
            });
        };
        if file.namespace != pinned.namespace() {
            return Err(Error::new(
                ErrorCode::NamespaceMismatch,
                "$.namespace",
                "persisted trust state belongs to another namespace",
            ));
        }
        let mut root = pinned.clone();
        let mut chain = Vec::new();
        for link in &file.root_chain {
            let (bytes, signatures) = decode_link(link)?;
            // Obtained from the file only after its own threshold of root
            // keys signed it; the version tells whether pinned supersedes it.
            let candidate =
                TrustRoot::load_pinned(&bytes, &signatures, pinned.namespace(), link.accepted_at)
                    .map_err(|_| corrupt("persisted trust-root link is invalid"))?;
            if candidate.version() <= root.version() {
                continue;
            }
            root = root
                .verify_rotation(&bytes, &signatures, link.accepted_at)
                .map_err(|_| corrupt("persisted trust-root chain does not replay"))?;
            chain.push(link.clone());
        }
        let mut catalogs = CatalogTrustState::new();
        for accepted in &file.accepted {
            let digest = unhex(&accepted.sha256)
                .ok_or_else(|| corrupt("accepted digest is not 64 hex characters"))?;
            catalogs.restore(accepted.catalog_id.clone(), accepted.sequence, digest);
        }
        Ok(LoadedTrust {
            root,
            generation: file.generation,
            namespace: file.namespace,
            next_receipt_id: file.next_receipt_id,
            chain,
            catalogs,
            receipts: file.receipts,
        })
    }

    /// Records a verified catalog: raises the accepted sequence, then
    /// persists. A lower sequence is `rollback`; the same sequence with other
    /// bytes is `sequence_reuse`; identical bytes are idempotent. The
    /// catalog must come from the root now in force. On failure nothing in
    /// memory or on disk changes.
    pub fn commit_catalog(
        &self,
        loaded: &mut LoadedTrust,
        catalog: &RootedCatalog,
    ) -> Result<(), Error> {
        if catalog.root_version() != loaded.root.version() {
            return Err(Error::new(
                ErrorCode::TrustStateConflict,
                "$.root_version",
                "catalog was verified under a different trust root",
            ));
        }
        let id = &catalog.catalog().catalog_id;
        if !loaded.root.trusts_catalog_id(id) {
            return Err(Error::new(
                ErrorCode::UnauthorizedCatalog,
                "$.catalog_id",
                "catalog_id is not trusted by the current trust root",
            ));
        }
        let sequence = catalog.catalog().sequence;
        let digest = catalog.digest();
        if let (Some(accepted), Some(accepted_digest)) = (
            loaded.catalogs.accepted_sequence(id),
            loaded.catalogs.accepted_digest(id),
        ) {
            if sequence < accepted {
                return Err(Error::new(
                    ErrorCode::Rollback,
                    "$.sequence",
                    "sequence is lower than the highest accepted sequence",
                ));
            }
            if sequence == accepted && accepted_digest != digest {
                return Err(Error::new(
                    ErrorCode::SequenceReuse,
                    "$.sequence",
                    "different catalog bytes reuse an accepted sequence",
                ));
            }
            if sequence == accepted {
                return Ok(());
            }
        } else if loaded.catalogs.entries().count() >= MAX_ACCEPTED_CATALOGS {
            return Err(Error::new(
                ErrorCode::TrustStateConflict,
                "$.accepted",
                "too many accepted catalog IDs",
            ));
        }
        let mut next = loaded.clone();
        next.catalogs.restore(id.clone(), sequence, digest);
        self.save(&mut next)?;
        *loaded = next;
        Ok(())
    }

    /// Verifies and persists the next trust-root version, signed by the
    /// current root's keys and its own. Accepted sequences are kept: a
    /// rotation cannot reset them. A new key ID never changes the floor.
    pub fn apply_rotation(
        &self,
        loaded: &mut LoadedTrust,
        root_bytes: &[u8],
        signatures: &[u8],
        now_unix_seconds: i64,
    ) -> Result<(), Error> {
        let next_root = loaded
            .root
            .verify_rotation(root_bytes, signatures, now_unix_seconds)?;
        if loaded.chain.len() >= MAX_ROOT_CHAIN {
            return Err(Error::new(
                ErrorCode::TrustStateConflict,
                "$.root_chain",
                "too many rotations since the application's pinned root; update the application",
            ));
        }
        let mut next = loaded.clone();
        next.chain.push(RootLink {
            accepted_at: now_unix_seconds,
            root: STANDARD.encode(root_bytes),
            signatures: STANDARD.encode(signatures),
        });
        next.root = next_root;
        self.save(&mut next)?;
        *loaded = next;
        Ok(())
    }

    /// Records an advanced install-recovery receipt: user-visible reason,
    /// single-catalog scope, bounded window. The receipt only lets
    /// [`LoadedTrust::authorize_install`] accept a catalog that already
    /// passed every cryptographic and policy check; it never changes a
    /// signature, origin, revocation or rollback decision.
    pub fn record_recovery(
        &self,
        loaded: &mut LoadedTrust,
        request: &RecoveryRequest,
        now_unix_seconds: i64,
    ) -> Result<RecoveryReceipt, Error> {
        if request.kind == RecoveryKind::StateReset {
            return Err(recovery_invalid("state reset has its own explicit action"));
        }
        validate_reason(&request.reason)?;
        if !loaded.root.trusts_catalog_id(&request.catalog_id) {
            return Err(recovery_invalid(
                "recovery scope must be a catalog ID the trust root authorizes",
            ));
        }
        if !(1..=MAX_RECOVERY_WINDOW_SECONDS).contains(&request.duration_seconds) {
            return Err(recovery_invalid(
                "recovery window must be 1 second to 24 hours",
            ));
        }
        let receipt = RecoveryReceipt {
            id: loaded.next_receipt_id,
            kind: request.kind,
            catalog_id: Some(request.catalog_id.clone()),
            reason: request.reason.trim().to_owned(),
            granted_at: now_unix_seconds,
            valid_until: now_unix_seconds.saturating_add(request.duration_seconds),
            root_version: loaded.root.version(),
        };
        let mut next = loaded.clone();
        push_receipt(&mut next, receipt.clone())?;
        self.save(&mut next)?;
        *loaded = next;
        Ok(receipt)
    }

    /// Explicit recovery from a corrupt trust-state file: the damaged file is
    /// kept as `catalog-trust-state.json.corrupt`, and a fresh state at
    /// `pinned` is written with a `state_reset` receipt. Accepted sequences
    /// are lost with the file, so this is the one action that can lower the
    /// floor; it exists because the floor is unknowable once the file is
    /// unreadable, is never automatic, and is always receipted. Fails if the
    /// file is readable (nothing to recover).
    pub fn reset_corrupt(
        &self,
        pinned: &TrustRoot,
        reason: &str,
        now_unix_seconds: i64,
    ) -> Result<LoadedTrust, Error> {
        validate_reason(reason)?;
        match self.read_file() {
            // A future-schema file is never overwritten: that would be a downgrade.
            Err(error) if error.code == ErrorCode::TrustStateCorrupt => {}
            Err(error) => return Err(error),
            Ok(_) => {
                return Err(recovery_invalid(
                    "trust state is readable; nothing to reset",
                ));
            }
        }
        let path = self.path();
        let corrupt_path = self.dir.join(CORRUPT_FILE);
        // Rename overwrites an older quarantined copy on Windows and Unix.
        fs::rename(&path, &corrupt_path).map_err(|_| io_error("could not quarantine file"))?;
        let mut fresh = self.load(pinned)?;
        let receipt = RecoveryReceipt {
            id: fresh.next_receipt_id,
            kind: RecoveryKind::StateReset,
            catalog_id: None,
            reason: reason.trim().to_owned(),
            granted_at: now_unix_seconds,
            valid_until: now_unix_seconds,
            root_version: fresh.root.version(),
        };
        push_receipt(&mut fresh, receipt)?;
        self.save(&mut fresh)?;
        Ok(fresh)
    }

    fn read_file(&self) -> Result<Option<StateFile>, Error> {
        let bytes = match fs::read(self.path()) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(io_error("could not read trust state")),
        };
        if bytes.len() > MAX_TRUST_STATE_BYTES {
            return Err(corrupt("trust state exceeds its byte limit"));
        }
        let value: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|_| corrupt("trust state is not valid JSON"))?;
        match value
            .get("schema_version")
            .and_then(serde_json::Value::as_u64)
        {
            Some(version) if version == u64::from(TRUST_STATE_SCHEMA_VERSION) => {}
            Some(_) => {
                return Err(Error::new(
                    ErrorCode::TrustStateVersion,
                    "$.schema_version",
                    "trust state was written by an incompatible version",
                ));
            }
            None => return Err(corrupt("trust state has no schema version")),
        }
        let file: StateFile = serde_json::from_value(value)
            .map_err(|_| corrupt("trust state is not a closed document"))?;
        validate_file(&file)?;
        Ok(Some(file))
    }

    /// Persists `next` as generation + 1 if disk still holds `next`'s
    /// generation; on success `next.generation` advances.
    fn save(&self, next: &mut LoadedTrust) -> Result<(), Error> {
        let on_disk = match self.read_file()? {
            Some(file) => file.generation,
            None => 0,
        };
        if on_disk != next.generation {
            return Err(Error::new(
                ErrorCode::TrustStateConflict,
                "$.generation",
                "trust state changed since it was loaded; reload before updating",
            ));
        }
        let mut persisted = next.clone();
        persisted.generation = next
            .generation
            .checked_add(1)
            .ok_or_else(|| io_error("generation overflow"))?;
        let bytes = serde_json::to_vec_pretty(&persisted.to_file())
            .map_err(|_| io_error("could not encode trust state"))?;
        if bytes.len() > MAX_TRUST_STATE_BYTES {
            return Err(Error::new(
                ErrorCode::TrustStateConflict,
                "$",
                "trust state would exceed its byte limit",
            ));
        }
        write_atomic(&self.dir, &bytes)?;
        next.generation = persisted.generation;
        Ok(())
    }
}

fn write_atomic(dir: &Path, bytes: &[u8]) -> Result<(), Error> {
    fs::create_dir_all(dir).map_err(|_| io_error("could not create trust-state directory"))?;
    let temp = dir.join(TEMP_FILE);
    let target = dir.join(TRUST_STATE_FILE);
    let result = (|| {
        let mut file = fs::File::create(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, &target)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
        return Err(io_error("could not write trust state"));
    }
    Ok(())
}

fn push_receipt(loaded: &mut LoadedTrust, receipt: RecoveryReceipt) -> Result<(), Error> {
    if loaded.receipts.len() >= MAX_RECOVERY_RECEIPTS {
        return Err(recovery_invalid("recovery audit log is full"));
    }
    loaded.next_receipt_id = loaded
        .next_receipt_id
        .checked_add(1)
        .ok_or_else(|| recovery_invalid("receipt counter exhausted"))?;
    loaded.receipts.push(receipt);
    Ok(())
}

fn validate_reason(reason: &str) -> Result<(), Error> {
    let trimmed = reason.trim();
    if trimmed.len() < MIN_RECOVERY_REASON_BYTES
        || trimmed.len() > MAX_RECOVERY_REASON_BYTES
        || trimmed.chars().any(char::is_control)
    {
        return Err(recovery_invalid(
            "reason must be 8..=256 bytes of printable text",
        ));
    }
    Ok(())
}

fn validate_file(file: &StateFile) -> Result<(), Error> {
    if file.root_chain.len() > MAX_ROOT_CHAIN
        || file.accepted.len() > MAX_ACCEPTED_CATALOGS
        || file.receipts.len() > MAX_RECOVERY_RECEIPTS
    {
        return Err(corrupt("trust state exceeds a collection bound"));
    }
    let mut seen = BTreeSet::new();
    for accepted in &file.accepted {
        if accepted.catalog_id.is_empty()
            || accepted.catalog_id.len() > 128
            || unhex(&accepted.sha256).is_none()
            || !seen.insert(accepted.catalog_id.as_str())
        {
            return Err(corrupt("accepted catalog entry is invalid"));
        }
    }
    let mut last_id = 0;
    for receipt in &file.receipts {
        if receipt.id <= last_id
            || receipt.id >= file.next_receipt_id
            || validate_reason(&receipt.reason).is_err()
        {
            return Err(corrupt("recovery receipt is invalid"));
        }
        last_id = receipt.id;
    }
    Ok(())
}

fn decode_link(link: &RootLink) -> Result<(Vec<u8>, Vec<u8>), Error> {
    let root = STANDARD
        .decode(link.root.as_bytes())
        .map_err(|_| corrupt("persisted trust root is not Base64"))?;
    let signatures = STANDARD
        .decode(link.signatures.as_bytes())
        .map_err(|_| corrupt("persisted root signatures are not Base64"))?;
    Ok((root, signatures))
}

fn corrupt(message: &'static str) -> Error {
    Error::new(ErrorCode::TrustStateCorrupt, "$", message)
}

fn io_error(message: &'static str) -> Error {
    Error::new(ErrorCode::TrustStateIo, "$", message)
}

fn recovery_invalid(message: &'static str) -> Error {
    Error::new(ErrorCode::RecoveryInvalid, "$", message)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64
        || !text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    let mut out = [0u8; 32];
    for (index, slot) in out.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(out)
}
