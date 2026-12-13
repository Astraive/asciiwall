//! Portable capability evaluation, activation gating and safe fallback selection.
//!
//! The host adapter converts its native probe results into a [`CapabilityReport`]; this module
//! never looks at an operating-system name, never prompts for permission and never performs a
//! probe. Availability is derived only from each record's status, scope, permission, freshness and
//! adapter health. Missing, stale or unhealthy evidence is treated conservatively: it is never read
//! as "no windows" or "pointer observed". A failing feature is quarantined on its own and does not
//! affect unrelated features.
//!
//! The report type mirrors the platform snapshot contract (v1.x) without depending on the leaf
//! platform crate, so a host adapter owns the conversion.

use core::fmt;

use serde::Serialize;

/// Highest capability contract major version this evaluator understands.
pub const SUPPORTED_CONTRACT_MAJOR: u16 = 1;
/// Maximum records accepted in one report.
pub const MAX_REPORT_RECORDS: usize = 64;
/// Maximum requirements accepted in one evaluation.
pub const MAX_REQUIREMENTS: usize = 64;

/// Independently reported capability. Geometry and window state are separate features.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Feature {
    /// Native wallpaper presentation surface.
    WallpaperSurface,
    /// Shell-owned live frame/glyph presenter.
    ShellFrameGlyphPresenter,
    /// OS static-wallpaper setting path.
    StaticWallpaper,
    /// Passive global pointer position observation.
    PointerPosition,
    /// Passive global pointer button observation.
    PointerButtons,
    /// Host-forwarded local pointer events.
    PointerLocal,
    /// Window rectangles.
    WindowRectangles,
    /// Coarse window or fullscreen state.
    WindowState,
    /// Session lock state.
    LockState,
    /// Battery and power state.
    BatteryState,
    /// Tray integration.
    Tray,
}

impl Feature {
    /// Stable machine-readable name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::WallpaperSurface => "wallpaper.surface",
            Self::ShellFrameGlyphPresenter => "presentation.shell-frame-glyph",
            Self::StaticWallpaper => "presentation.static-fallback",
            Self::PointerPosition => "input.pointer-global",
            Self::PointerButtons => "input.buttons-passive",
            Self::PointerLocal => "input.pointer-local",
            Self::WindowRectangles => "windows.geometry",
            Self::WindowState => "windows.fullscreen-state",
            Self::LockState => "session.lock-state",
            Self::BatteryState => "power.battery-state",
            Self::Tray => "shell.tray",
        }
    }
}

/// Where a record applies.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Scope {
    /// Scope not established.
    Unknown,
    /// Whole adapter.
    Host,
    /// Current user session.
    Session,
    /// Desktop across outputs.
    Desktop,
    /// All outputs summary.
    AllOutputs,
    /// One output by caller-owned local id (never a serial number).
    Output(u64),
}

/// Reported availability. Unknown, denied, unsupported and faulted stay distinct.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Status {
    /// Not established.
    Unknown,
    /// Available in scope.
    Available,
    /// Needs explicit user permission first.
    PermissionRequired,
    /// Denied or revoked.
    Denied,
    /// Not implemented by this host/session.
    Unsupported,
    /// Absent for a non-permission reason.
    Unavailable,
    /// Expected to recover.
    TemporarilyUnavailable,
    /// The adapter reported a fault.
    Faulted,
}

/// Adapter health for one record.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum AdapterHealth {
    /// Operating normally.
    Healthy,
    /// Working with reduced quality.
    Degraded,
    /// Failed: the feature is quarantined.
    Failed,
}

/// Evidence quality, separate from availability.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Quality {
    /// Not known.
    Unknown,
    /// Coarse or best-effort.
    Low,
    /// Useful, not authoritative.
    Medium,
    /// Direct observation.
    High,
}

/// One host-supplied capability observation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CapabilityRecord {
    /// Feature observed.
    pub feature: Feature,
    /// Scope of the observation.
    pub scope: Scope,
    /// Reported status.
    pub status: Status,
    /// Adapter health for this feature.
    pub health: AdapterHealth,
    /// Evidence quality.
    pub quality: Quality,
    /// Monotonic observation time in milliseconds, or `None` when unknown.
    pub observed_at_ms: Option<u64>,
    /// Maximum age in milliseconds before the observation is stale.
    pub max_age_ms: u32,
}

/// Rejection of a malformed report.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReportError {
    /// The report's major version is not supported.
    UnsupportedContract {
        /// Reported major version.
        major: u16,
    },
    /// More than [`MAX_REPORT_RECORDS`] records.
    TooManyRecords,
    /// Two records share a feature and scope.
    DuplicateRecord(Feature),
}

impl fmt::Display for ReportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedContract { major } => {
                write!(f, "unsupported capability contract major version {major}")
            }
            Self::TooManyRecords => {
                write!(f, "capability report exceeds {MAX_REPORT_RECORDS} records")
            }
            Self::DuplicateRecord(feature) => {
                write!(f, "duplicate capability record for {}", feature.name())
            }
        }
    }
}

impl std::error::Error for ReportError {}

/// Versioned, bounded set of capability records.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CapabilityReport {
    major: u16,
    minor: u16,
    records: Vec<CapabilityRecord>,
}

impl CapabilityReport {
    /// Validates version, bound and uniqueness.
    pub fn new(
        major: u16,
        minor: u16,
        records: Vec<CapabilityRecord>,
    ) -> Result<Self, ReportError> {
        if major != SUPPORTED_CONTRACT_MAJOR {
            return Err(ReportError::UnsupportedContract { major });
        }
        if records.len() > MAX_REPORT_RECORDS {
            return Err(ReportError::TooManyRecords);
        }
        for (index, record) in records.iter().enumerate() {
            if records[..index]
                .iter()
                .any(|other| other.feature == record.feature && other.scope == record.scope)
            {
                return Err(ReportError::DuplicateRecord(record.feature));
            }
        }
        Ok(Self {
            major,
            minor,
            records,
        })
    }

    /// An empty report: every feature is unobserved.
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            major: SUPPORTED_CONTRACT_MAJOR,
            minor: 0,
            records: Vec::new(),
        }
    }

    /// Reported `(major, minor)` contract version.
    #[must_use]
    pub const fn version(&self) -> (u16, u16) {
        (self.major, self.minor)
    }

    /// Replaces or inserts one record (a later probe result).
    pub fn upsert(&mut self, record: CapabilityRecord) -> Result<(), ReportError> {
        if let Some(slot) = self
            .records
            .iter_mut()
            .find(|r| r.feature == record.feature && r.scope == record.scope)
        {
            *slot = record;
            return Ok(());
        }
        if self.records.len() >= MAX_REPORT_RECORDS {
            return Err(ReportError::TooManyRecords);
        }
        self.records.push(record);
        Ok(())
    }
}

/// Stable machine-readable reason a feature is not usable.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Reason {
    /// No probe reported it.
    NotObserved,
    /// Needs explicit user opt-in.
    PermissionRequired,
    /// Denied or revoked.
    PermissionDenied,
    /// Not implemented by the host.
    UnsupportedByHost,
    /// Feed absent for a non-permission reason.
    FeedUnavailable,
    /// Transient condition.
    TemporaryFailure,
    /// The adapter faulted or failed; the feature is quarantined.
    AdapterFault,
    /// Observation older than its age limit.
    StaleData,
    /// Observation timestamp is in the future.
    ClockSkew,
}

impl Reason {
    /// Safe, generic next step. Contains no paths, titles or command lines.
    #[must_use]
    pub const fn remediation(self) -> &'static str {
        match self {
            Self::NotObserved => "Run `asciiwall doctor` to re-probe this capability.",
            Self::PermissionRequired => {
                "Enable this feature explicitly in settings; nothing is requested automatically."
            }
            Self::PermissionDenied => {
                "Grant access in the system privacy settings, then re-run the probe."
            }
            Self::UnsupportedByHost => {
                "This desktop does not support the feature; the fallback is used."
            }
            Self::FeedUnavailable => {
                "Reconnect or restart the host adapter, then re-run the probe."
            }
            Self::TemporaryFailure => "Wait for the condition to clear; the probe is retried.",
            Self::AdapterFault => {
                "Restart the host adapter; the feature stays disabled until a probe succeeds."
            }
            Self::StaleData => "Restart the observation feed; stale data is never trusted.",
            Self::ClockSkew => "Restart the host adapter to resynchronise its clock.",
        }
    }

    const fn is_probe_failure(self) -> bool {
        matches!(
            self,
            Self::AdapterFault
                | Self::FeedUnavailable
                | Self::StaleData
                | Self::ClockSkew
                | Self::TemporaryFailure
        )
    }
}

/// Effective state of a feature after evaluation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Effective {
    /// Usable now.
    Usable {
        /// Quality of the evidence (lowest among covering records).
        quality: Quality,
    },
    /// Not usable.
    Unusable(Reason),
}

impl Effective {
    /// Whether the feature is usable.
    #[must_use]
    pub const fn is_usable(self) -> bool {
        matches!(self, Self::Usable { .. })
    }
}

/// Evaluates one feature from a report at a caller-supplied monotonic time.
///
/// Every record for the feature must be usable; a refusing or stale scope makes the feature
/// unusable (conservative). A feature with no record is `NotObserved`.
#[must_use]
pub fn evaluate_feature(report: &CapabilityReport, feature: Feature, now_ms: u64) -> Effective {
    let mut lowest = Quality::High;
    let mut seen = false;
    for record in report.records.iter().filter(|r| r.feature == feature) {
        seen = true;
        match evaluate_record(record, now_ms) {
            Effective::Usable { quality } => lowest = lowest.min(quality),
            unusable => return unusable,
        }
    }
    if seen {
        Effective::Usable { quality: lowest }
    } else {
        Effective::Unusable(Reason::NotObserved)
    }
}

fn evaluate_record(record: &CapabilityRecord, now_ms: u64) -> Effective {
    if record.health == AdapterHealth::Failed || record.status == Status::Faulted {
        return Effective::Unusable(Reason::AdapterFault);
    }
    match record.status {
        Status::Unknown => return Effective::Unusable(Reason::NotObserved),
        Status::PermissionRequired => return Effective::Unusable(Reason::PermissionRequired),
        Status::Denied => return Effective::Unusable(Reason::PermissionDenied),
        Status::Unsupported => return Effective::Unusable(Reason::UnsupportedByHost),
        Status::Unavailable => return Effective::Unusable(Reason::FeedUnavailable),
        Status::TemporarilyUnavailable => return Effective::Unusable(Reason::TemporaryFailure),
        Status::Available | Status::Faulted => {}
    }
    match record.observed_at_ms {
        None => Effective::Unusable(Reason::NotObserved),
        Some(at) if at > now_ms => Effective::Unusable(Reason::ClockSkew),
        Some(at) if now_ms - at > u64::from(record.max_age_ms) => {
            Effective::Unusable(Reason::StaleData)
        }
        Some(_) => {
            let quality = if record.health == AdapterHealth::Degraded {
                record.quality.min(Quality::Medium)
            } else {
                record.quality
            };
            Effective::Usable { quality }
        }
    }
}

/// How a package depends on a feature.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Level {
    /// Activation is rejected without it.
    Required,
    /// The node uses its declared fallback without it.
    Optional,
}

/// Fallback a scene node declares for an optional feature.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DeclaredFallback {
    /// Disable the node.
    Disable,
    /// Run a documented idle animation (pointer nodes).
    IdleAnimation,
}

/// One feature a package needs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Requirement {
    /// Feature needed.
    pub feature: Feature,
    /// Required or optional.
    pub level: Level,
    /// Declared fallback when optional.
    pub fallback: DeclaredFallback,
}

impl Requirement {
    /// A required feature.
    #[must_use]
    pub const fn required(feature: Feature) -> Self {
        Self {
            feature,
            level: Level::Required,
            fallback: DeclaredFallback::Disable,
        }
    }

    /// An optional feature with a declared fallback.
    #[must_use]
    pub const fn optional(feature: Feature, fallback: DeclaredFallback) -> Self {
        Self {
            feature,
            level: Level::Optional,
            fallback,
        }
    }
}

/// Selected pointer behavior. Never an invisible input-capturing overlay.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum PointerMode {
    /// Approved passive/local observation.
    Passive,
    /// Host-forwarded local events.
    LocalForwarded,
    /// Documented idle animation.
    Idle,
    /// Pointer node disabled.
    Disabled,
}

/// Selected window awareness. Missing geometry is never "all windows visible".
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum WindowAwareness {
    /// Quality-marked geometry feed.
    QualityGeometry,
    /// Host fullscreen/visibility signal.
    FullscreenSignal,
    /// Explicit user policy.
    UserPolicy,
    /// Remain active conservatively.
    Conservative,
}

/// Selected presentation route. There is no topmost-window variant by design.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Presentation {
    /// Native wallpaper surface.
    NativeSurface,
    /// Shell-owned frame/glyph presenter.
    ShellPresenter,
    /// Static exported image through the OS wallpaper path.
    StaticImage,
    /// Preview only; nothing is placed on the desktop.
    PreviewOnly,
}

/// Outcome for one requirement.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    /// Feature usable.
    Enabled,
    /// Node uses its idle animation.
    FallbackIdle,
    /// Node disabled with a reason.
    Disabled,
}

/// Decision and diagnostic for one requirement.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FeatureDecision {
    /// Feature.
    pub feature: Feature,
    /// Outcome.
    pub outcome: Outcome,
    /// Reason when not enabled.
    pub reason: Option<Reason>,
    /// True when the feature would work after the user explicitly opts in.
    pub opt_in_available: bool,
}

/// Activation is refused because required features are unusable.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ActivationRejected {
    /// Each missing required feature with its reason.
    pub missing: Vec<(Feature, Reason)>,
}

impl fmt::Display for ActivationRejected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "activation rejected; missing required capabilities:")?;
        for (feature, reason) in &self.missing {
            write!(f, " {} ({reason:?})", feature.name())?;
        }
        Ok(())
    }
}

impl std::error::Error for ActivationRejected {}

impl ActivationRejected {
    /// Machine-readable doctor entry for a rejected activation.
    #[must_use]
    pub fn doctor_json(&self) -> serde_json::Value {
        serde_json::json!({
            "activation": "rejected",
            "missing": self.missing.iter().map(|(feature, reason)| serde_json::json!({
                "feature": feature.name(),
                "reason": reason,
                "probe_failed": reason.is_probe_failure(),
                "remediation": reason.remediation(),
            })).collect::<Vec<_>>(),
            "consent_requested": false,
        })
    }
}

/// Evaluation could not run.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlanError {
    /// More than [`MAX_REQUIREMENTS`] requirements.
    TooManyRequirements,
}

/// Result of evaluating a package against a capability report.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CompatibilityPlan {
    /// Per-requirement decisions in request order.
    pub decisions: Vec<FeatureDecision>,
    /// Chosen pointer behavior.
    pub pointer: PointerMode,
    /// Chosen window awareness.
    pub windows: WindowAwareness,
    /// Chosen presentation route.
    pub presentation: Presentation,
    /// Quarantined features (failed probe or adapter), each independent.
    pub quarantined: Vec<Feature>,
    /// Always false: evaluation never triggers observer consent or a permission prompt.
    pub consent_requested: bool,
}

/// Inputs beyond the report that the host or user supplies.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Policy {
    /// The user configured an explicit window-visibility policy.
    pub user_window_policy: bool,
}

/// Evaluates `requirements` against `report`; rejects activation if a required one is unusable.
pub fn plan_activation(
    report: &CapabilityReport,
    requirements: &[Requirement],
    policy: Policy,
    now_ms: u64,
) -> Result<CompatibilityPlan, PlanOrReject> {
    if requirements.len() > MAX_REQUIREMENTS {
        return Err(PlanOrReject::Plan(PlanError::TooManyRequirements));
    }
    let mut missing = Vec::new();
    let mut decisions = Vec::with_capacity(requirements.len());
    for req in requirements {
        let effective = evaluate_feature(report, req.feature, now_ms);
        let decision = match (effective, req.level) {
            (Effective::Usable { .. }, _) => FeatureDecision {
                feature: req.feature,
                outcome: Outcome::Enabled,
                reason: None,
                opt_in_available: false,
            },
            (Effective::Unusable(reason), Level::Required) => {
                missing.push((req.feature, reason));
                FeatureDecision {
                    feature: req.feature,
                    outcome: Outcome::Disabled,
                    reason: Some(reason),
                    opt_in_available: reason == Reason::PermissionRequired,
                }
            }
            (Effective::Unusable(reason), Level::Optional) => FeatureDecision {
                feature: req.feature,
                outcome: if req.fallback == DeclaredFallback::IdleAnimation
                    && is_pointer(req.feature)
                {
                    Outcome::FallbackIdle
                } else {
                    Outcome::Disabled
                },
                reason: Some(reason),
                opt_in_available: reason == Reason::PermissionRequired,
            },
        };
        decisions.push(decision);
    }
    if !missing.is_empty() {
        return Err(PlanOrReject::Rejected(ActivationRejected { missing }));
    }
    let quarantined = Feature::ALL
        .into_iter()
        .filter(|f| {
            matches!(
                evaluate_feature(report, *f, now_ms),
                Effective::Unusable(reason) if reason == Reason::AdapterFault
            )
        })
        .collect();
    let idle_declared = requirements
        .iter()
        .any(|r| is_pointer(r.feature) && r.fallback == DeclaredFallback::IdleAnimation);
    Ok(CompatibilityPlan {
        decisions,
        pointer: select_pointer(report, now_ms, idle_declared),
        windows: select_window_awareness(report, policy, now_ms),
        presentation: select_presentation(report, now_ms),
        quarantined,
        consent_requested: false,
    })
}

impl Feature {
    /// All features in stable order.
    pub const ALL: [Self; 11] = [
        Self::WallpaperSurface,
        Self::ShellFrameGlyphPresenter,
        Self::StaticWallpaper,
        Self::PointerPosition,
        Self::PointerButtons,
        Self::PointerLocal,
        Self::WindowRectangles,
        Self::WindowState,
        Self::LockState,
        Self::BatteryState,
        Self::Tray,
    ];
}

/// Error from [`plan_activation`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PlanOrReject {
    /// Evaluation could not run.
    Plan(PlanError),
    /// A required capability is unusable.
    Rejected(ActivationRejected),
}

const fn is_pointer(feature: Feature) -> bool {
    matches!(
        feature,
        Feature::PointerPosition | Feature::PointerButtons | Feature::PointerLocal
    )
}

/// Pointer fallback: approved passive observation, then host-forwarded local events, then idle
/// animation if declared, else disabled. Never an input-capturing overlay.
#[must_use]
pub fn select_pointer(report: &CapabilityReport, now_ms: u64, idle_declared: bool) -> PointerMode {
    if evaluate_feature(report, Feature::PointerPosition, now_ms).is_usable() {
        PointerMode::Passive
    } else if evaluate_feature(report, Feature::PointerLocal, now_ms).is_usable() {
        PointerMode::LocalForwarded
    } else if idle_declared {
        PointerMode::Idle
    } else {
        PointerMode::Disabled
    }
}

/// Window awareness: quality-marked geometry, else a fullscreen signal, else explicit user policy,
/// else conservative activity. Low or unknown quality geometry is not trusted.
#[must_use]
pub fn select_window_awareness(
    report: &CapabilityReport,
    policy: Policy,
    now_ms: u64,
) -> WindowAwareness {
    if let Effective::Usable { quality } =
        evaluate_feature(report, Feature::WindowRectangles, now_ms)
        && quality >= Quality::Medium
    {
        return WindowAwareness::QualityGeometry;
    }
    if evaluate_feature(report, Feature::WindowState, now_ms).is_usable() {
        WindowAwareness::FullscreenSignal
    } else if policy.user_window_policy {
        WindowAwareness::UserPolicy
    } else {
        WindowAwareness::Conservative
    }
}

/// Presentation: native surface, shell presenter, supported static image, else preview only.
#[must_use]
pub fn select_presentation(report: &CapabilityReport, now_ms: u64) -> Presentation {
    if evaluate_feature(report, Feature::WallpaperSurface, now_ms).is_usable() {
        Presentation::NativeSurface
    } else if evaluate_feature(report, Feature::ShellFrameGlyphPresenter, now_ms).is_usable() {
        Presentation::ShellPresenter
    } else if evaluate_feature(report, Feature::StaticWallpaper, now_ms).is_usable() {
        Presentation::StaticImage
    } else {
        Presentation::PreviewOnly
    }
}

impl CompatibilityPlan {
    /// One-line, user-facing compatibility summary.
    #[must_use]
    pub fn summary(&self) -> String {
        let run = match self.presentation {
            Presentation::NativeSurface => "Runs on this desktop",
            Presentation::ShellPresenter => "Runs through the shell presenter",
            Presentation::StaticImage => "Shows a static wallpaper image",
            Presentation::PreviewOnly => "Preview only",
        };
        let mut parts = vec![run.to_owned()];
        for d in &self.decisions {
            match (d.outcome, d.opt_in_available) {
                (Outcome::Enabled, _) => {}
                (_, true) => parts.push(format!(
                    "{} available after explicit opt-in",
                    d.feature.name()
                )),
                (Outcome::FallbackIdle, false) => {
                    parts.push(format!("{} uses idle animation", d.feature.name()));
                }
                (Outcome::Disabled, false) => parts.push(format!("{} disabled", d.feature.name())),
            }
        }
        format!("{}.", parts.join("; "))
    }

    /// Machine-readable doctor report: observed state, reason, failed probe and safe next step.
    /// Contains only stable codes and generic remediation text.
    #[must_use]
    pub fn doctor_json(&self) -> serde_json::Value {
        let features: Vec<_> = self
            .decisions
            .iter()
            .map(|d| {
                serde_json::json!({
                    "feature": d.feature.name(),
                    "outcome": d.outcome,
                    "reason": d.reason,
                    "probe_failed": d.reason.is_some_and(Reason::is_probe_failure),
                    "remediation": d.reason.map(Reason::remediation),
                })
            })
            .collect();
        serde_json::json!({
            "presentation": self.presentation,
            "pointer": self.pointer,
            "windows": self.windows,
            "quarantined": self.quarantined.iter().map(|f| f.name()).collect::<Vec<_>>(),
            "features": features,
            "consent_requested": self.consent_requested,
            "summary": self.summary(),
        })
    }
}
