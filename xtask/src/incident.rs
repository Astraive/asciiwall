//! Vulnerability advisories and emergency-release handling (REL-008).
//!
//! An advisory is a JSON document naming affected versions by exact SHA-256, the last valid
//! artifact and the fixed artifact. It is only honoured when its exact bytes carry a valid
//! Ed25519 signature from a trusted publisher key *and* signatures from enough distinct trusted
//! approvers, it belongs to the verifier's trust namespace (production keys never verify a
//! nonproduction rehearsal and vice versa), its key is not revoked, and its sequence number is
//! newer than the last accepted one (no replay of an old, weaker advisory).
//!
//! Nothing here touches the network. An advisory can only arrive through a trusted refresh, so an
//! offline install keeps [`PackageWarning::Unknown`] and is never told a package is safe: a scan
//! can report a known-advisory match or "no known advisory", which is not proof of safety.
//! Incident logs are bounded ring buffers that refuse user media and are never uploaded.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};

pub const MAX_ADVISORY_BYTES: usize = 64 * 1024;
pub const MAX_AFFECTED: usize = 1_000;
pub const MAX_LOG_ENTRIES: usize = 256;
pub const MAX_LOG_ENTRY_BYTES: usize = 1_024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Namespace {
    Production,
    Nonproduction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactRef {
    pub version: String,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Advisory {
    pub id: String,
    pub namespace: Namespace,
    /// Strictly increasing per feed; a verifier rejects anything not newer than the last seen.
    pub sequence: u64,
    pub summary: String,
    pub affected: Vec<ArtifactRef>,
    /// Newest artifact known to be unaffected; the rollback target.
    pub last_valid: Option<ArtifactRef>,
    pub fixed: Option<ArtifactRef>,
    /// Key ids that must no longer be trusted from this advisory on.
    pub revoked_key_ids: Vec<String>,
    pub compatibility: String,
}

fn valid_sha(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

impl Advisory {
    pub fn to_bytes(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("advisory serializes")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endorsement {
    pub key_id: String,
    pub signature: [u8; 64],
}

/// Exact advisory bytes plus the publisher signature and approver endorsements over them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedAdvisory {
    pub payload: Vec<u8>,
    pub publisher: Endorsement,
    pub approvals: Vec<Endorsement>,
}

pub fn endorse(key_id: &str, key: &SigningKey, payload: &[u8]) -> Endorsement {
    Endorsement {
        key_id: key_id.into(),
        signature: key.sign(payload).to_bytes(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdvisoryError {
    TooLarge(usize),
    Malformed(String),
    WrongNamespace {
        expected: Namespace,
        found: Namespace,
    },
    UnknownKey(String),
    RevokedKey(String),
    BadSignature(String),
    InsufficientApprovals {
        required: usize,
        valid: usize,
    },
    Replay {
        last: u64,
        got: u64,
    },
    InvalidField(String),
}

impl fmt::Display for AdvisoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge(n) => write!(f, "advisory of {n} bytes exceeds the size bound"),
            Self::Malformed(m) => write!(f, "malformed advisory: {m}"),
            Self::WrongNamespace { expected, found } => {
                write!(
                    f,
                    "advisory namespace {found:?} does not match trust namespace {expected:?}"
                )
            }
            Self::UnknownKey(k) => write!(f, "key {k:?} is not trusted"),
            Self::RevokedKey(k) => write!(f, "key {k:?} is revoked"),
            Self::BadSignature(k) => write!(f, "signature by {k:?} does not verify"),
            Self::InsufficientApprovals { required, valid } => {
                write!(f, "{valid} valid distinct approvals, {required} required")
            }
            Self::Replay { last, got } => {
                write!(f, "advisory sequence {got} is not newer than {last}")
            }
            Self::InvalidField(m) => write!(f, "invalid advisory field: {m}"),
        }
    }
}

impl std::error::Error for AdvisoryError {}

/// Trust roots for one namespace. Revocations are sticky.
#[derive(Debug, Clone)]
pub struct TrustStore {
    pub namespace: Namespace,
    publishers: BTreeMap<String, VerifyingKey>,
    approvers: BTreeMap<String, VerifyingKey>,
    revoked: BTreeSet<String>,
    pub required_approvals: usize,
    last_sequence: u64,
}

impl TrustStore {
    pub fn new(namespace: Namespace, required_approvals: usize) -> Self {
        Self {
            namespace,
            publishers: BTreeMap::new(),
            approvers: BTreeMap::new(),
            revoked: BTreeSet::new(),
            required_approvals,
            last_sequence: 0,
        }
    }

    pub fn trust_publisher(&mut self, id: &str, key: VerifyingKey) {
        self.publishers.insert(id.into(), key);
    }

    pub fn trust_approver(&mut self, id: &str, key: VerifyingKey) {
        self.approvers.insert(id.into(), key);
    }

    pub fn is_revoked(&self, id: &str) -> bool {
        self.revoked.contains(id)
    }

    pub fn last_sequence(&self) -> u64 {
        self.last_sequence
    }

    fn check(
        &self,
        keys: &BTreeMap<String, VerifyingKey>,
        e: &Endorsement,
        payload: &[u8],
    ) -> Result<(), AdvisoryError> {
        if self.revoked.contains(&e.key_id) {
            return Err(AdvisoryError::RevokedKey(e.key_id.clone()));
        }
        let key = keys
            .get(&e.key_id)
            .ok_or_else(|| AdvisoryError::UnknownKey(e.key_id.clone()))?;
        key.verify(payload, &Signature::from_bytes(&e.signature))
            .map_err(|_| AdvisoryError::BadSignature(e.key_id.clone()))
    }

    /// Verify and accept an advisory. On success the sequence advances and the advisory's
    /// revocations take effect; on any error the store is unchanged.
    pub fn accept(&mut self, signed: &SignedAdvisory) -> Result<Advisory, AdvisoryError> {
        if signed.payload.len() > MAX_ADVISORY_BYTES {
            return Err(AdvisoryError::TooLarge(signed.payload.len()));
        }
        self.check(&self.publishers, &signed.publisher, &signed.payload)?;
        let mut approvers = BTreeSet::new();
        for a in &signed.approvals {
            // A publisher key cannot approve its own advisory; only approver keys count.
            if self.check(&self.approvers, a, &signed.payload).is_ok() {
                approvers.insert(a.key_id.clone());
            }
        }
        if approvers.len() < self.required_approvals {
            return Err(AdvisoryError::InsufficientApprovals {
                required: self.required_approvals,
                valid: approvers.len(),
            });
        }
        let adv: Advisory = serde_json::from_slice(&signed.payload)
            .map_err(|e| AdvisoryError::Malformed(e.to_string()))?;
        if adv.namespace != self.namespace {
            return Err(AdvisoryError::WrongNamespace {
                expected: self.namespace,
                found: adv.namespace,
            });
        }
        if adv.sequence <= self.last_sequence {
            return Err(AdvisoryError::Replay {
                last: self.last_sequence,
                got: adv.sequence,
            });
        }
        if adv.affected.len() > MAX_AFFECTED {
            return Err(AdvisoryError::InvalidField(
                "too many affected artifacts".into(),
            ));
        }
        for r in adv
            .affected
            .iter()
            .chain(adv.last_valid.iter())
            .chain(adv.fixed.iter())
        {
            if !valid_sha(&r.sha256) {
                return Err(AdvisoryError::InvalidField(format!(
                    "sha256 {:?}",
                    r.sha256
                )));
            }
        }
        self.last_sequence = adv.sequence;
        self.revoked.extend(adv.revoked_key_ids.iter().cloned());
        Ok(adv)
    }
}

/// What the product may say about a package or binary hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PackageWarning {
    /// A trusted, refreshed advisory lists this hash.
    Dangerous { advisory: String },
    /// A trusted advisory was applied and does not list the hash. This is *not* proof of
    /// safety: advisories only cover known problems.
    NoKnownAdvisory,
    /// No trusted advisory has been applied (offline or never refreshed). Revocation cannot
    /// have reached this install.
    Unknown,
}

impl PackageWarning {
    pub fn explanation(&self) -> &'static str {
        match self {
            Self::Dangerous { .. } => "Listed as dangerous by a trusted advisory; do not open it.",
            Self::NoKnownAdvisory => {
                "No known advisory matches this hash. That is not proof the package is safe."
            }
            Self::Unknown => {
                "No advisory refresh has been applied, so newly revoked items cannot be shown while offline."
            }
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct AdvisoryFeed {
    applied: Vec<Advisory>,
}

impl AdvisoryFeed {
    pub fn new() -> Self {
        Self::default()
    }

    /// Apply a refresh. Only advisories returned by [`TrustStore::accept`] can be applied.
    pub fn apply(&mut self, advisory: Advisory) {
        self.applied.push(advisory);
    }

    pub fn warning_for(&self, sha256: &str) -> PackageWarning {
        if self.applied.is_empty() {
            return PackageWarning::Unknown;
        }
        for a in &self.applied {
            if a.affected.iter().any(|r| r.sha256 == sha256) {
                return PackageWarning::Dangerous {
                    advisory: a.id.clone(),
                };
            }
        }
        PackageWarning::NoKnownAdvisory
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Attachment {
    Text,
    UserMedia,
    Secret,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogError {
    Refused(&'static str),
}

/// Bounded local incident log. Never uploaded: there is deliberately no upload method.
#[derive(Debug, Default)]
pub struct IncidentLog {
    entries: std::collections::VecDeque<String>,
    pub dropped: u64,
}

impl IncidentLog {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a text entry, truncated to [`MAX_LOG_ENTRY_BYTES`] on a char boundary. Entries
    /// that carry user media or secrets are refused, not stored.
    pub fn record(&mut self, text: &str, attachment: Attachment) -> Result<(), LogError> {
        match attachment {
            Attachment::UserMedia => return Err(LogError::Refused("user media is never recorded")),
            Attachment::Secret => return Err(LogError::Refused("secrets are never recorded")),
            Attachment::Text => {}
        }
        let mut end = text.len().min(MAX_LOG_ENTRY_BYTES);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        if self.entries.len() == MAX_LOG_ENTRIES {
            self.entries.pop_front();
            self.dropped += 1;
        }
        self.entries.push_back(text[..end].to_string());
        Ok(())
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn entries(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(String::as_str)
    }
}
