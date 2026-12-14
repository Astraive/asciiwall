//! Release manifest verification (REL-006).
//!
//! `verify_release` is a pure, bounded check over a parsed [`ReleaseManifest`]. It proves the
//! manifest pins exact versions, lists every required distribution component with a SHA-256,
//! rejects mutable references, and demands recorded evidence for the H02/H04/H05/P08 gates,
//! the offline clean-machine smoke runs and the downgrade policy. The receipt it returns is a
//! release input; it is not H08 support promotion and does not itself run any gate.
//!
//! Signature handling: the manifest records the SHA-256 of the exact manifest bytes that were
//! signed. [`ReleaseManifest::from_bytes`] hashes the bytes actually read, so a manifest whose
//! bytes differ from what was signed is rejected. [`crate::signing::verify_release_signed`] adds
//! the cryptographic check: a detached Ed25519 signature over those exact bytes, verified against
//! a pinned release public key (the production key itself is a release-owner decision).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Component, Path};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const SCHEMA_VERSION: u32 = 1;
pub const MAX_ARTIFACTS: usize = 10_000;
pub const MAX_MANIFEST_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_ARTIFACT_BYTES: u64 = 2 * 1024 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Malformed(String),
    UnsupportedSchema(u32),
    MutableReference { field: String, value: String },
    MissingComponent(String),
    InvalidArtifact { path: String, reason: String },
    ManifestSignatureMismatch,
    MissingSignature,
    MissingPlatformReceipt { platform: String, what: String },
    GateNotPassed(String),
    SmokeNotPassed(String),
    MissingPolicy(String),
    ArtifactMismatch { path: String, reason: String },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed(m) => write!(f, "malformed manifest: {m}"),
            Self::UnsupportedSchema(v) => write!(f, "unsupported manifest schema version {v}"),
            Self::MutableReference { field, value } => {
                write!(f, "mutable or inexact reference in {field}: {value:?}")
            }
            Self::MissingComponent(c) => {
                write!(f, "distribution is missing required component {c}")
            }
            Self::InvalidArtifact { path, reason } => {
                write!(f, "invalid artifact {path:?}: {reason}")
            }
            Self::ManifestSignatureMismatch => {
                write!(f, "manifest bytes do not match the signed manifest digest")
            }
            Self::MissingSignature => write!(f, "release channel manifest has no signature record"),
            Self::MissingPlatformReceipt { platform, what } => {
                write!(f, "advertised platform {platform} lacks {what}")
            }
            Self::GateNotPassed(g) => write!(f, "required gate {g} has no passing evidence"),
            Self::SmokeNotPassed(s) => write!(f, "required smoke run {s} has not passed"),
            Self::MissingPolicy(p) => write!(f, "missing release policy: {p}"),
            Self::ArtifactMismatch { path, reason } => {
                write!(f, "artifact {path:?} mismatch: {reason}")
            }
        }
    }
}

impl std::error::Error for Error {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Channel {
    Development,
    Release,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Role {
    Controller,
    NativeHost,
    MediaWorker,
    Cli,
    Scenes,
    Fonts,
    Notices,
    Other,
}

impl Role {
    fn label(self) -> &'static str {
        match self {
            Self::Controller => "controller",
            Self::NativeHost => "native-host",
            Self::MediaWorker => "restricted-media-worker",
            Self::Cli => "cli",
            Self::Scenes => "scenes",
            Self::Fonts => "fonts",
            Self::Notices => "notices",
            Self::Other => "other",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Artifact {
    pub path: String,
    pub role: Role,
    /// Platform for platform-specific artifacts (for example native hosts); `None` is portable.
    #[serde(default)]
    pub platform: Option<String>,
    pub bytes: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodecDependency {
    pub name: String,
    pub version: String,
    /// SHA-256 of the reviewed source/binary, or a full 40-hex commit.
    pub source_pin: String,
    pub reviewed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Toolchain {
    pub rustc: String,
    pub cargo: String,
}

/// Versions of every contract the distribution must agree on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContractVersions {
    pub schema: String,
    pub config: String,
    pub ipc: String,
    pub package: String,
    pub scene: String,
    pub clip: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evidence {
    pub passed: bool,
    /// Path or URL of the recorded evidence; must be non-empty for a pass.
    pub reference: String,
    /// SHA-256 of the evidence file.
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gates {
    /// H02 confinement.
    pub h02_confinement: Evidence,
    /// H04 accessibility.
    pub h04_accessibility: Evidence,
    /// H05 diagnostics.
    pub h05_diagnostics: Evidence,
    /// Complete P08 CLI behaviour.
    pub p08_cli: Evidence,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SmokeRuns {
    /// Clean machine, network denied: launch/import/play/export.
    pub offline_launch_import_play_export: Evidence,
    /// Opt-in startup/update/uninstall.
    pub startup_update_uninstall: Evidence,
    /// Uninstall removed only owned startup entries/surfaces.
    pub removed_only_owned: bool,
    /// Original media and external wallpaper changes were preserved.
    pub preserved_originals_and_wallpaper: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlatformReceipt {
    pub platform: String,
    pub package_sha256: String,
    pub signed: bool,
    pub notarization_required: bool,
    #[serde(default)]
    pub notarized: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signature {
    pub signer: String,
    /// SHA-256 of the exact manifest bytes that were signed.
    pub signed_manifest_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryPolicy {
    /// Last known valid binary retained (version and SHA-256).
    pub last_known_valid_version: String,
    pub last_known_valid_sha256: String,
    pub downgrade_tested: bool,
    pub read_only_policy_documented: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Publication {
    pub changelog: String,
    pub verification_instructions: String,
    pub provenance: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseManifest {
    pub schema_version: u32,
    pub channel: Channel,
    pub version: String,
    pub source_revision: String,
    pub source_date_epoch: u64,
    pub toolchain: Toolchain,
    pub targets: Vec<String>,
    pub features: Vec<String>,
    pub native_build: BTreeMap<String, String>,
    pub helpers: BTreeMap<String, String>,
    pub codecs: Vec<CodecDependency>,
    pub contracts: ContractVersions,
    pub clip_versions: Vec<String>,
    pub artifacts: Vec<Artifact>,
    /// Platforms the release advertises; only these need package/signing receipts.
    pub advertised_platforms: Vec<String>,
    #[serde(default)]
    pub platform_receipts: Vec<PlatformReceipt>,
    pub gates: Gates,
    pub smoke: SmokeRuns,
    pub recovery: RecoveryPolicy,
    pub publication: Publication,
    #[serde(default)]
    pub signature: Option<Signature>,
    /// SHA-256 of the bytes this manifest was parsed from; set by `from_bytes`.
    #[serde(skip)]
    pub raw_sha256: Option<String>,
}

impl ReleaseManifest {
    /// Parse manifest bytes (bounded) and record their SHA-256 for signature comparison.
    pub fn from_bytes(raw: &[u8]) -> Result<Self, Error> {
        if raw.len() > MAX_MANIFEST_BYTES {
            return Err(Error::Malformed("manifest exceeds size bound".into()));
        }
        let mut manifest: Self =
            serde_json::from_slice(raw).map_err(|e| Error::Malformed(e.to_string()))?;
        manifest.raw_sha256 = Some(hex(&Sha256::digest(raw)));
        Ok(manifest)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReleaseReceipt {
    pub version: String,
    pub channel: Channel,
    /// `development` for unsigned dev builds, `release` otherwise.
    pub label: String,
    pub source_revision: String,
    pub manifest_sha256: Option<String>,
    pub artifact_count: usize,
    pub total_bytes: u64,
    /// Role label to number of artifacts.
    pub roles: BTreeMap<String, usize>,
    pub advertised_platforms: Vec<String>,
    /// Always false: a receipt is release input, not H08 support promotion.
    pub support_promotion: bool,
    /// True only for a signed release-channel manifest.
    pub release_eligible: bool,
    /// True only when [`crate::signing::verify_release_signed`] checked the detached Ed25519
    /// signature over the exact manifest bytes against a pinned release public key.
    pub signature_verified: bool,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn is_hex(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Exact, immutable version: `MAJOR.MINOR.PATCH` with optional `-pre`/`+build`, no ranges.
fn exact_version(v: &str) -> bool {
    let (core, rest) = match v.find(['-', '+']) {
        Some(i) => (&v[..i], &v[i + 1..]),
        None => (v, "x"),
    };
    let parts: Vec<&str> = core.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 10 && p.bytes().all(|b| b.is_ascii_digit()))
        && !rest.is_empty()
        && rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-' || b == b'+')
}

fn require_exact(field: &str, value: &str) -> Result<(), Error> {
    if exact_version(value) {
        Ok(())
    } else {
        Err(Error::MutableReference {
            field: field.into(),
            value: value.into(),
        })
    }
}

fn require_nonempty(field: &str, value: &str) -> Result<(), Error> {
    if value.trim().is_empty() {
        Err(Error::Malformed(format!("{field} is empty")))
    } else {
        Ok(())
    }
}

/// A rustc/cargo version string such as `rustc 1.100.0 (abc 2026-01-01)` is exact when it
/// contains an exact version token.
fn exact_tool(field: &str, value: &str) -> Result<(), Error> {
    if value.split_whitespace().any(exact_version) {
        Ok(())
    } else {
        Err(Error::MutableReference {
            field: field.into(),
            value: value.into(),
        })
    }
}

fn safe_path(path: &str) -> bool {
    if path.is_empty() || path.contains('\\') || path.contains(':') || path.starts_with('/') {
        return false;
    }
    Path::new(path)
        .components()
        .all(|c| matches!(c, Component::Normal(_)))
}

fn check_evidence(name: &str, e: &Evidence, smoke: bool) -> Result<(), Error> {
    let ok = e.passed && !e.reference.trim().is_empty() && is_hex(&e.sha256, 64);
    match (ok, smoke) {
        (true, _) => Ok(()),
        (false, true) => Err(Error::SmokeNotPassed(name.into())),
        (false, false) => Err(Error::GateNotPassed(name.into())),
    }
}

/// Verify a release manifest and produce a receipt, or the first typed failure.
pub fn verify_release(manifest: &ReleaseManifest) -> Result<ReleaseReceipt, Error> {
    if manifest.schema_version != SCHEMA_VERSION {
        return Err(Error::UnsupportedSchema(manifest.schema_version));
    }
    require_exact("version", &manifest.version)?;
    if !is_hex(&manifest.source_revision, 40) {
        return Err(Error::MutableReference {
            field: "source_revision".into(),
            value: manifest.source_revision.clone(),
        });
    }
    exact_tool("toolchain.rustc", &manifest.toolchain.rustc)?;
    exact_tool("toolchain.cargo", &manifest.toolchain.cargo)?;
    if manifest.targets.is_empty() {
        return Err(Error::Malformed("no target triples recorded".into()));
    }
    if manifest.features.is_empty() {
        return Err(Error::Malformed(
            "features not recorded (use [\"default\"] explicitly)".into(),
        ));
    }
    if manifest.native_build.is_empty() {
        return Err(Error::MissingComponent("native-build versions".into()));
    }
    for (name, v) in &manifest.native_build {
        require_exact(&format!("native_build.{name}"), v)?;
    }
    for (name, v) in &manifest.helpers {
        require_exact(&format!("helpers.{name}"), v)?;
    }
    if manifest.codecs.is_empty() {
        return Err(Error::MissingComponent(
            "reviewed codec dependencies".into(),
        ));
    }
    for c in &manifest.codecs {
        require_exact(&format!("codecs.{}", c.name), &c.version)?;
        if !is_hex(&c.source_pin, 64) && !is_hex(&c.source_pin, 40) {
            return Err(Error::MutableReference {
                field: format!("codecs.{}.source_pin", c.name),
                value: c.source_pin.clone(),
            });
        }
        if !c.reviewed {
            return Err(Error::MissingComponent(format!(
                "review of codec {}",
                c.name
            )));
        }
    }
    let ct = &manifest.contracts;
    for (n, v) in [
        ("schema", &ct.schema),
        ("config", &ct.config),
        ("ipc", &ct.ipc),
        ("package", &ct.package),
        ("scene", &ct.scene),
        ("clip", &ct.clip),
    ] {
        require_exact(&format!("contracts.{n}"), v)?;
    }
    if manifest.clip_versions.is_empty() {
        return Err(Error::MissingComponent("clip versions".into()));
    }
    for v in &manifest.clip_versions {
        require_exact("clip_versions", v)?;
    }

    let (roles, total_bytes) = check_artifacts(manifest)?;

    if manifest.advertised_platforms.is_empty() {
        return Err(Error::Malformed("no advertised platforms".into()));
    }
    let advertised: BTreeSet<&str> = manifest
        .advertised_platforms
        .iter()
        .map(String::as_str)
        .collect();
    for platform in &advertised {
        let has_host = manifest
            .artifacts
            .iter()
            .any(|a| a.role == Role::NativeHost && a.platform.as_deref() == Some(platform));
        if !has_host {
            return Err(Error::MissingComponent(format!(
                "native host for {platform}"
            )));
        }
    }
    let release = manifest.channel == Channel::Release;
    for platform in &advertised {
        let receipt = manifest
            .platform_receipts
            .iter()
            .find(|r| r.platform == *platform);
        match receipt {
            None if release => {
                return Err(Error::MissingPlatformReceipt {
                    platform: (*platform).into(),
                    what: "a package/signing receipt".into(),
                });
            }
            None => {}
            Some(r) => {
                if !is_hex(&r.package_sha256, 64) {
                    return Err(Error::MissingPlatformReceipt {
                        platform: r.platform.clone(),
                        what: "a valid package SHA-256".into(),
                    });
                }
                if release && !r.signed {
                    return Err(Error::MissingPlatformReceipt {
                        platform: r.platform.clone(),
                        what: "a signing receipt".into(),
                    });
                }
                if release && r.notarization_required && !r.notarized {
                    return Err(Error::MissingPlatformReceipt {
                        platform: r.platform.clone(),
                        what: "a notarization receipt".into(),
                    });
                }
            }
        }
    }

    let g = &manifest.gates;
    check_evidence("H02 confinement", &g.h02_confinement, false)?;
    check_evidence("H04 accessibility", &g.h04_accessibility, false)?;
    check_evidence("H05 diagnostics", &g.h05_diagnostics, false)?;
    check_evidence("P08 CLI", &g.p08_cli, false)?;
    let s = &manifest.smoke;
    check_evidence(
        "offline launch/import/play/export",
        &s.offline_launch_import_play_export,
        true,
    )?;
    check_evidence(
        "startup/update/uninstall",
        &s.startup_update_uninstall,
        true,
    )?;
    if !s.removed_only_owned {
        return Err(Error::SmokeNotPassed(
            "uninstall removes only owned startup/surfaces".into(),
        ));
    }
    if !s.preserved_originals_and_wallpaper {
        return Err(Error::SmokeNotPassed(
            "originals and external wallpaper preserved".into(),
        ));
    }

    let r = &manifest.recovery;
    require_exact(
        "recovery.last_known_valid_version",
        &r.last_known_valid_version,
    )?;
    if !is_hex(&r.last_known_valid_sha256, 64) {
        return Err(Error::MissingPolicy(
            "last known valid binary SHA-256".into(),
        ));
    }
    if !r.downgrade_tested {
        return Err(Error::MissingPolicy("tested downgrade behaviour".into()));
    }
    if !r.read_only_policy_documented {
        return Err(Error::MissingPolicy("read-only policy".into()));
    }
    let p = &manifest.publication;
    require_nonempty("publication.changelog", &p.changelog)
        .map_err(|_| Error::MissingPolicy("changelog".into()))?;
    require_nonempty(
        "publication.verification_instructions",
        &p.verification_instructions,
    )
    .map_err(|_| Error::MissingPolicy("checksum/signature verification instructions".into()))?;
    require_nonempty("publication.provenance", &p.provenance)
        .map_err(|_| Error::MissingPolicy("provenance".into()))?;

    let release_eligible = match (&manifest.channel, &manifest.signature) {
        (Channel::Release, None) => return Err(Error::MissingSignature),
        (Channel::Release, Some(sig)) => {
            if !is_hex(&sig.signed_manifest_sha256, 64) || sig.signer.trim().is_empty() {
                return Err(Error::ManifestSignatureMismatch);
            }
            match &manifest.raw_sha256 {
                Some(actual) if *actual == sig.signed_manifest_sha256 => true,
                _ => return Err(Error::ManifestSignatureMismatch),
            }
        }
        (Channel::Development, _) => false,
    };

    Ok(ReleaseReceipt {
        version: manifest.version.clone(),
        channel: manifest.channel,
        label: if release_eligible {
            "release".into()
        } else {
            "development".into()
        },
        source_revision: manifest.source_revision.clone(),
        manifest_sha256: manifest.raw_sha256.clone(),
        artifact_count: manifest.artifacts.len(),
        total_bytes,
        roles,
        advertised_platforms: manifest.advertised_platforms.clone(),
        support_promotion: false,
        release_eligible,
        signature_verified: false,
    })
}

fn check_artifacts(manifest: &ReleaseManifest) -> Result<(BTreeMap<String, usize>, u64), Error> {
    if manifest.artifacts.is_empty() || manifest.artifacts.len() > MAX_ARTIFACTS {
        return Err(Error::Malformed(
            "artifact inventory empty or too large".into(),
        ));
    }
    let mut seen = BTreeSet::new();
    let mut roles: BTreeMap<String, usize> = BTreeMap::new();
    let mut total: u64 = 0;
    for a in &manifest.artifacts {
        let bad = |reason: &str| Error::InvalidArtifact {
            path: a.path.clone(),
            reason: reason.into(),
        };
        if !safe_path(&a.path) {
            return Err(bad("unsafe path"));
        }
        if !is_hex(&a.sha256, 64) {
            return Err(bad("sha256 is not 64 lowercase hex characters"));
        }
        if a.bytes == 0 || a.bytes > MAX_ARTIFACT_BYTES {
            return Err(bad("size out of bounds"));
        }
        if !seen.insert(a.path.to_ascii_lowercase()) {
            return Err(bad("duplicate path"));
        }
        total = total
            .checked_add(a.bytes)
            .ok_or_else(|| bad("total size overflow"))?;
        *roles.entry(a.role.label().into()).or_default() += 1;
    }
    for required in [
        Role::Controller,
        Role::NativeHost,
        Role::MediaWorker,
        Role::Cli,
        Role::Scenes,
        Role::Fonts,
        Role::Notices,
    ] {
        if !roles.contains_key(required.label()) {
            return Err(Error::MissingComponent(required.label().into()));
        }
    }
    Ok((roles, total))
}

/// Check the on-disk artifact tree against the inventory: every listed file must exist as a
/// regular file with the recorded size and SHA-256, and no unlisted file may be present.
pub fn verify_artifacts_on_disk(manifest: &ReleaseManifest, root: &Path) -> Result<(), Error> {
    let mismatch = |p: &str, r: &str| Error::ArtifactMismatch {
        path: p.into(),
        reason: r.into(),
    };
    let mut listed = BTreeSet::new();
    for a in &manifest.artifacts {
        if !safe_path(&a.path) {
            return Err(Error::InvalidArtifact {
                path: a.path.clone(),
                reason: "unsafe path".into(),
            });
        }
        let full = root.join(&a.path);
        let meta = std::fs::symlink_metadata(&full).map_err(|_| mismatch(&a.path, "missing"))?;
        if !meta.is_file() {
            return Err(mismatch(&a.path, "not a regular file"));
        }
        if meta.len() != a.bytes {
            return Err(mismatch(&a.path, "size differs from inventory"));
        }
        let data = std::fs::read(&full).map_err(|_| mismatch(&a.path, "unreadable"))?;
        if hex(&Sha256::digest(&data)) != a.sha256 {
            return Err(mismatch(&a.path, "sha256 differs from inventory"));
        }
        listed.insert(a.path.clone());
    }
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir)
            .map_err(|_| mismatch(&dir.to_string_lossy(), "unreadable directory"))?
        {
            let entry = entry.map_err(|_| mismatch(&dir.to_string_lossy(), "unreadable entry"))?;
            let path = entry.path();
            let ft = entry
                .file_type()
                .map_err(|_| mismatch(&path.to_string_lossy(), "unreadable"))?;
            if ft.is_dir() {
                stack.push(path);
            } else {
                let rel = path
                    .strip_prefix(root)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('\\', "/");
                if !listed.contains(&rel) {
                    return Err(mismatch(&rel, "present on disk but not in the inventory"));
                }
            }
        }
    }
    Ok(())
}
