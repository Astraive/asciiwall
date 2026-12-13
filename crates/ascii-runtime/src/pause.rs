//! Portable pause directives and bounded resume-clock primitives.
//!
//! This module consumes [`crate::AssignmentSnapshot`] and [`crate::Blockers`]; it does not own a
//! second assignment controller or subscribe to operating-system events. A native/event consumer
//! must reprobe topology and capabilities before calling [`ResumeClock::resume_after_reprobe`].

use core::{fmt, num::NonZeroU64};

use crate::clock::{ClockError, MediaClock, MonoTime};
use crate::power::{EffectiveMode, PauseDecision, ReasonSet};
use crate::{AssignmentSnapshot, AssignmentState, Blocker, Blockers, ReasonCode, StopKind};

/// Whether a suspension keeps the surface attached or releases it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SurfaceDisposition {
    /// Keep the current surface and its approved frame attached.
    Retain,
    /// Release the surface; the consumer must attach a fresh one after reprobe.
    Release,
}

/// Resource-retention policy applied while the assignment is suspended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SuspendResourcePolicy {
    /// Retain expensive resources for a faster resume when the host policy allows it.
    Retain,
    /// Release expensive resources while suspended.
    ReleaseExpensive,
}

/// Caller-owned native/resource policy for a portable suspended directive.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SuspendPolicy {
    /// Whether expensive resources remain retained.
    pub resources: SuspendResourcePolicy,
    /// Whether the native surface remains attached.
    pub surface: SurfaceDisposition,
}

/// Whether a host may use a configured cosmetic transition for a state change.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransitionPolicy {
    /// The host may apply its configured non-security transition.
    AllowConfigured,
    /// Skip cosmetic transitions and apply the state change immediately.
    Bypass,
}

/// Action derived from the existing transactional assignment snapshot.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PauseAction {
    /// There is no current assignment to present.
    Inactive,
    /// Advance simulation and render normally.
    Continue,
    /// Freeze simulation and retain the assignment and its approved frame.
    FreezeSimulation,
    /// Keep simulation semantics distinct from pause while limiting render work.
    ThrottleRender,
    /// Stop visual work; resource and surface release remain explicit host policy.
    Suspend {
        /// Resource policy selected by the caller.
        resources: SuspendResourcePolicy,
        /// Surface policy selected by the caller.
        surface: SurfaceDisposition,
        /// Lock, display-off, and unavailable-host transitions bypass animation.
        transition: TransitionPolicy,
    },
    /// Detach the assignment and end background work using the controller's stop path.
    Stop {
        /// Stop kind already authorized by `AssignmentController::begin_stop`.
        kind: StopKind,
    },
}

/// A snapshot cannot be translated into a pause action in its current lifecycle state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PausePolicyError {
    /// `Stopping` must carry one of the controller's typed stop reason codes.
    MissingStopKind,
    /// Validation, preparation, attachment, and failure states are controlled by assignment flow.
    LifecycleStateNotControllable,
}

impl fmt::Display for PausePolicyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingStopKind => formatter.write_str("stopping assignment has no stop kind"),
            Self::LifecycleStateNotControllable => {
                formatter.write_str("assignment lifecycle state is not pause-controllable")
            }
        }
    }
}

impl std::error::Error for PausePolicyError {}

fn hard_blocker_present(blockers: Blockers) -> bool {
    blockers.contains(Blocker::SessionLocked)
        || blockers.contains(Blocker::SystemSuspend)
        || blockers.contains(Blocker::DisplayOff)
        || blockers.contains(Blocker::HostUnavailable)
}

fn suspend_action(snapshot: AssignmentSnapshot, policy: SuspendPolicy) -> PauseAction {
    let transition = if hard_blocker_present(snapshot.blockers) {
        TransitionPolicy::Bypass
    } else {
        TransitionPolicy::AllowConfigured
    };
    PauseAction::Suspend {
        resources: policy.resources,
        surface: policy.surface,
        transition,
    }
}

/// Derives a portable presentation action without changing controller state.
///
/// Stop is resolved before blocker policy. The assignment controller remains the sole owner of
/// generation invalidation, detach acknowledgement, and active-resource release.
pub fn pause_action(
    snapshot: AssignmentSnapshot,
    suspend_policy: SuspendPolicy,
) -> Result<PauseAction, PausePolicyError> {
    match snapshot.state {
        AssignmentState::Unloaded | AssignmentState::Detached => Ok(PauseAction::Inactive),
        AssignmentState::Running => Ok(PauseAction::Continue),
        AssignmentState::Paused => Ok(PauseAction::FreezeSimulation),
        AssignmentState::Throttled => Ok(PauseAction::ThrottleRender),
        AssignmentState::Suspended => Ok(suspend_action(snapshot, suspend_policy)),
        AssignmentState::Preparing | AssignmentState::Failed
            if snapshot.active_assignment.is_some() =>
        {
            let mut active_snapshot = snapshot;
            active_snapshot.state = crate::assignment::state_for(snapshot.blockers);
            pause_action(active_snapshot, suspend_policy)
        }
        AssignmentState::Stopping => {
            let kind = match snapshot.reason {
                Some(ReasonCode::UserStop) => StopKind::User,
                Some(ReasonCode::SecurityStop) => StopKind::Security,
                Some(ReasonCode::ForcedStop) => StopKind::Forced,
                _ => return Err(PausePolicyError::MissingStopKind),
            };
            Ok(PauseAction::Stop { kind })
        }
        AssignmentState::Validating
        | AssignmentState::Preparing
        | AssignmentState::Attaching
        | AssignmentState::Reconciling
        | AssignmentState::Failed => Err(PausePolicyError::LifecycleStateNotControllable),
    }
}

/// Playback-position policy chosen by the source settings for resume.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlaybackPositionPolicy {
    /// Resume from the last approved playback position.
    RestoreSavedPosition,
    /// Align playback to the configured external or wall-clock source.
    RealignToClock,
}

/// Portable instructions returned after the consumer has reprobed its host.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ResumePlan {
    /// Source-selected playback-position behavior.
    pub position: PlaybackPositionPolicy,
    /// Fresh monotonic baseline established for the resumed session.
    pub monotonic_baseline_ns: u64,
    /// Events at or below this source sequence are stale and must be discarded.
    pub discard_external_events_through: u64,
}

/// A bounded monotonic clock with stale-event filtering for a resumed session.
///
/// Monotonic timestamps are nanoseconds in the caller's clock domain. External event sequence
/// numbers must increase monotonically for the lifetime of that source; source restarts must be
/// represented by a new caller-managed sequence domain.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ResumeClock {
    baseline_ns: u64,
    max_catch_up_ns: NonZeroU64,
    event_watermark: u64,
}

impl ResumeClock {
    /// Creates a clock with its initial baseline, event watermark, and nonzero per-tick bound.
    #[must_use]
    pub const fn new(baseline_ns: u64, event_watermark: u64, max_catch_up_ns: NonZeroU64) -> Self {
        Self {
            baseline_ns,
            max_catch_up_ns,
            event_watermark,
        }
    }

    /// Resets time and stale-event state after fresh topology/capability probes have completed.
    ///
    /// The returned plan preserves the source's restore-versus-realign choice. No operating-system
    /// probe or event subscription occurs here; the caller owns those operations and must invoke
    /// this method only after a successful fresh probe. A lower supplied event sequence never
    /// reopens events already discarded or accepted in the current sequence domain. A regressing
    /// timestamp leaves the prior monotonic baseline intact.
    pub fn resume_after_reprobe(
        &mut self,
        now_ns: u64,
        latest_external_event: u64,
        position: PlaybackPositionPolicy,
    ) -> ResumePlan {
        self.baseline_ns = self.baseline_ns.max(now_ns);
        self.event_watermark = self.event_watermark.max(latest_external_event);
        ResumePlan {
            position,
            monotonic_baseline_ns: self.baseline_ns,
            discard_external_events_through: self.event_watermark,
        }
    }

    /// Returns elapsed simulation time since the previous tick, clamped to the configured bound.
    ///
    /// The baseline advances to `now_ns` even when the elapsed interval is clamped, so the
    /// discarded excess is not replayed as repeated catch-up work. A regressing clock yields zero
    /// and leaves the previous baseline intact.
    pub fn tick_delta_ns(&mut self, now_ns: u64) -> u64 {
        let elapsed = now_ns.saturating_sub(self.baseline_ns);
        self.baseline_ns = self.baseline_ns.max(now_ns);
        elapsed.min(self.max_catch_up_ns.get())
    }

    /// Accepts a strictly newer event and advances the watermark; stale or duplicate events drop.
    pub fn accept_external_event(&mut self, sequence: u64) -> bool {
        if sequence <= self.event_watermark {
            return false;
        }
        self.event_watermark = sequence;
        true
    }
}

/// Result of changing the pause state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PauseTransition {
    /// The paused/running state did not change.
    Unchanged,
    /// The first reason arrived: the media mapping froze at the current position.
    Paused,
    /// The last reason cleared: the runtime epoch was rebased at the supplied instant.
    Resumed,
}

/// Coordinates independent pause reasons over one [`MediaClock`].
///
/// Two independent sources hold the clock paused: this media's own manual pause
/// ([`Self::set_manual`]) and the authoritative [`PauseDecision`] from the
/// [`crate::power::PauseArbiter`] ([`Self::apply_decision`]), whose active
/// [`ReasonSet`] already carries fullscreen, session, power, and application-rule reasons as a
/// set. A decision never overwrites the manual pause and clearing the manual pause never
/// overrides a policy pause, so reasons arriving and clearing in any order resume only when all
/// are gone. Pause captures the exact media position and resume rebases only the runtime epoch,
/// so any number of pause/resume cycles accumulates no drift.
#[derive(Clone, Copy, Debug)]
pub struct PauseCoordinator {
    clock: MediaClock,
    manual: bool,
    policy: ReasonSet,
    policy_paused: bool,
}

impl PauseCoordinator {
    /// Wraps a running or already paused clock; an already paused clock is treated as manual.
    #[must_use]
    pub fn new(clock: MediaClock) -> Self {
        Self {
            clock,
            manual: clock.is_paused(),
            policy: ReasonSet::EMPTY,
            policy_paused: false,
        }
    }

    /// Returns whether the media's own manual pause is set.
    #[must_use]
    pub const fn manual(&self) -> bool {
        self.manual
    }

    /// Returns the policy reasons from the last applied decision.
    #[must_use]
    pub const fn policy_reasons(&self) -> ReasonSet {
        self.policy
    }

    /// Returns whether any source keeps playback paused.
    #[must_use]
    pub const fn is_paused(&self) -> bool {
        self.manual || self.policy_paused
    }

    /// Returns whether decode and conversion beyond the frame already shown can be suppressed.
    #[must_use]
    pub const fn suppresses_work(&self) -> bool {
        self.is_paused()
    }

    /// Returns the underlying clock (for deadlines and rate queries).
    #[must_use]
    pub const fn clock(&self) -> MediaClock {
        self.clock
    }

    /// Returns the media position at `now`; constant while paused.
    pub fn media_time_at(&self, now: MonoTime) -> Result<i64, ClockError> {
        self.clock.media_time_at(now)
    }

    /// Seeks the underlying clock, preserving pause state and reasons.
    pub fn seek(&mut self, media_time_us: i64, now: MonoTime) -> Result<(), ClockError> {
        self.clock.seek(media_time_us, now)
    }

    /// Sets or clears this media's manual pause without touching policy reasons.
    pub fn set_manual(
        &mut self,
        manual: bool,
        now: MonoTime,
    ) -> Result<PauseTransition, ClockError> {
        let transition = self.set(manual, self.policy_paused, now)?;
        self.manual = manual;
        Ok(transition)
    }

    /// Applies the authoritative decision; the manual pause is left exactly as it was.
    ///
    /// Static, paused, and suspended modes freeze the media mapping; playing and throttled keep
    /// it running (throttling reduces render work but is not a pause).
    pub fn apply_decision(
        &mut self,
        decision: &PauseDecision,
        now: MonoTime,
    ) -> Result<PauseTransition, ClockError> {
        let paused = decision.mode >= EffectiveMode::Static;
        let transition = self.set(self.manual, paused, now)?;
        self.policy = decision.active;
        self.policy_paused = paused;
        Ok(transition)
    }

    fn set(
        &mut self,
        manual: bool,
        policy_paused: bool,
        now: MonoTime,
    ) -> Result<PauseTransition, ClockError> {
        match (self.is_paused(), manual || policy_paused) {
            (false, true) => {
                self.clock.pause(now)?;
                Ok(PauseTransition::Paused)
            }
            (true, false) => {
                self.clock.resume(now)?;
                Ok(PauseTransition::Resumed)
            }
            _ => Ok(PauseTransition::Unchanged),
        }
    }
}
