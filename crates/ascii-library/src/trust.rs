use std::collections::BTreeMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::{Signature, VerifyingKey};
use serde::Deserialize;

use crate::catalog::{self, Catalog, Freshness};
use crate::error::{Error, ErrorCode};

/// Domain separator: ASCII `asciiwall-catalog-v1` followed by one zero byte.
pub const CATALOG_DOMAIN_SEPARATOR: &[u8] = b"asciiwall-catalog-v1\0";
/// The only accepted signature scheme.
pub const ED25519_SCHEME: &str = "ed25519";
/// Raw Ed25519 signature length.
pub const SIGNATURE_BYTES: usize = 64;
/// Padded standard Base64 length of a 64-byte signature.
pub const SIGNATURE_BASE64_BYTES: usize = 88;
/// Implementation limit: serialized envelope document size.
pub const MAX_ENVELOPE_BYTES: usize = 1024;
/// Implementation limit: `key_id` length in bytes.
pub const MAX_KEY_ID_BYTES: usize = 64;

/// Detached signature envelope: `{"scheme","key_id","signature"}`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Envelope {
    pub scheme: String,
    pub key_id: String,
    /// Padded standard Base64 of exactly 64 bytes.
    pub signature: String,
}

impl Envelope {
    /// Parses an envelope document with strict byte and field limits. Unknown
    /// and duplicate fields reject. No cryptography runs here.
    pub fn parse(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() > MAX_ENVELOPE_BYTES {
            return Err(Error::new(
                ErrorCode::EnvelopeTooLarge,
                "$",
                "envelope exceeds its byte limit",
            ));
        }
        let envelope: Self = serde_json::from_slice(bytes).map_err(|_| {
            Error::new(
                ErrorCode::EnvelopeMalformed,
                "$",
                "envelope is not a closed JSON object with unique known fields",
            )
        })?;
        envelope.validate_fields()?;
        Ok(envelope)
    }

    /// Cheap field checks run before any expensive work.
    pub(crate) fn validate_fields(&self) -> Result<(), Error> {
        if self.scheme != ED25519_SCHEME {
            return Err(Error::new(
                ErrorCode::UnsupportedScheme,
                "$.scheme",
                "only the ed25519 scheme is supported",
            ));
        }
        let key_ok = !self.key_id.is_empty()
            && self.key_id.len() <= MAX_KEY_ID_BYTES
            && self.key_id.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"._-".contains(&byte)
            });
        if !key_ok {
            return Err(Error::new(
                ErrorCode::InvalidKeyId,
                "$.key_id",
                "key_id must be 1..=64 bytes of [a-z0-9._-]",
            ));
        }
        if self.signature.len() > SIGNATURE_BASE64_BYTES + 8 {
            return Err(Error::new(
                ErrorCode::SignatureLength,
                "$.signature",
                "signature text is far longer than a 64-byte signature",
            ));
        }
        Ok(())
    }

    pub(crate) fn decode_signature(&self) -> Result<Signature, Error> {
        let raw = STANDARD.decode(self.signature.as_bytes()).map_err(|_| {
            Error::new(
                ErrorCode::SignatureEncoding,
                "$.signature",
                "signature is not canonical padded Base64",
            )
        })?;
        let array: [u8; SIGNATURE_BYTES] = raw.as_slice().try_into().map_err(|_| {
            Error::new(
                ErrorCode::SignatureLength,
                "$.signature",
                "signature must decode to exactly 64 bytes",
            )
        })?;
        Ok(Signature::from_bytes(&array))
    }
}

/// Keys trusted out of band (signed release or explicit user action) plus the
/// highest sequence already accepted per `catalog_id`. A catalog can never add
/// to this set. Persistence of the sequences is LIBAPP-006.
#[derive(Clone, Debug, Default)]
pub struct TrustStore {
    keys: BTreeMap<String, VerifyingKey>,
    accepted_sequences: BTreeMap<String, u64>,
}

impl TrustStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Trusts a 32-byte Ed25519 public key under `key_id`.
    pub fn add_key(&mut self, key_id: &str, public_key: [u8; 32]) -> Result<(), Error> {
        let probe = Envelope {
            scheme: ED25519_SCHEME.into(),
            key_id: key_id.into(),
            signature: String::new(),
        };
        probe.validate_fields().map_err(|error| {
            if error.code == ErrorCode::InvalidKeyId {
                Error::new(ErrorCode::InvalidKeyId, "$.key_id", error.message)
            } else {
                error
            }
        })?;
        let key = VerifyingKey::from_bytes(&public_key).map_err(|_| {
            Error::new(
                ErrorCode::InvalidTrustKey,
                "$.public_key",
                "public key is not a valid Ed25519 point",
            )
        })?;
        if key.is_weak() {
            return Err(Error::new(
                ErrorCode::InvalidTrustKey,
                "$.public_key",
                "weak (small-order) public keys are rejected",
            ));
        }
        self.keys.insert(key_id.to_owned(), key);
        Ok(())
    }

    /// Records the highest sequence previously accepted for `catalog_id`.
    pub fn set_accepted_sequence(&mut self, catalog_id: &str, sequence: u64) {
        let slot = self
            .accepted_sequences
            .entry(catalog_id.to_owned())
            .or_insert(0);
        *slot = (*slot).max(sequence);
    }

    pub fn accepted_sequence(&self, catalog_id: &str) -> Option<u64> {
        self.accepted_sequences.get(catalog_id).copied()
    }

    /// Strict Ed25519 over `domain || exact bytes` with the key named by the
    /// envelope. Used for catalogs and (with another domain) trust roots.
    pub(crate) fn verify_domain(
        &self,
        domain: &[u8],
        bytes: &[u8],
        signature: &Envelope,
    ) -> Result<(), Error> {
        let decoded = signature.decode_signature()?;
        let key = self.keys.get(&signature.key_id).ok_or_else(|| {
            Error::new(
                ErrorCode::UnknownKey,
                "$.key_id",
                "key_id is not in the trust store",
            )
        })?;
        let mut message = Vec::with_capacity(domain.len() + bytes.len());
        message.extend_from_slice(domain);
        message.extend_from_slice(bytes);
        key.verify_strict(&message, &decoded).map_err(|_| {
            Error::new(
                ErrorCode::SignatureInvalid,
                "$.signature",
                "signature does not match the exact signed bytes",
            )
        })
    }
}

/// A catalog whose exact bytes verified against a trusted key and whose schema
/// and semantics passed. It says nothing about freshness: call
/// [`TrustedCatalog::freshness`]. It performs no installation by itself.
#[derive(Clone, Debug, PartialEq)]
pub struct TrustedCatalog {
    catalog: Catalog,
    key_id: String,
}

impl TrustedCatalog {
    pub fn catalog(&self) -> &Catalog {
        &self.catalog
    }

    pub fn key_id(&self) -> &str {
        &self.key_id
    }

    /// Freshness at `now_unix_seconds`. Expired metadata stays browsable.
    pub fn freshness(&self, now_unix_seconds: i64) -> Freshness {
        catalog::freshness(&self.catalog, now_unix_seconds)
    }

    /// New remote installation is allowed only from fresh trusted metadata.
    pub fn allows_remote_install(&self, now_unix_seconds: i64) -> bool {
        self.freshness(now_unix_seconds) == Freshness::Fresh
    }
}

/// Verifies `bytes` against `signature` using `trust`, then parses and
/// validates the draft catalog 1.0 schema and semantics.
///
/// Order: byte bound, envelope fields, key lookup, signature over
/// `domain || exact bytes` (strict Ed25519, never reserialized), and only then
/// JSON parsing. A sequence lower than the accepted one rejects as rollback.
pub fn verify_catalog(
    bytes: &[u8],
    signature: &Envelope,
    trust: &TrustStore,
) -> Result<TrustedCatalog, Error> {
    if bytes.len() > catalog::MAX_CATALOG_BYTES {
        return Err(Error::new(
            ErrorCode::CatalogTooLarge,
            "$",
            "catalog exceeds 16 MiB",
        ));
    }
    signature.validate_fields()?;
    trust.verify_domain(CATALOG_DOMAIN_SEPARATOR, bytes, signature)?;
    let catalog = catalog::parse_and_validate(bytes)?;
    if let Some(accepted) = trust.accepted_sequence(&catalog.catalog_id)
        && catalog.sequence < accepted
    {
        return Err(Error::new(
            ErrorCode::Rollback,
            "$.sequence",
            "sequence is lower than the highest accepted sequence",
        ));
    }
    Ok(TrustedCatalog {
        catalog,
        key_id: signature.key_id.clone(),
    })
}
