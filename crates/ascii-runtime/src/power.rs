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

use crate::{
    AssignmentController, Blocker, Blockers, PlaybackPositionPolicy, ReasonCode, TransitionPolicy,
};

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

// ---------------------------------------------------------------------------------------------
// Battery, thermal, and static-idle policy (PWR-003).
// ---------------------------------------------------------------------------------------------
//
// [`PowerPolicy`] turns optional, unprivileged battery and thermal readings into the global
// `Battery` and `Thermal` reasons of a [`PauseArbiter`]. Readings pass through a hysteresis latch
// so noise around the low-battery threshold cannot flap the mode, and a missing, unsupported,
// invalid, or stale sensor is an explicit unknown signal that never asserts a power reason (it is
// never read as zero percent or as critical heat). Because the policy only acquires or releases
// its own arbiter keys, it cannot relax a user, rule, lifecycle, or safety reason.
//
// [`effective_budget`] derives effective FPS and grid density from a requested budget without
// mutating it, and [`work_plan`] / [`aggregate_decoder`] describe the decode, conversion, and
// render work an output may schedule: static images and policy-paused animation schedule no
// recurring timers, and several outputs sharing one source share one decoder demand.

/// `power.on-battery`: what the battery policy asks for while the low-battery state is active.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum OnBattery {
    /// Keep normal playback; the battery reason is never asserted.
    Continue,
    /// Reduce FPS and grid density (the default profile).
    Reduce,
    /// Show a retained static snapshot and idle the decoder and render loop.
    Static,
    /// Freeze presentation.
    Pause,
}

impl OnBattery {
    /// Parses the stored `power.on-battery` choice.
    #[must_use]
    pub fn from_setting(value: &str) -> Option<Self> {
        match value {
            "continue" => Some(Self::Continue),
            "reduce" => Some(Self::Reduce),
            "static" => Some(Self::Static),
            "pause" => Some(Self::Pause),
            _ => None,
        }
    }

    /// Arbiter response for this choice; `None` means the reason is never asserted.
    #[must_use]
    pub const fn response(self) -> Option<PolicyResponse> {
        match self {
            Self::Continue => None,
            Self::Reduce => Some(PolicyResponse::Throttle),
            Self::Static => Some(PolicyResponse::Static),
            Self::Pause => Some(PolicyResponse::Pause),
        }
    }
}

/// Coarse, unprivileged thermal pressure level, lowest first.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum ThermalLevel {
    /// No thermal pressure.
    Nominal,
    /// Slightly elevated.
    Fair,
    /// The platform asks applications to reduce work.
    Serious,
    /// The platform is throttling hard.
    Critical,
}

/// Low-battery settings (`power.*` keys) plus the throttle density used by power policy.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct BatteryPolicyConfig {
    /// `power.on-battery`.
    pub on_battery: OnBattery,
    /// `power.battery-fps` (1 to 30): FPS cap while power policy throttles.
    pub battery_fps: u16,
    /// `power.low-battery-percent` (5 to 50): enter the low state at or below this percentage.
    pub low_battery_percent: u8,
    /// `power.low-battery-hysteresis` (1 to 15): leave the low state only at or above
    /// `low_battery_percent + low_battery_hysteresis`.
    pub low_battery_hysteresis: u8,
    /// Per-axis grid density kept while throttled, in percent (25 to 100).
    pub throttle_density_percent: u8,
    /// A reading older than this is stale and becomes unknown (nonzero).
    pub stale_after_ns: u64,
}

impl BatteryPolicyConfig {
    /// Documented defaults: reduce to 10 FPS and 75% density per axis below 20%, clear at 25%,
    /// readings stale after two minutes.
    pub const DEFAULT: Self = Self {
        on_battery: OnBattery::Reduce,
        battery_fps: 10,
        low_battery_percent: 20,
        low_battery_hysteresis: 5,
        throttle_density_percent: 75,
        stale_after_ns: 120_000_000_000,
    };

    /// Percentage at or above which the low state clears.
    #[must_use]
    pub const fn recovery_percent(&self) -> u8 {
        self.low_battery_percent + self.low_battery_hysteresis
    }

    fn validate(&self) -> Result<(), PowerPolicyError> {
        let checks: [(bool, &'static str); 5] = [
            ((1..=30).contains(&self.battery_fps), "power.battery-fps"),
            (
                (5..=50).contains(&self.low_battery_percent),
                "power.low-battery-percent",
            ),
            (
                (1..=15).contains(&self.low_battery_hysteresis),
                "power.low-battery-hysteresis",
            ),
            (
                (25..=100).contains(&self.throttle_density_percent),
                "throttle-density-percent",
            ),
            (self.stale_after_ns > 0, "battery-stale-after"),
        ];
        match checks.iter().find(|(valid, _)| !valid) {
            Some((_, key)) => Err(PowerPolicyError::OutOfRange { key }),
            None => Ok(()),
        }
    }
}

impl Default for BatteryPolicyConfig {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Optional thermal policy. Thermal support is never required for playback.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ThermalPolicyConfig {
    /// Response while thermal pressure is elevated; `None` disables the thermal reason.
    pub response: Option<PolicyResponse>,
    /// Enter the elevated state at or above this level.
    pub enter_at: ThermalLevel,
    /// Leave the elevated state only at or below this level (must be below `enter_at`).
    pub clear_at: ThermalLevel,
    /// A reading older than this is stale and becomes unknown (nonzero).
    pub stale_after_ns: u64,
}

impl ThermalPolicyConfig {
    /// Throttle at `Serious` or worse; clear only once back to `Nominal`.
    pub const DEFAULT: Self = Self {
        response: Some(PolicyResponse::Throttle),
        enter_at: ThermalLevel::Serious,
        clear_at: ThermalLevel::Nominal,
        stale_after_ns: 120_000_000_000,
    };

    fn validate(&self) -> Result<(), PowerPolicyError> {
        if self.clear_at >= self.enter_at {
            return Err(PowerPolicyError::OutOfRange {
                key: "thermal-clear-level",
            });
        }
        if self.stale_after_ns == 0 {
            return Err(PowerPolicyError::OutOfRange {
                key: "thermal-stale-after",
            });
        }
        Ok(())
    }
}

impl Default for ThermalPolicyConfig {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// A power-policy setting is outside its documented range (invalid state).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum PowerPolicyError {
    /// The named setting is out of range or inconsistent.
    OutOfRange {
        /// Setting key (or internal parameter name).
        key: &'static str,
    },
}

impl fmt::Display for PowerPolicyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OutOfRange { key } => write!(formatter, "{key} is out of range"),
        }
    }
}

impl std::error::Error for PowerPolicyError {}

/// One unprivileged battery reading from the host.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BatteryReading {
    /// The host reports no battery (typical desktop).
    Absent,
    /// Battery state could not be read (unsupported, denied, or failed query).
    Unavailable,
    /// Running on external power; the low-battery policy does not apply.
    ExternalPower,
    /// Discharging at `percent`; NaN, infinite, or values outside 0 to 100 are invalid noise.
    Discharging {
        /// Remaining charge in percent.
        percent: f32,
    },
}

/// One unprivileged thermal reading from the host.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ThermalReading {
    /// No thermal signal is available on this host.
    Unavailable,
    /// Current thermal pressure.
    Level(ThermalLevel),
}

/// Why an effective power signal is unknown.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum UnknownCause {
    /// No reading has been observed yet.
    NotObserved,
    /// The host reports no sensor (for example no battery).
    Absent,
    /// The sensor could not be read.
    Unavailable,
    /// Only invalid (NaN, infinite, or out-of-range) values were observed.
    Invalid,
    /// The last valid reading is older than the configured staleness bound.
    Stale,
}

/// Effective battery signal; unknown is neutral and never low.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BatterySignal {
    /// No trustworthy reading; the battery reason is not asserted.
    Unknown(UnknownCause),
    /// External power; the battery reason is not asserted.
    ExternalPower,
    /// Discharging above the low state (or inside the hysteresis band without having entered).
    Discharging {
        /// Last valid percentage.
        percent: f32,
    },
    /// Discharging in the low-battery state.
    Low {
        /// Last valid percentage.
        percent: f32,
    },
}

/// Effective thermal signal; unknown is neutral and never elevated.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ThermalSignal {
    /// No trustworthy reading; the thermal reason is not asserted.
    Unknown(UnknownCause),
    /// Below the elevated state.
    Normal(ThermalLevel),
    /// In the elevated state.
    Elevated(ThermalLevel),
}

/// Whether a sample was used.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum SampleOutcome {
    /// The sample updated the effective signal.
    Accepted,
    /// The value was invalid; the last valid reading is kept until it goes stale.
    Invalid,
    /// The sample was not newer than the last accepted one and was ignored.
    OutOfOrder,
}

/// Diagnostics snapshot of the chosen power state.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PowerPolicyStatus {
    /// Effective battery signal.
    pub battery: BatterySignal,
    /// Effective thermal signal.
    pub thermal: ThermalSignal,
    /// Whether the global `Battery` reason should be asserted.
    pub battery_reason: bool,
    /// Whether the global `Thermal` reason should be asserted.
    pub thermal_reason: bool,
    /// Selected low-battery threshold in percent.
    pub low_battery_percent: u8,
    /// Selected recovery percentage (threshold plus hysteresis).
    pub recovery_percent: u8,
    /// Number of low-battery state entries plus exits so far.
    pub battery_transitions: u64,
    /// Number of elevated-thermal state entries plus exits so far.
    pub thermal_transitions: u64,
    /// Number of invalid samples ignored so far.
    pub invalid_samples: u64,
}

/// Arbiter outcomes of one [`PowerPolicy::sync_arbiter`] call.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PowerSync {
    /// Outcome for the global `Battery` key.
    pub battery: SignalOutcome,
    /// Outcome for the global `Thermal` key.
    pub thermal: SignalOutcome,
    /// Status the outcomes were derived from.
    pub status: PowerPolicyStatus,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum BatteryFact {
    Absent,
    Unavailable,
    ExternalPower,
    Discharging(f32),
}

#[derive(Clone, Copy, Debug)]
struct Sensor<T> {
    last_valid: Option<(T, u64)>,
    last_seen_ns: Option<u64>,
    invalid_seen: bool,
}

impl<T: Copy> Sensor<T> {
    fn newer(&self, observed_ns: u64) -> bool {
        self.last_seen_ns.is_none_or(|last| observed_ns > last)
    }

    fn fresh(&self, now_ns: u64, stale_after_ns: u64) -> Result<T, UnknownCause> {
        match self.last_valid {
            Some((value, at)) if now_ns.saturating_sub(at) <= stale_after_ns => Ok(value),
            Some(_) => Err(UnknownCause::Stale),
            None if self.invalid_seen => Err(UnknownCause::Invalid),
            None => Err(UnknownCause::NotObserved),
        }
    }
}

/// Hysteresis-latched battery and thermal policy feeding a [`PauseArbiter`].
///
/// The policy is the single producer of the global `Battery` and `Thermal` arbiter keys and owns
/// their sequence numbers. Readings are timestamped in the caller's monotonic clock; samples that
/// are not newer than the previous sample for the same sensor are ignored.
#[derive(Clone, Debug)]
pub struct PowerPolicy {
    battery_config: BatteryPolicyConfig,
    thermal_config: ThermalPolicyConfig,
    battery: Sensor<BatteryFact>,
    thermal: Sensor<ThermalLevel>,
    low: bool,
    elevated: bool,
    battery_transitions: u64,
    thermal_transitions: u64,
    invalid_samples: u64,
    sequence: u64,
}

impl PowerPolicy {
    /// Creates a policy after validating both configurations.
    pub fn new(
        battery: BatteryPolicyConfig,
        thermal: ThermalPolicyConfig,
    ) -> Result<Self, PowerPolicyError> {
        battery.validate()?;
        thermal.validate()?;
        Ok(Self {
            battery_config: battery,
            thermal_config: thermal,
            battery: Sensor {
                last_valid: None,
                last_seen_ns: None,
                invalid_seen: false,
            },
            thermal: Sensor {
                last_valid: None,
                last_seen_ns: None,
                invalid_seen: false,
            },
            low: false,
            elevated: false,
            battery_transitions: 0,
            thermal_transitions: 0,
            invalid_samples: 0,
            sequence: 0,
        })
    }

    /// Battery configuration in use.
    #[must_use]
    pub const fn battery_config(&self) -> BatteryPolicyConfig {
        self.battery_config
    }

    /// Thermal configuration in use.
    #[must_use]
    pub const fn thermal_config(&self) -> ThermalPolicyConfig {
        self.thermal_config
    }

    /// Arbiter responses for this policy, keeping the caller's power-saver response.
    ///
    /// When a reason is disabled its response is irrelevant (the reason is never asserted) and
    /// reported as `Throttle`.
    #[must_use]
    pub const fn responses(&self, power_saver: PolicyResponse) -> PowerResponses {
        let battery = match self.battery_config.on_battery.response() {
            Some(response) => response,
            None => PolicyResponse::Throttle,
        };
        let thermal = match self.thermal_config.response {
            Some(response) => response,
            None => PolicyResponse::Throttle,
        };
        PowerResponses::new(power_saver, battery, thermal)
    }

    /// Records one battery reading observed at `observed_ns`.
    pub fn observe_battery(&mut self, reading: BatteryReading, observed_ns: u64) -> SampleOutcome {
        if !self.battery.newer(observed_ns) {
            return SampleOutcome::OutOfOrder;
        }
        self.battery.last_seen_ns = Some(observed_ns);
        let fact = match reading {
            BatteryReading::Absent => BatteryFact::Absent,
            BatteryReading::Unavailable => BatteryFact::Unavailable,
            BatteryReading::ExternalPower => BatteryFact::ExternalPower,
            BatteryReading::Discharging { percent }
                if percent.is_finite() && (0.0..=100.0).contains(&percent) =>
            {
                BatteryFact::Discharging(percent)
            }
            BatteryReading::Discharging { .. } => {
                self.battery.invalid_seen = true;
                self.invalid_samples += 1;
                self.refresh(observed_ns);
                return SampleOutcome::Invalid;
            }
        };
        self.battery.last_valid = Some((fact, observed_ns));
        self.refresh(observed_ns);
        SampleOutcome::Accepted
    }

    /// Records one thermal reading observed at `observed_ns`.
    pub fn observe_thermal(&mut self, reading: ThermalReading, observed_ns: u64) -> SampleOutcome {
        if !self.thermal.newer(observed_ns) {
            return SampleOutcome::OutOfOrder;
        }
        self.thermal.last_seen_ns = Some(observed_ns);
        match reading {
            ThermalReading::Unavailable => {
                self.thermal.last_valid = None;
                self.thermal.invalid_seen = false;
            }
            ThermalReading::Level(level) => self.thermal.last_valid = Some((level, observed_ns)),
        }
        self.refresh(observed_ns);
        SampleOutcome::Accepted
    }

    fn battery_signal(&self, now_ns: u64) -> BatterySignal {
        match self
            .battery
            .fresh(now_ns, self.battery_config.stale_after_ns)
        {
            Err(cause) => BatterySignal::Unknown(cause),
            Ok(BatteryFact::Absent) => BatterySignal::Unknown(UnknownCause::Absent),
            Ok(BatteryFact::Unavailable) => BatterySignal::Unknown(UnknownCause::Unavailable),
            Ok(BatteryFact::ExternalPower) => BatterySignal::ExternalPower,
            Ok(BatteryFact::Discharging(percent)) if self.low => BatterySignal::Low { percent },
            Ok(BatteryFact::Discharging(percent)) => BatterySignal::Discharging { percent },
        }
    }

    fn thermal_signal(&self, now_ns: u64) -> ThermalSignal {
        if self.thermal.last_valid.is_none() && self.thermal.last_seen_ns.is_some() {
            return ThermalSignal::Unknown(UnknownCause::Unavailable);
        }
        match self
            .thermal
            .fresh(now_ns, self.thermal_config.stale_after_ns)
        {
            Err(cause) => ThermalSignal::Unknown(cause),
            Ok(level) if self.elevated => ThermalSignal::Elevated(level),
            Ok(level) => ThermalSignal::Normal(level),
        }
    }

    /// Re-applies staleness and the hysteresis latches at `now_ns`.
    fn refresh(&mut self, now_ns: u64) {
        let fact = self
            .battery
            .fresh(now_ns, self.battery_config.stale_after_ns)
            .ok();
        let low = match fact {
            Some(BatteryFact::Discharging(percent)) => {
                if self.low {
                    percent < f32::from(self.battery_config.recovery_percent())
                } else {
                    percent <= f32::from(self.battery_config.low_battery_percent)
                }
            }
            // Unknown, absent, stale, and external power are neutral.
            _ => false,
        };
        if low != self.low {
            self.low = low;
            self.battery_transitions += 1;
        }
        let level = self
            .thermal
            .fresh(now_ns, self.thermal_config.stale_after_ns)
            .ok();
        let elevated = match level {
            Some(level) if self.elevated => level > self.thermal_config.clear_at,
            Some(level) => level >= self.thermal_config.enter_at,
            None => false,
        };
        if elevated != self.elevated {
            self.elevated = elevated;
            self.thermal_transitions += 1;
        }
    }

    /// Applies staleness at `now_ns` and returns the chosen state for diagnostics.
    pub fn evaluate(&mut self, now_ns: u64) -> PowerPolicyStatus {
        self.refresh(now_ns);
        PowerPolicyStatus {
            battery: self.battery_signal(now_ns),
            thermal: self.thermal_signal(now_ns),
            battery_reason: self.low && self.battery_config.on_battery.response().is_some(),
            thermal_reason: self.elevated && self.thermal_config.response.is_some(),
            low_battery_percent: self.battery_config.low_battery_percent,
            recovery_percent: self.battery_config.recovery_percent(),
            battery_transitions: self.battery_transitions,
            thermal_transitions: self.thermal_transitions,
            invalid_samples: self.invalid_samples,
        }
    }

    /// Evaluates at `now_ns` and writes the global `Battery` and `Thermal` reasons and their
    /// responses into `arbiter`. The power-saver response and every other reason are untouched.
    pub fn sync_arbiter(
        &mut self,
        arbiter: &mut PauseArbiter,
        now_ns: u64,
    ) -> Result<PowerSync, ArbiterError> {
        let status = self.evaluate(now_ns);
        arbiter.set_responses(self.responses(arbiter.responses().power_saver));
        self.sequence += 1;
        let battery = arbiter.update(
            PauseReason::Battery,
            ReasonScope::Global,
            status.battery_reason,
            self.sequence,
        )?;
        self.sequence += 1;
        let thermal = arbiter.update(
            PauseReason::Thermal,
            ReasonScope::Global,
            status.thermal_reason,
            self.sequence,
        )?;
        Ok(PowerSync {
            battery,
            thermal,
            status,
        })
    }
}

/// Requested or effective render budget for one output.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct RenderBudget {
    /// Frames per second; zero means no continuous rendering.
    pub fps: u16,
    /// Grid columns.
    pub columns: u16,
    /// Grid rows; zero keeps "derive from aspect".
    pub rows: u16,
}

impl RenderBudget {
    /// Component-wise minimum, used to aggregate independent caps.
    #[must_use]
    pub fn min(self, other: Self) -> Self {
        Self {
            fps: self.fps.min(other.fps),
            columns: self.columns.min(other.columns),
            rows: match (self.rows, other.rows) {
                (0, rows) | (rows, 0) => rows,
                (a, b) => a.min(b),
            },
        }
    }
}

/// Requested versus effective budget. The requested budget is never mutated.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EffectiveBudget {
    /// What settings and packages asked for.
    pub requested: RenderBudget,
    /// What the runtime will schedule.
    pub effective: RenderBudget,
    /// Reason that limited the budget, if any.
    pub limited_by: Option<ReasonCode>,
}

fn scale_axis(value: u16, percent: u8) -> u16 {
    if value == 0 {
        return 0;
    }
    let scaled = u32::from(value) * u32::from(percent) / 100;
    u16::try_from(scaled.max(1)).unwrap_or(value)
}

/// Derives the effective budget for `decision` from `requested` (an effective override; user
/// defaults are not rewritten). Throttling caps FPS at `power.battery-fps` and scales grid
/// density; static, paused, and suspended modes schedule no frames.
#[must_use]
pub fn effective_budget(
    config: &BatteryPolicyConfig,
    requested: RenderBudget,
    decision: &PauseDecision,
) -> EffectiveBudget {
    let limited_by = decision.mode_reason.map(|detail| detail.code);
    match decision.mode {
        EffectiveMode::Playing => EffectiveBudget {
            requested,
            effective: requested,
            limited_by: None,
        },
        EffectiveMode::Throttled => {
            let cap = RenderBudget {
                fps: config.battery_fps,
                columns: scale_axis(requested.columns, config.throttle_density_percent),
                rows: scale_axis(requested.rows, config.throttle_density_percent),
            };
            let effective = requested.min(cap);
            EffectiveBudget {
                requested,
                effective,
                limited_by: if effective == requested {
                    None
                } else {
                    limited_by
                },
            }
        }
        EffectiveMode::Static | EffectiveMode::Paused | EffectiveMode::Suspended => {
            EffectiveBudget {
                requested,
                effective: RenderBudget {
                    fps: 0,
                    ..requested
                },
                limited_by,
            }
        }
    }
}

/// Whether a source changes over time.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum SourceMotion {
    /// A still image: converted once per settings/grid change.
    StaticImage,
    /// Animated image or video.
    Animated,
}

/// Decoder work, ordered from least to most demanding.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum DecoderDirective {
    /// Close the decoder and free its buffers.
    Release,
    /// Keep the decoder open but issue no decode requests.
    Idle,
    /// Decode a single frame (static image not yet decoded), then release.
    DecodeOnce,
    /// Decode continuously at this frame rate.
    Run {
        /// Decode frame rate.
        fps: u16,
    },
}

/// Conversion or render scheduling.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum LoopDirective {
    /// Stop: no work and no timer.
    Stopped,
    /// Work only when content, settings, or the surface is invalidated; no timer.
    OnInvalidation,
    /// Recurring timer at this rate.
    Continuous {
        /// Timer rate.
        fps: u16,
    },
}

/// Frame retained while not playing (at most one frame per output).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum FrameRetention {
    /// Keep no frame.
    None,
    /// Keep the last converted frame.
    LastFrame,
}

/// Work an output may schedule for its current mode.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct WorkPlan {
    /// Decoder demand of this output.
    pub decoder: DecoderDirective,
    /// Raster-to-ASCII conversion scheduling.
    pub conversion: LoopDirective,
    /// Presentation scheduling.
    pub render: LoopDirective,
    /// Bounded frame retention.
    pub retention: FrameRetention,
}

impl WorkPlan {
    /// Returns true when the plan schedules any recurring timer or continuous decode.
    #[must_use]
    pub const fn has_recurring_work(&self) -> bool {
        matches!(self.decoder, DecoderDirective::Run { .. })
            || matches!(self.conversion, LoopDirective::Continuous { .. })
            || matches!(self.render, LoopDirective::Continuous { .. })
    }
}

/// Inputs of [`work_plan`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WorkInput {
    /// Source motion.
    pub motion: SourceMotion,
    /// Effective mode from the arbiter.
    pub mode: EffectiveMode,
    /// Effective FPS from [`effective_budget`].
    pub fps: u16,
    /// Resume behavior selected by the source.
    pub position: PlaybackPositionPolicy,
    /// Whether a frame for this output was already decoded and converted.
    pub has_frame: bool,
    /// Time spent continuously in a non-playing mode.
    pub idle_for_ns: u64,
    /// Idle time after which an idle decoder is released.
    pub release_decoder_after_ns: u64,
}

/// Work an output may schedule. Static images never run a continuous loop; policy-paused or
/// static animation idles its decoder, then releases it after `release_decoder_after_ns`;
/// suspended outputs release the decoder and keep the last frame only when resume restores the
/// saved position (a clock-realigned resume would show a stale frame).
#[must_use]
pub fn work_plan(input: WorkInput) -> WorkPlan {
    let live = matches!(
        input.mode,
        EffectiveMode::Playing | EffectiveMode::Throttled
    );
    let retained = match input.position {
        PlaybackPositionPolicy::RestoreSavedPosition => FrameRetention::LastFrame,
        PlaybackPositionPolicy::RealignToClock => FrameRetention::None,
    };
    if input.mode == EffectiveMode::Suspended {
        return WorkPlan {
            decoder: DecoderDirective::Release,
            conversion: LoopDirective::Stopped,
            render: LoopDirective::Stopped,
            retention: retained,
        };
    }
    match input.motion {
        SourceMotion::StaticImage => WorkPlan {
            decoder: if input.has_frame {
                DecoderDirective::Release
            } else {
                DecoderDirective::DecodeOnce
            },
            conversion: LoopDirective::OnInvalidation,
            render: LoopDirective::OnInvalidation,
            retention: FrameRetention::LastFrame,
        },
        SourceMotion::Animated if live && input.fps > 0 => WorkPlan {
            decoder: DecoderDirective::Run { fps: input.fps },
            conversion: LoopDirective::Continuous { fps: input.fps },
            render: LoopDirective::Continuous { fps: input.fps },
            retention: FrameRetention::LastFrame,
        },
        SourceMotion::Animated => WorkPlan {
            decoder: if input.idle_for_ns >= input.release_decoder_after_ns {
                DecoderDirective::Release
            } else {
                DecoderDirective::Idle
            },
            conversion: LoopDirective::Stopped,
            render: LoopDirective::OnInvalidation,
            // The visible static snapshot is the one retained frame.
            retention: FrameRetention::LastFrame,
        },
    }
}

/// Single decoder demand for one source shared by several outputs: the most demanding plan
/// wins (the highest FPS among running outputs), so outputs never duplicate decoding.
#[must_use]
pub fn aggregate_decoder<'a>(plans: impl IntoIterator<Item = &'a WorkPlan>) -> DecoderDirective {
    plans
        .into_iter()
        .map(|plan| plan.decoder)
        .max()
        .unwrap_or(DecoderDirective::Release)
}
