//! Evidence-gated promotion of native support tuples (QA-003 / H08).
//!
//! Support is claimed per named tuple, never per operating-system logo. A build, a preview
//! window or a schema check is not evidence of wallpaper support: promotion requires signed,
//! dated, hash-bound receipts for every relevant gate. This module is portable and performs no
//! OS, file or network access; it only judges evidence handed to it.

use crate::CapabilityFeature;

/// Maximum receipts, benchmarks, regressions and list entries accepted in one evidence set.
pub const MAX_EVIDENCE_ENTRIES: usize = 256;
/// Default maximum receipt age, in days, before evidence is stale.
pub const DEFAULT_MAX_RECEIPT_AGE_DAYS: u32 = 90;

/// Observer-style capabilities that must each have an explicit status and fallback.
pub const OBSERVER_FEATURES: [CapabilityFeature; 4] = [
    CapabilityFeature::PointerPosition,
    CapabilityFeature::PointerButtons,
    CapabilityFeature::WindowRectangles,
    CapabilityFeature::WindowState,
];

/// Host adapter family. Each family is promoted, kept experimental or omitted independently.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum HostFamily {
    /// Windows desktop host.
    Windows,
    /// macOS desktop host.
    MacOs,
    /// Linux X11 desktop hints.
    LinuxX11,
    /// Linux Wayland layer-shell.
    LinuxLayerShell,
    /// KDE Plasma wallpaper plugin.
    LinuxPlasma,
    /// GNOME shell extension.
    LinuxGnome,
}

/// Requested or granted support tier.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SupportTier {
    /// Named tuple passed the release matrix.
    Supported,
    /// Useful but unproven; prominent status and fallback required.
    Experimental,
    /// Not offered for this tuple.
    Omitted,
}

/// Named OS/build/session/compositor/extension/GPU/driver/package tuple.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SupportTuple {
    /// OS name and build, for example `Windows 11 26100`.
    pub os_build: String,
    /// Session kind (console, RDP, Wayland, X11, ...).
    pub session: String,
    /// Compositor or shell version; `none` is not accepted, use the real name.
    pub compositor: String,
    /// Shell extension or plugin, when the family has one.
    pub extension: Option<String>,
    /// GPU adapter name.
    pub gpu: String,
    /// GPU driver version.
    pub driver: String,
    /// Package format and version.
    pub package: String,
}

impl SupportTuple {
    /// Stable one-line label used in sign-off lists and claims.
    #[must_use]
    pub fn label(&self) -> String {
        format!(
            "{}|{}|{}|{}|{}|{}|{}",
            self.os_build,
            self.session,
            self.compositor,
            self.extension.as_deref().unwrap_or("-"),
            self.gpu,
            self.driver,
            self.package
        )
    }
}

/// Gate a receipt belongs to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EvidenceKind {
    /// Host lifecycle (install, start, stop, remove).
    Lifecycle,
    /// Input preservation.
    Input,
    /// Lock/unlock behavior.
    Lock,
    /// Display hotplug.
    Hotplug,
    /// Crash/recovery to a safe state.
    Recovery,
    /// Worker/process isolation.
    Isolation,
    /// Performance controls (pause, caps, adaptive quality).
    PerformanceControls,
    /// Release composition (hashes, signing, inventory).
    ReleaseComposition,
    /// Feature-specific capability proof.
    Capability(CapabilityFeature),
    /// Other relevant P0 scenario.
    Scenario,
    /// Build or compile success only; never promotes.
    BuildOnly,
    /// Preview/screenshot only; never promotes.
    PreviewOnly,
}

/// Receipt outcome.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Outcome {
    /// Passed on the named tuple.
    Pass,
    /// Failed.
    Fail,
    /// Host not available; not a pass.
    NotRun,
    /// Waived with a documented limitation (P1, non-critical only).
    Waived,
}

/// Receipt priority.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Priority {
    /// Must pass.
    P0,
    /// May be waived as an accepted limitation unless critical.
    P1,
}

/// One reviewed evidence receipt.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Receipt {
    /// Scenario identifier, unique within the set.
    pub id: String,
    /// Gate this receipt covers.
    pub kind: EvidenceKind,
    /// Outcome.
    pub outcome: Outcome,
    /// Priority.
    pub priority: Priority,
    /// Security, destructive-data or unrecoverable-desktop case; never waivable.
    pub critical: bool,
    /// Reviewer who signed the receipt.
    pub reviewer: String,
    /// Receipt date, `YYYY-MM-DD`.
    pub date: String,
    /// Source (run log, issue or evidence path).
    pub source: String,
    /// SHA-256 (64 lowercase hex) of the binary tested.
    pub binary_sha256: String,
}

/// Declared status of one capability on this tuple.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CapabilityStatus {
    /// Verified by a [`EvidenceKind::Capability`] receipt.
    Verified,
    /// Implemented but unproven; cannot be part of a supported claim.
    Experimental,
    /// Known unavailable on the tuple.
    Unavailable,
    /// Not determined.
    Unknown,
}

/// Capability claim for the tuple.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CapabilityEvidence {
    /// Feature.
    pub feature: CapabilityFeature,
    /// Declared status.
    pub status: CapabilityStatus,
    /// Whether the unavailable/unknown fallback is explicitly documented and shown.
    pub fallback_documented: bool,
}

/// Benchmark run reference on a named machine.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BenchmarkRef {
    /// Named machine.
    pub machine: String,
    /// Run identifier or evidence path.
    pub run_id: String,
    /// SHA-256 of the benchmark report.
    pub report_sha256: String,
}

/// H07 regression-corpus entry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Regression {
    /// Identifier.
    pub id: String,
    /// Whether the regression is fixed and covered.
    pub resolved: bool,
}

/// Reviewer sign-off on the actual supported list.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Signoff {
    /// Reviewer.
    pub reviewer: String,
    /// Sign-off date, `YYYY-MM-DD`.
    pub date: String,
    /// Labels of the tuples the reviewer signed.
    pub supported_tuples: Vec<String>,
    /// Receipt ids accepted as P1 limitations.
    pub accepted_limitations: Vec<String>,
    /// Capabilities excluded from the claim.
    pub excluded_capabilities: Vec<CapabilityFeature>,
}

/// Everything known about one tuple.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NativeEvidenceSet {
    /// Adapter family.
    pub family: HostFamily,
    /// Tier requested.
    pub requested_tier: SupportTier,
    /// Named tuple.
    pub tuple: SupportTuple,
    /// Evaluation date, `YYYY-MM-DD`.
    pub as_of: String,
    /// Maximum receipt age in days.
    pub max_receipt_age_days: u32,
    /// SHA-256 of the release binary under evaluation.
    pub release_binary_sha256: String,
    /// Whether process isolation applies to this tuple.
    pub isolation_applicable: bool,
    /// Capability declarations.
    pub capabilities: Vec<CapabilityEvidence>,
    /// Receipts.
    pub receipts: Vec<Receipt>,
    /// Named-machine benchmark references.
    pub benchmarks: Vec<BenchmarkRef>,
    /// Rollback instructions reference or text.
    pub rollback: String,
    /// WPH support record reference.
    pub wph_record: String,
    /// H03 adaptive/global-budget evidence reference.
    pub h03_budget_evidence: String,
    /// H06 release receipt SHA-256 (must match the binary).
    pub h06_release_receipt_sha256: String,
    /// H07 regression entries.
    pub h07_regressions: Vec<Regression>,
    /// Reviewer sign-off.
    pub signoff: Option<Signoff>,
}

/// Granted claim.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SupportClaim {
    /// Family.
    pub family: HostFamily,
    /// Granted tier.
    pub tier: SupportTier,
    /// Tuple label.
    pub tuple_label: String,
    /// Verified capabilities (empty unless Supported).
    pub supported_features: Vec<CapabilityFeature>,
    /// Capabilities explicitly not claimed.
    pub excluded_features: Vec<CapabilityFeature>,
    /// Accepted P1 limitations.
    pub accepted_limitations: Vec<String>,
    /// Signing reviewer for a supported claim.
    pub signed_by: Option<String>,
    /// Binary hash the claim is bound to.
    pub binary_sha256: String,
}

/// Typed rejection reasons.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PromotionError {
    /// Evidence exceeds [`MAX_EVIDENCE_ENTRIES`].
    TooManyEntries,
    /// A required tuple field is empty.
    IncompleteTuple(&'static str),
    /// A date is not a valid `YYYY-MM-DD`.
    InvalidDate(String),
    /// A hash is not 64 lowercase hex characters.
    InvalidHash(String),
    /// Duplicate receipt id.
    DuplicateReceipt(String),
    /// Only build or preview evidence exists for wallpaper support.
    BuildOrPreviewOnly,
    /// A required gate has no receipt.
    MissingEvidence(EvidenceKind),
    /// A receipt failed or was not run.
    FailingReceipt(String),
    /// A receipt lacks reviewer or source.
    UnsignedReceipt(String),
    /// A receipt is older than the allowed age or dated in the future.
    StaleReceipt(String),
    /// A receipt was recorded for a different binary.
    BinaryMismatch(String),
    /// A critical or P0 receipt was waived.
    WaivedCriticalReceipt(String),
    /// A waived receipt is not an accepted limitation in the sign-off.
    UnacceptedWaiver(String),
    /// An observer capability is missing a declaration.
    UndeclaredObserver(CapabilityFeature),
    /// Experimental observer claimed inside a supported tuple.
    ExperimentalObserverClaim(CapabilityFeature),
    /// Verified capability has no passing receipt.
    UnprovenCapability(CapabilityFeature),
    /// Unavailable or unknown capability has no documented fallback.
    MissingFallback(CapabilityFeature),
    /// Wallpaper surface capability is not verified.
    WallpaperNotVerified,
    /// No named-machine benchmark reference.
    MissingBenchmark,
    /// Rollback instructions absent.
    MissingRollback,
    /// WPH record, H03 or H06 reconciliation absent or inconsistent.
    ReconciliationMissing(&'static str),
    /// An H07 regression remains unresolved.
    UnresolvedRegression(String),
    /// Sign-off missing or inconsistent.
    SignoffInvalid(&'static str),
}

impl core::fmt::Display for PromotionError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "support promotion rejected: {self:?}")
    }
}

impl std::error::Error for PromotionError {}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn parse_date(text: &str) -> Result<i64, PromotionError> {
    let bad = || PromotionError::InvalidDate(text.to_owned());
    let bytes = text.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return Err(bad());
    }
    let num = |s: &str| {
        s.parse::<i64>()
            .ok()
            .filter(|_| s.bytes().all(|b| b.is_ascii_digit()))
    };
    let (y, m, d) = (
        num(&text[0..4]).ok_or_else(bad)?,
        num(&text[5..7]).ok_or_else(bad)?,
        num(&text[8..10]).ok_or_else(bad)?,
    );
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let max_day = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return Err(bad()),
    };
    if d < 1 || d > max_day {
        return Err(bad());
    }
    Ok(days_from_civil(y, m, d))
}

fn check_hash(hash: &str) -> Result<(), PromotionError> {
    if hash.len() == 64
        && hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        Ok(())
    } else {
        Err(PromotionError::InvalidHash(hash.to_owned()))
    }
}

fn blank(s: &str) -> bool {
    s.trim().is_empty()
}

fn validate_tuple(t: &SupportTuple) -> Result<(), PromotionError> {
    let fields: [(&str, &'static str); 6] = [
        (&t.os_build, "os_build"),
        (&t.session, "session"),
        (&t.compositor, "compositor"),
        (&t.gpu, "gpu"),
        (&t.driver, "driver"),
        (&t.package, "package"),
    ];
    for (value, name) in fields {
        if blank(value) {
            return Err(PromotionError::IncompleteTuple(name));
        }
    }
    if t.extension.as_deref().is_some_and(blank) {
        return Err(PromotionError::IncompleteTuple("extension"));
    }
    Ok(())
}

/// Judges one tuple's evidence and returns the claim it earns, or why it earns none.
///
/// `Omitted` requests yield an omitted claim without needing evidence. `Experimental` requests
/// need a tuple name and a documented rollback but never claim any capability as supported.
/// `Supported` requests need every gate described in QA-003.
///
/// # Errors
/// Returns the first [`PromotionError`] found; evidence is never partially accepted.
pub fn promote_support(evidence: &NativeEvidenceSet) -> Result<SupportClaim, PromotionError> {
    if evidence.receipts.len() > MAX_EVIDENCE_ENTRIES
        || evidence.capabilities.len() > MAX_EVIDENCE_ENTRIES
        || evidence.benchmarks.len() > MAX_EVIDENCE_ENTRIES
        || evidence.h07_regressions.len() > MAX_EVIDENCE_ENTRIES
    {
        return Err(PromotionError::TooManyEntries);
    }
    validate_tuple(&evidence.tuple)?;
    let label = evidence.tuple.label();
    let claim =
        |tier, supported: Vec<_>, excluded: Vec<_>, limits: Vec<_>, signer: Option<String>| {
            SupportClaim {
                family: evidence.family,
                tier,
                tuple_label: label.clone(),
                supported_features: supported,
                excluded_features: excluded,
                accepted_limitations: limits,
                signed_by: signer,
                binary_sha256: evidence.release_binary_sha256.clone(),
            }
        };
    let all_features: Vec<_> = evidence.capabilities.iter().map(|c| c.feature).collect();
    match evidence.requested_tier {
        SupportTier::Omitted => {
            return Ok(claim(
                SupportTier::Omitted,
                vec![],
                all_features,
                vec![],
                None,
            ));
        }
        SupportTier::Experimental => {
            if blank(&evidence.rollback) {
                return Err(PromotionError::MissingRollback);
            }
            return Ok(claim(
                SupportTier::Experimental,
                vec![],
                all_features,
                vec![],
                None,
            ));
        }
        SupportTier::Supported => {}
    }

    check_hash(&evidence.release_binary_sha256)?;
    let as_of = parse_date(&evidence.as_of)?;
    let mut seen = Vec::new();
    for receipt in &evidence.receipts {
        if seen.contains(&receipt.id.as_str()) {
            return Err(PromotionError::DuplicateReceipt(receipt.id.clone()));
        }
        seen.push(receipt.id.as_str());
    }

    // Build or preview evidence alone never promotes wallpaper support.
    let native =
        |r: &&Receipt| !matches!(r.kind, EvidenceKind::BuildOnly | EvidenceKind::PreviewOnly);
    if !evidence.receipts.iter().any(|r| native(&r)) {
        return Err(PromotionError::BuildOrPreviewOnly);
    }

    let mut limitations = Vec::new();
    for receipt in evidence.receipts.iter().filter(native) {
        if blank(&receipt.reviewer) || blank(&receipt.source) {
            return Err(PromotionError::UnsignedReceipt(receipt.id.clone()));
        }
        let date = parse_date(&receipt.date)?;
        if date > as_of || as_of - date > i64::from(evidence.max_receipt_age_days) {
            return Err(PromotionError::StaleReceipt(receipt.id.clone()));
        }
        check_hash(&receipt.binary_sha256)?;
        if receipt.binary_sha256 != evidence.release_binary_sha256 {
            return Err(PromotionError::BinaryMismatch(receipt.id.clone()));
        }
        match receipt.outcome {
            Outcome::Pass => {}
            Outcome::Fail | Outcome::NotRun => {
                return Err(PromotionError::FailingReceipt(receipt.id.clone()));
            }
            Outcome::Waived => {
                if receipt.critical || receipt.priority == Priority::P0 {
                    return Err(PromotionError::WaivedCriticalReceipt(receipt.id.clone()));
                }
                limitations.push(receipt.id.clone());
            }
        }
    }

    let has_pass = |kind: EvidenceKind| {
        evidence
            .receipts
            .iter()
            .any(|r| r.kind == kind && r.outcome == Outcome::Pass)
    };
    let mut required = vec![
        EvidenceKind::Lifecycle,
        EvidenceKind::Input,
        EvidenceKind::Lock,
        EvidenceKind::Hotplug,
        EvidenceKind::Recovery,
        EvidenceKind::PerformanceControls,
        EvidenceKind::ReleaseComposition,
    ];
    if evidence.isolation_applicable {
        required.push(EvidenceKind::Isolation);
    }
    for kind in required {
        if !has_pass(kind) {
            return Err(PromotionError::MissingEvidence(kind));
        }
    }

    // Capabilities: observers need an explicit status, fallbacks and no experimental claims.
    for feature in OBSERVER_FEATURES {
        if !evidence.capabilities.iter().any(|c| c.feature == feature) {
            return Err(PromotionError::UndeclaredObserver(feature));
        }
    }
    let mut supported = Vec::new();
    let mut excluded = Vec::new();
    for cap in &evidence.capabilities {
        match cap.status {
            CapabilityStatus::Verified => {
                if !has_pass(EvidenceKind::Capability(cap.feature)) {
                    return Err(PromotionError::UnprovenCapability(cap.feature));
                }
                supported.push(cap.feature);
            }
            CapabilityStatus::Experimental => {
                if OBSERVER_FEATURES.contains(&cap.feature) {
                    return Err(PromotionError::ExperimentalObserverClaim(cap.feature));
                }
                excluded.push(cap.feature);
            }
            CapabilityStatus::Unavailable | CapabilityStatus::Unknown => {
                if !cap.fallback_documented {
                    return Err(PromotionError::MissingFallback(cap.feature));
                }
                excluded.push(cap.feature);
            }
        }
    }
    if !supported.contains(&CapabilityFeature::WallpaperSurface) {
        return Err(PromotionError::WallpaperNotVerified);
    }

    let named = |m: &str, r: &str, h: &str| !blank(m) && !blank(r) && check_hash(h).is_ok();
    if !evidence
        .benchmarks
        .iter()
        .any(|b| named(&b.machine, &b.run_id, &b.report_sha256))
    {
        return Err(PromotionError::MissingBenchmark);
    }
    if blank(&evidence.rollback) {
        return Err(PromotionError::MissingRollback);
    }

    // Reconciliation of WPH records, H03 budgets, H06 receipt and H07 regressions.
    if blank(&evidence.wph_record) {
        return Err(PromotionError::ReconciliationMissing("wph_record"));
    }
    if blank(&evidence.h03_budget_evidence) {
        return Err(PromotionError::ReconciliationMissing("h03_budget_evidence"));
    }
    if evidence.h06_release_receipt_sha256 != evidence.release_binary_sha256 {
        return Err(PromotionError::ReconciliationMissing("h06_release_receipt"));
    }
    if let Some(r) = evidence.h07_regressions.iter().find(|r| !r.resolved) {
        return Err(PromotionError::UnresolvedRegression(r.id.clone()));
    }

    let signoff = evidence
        .signoff
        .as_ref()
        .ok_or(PromotionError::SignoffInvalid("missing"))?;
    if blank(&signoff.reviewer) {
        return Err(PromotionError::SignoffInvalid("reviewer"));
    }
    let signed = parse_date(&signoff.date)?;
    if signed < as_of - i64::from(evidence.max_receipt_age_days) || signed > as_of {
        return Err(PromotionError::SignoffInvalid("date"));
    }
    if !signoff.supported_tuples.contains(&label) {
        return Err(PromotionError::SignoffInvalid("tuple not listed"));
    }
    if limitations
        .iter()
        .any(|l| !signoff.accepted_limitations.contains(l))
    {
        return Err(PromotionError::UnacceptedWaiver(
            limitations
                .into_iter()
                .find(|l| !signoff.accepted_limitations.contains(l))
                .unwrap_or_default(),
        ));
    }
    if excluded
        .iter()
        .any(|f| !signoff.excluded_capabilities.contains(f))
    {
        return Err(PromotionError::SignoffInvalid(
            "excluded capabilities incomplete",
        ));
    }

    Ok(claim(
        SupportTier::Supported,
        supported,
        excluded,
        signoff.accepted_limitations.clone(),
        Some(signoff.reviewer.clone()),
    ))
}

/// Result for one tuple in a matrix evaluation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MatrixEntry {
    /// Family evaluated.
    pub family: HostFamily,
    /// Claim or rejection.
    pub result: Result<SupportClaim, PromotionError>,
}

/// Evaluates tuples independently: one failing adapter never changes another's outcome.
#[must_use]
pub fn evaluate_matrix(sets: &[NativeEvidenceSet]) -> Vec<MatrixEntry> {
    sets.iter()
        .map(|set| MatrixEntry {
            family: set.family,
            result: promote_support(set),
        })
        .collect()
}

/// True when a Windows-only alpha is verified: at least one Windows tuple is Supported, and
/// failures of any other family (or experimental/omitted tuples) are ignored.
#[must_use]
pub fn windows_alpha_verified(matrix: &[MatrixEntry]) -> bool {
    matrix.iter().any(|e| {
        e.family == HostFamily::Windows
            && matches!(&e.result, Ok(c) if c.tier == SupportTier::Supported)
    })
}
