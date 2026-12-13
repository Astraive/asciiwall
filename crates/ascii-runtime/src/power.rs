//! Explainable pause-reason arbitration (PWR-001).
//!
//! [`PauseArbiter`] keeps every pause/static reason as an independent, scoped signal instead of
//! one mutable pause flag. Acquiring or releasing a reason never changes another reason, so an
//! out-of-order clear, a duplicated notification, a stale fullscreen signal, or one output
//! returning cannot resume a different reason or a different output.
//!
//! Reason acquisition is separate from presentation choice. [`PauseArbiter::decision`] derives a
//! deterministic [`PauseDecision`] for one output from the global reasons plus that output's
//! reasons, using the priority order
//!
//! 1. safety / invalid host ([`PriorityTier::Safety`]),
//! 2. lock, suspend, and display sleep ([`PriorityTier::Lifecycle`]),
//! 3. user pause ([`PriorityTier::User`]),
//! 4. explicit application rule ([`PriorityTier::ApplicationRule`]),
//! 5. power policy ([`PriorityTier::PowerPolicy`]),
//! 6. visibility optimization ([`PriorityTier::Visibility`]),
//! 7. normal playback.
//!
//! The effective mode is the most restrictive mode requested by any active reason, so a
//! lower-priority reason can never relax (resume) a higher-priority one; the highest-priority
//! active reason is the primary explanation. Power policy may request a static snapshot or
//! throttling instead of a full pause; safety and lifecycle reasons always suspend immediately.
//!
//! This module stores only enum values, opaque monitor identities, and caller sequence numbers.
//! It holds no window titles, process names, paths, or other private window content, and it
//! performs no native calls. Native signal subscriptions belong to the platform host (PWR-002).

use core::fmt;

use ascii_core::MonitorId;

use crate::{AssignmentController, Blocker, Blockers, ReasonCode, TransitionPolicy};

/// One independent cause that can pause, throttle, or suspend presentation.
///
/// Declaration order is the deterministic priority order (highest first).
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum PauseReason {
    /// A host or runtime error made presentation unsafe ("error").
    HostFault,
    /// The presentation host is invalid, lost, or not yet reprobed for this output.
    InvalidHost,
    /// The user session is locked.
    SessionLocked,
    /// The system is suspending, or resumed without a completed reprobe.
    SystemSuspend,
    /// The display is asleep or powered off.
    DisplaySleep,
    /// The user paused manually.
    UserPause,
    /// An explicit user rule matched (for example "pause all outputs when this app runs").
    ApplicationRule,
    /// An operating-system or user power-saving policy is active.
    PowerSaver,
    /// The battery crossed the configured low-battery threshold.
    Battery,
    /// A thermal policy asked for reduced work.
    Thermal,
    /// A fullscreen application covers this output.
    Fullscreen,
    /// Estimated window coverage of this output exceeded the configured threshold.
    Coverage,
}

impl PauseReason {
    /// Every reason in priority order, highest first.
    pub const ALL: [Self; 12] = [
        Self::HostFault,
        Self::InvalidHost,
        Self::SessionLocked,
        Self::SystemSuspend,
        Self::DisplaySleep,
        Self::UserPause,
        Self::ApplicationRule,
        Self::PowerSaver,
        Self::Battery,
        Self::Thermal,
        Self::Fullscreen,
        Self::Coverage,
    ];

    const fn index(self) -> usize {
        match self {
            Self::HostFault => 0,
            Self::InvalidHost => 1,
            Self::SessionLocked => 2,
            Self::SystemSuspend => 3,
            Self::DisplaySleep => 4,
            Self::UserPause => 5,
            Self::ApplicationRule => 6,
            Self::PowerSaver => 7,
            Self::Battery => 8,
            Self::Thermal => 9,
            Self::Fullscreen => 10,
            Self::Coverage => 11,
        }
    }

    /// Priority tier used for arbitration.
    #[must_use]
    pub const fn tier(self) -> PriorityTier {
        match self {
            Self::HostFault | Self::InvalidHost => PriorityTier::Safety,
            Self::SessionLocked | Self::SystemSuspend | Self::DisplaySleep => {
                PriorityTier::Lifecycle
            }
            Self::UserPause => PriorityTier::User,
            Self::ApplicationRule => PriorityTier::ApplicationRule,
            Self::PowerSaver | Self::Battery | Self::Thermal => PriorityTier::PowerPolicy,
            Self::Fullscreen | Self::Coverage => PriorityTier::Visibility,
        }
    }

    /// Category of producer that owns this reason, for diagnostics provenance.
    #[must_use]
    pub const fn origin(self) -> ReasonOrigin {
        match self {
            Self::HostFault | Self::InvalidHost => ReasonOrigin::HostRuntime,
            Self::SessionLocked | Self::SystemSuspend | Self::DisplaySleep => {
                ReasonOrigin::OperatingSystem
            }
            Self::UserPause => ReasonOrigin::User,
            Self::ApplicationRule => ReasonOrigin::UserRule,
            Self::PowerSaver | Self::Battery | Self::Thermal => ReasonOrigin::PowerPolicy,
            Self::Fullscreen | Self::Coverage => ReasonOrigin::VisibilityHeuristic,
        }
    }

    /// Whether the reason may be asserted at global or per-output scope.
    ///
    /// Lock, suspend, and power facts are session-wide. Fullscreen and coverage are per-output
    /// heuristics; the global "pause when an app matches" option is [`Self::ApplicationRule`].
    #[must_use]
    pub const fn allows(self, scope: ReasonScope) -> bool {
        let session_wide = matches!(
            self,
            Self::SessionLocked
                | Self::SystemSuspend
                | Self::PowerSaver
                | Self::Battery
                | Self::Thermal
        );
        let output_only = matches!(self, Self::Fullscreen | Self::Coverage);
        match scope {
            ReasonScope::Global => !output_only,
            ReasonScope::Output(_) => !session_wide,
        }
    }

    /// Stable sanitized reason code shared with assignment snapshots and status views.
    #[must_use]
    pub const fn reason_code(self, responses: PowerResponses) -> ReasonCode {
        match self {
            Self::HostFault | Self::InvalidHost => ReasonCode::HostUnavailable,
            Self::SessionLocked => ReasonCode::SessionLocked,
            Self::SystemSuspend => ReasonCode::SystemSuspend,
            Self::DisplaySleep => ReasonCode::DisplayOff,
            Self::UserPause => ReasonCode::UserPause,
            Self::ApplicationRule => ReasonCode::ApplicationRule,
            Self::PowerSaver | Self::Battery | Self::Thermal => {
                match (self, responses.for_reason(self)) {
                    (_, PolicyResponse::Static | PolicyResponse::Pause) => {
                        ReasonCode::PowerPolicyPause
                    }
                    (Self::Battery, PolicyResponse::Throttle) => ReasonCode::LowBattery,
                    (Self::Thermal, PolicyResponse::Throttle) => ReasonCode::ThermalPolicy,
                    (_, PolicyResponse::Throttle) => ReasonCode::BatterySaver,
                }
            }
            Self::Fullscreen => ReasonCode::FullscreenPolicy,
            Self::Coverage => ReasonCode::CoverageOptimization,
        }
    }

    /// Assignment-controller blocker that reproduces this reason's lifecycle state.
    #[must_use]
    pub const fn blocker(self, responses: PowerResponses) -> Blocker {
        match self.reason_code(responses) {
            ReasonCode::SessionLocked => Blocker::SessionLocked,
            ReasonCode::SystemSuspend => Blocker::SystemSuspend,
            ReasonCode::DisplayOff => Blocker::DisplayOff,
            ReasonCode::UserPause => Blocker::UserPause,
            ReasonCode::ApplicationRule => Blocker::ApplicationRule,
            ReasonCode::PowerPolicyPause => Blocker::PowerPolicyPause,
            ReasonCode::LowBattery => Blocker::LowBattery,
            ReasonCode::ThermalPolicy => Blocker::ThermalPolicy,
            ReasonCode::BatterySaver => Blocker::BatterySaver,
            ReasonCode::FullscreenPolicy => Blocker::FullscreenPolicy,
            ReasonCode::CoverageOptimization => Blocker::CoverageOptimization,
            _ => Blocker::HostUnavailable,
        }
    }

    /// Mode this reason requests when it is the only active reason.
    #[must_use]
    pub const fn requested_mode(self, responses: PowerResponses) -> EffectiveMode {
        match self.tier() {
            PriorityTier::Safety | PriorityTier::Lifecycle => EffectiveMode::Suspended,
            PriorityTier::User | PriorityTier::ApplicationRule | PriorityTier::Visibility => {
                EffectiveMode::Paused
            }
            PriorityTier::PowerPolicy => responses.for_reason(self).mode(),
        }
    }
}

/// Priority tiers, highest first. `Ord` follows priority: `Safety < Lifecycle < ...`.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum PriorityTier {
    /// Safety and invalid-host conditions.
    Safety,
    /// Lock, suspend, and display sleep.
    Lifecycle,
    /// Manual user pause.
    User,
    /// Explicit user application-match rule.
    ApplicationRule,
    /// Battery, power-saver, and thermal policy.
    PowerPolicy,
    /// Fullscreen and coverage visibility optimization.
    Visibility,
}

/// Producer category of a reason, exposed as provenance without any producer-specific data.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ReasonOrigin {
    /// Host/runtime health checks.
    HostRuntime,
    /// Operating-system session, power, or display notifications.
    OperatingSystem,
    /// A direct user command.
    User,
    /// A user-configured explicit rule.
    UserRule,
    /// Power or thermal policy.
    PowerPolicy,
    /// A best-effort visibility heuristic.
    VisibilityHeuristic,
}

/// Where a reason applies.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ReasonScope {
    /// Every output.
    Global,
    /// One output only.
    Output(MonitorId),
}

/// Presentation chosen by power policy instead of a full stop.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum PolicyResponse {
    /// Keep playing with reduced frame rate or density.
    Throttle,
    /// Show a retained static snapshot and idle the decoder/render loop.
    Static,
    /// Freeze presentation.
    Pause,
}

impl PolicyResponse {
    const fn mode(self) -> EffectiveMode {
        match self {
            Self::Throttle => EffectiveMode::Throttled,
            Self::Static => EffectiveMode::Static,
            Self::Pause => EffectiveMode::Paused,
        }
    }
}

/// Requested per-reason power-policy settings. There are no implicit defaults.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct PowerResponses {
    /// Response while an OS or user power-saving policy is active.
    pub power_saver: PolicyResponse,
    /// Response below the low-battery threshold.
    pub battery: PolicyResponse,
    /// Response while thermal policy requests reduced work.
    pub thermal: PolicyResponse,
}

impl PowerResponses {
    /// Creates explicit power-policy responses.
    #[must_use]
    pub const fn new(
        power_saver: PolicyResponse,
        battery: PolicyResponse,
        thermal: PolicyResponse,
    ) -> Self {
        Self {
            power_saver,
            battery,
            thermal,
        }
    }

    const fn for_reason(self, reason: PauseReason) -> PolicyResponse {
        match reason {
            PauseReason::Battery => self.battery,
            PauseReason::Thermal => self.thermal,
            _ => self.power_saver,
        }
    }
}

/// Effective presentation mode, ordered from least to most restrictive.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum EffectiveMode {
    /// Normal playback.
    Playing,
    /// Playback with reduced render work.
    Throttled,
    /// Retained static snapshot; no continuous decode or render loop.
    Static,
    /// Simulation and presentation frozen.
    Paused,
    /// Visual work stopped; resource and surface release follow host policy.
    Suspended,
}

/// Whether window/input observers may keep running.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ObserverDirective {
    /// Observers may continue under their own permissions.
    Allowed,
    /// Stop observer feeds and clear retained window/input snapshots immediately.
    StopAndClear,
}

/// Fixed-size set of active [`PauseReason`] values.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct ReasonSet(u16);

impl ReasonSet {
    /// The empty set.
    pub const EMPTY: Self = Self(0);

    const fn bit(reason: PauseReason) -> u16 {
        1 << reason.index()
    }

    /// Returns true when `reason` is present.
    #[must_use]
    pub const fn contains(self, reason: PauseReason) -> bool {
        self.0 & Self::bit(reason) != 0
    }

    /// Returns true when no reason is present.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Number of present reasons.
    #[must_use]
    pub const fn len(self) -> usize {
        self.0.count_ones() as usize
    }

    const fn with(self, reason: PauseReason) -> Self {
        Self(self.0 | Self::bit(reason))
    }

    const fn without(self, reason: PauseReason) -> Self {
        Self(self.0 & !Self::bit(reason))
    }

    const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Present reasons in priority order, highest first.
    pub fn iter(self) -> impl Iterator<Item = PauseReason> {
        PauseReason::ALL
            .into_iter()
            .filter(move |reason| self.contains(*reason))
    }
}

/// Provenance of one contributing reason.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReasonDetail {
    /// The reason.
    pub reason: PauseReason,
    /// Its priority tier.
    pub tier: PriorityTier,
    /// Producer category.
    pub origin: ReasonOrigin,
    /// Global or output scope at which it is asserted. Global wins when both are present.
    pub scope: ReasonScope,
    /// Sanitized code for status views.
    pub code: ReasonCode,
    /// Mode this reason requests by itself.
    pub requested_mode: EffectiveMode,
}

/// Deterministic, explainable outcome of arbitration for one output.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PauseDecision {
    /// Output the decision applies to; `None` means global reasons only.
    pub output: Option<MonitorId>,
    /// Effective mode: the most restrictive mode requested by any active reason.
    pub mode: EffectiveMode,
    /// Highest-priority active reason; the primary explanation for tray and diagnostics.
    pub reason: Option<ReasonDetail>,
    /// Highest-priority reason that requests [`Self::mode`]; differs from `reason` only when a
    /// lower-priority reason requests a more restrictive mode (for example a fullscreen pause
    /// while power policy requests throttling).
    pub mode_reason: Option<ReasonDetail>,
    /// Every contributing active reason, global and output-scoped.
    pub active: ReasonSet,
    /// Power-policy setting requested by the active power reasons (the most restrictive one);
    /// compare with [`Self::mode`] to show requested versus effective behavior.
    pub requested_power: Option<PolicyResponse>,
    /// Safety and lifecycle reasons bypass cosmetic transitions.
    pub transition: TransitionPolicy,
    /// Safety and lifecycle reasons stop and clear observers.
    pub observers: ObserverDirective,
}

impl PauseDecision {
    /// Returns true when normal playback is allowed.
    #[must_use]
    pub const fn is_playing(&self) -> bool {
        matches!(self.mode, EffectiveMode::Playing)
    }
}

/// Result of one signal update.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum SignalOutcome {
    /// The reason was acquired or released; decisions in `scope` may have changed.
    Applied {
        /// Scope whose decisions must be recomputed; `Global` affects every output.
        scope: ReasonScope,
    },
    /// A newer sequence repeated the current state; nothing changed.
    Unchanged,
    /// The sequence was not newer than the last accepted one (stale or duplicate); ignored.
    Stale,
}

/// A signal could not be accepted.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ArbiterError {
    /// The reason is not valid at the requested scope (invalid state).
    ScopeNotAllowed {
        /// Rejected reason.
        reason: PauseReason,
    },
    /// No more distinct outputs can be tracked (unavailable); existing outputs are unaffected.
    OutputCapacity,
}

impl fmt::Display for ArbiterError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ScopeNotAllowed { reason } => {
                write!(formatter, "{reason:?} is not valid at the requested scope")
            }
            Self::OutputCapacity => formatter.write_str("pause arbiter output capacity reached"),
        }
    }
}

impl std::error::Error for ArbiterError {}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct SignalTable {
    active: ReasonSet,
    last_sequence: [Option<u64>; PauseReason::ALL.len()],
}

impl SignalTable {
    fn update(&mut self, reason: PauseReason, present: bool, sequence: u64) -> Option<bool> {
        let slot = &mut self.last_sequence[reason.index()];
        if slot.is_some_and(|last| sequence <= last) {
            return None;
        }
        *slot = Some(sequence);
        let next = if present {
            self.active.with(reason)
        } else {
            self.active.without(reason)
        };
        let changed = next != self.active;
        self.active = next;
        Some(changed)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct OutputSignals {
    output: MonitorId,
    table: SignalTable,
}

/// Bounded, scoped set of pause reasons with deterministic arbitration.
///
/// Each `(reason, scope)` key has exactly one producer, which supplies strictly increasing
/// sequence numbers. Updates whose sequence is not newer than the last accepted update for the
/// same key are ignored, so delayed or duplicated notifications cannot resurrect or clear a
/// reason. Keys are independent: no update touches another reason or another scope.
#[derive(Clone, Debug)]
pub struct PauseArbiter {
    responses: PowerResponses,
    global: SignalTable,
    outputs: Vec<OutputSignals>,
    max_outputs: usize,
}

impl PauseArbiter {
    /// Creates an arbiter tracking at most `max_outputs` distinct outputs.
    #[must_use]
    pub fn new(responses: PowerResponses, max_outputs: usize) -> Self {
        Self {
            responses,
            global: SignalTable::default(),
            outputs: Vec::new(),
            max_outputs,
        }
    }

    /// Requested power-policy settings.
    #[must_use]
    pub const fn responses(&self) -> PowerResponses {
        self.responses
    }

    /// Replaces requested power-policy settings; active reasons are unchanged.
    pub fn set_responses(&mut self, responses: PowerResponses) {
        self.responses = responses;
    }

    /// Acquires (`present = true`) or releases one reason at one scope.
    pub fn update(
        &mut self,
        reason: PauseReason,
        scope: ReasonScope,
        present: bool,
        sequence: u64,
    ) -> Result<SignalOutcome, ArbiterError> {
        if !reason.allows(scope) {
            return Err(ArbiterError::ScopeNotAllowed { reason });
        }
        let table = match scope {
            ReasonScope::Global => &mut self.global,
            ReasonScope::Output(output) => {
                let index = match self.outputs.iter().position(|entry| entry.output == output) {
                    Some(index) => index,
                    None => {
                        if self.outputs.len() >= self.max_outputs {
                            return Err(ArbiterError::OutputCapacity);
                        }
                        self.outputs.push(OutputSignals {
                            output,
                            table: SignalTable::default(),
                        });
                        self.outputs.len() - 1
                    }
                };
                &mut self.outputs[index].table
            }
        };
        Ok(match table.update(reason, present, sequence) {
            None => SignalOutcome::Stale,
            Some(false) => SignalOutcome::Unchanged,
            Some(true) => SignalOutcome::Applied { scope },
        })
    }

    /// Acquires one reason. See [`Self::update`].
    pub fn acquire(
        &mut self,
        reason: PauseReason,
        scope: ReasonScope,
        sequence: u64,
    ) -> Result<SignalOutcome, ArbiterError> {
        self.update(reason, scope, true, sequence)
    }

    /// Releases one reason without affecting any other reason. See [`Self::update`].
    pub fn release(
        &mut self,
        reason: PauseReason,
        scope: ReasonScope,
        sequence: u64,
    ) -> Result<SignalOutcome, ArbiterError> {
        self.update(reason, scope, false, sequence)
    }

    /// Forgets a removed output and its output-scoped reasons. Global reasons and other outputs
    /// are untouched. Returns whether the output was tracked.
    pub fn forget_output(&mut self, output: MonitorId) -> bool {
        let before = self.outputs.len();
        self.outputs.retain(|entry| entry.output != output);
        before != self.outputs.len()
    }

    /// Outputs currently tracked with their own reason table.
    pub fn outputs(&self) -> impl Iterator<Item = MonitorId> + '_ {
        self.outputs.iter().map(|entry| entry.output)
    }

    fn output_reasons(&self, output: MonitorId) -> ReasonSet {
        self.outputs
            .iter()
            .find(|entry| entry.output == output)
            .map_or(ReasonSet::EMPTY, |entry| entry.table.active)
    }

    /// Active reasons for one output (global plus output-scoped), or global only for `None`.
    #[must_use]
    pub fn active_reasons(&self, output: Option<MonitorId>) -> ReasonSet {
        match output {
            None => self.global.active,
            Some(output) => self.global.active.union(self.output_reasons(output)),
        }
    }

    fn detail(&self, reason: PauseReason, output: Option<MonitorId>) -> ReasonDetail {
        let scope = match output {
            Some(output) if !self.global.active.contains(reason) => ReasonScope::Output(output),
            _ => ReasonScope::Global,
        };
        ReasonDetail {
            reason,
            tier: reason.tier(),
            origin: reason.origin(),
            scope,
            code: reason.reason_code(self.responses),
            requested_mode: reason.requested_mode(self.responses),
        }
    }

    /// Derives the effective presentation decision for one output (or global-only for `None`).
    #[must_use]
    pub fn decision(&self, output: Option<MonitorId>) -> PauseDecision {
        let active = self.active_reasons(output);
        let primary = active.iter().next();
        let mode = active
            .iter()
            .map(|reason| reason.requested_mode(self.responses))
            .max()
            .unwrap_or(EffectiveMode::Playing);
        let mode_source = active
            .iter()
            .find(|reason| reason.requested_mode(self.responses) == mode);
        let requested_power = active
            .iter()
            .filter(|reason| reason.tier() == PriorityTier::PowerPolicy)
            .map(|reason| self.responses.for_reason(reason))
            .max_by_key(|response| response.mode());
        let hard = primary.is_some_and(|reason| reason.tier() <= PriorityTier::Lifecycle);
        PauseDecision {
            output,
            mode,
            reason: primary.map(|reason| self.detail(reason, output)),
            mode_reason: mode_source.map(|reason| self.detail(reason, output)),
            active,
            requested_power,
            transition: if hard {
                TransitionPolicy::Bypass
            } else {
                TransitionPolicy::AllowConfigured
            },
            observers: if hard {
                ObserverDirective::StopAndClear
            } else {
                ObserverDirective::Allowed
            },
        }
    }

    /// Status for the tray/diagnostics: the global decision followed by one per tracked output.
    pub fn statuses(&self) -> impl Iterator<Item = PauseDecision> + '_ {
        core::iter::once(self.decision(None)).chain(
            self.outputs
                .iter()
                .map(|entry| self.decision(Some(entry.output))),
        )
    }

    /// Projects the active reasons onto assignment-controller blockers.
    #[must_use]
    pub fn controller_blockers(&self, output: Option<MonitorId>) -> Blockers {
        let mut blockers = Blockers::default();
        for reason in self.active_reasons(output).iter() {
            blockers.insert(reason.blocker(self.responses));
        }
        blockers
    }

    /// Synchronizes one output's assignment controller with the arbitrated reasons.
    ///
    /// New blockers are inserted before stale ones are removed, so the controller never passes
    /// through a less restrictive state. Blockers the arbiter does not own
    /// ([`Blocker::ExportContention`]) are left unchanged.
    pub fn sync_controller<A>(
        &self,
        output: Option<MonitorId>,
        controller: &mut AssignmentController<A>,
    ) {
        let target = self.controller_blockers(output);
        let current = controller.snapshot().blockers;
        for blocker in OWNED_BLOCKERS {
            if target.contains(blocker) && !current.contains(blocker) {
                controller.set_blocker(blocker, true);
            }
        }
        for blocker in OWNED_BLOCKERS {
            if !target.contains(blocker) && current.contains(blocker) {
                controller.set_blocker(blocker, false);
            }
        }
    }
}

const OWNED_BLOCKERS: [Blocker; 12] = [
    Blocker::HostUnavailable,
    Blocker::SessionLocked,
    Blocker::SystemSuspend,
    Blocker::DisplayOff,
    Blocker::UserPause,
    Blocker::ApplicationRule,
    Blocker::PowerPolicyPause,
    Blocker::FullscreenPolicy,
    Blocker::CoverageOptimization,
    Blocker::ThermalPolicy,
    Blocker::LowBattery,
    Blocker::BatterySaver,
];
