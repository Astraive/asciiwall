//! Portable transactional assignment lifecycle primitives.
//!
//! This module owns state and resource transitions, not native presentation APIs. Hosts implement
//! [`AssignmentHost`] and report whether a failed switch preserved, invalidated, or left the
//! previous presentation indeterminate.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use ascii_core::{AssignmentId, CancellationToken, Generation};

/// Public lifecycle states exposed to command and presentation consumers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AssignmentState {
    Unloaded,
    Validating,
    Preparing,
    Attaching,
    Running,
    Paused,
    Throttled,
    Suspended,
    /// The host must resolve an uncertain replacement before another Apply can begin.
    Reconciling,
    Stopping,
    Detached,
    Failed,
}

/// Sanitized, stable reason codes. These values deliberately carry no caller-controlled text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReasonCode {
    InvalidAssignment,
    PreparationFailed,
    AttachmentFailed,
    SwitchFailed,
    GenerationExhausted,
    UserPause,
    SessionLocked,
    DisplayOff,
    FullscreenPolicy,
    LowBattery,
    BatterySaver,
    ThermalPolicy,
    HostUnavailable,
    ExportContention,
    /// The system is suspending or has resumed without a completed host reprobe.
    SystemSuspend,
    /// An explicit user application-match rule paused presentation.
    ApplicationRule,
    /// Power policy selected a static snapshot or pause instead of throttled playback.
    PowerPolicyPause,
    /// Estimated window coverage paused this output as a visibility optimization.
    CoverageOptimization,
    StopInProgress,
    /// A prior switch has not yet been reconciled.
    ReconciliationRequired,
    UserStop,
    SecurityStop,
    ForcedStop,
    /// The candidate's source decoder failed during preparation.
    DecoderFailed,
    /// The candidate's font was missing, deleted, or unusable during preparation.
    FontUnavailable,
    /// GPU device, atlas, or surface preparation failed or the device was lost.
    GpuPreparationFailed,
    /// Preparation plus the retained presentation would exceed the aggregate budget.
    BudgetExceeded,
    /// The saved-assignment record could not be durably staged.
    PersistenceFailed,
    /// The caller cancelled the Apply before it committed.
    ApplyCancelled,
    /// Effective settings changed after the job captured its fingerprint.
    SettingsChanged,
}

/// Conditions blocking or reducing active presentation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Blocker {
    UserPause,
    SessionLocked,
    DisplayOff,
    FullscreenPolicy,
    LowBattery,
    BatterySaver,
    ThermalPolicy,
    HostUnavailable,
    ExportContention,
    /// System suspend, or resume before the host has completed a fresh reprobe.
    SystemSuspend,
    /// An explicit user application-match rule.
    ApplicationRule,
    /// Power policy chose a static snapshot or pause rather than throttled playback.
    PowerPolicyPause,
    /// Estimated window coverage above the configured visibility threshold.
    CoverageOptimization,
}

/// Presentation policy passed only for an assignment replacement, not shutdown.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SwitchTransition {
    /// A user-requested wallpaper switch may use configured transition behavior.
    UserRequested,
    /// Startup, recovery, and other non-user changes switch without cosmetic animation.
    Immediate,
}

/// Fixed-size set of blockers, suitable for snapshots without allocation.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Blockers(u16);

impl Blockers {
    const fn bit(blocker: Blocker) -> u16 {
        match blocker {
            Blocker::UserPause => 1 << 0,
            Blocker::SessionLocked => 1 << 1,
            Blocker::DisplayOff => 1 << 2,
            Blocker::FullscreenPolicy => 1 << 3,
            Blocker::LowBattery => 1 << 4,
            Blocker::BatterySaver => 1 << 5,
            Blocker::ThermalPolicy => 1 << 6,
            Blocker::HostUnavailable => 1 << 7,
            Blocker::ExportContention => 1 << 8,
            Blocker::SystemSuspend => 1 << 9,
            Blocker::ApplicationRule => 1 << 10,
            Blocker::PowerPolicyPause => 1 << 11,
            Blocker::CoverageOptimization => 1 << 12,
        }
    }

    /// Adds one independent blocker; clearing another blocker never resumes presentation early.
    pub fn insert(&mut self, blocker: Blocker) {
        self.0 |= Self::bit(blocker);
    }

    /// Removes one blocker.
    pub fn remove(&mut self, blocker: Blocker) {
        self.0 &= !Self::bit(blocker);
    }

    /// Returns true when the blocker is present.
    #[must_use]
    pub const fn contains(self, blocker: Blocker) -> bool {
        self.0 & Self::bit(blocker) != 0
    }

    /// Returns true when any blocker remains.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

pub(crate) const fn state_for(blockers: Blockers) -> AssignmentState {
    if hard_blocker_reason(blockers).is_some() {
        AssignmentState::Suspended
    } else if blockers.contains(Blocker::UserPause)
        || blockers.contains(Blocker::ApplicationRule)
        || blockers.contains(Blocker::PowerPolicyPause)
        || blockers.contains(Blocker::FullscreenPolicy)
        || blockers.contains(Blocker::CoverageOptimization)
    {
        AssignmentState::Paused
    } else if !blockers.is_empty() {
        AssignmentState::Throttled
    } else {
        AssignmentState::Running
    }
}

const fn reason_for(blockers: Blockers) -> Option<ReasonCode> {
    if let Some(reason) = hard_blocker_reason(blockers) {
        Some(reason)
    } else if blockers.contains(Blocker::UserPause) {
        Some(ReasonCode::UserPause)
    } else if blockers.contains(Blocker::ApplicationRule) {
        Some(ReasonCode::ApplicationRule)
    } else if blockers.contains(Blocker::PowerPolicyPause) {
        Some(ReasonCode::PowerPolicyPause)
    } else if blockers.contains(Blocker::FullscreenPolicy) {
        Some(ReasonCode::FullscreenPolicy)
    } else if blockers.contains(Blocker::CoverageOptimization) {
        Some(ReasonCode::CoverageOptimization)
    } else if blockers.contains(Blocker::ThermalPolicy) {
        Some(ReasonCode::ThermalPolicy)
    } else if blockers.contains(Blocker::LowBattery) {
        Some(ReasonCode::LowBattery)
    } else if blockers.contains(Blocker::BatterySaver) {
        Some(ReasonCode::BatterySaver)
    } else if blockers.contains(Blocker::ExportContention) {
        Some(ReasonCode::ExportContention)
    } else {
        None
    }
}

/// Hard blockers in PWR-001 priority order: safety/invalid host, then lock/suspend/display sleep.
const fn hard_blocker_reason(blockers: Blockers) -> Option<ReasonCode> {
    if blockers.contains(Blocker::HostUnavailable) {
        Some(ReasonCode::HostUnavailable)
    } else if blockers.contains(Blocker::SessionLocked) {
        Some(ReasonCode::SessionLocked)
    } else if blockers.contains(Blocker::SystemSuspend) {
        Some(ReasonCode::SystemSuspend)
    } else if blockers.contains(Blocker::DisplayOff) {
        Some(ReasonCode::DisplayOff)
    } else {
        None
    }
}

/// Current observable state. No path, title, input history, or arbitrary error string is retained.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AssignmentSnapshot {
    pub state: AssignmentState,
    pub generation: Generation,
    pub active_assignment: Option<AssignmentId>,
    /// Generation of the confirmed active resource, distinct from an in-flight request.
    pub active_generation: Option<Generation>,
    /// Candidate whose native outcome is unresolved; it has not been committed.
    pub pending_assignment: Option<AssignmentId>,
    /// Generation associated with the unresolved candidate.
    pub pending_generation: Option<Generation>,
    pub blockers: Blockers,
    pub reason: Option<ReasonCode>,
}

/// Lightweight input carried to asynchronous preparation. The payload must not own prepared
/// presentation resources; only a current job may start preparation.
pub struct ApplyInput<I> {
    pub assignment: AssignmentId,
    pub transition: SwitchTransition,
    pub payload: I,
}

/// A validated preparation request. A busy job remains owned by its caller for later retry.
pub struct PreparationJob<I> {
    generation: Generation,
    input: ApplyInput<I>,
    cancellation: Arc<CancellationToken>,
    slot: Arc<AtomicBool>,
}

/// A dispatch that cannot start yet, or was superseded or cancelled before it started.
pub enum PreparationDispatchError<I> {
    Busy(PreparationJob<I>),
    Cancelled,
}

impl<I> core::fmt::Debug for PreparationDispatchError<I> {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Busy(_) => formatter.write_str("Busy"),
            Self::Cancelled => formatter.write_str("Cancelled"),
        }
    }
}

struct PreparationSlot(Arc<AtomicBool>);

impl Drop for PreparationSlot {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl<I> PreparationJob<I> {
    /// Generation captured when this preparation was requested.
    #[must_use]
    pub const fn generation(&self) -> Generation {
        self.generation
    }

    /// Attempts dispatch without blocking. `Busy` returns the same job for retry once the prior
    /// completion is consumed or dropped. If cancellation wins the atomic start transition,
    /// the host is not called. If start wins, the host may receive an already-cancelled token.
    pub fn try_execute<H>(
        self,
        host: &mut H,
    ) -> Result<PreparationCompletion<H::Prepared>, PreparationDispatchError<I>>
    where
        H: AssignmentHost<Input = I>,
    {
        self.try_execute_with(host, || {}, || {})
    }

    fn try_execute_with<H>(
        self,
        host: &mut H,
        before_start: impl FnOnce(),
        after_start: impl FnOnce(),
    ) -> Result<PreparationCompletion<H::Prepared>, PreparationDispatchError<I>>
    where
        H: AssignmentHost<Input = I>,
    {
        if self.cancellation.is_cancelled() {
            return Err(PreparationDispatchError::Cancelled);
        }
        if self
            .slot
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(PreparationDispatchError::Busy(self));
        }
        let slot = PreparationSlot(Arc::clone(&self.slot));
        before_start();
        if self.cancellation.commit_if_not_cancelled(|| ()).is_err() {
            return Err(PreparationDispatchError::Cancelled);
        }
        after_start();
        let result = host.prepare(self.input.payload, &self.cancellation);
        Ok(PreparationCompletion {
            generation: self.generation,
            assignment: self.input.assignment,
            transition: self.input.transition,
            result,
            _slot: slot,
        })
    }
}

/// Asynchronous preparation result. A stale successful result is dropped by the controller.
pub struct PreparationCompletion<P> {
    generation: Generation,
    assignment: AssignmentId,
    transition: SwitchTransition,
    result: Result<P, ReasonCode>,
    // Drop after `result`: another preparation must not start before stale resources are gone.
    _slot: PreparationSlot,
}

impl<P> PreparationCompletion<P> {
    /// Generation captured by the originating job.
    #[must_use]
    pub const fn generation(&self) -> Generation {
        self.generation
    }
}

/// Failed attachment or switch, classified by its effect on the previous presentation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SwitchFailure {
    /// The candidate was discarded without invalidating the previous active resource.
    NotSwitched(ReasonCode),
    /// Neither the previous resource nor the candidate remains active.
    PreviousInvalidated(ReasonCode),
    /// Native effects cannot yet be established; the host retains any candidate resources.
    Indeterminate(ReasonCode),
}

/// Authoritative host result for an earlier indeterminate attachment or switch.
pub enum SwitchResolution<A> {
    /// The previous resource remains the active presentation; the candidate was discarded.
    Previous,
    /// The candidate became active and its resource is transferred to the controller.
    Candidate(A),
    /// Neither previous nor candidate remains active.
    Neither,
    /// The host still cannot determine the result and retains the candidate.
    Indeterminate,
}

/// Result of attempting to reconcile the current indeterminate operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReconciliationOutcome {
    NoPending,
    StillIndeterminate,
    Previous,
    Candidate,
    Neither,
}

/// Portable host boundary for validation, preparation, hidden attachment, and switching.
///
/// The same host instance must handle attachment, switch, reconciliation, and stop. It serializes
/// native actions and retains at most one indeterminate candidate until reconciliation or
/// acknowledged stop. It must not report a previous resource as valid after its lease or host is
/// invalidated. Native handles remain inside the host boundary.
pub trait AssignmentHost {
    type Input;
    type Prepared;
    type Attached;
    type Active;

    /// Performs bounded, non-heavy validation before a preparation job is issued.
    fn validate(&mut self, input: &Self::Input) -> Result<(), ReasonCode>;

    /// Heavy work on the caller-selected worker. Cancellation may win after dispatch starts but
    /// before this call, so check it on entry and poll during bounded work. Release intermediate
    /// resources before returning an error; the returned resource must own all remaining resources.
    fn prepare(
        &mut self,
        input: Self::Input,
        cancellation: &CancellationToken,
    ) -> Result<Self::Prepared, ReasonCode>;

    /// Attaches a prepared safe-first-frame surface in a hidden/ready state.
    /// Failure must classify any concurrent loss of the previous presentation.
    fn attach_hidden(&mut self, prepared: Self::Prepared) -> Result<Self::Attached, SwitchFailure>;

    /// Makes `attached` active or reports the native effect of failure.
    fn switch(
        &mut self,
        previous: Option<&Self::Active>,
        attached: Self::Attached,
        transition: SwitchTransition,
    ) -> Result<Self::Active, SwitchFailure>;

    /// Observes the single outstanding indeterminate operation without revealing or creating
    /// a surface. `Previous` requires a previous resource whose lease remains valid.
    fn reconcile_switch(
        &mut self,
        previous: Option<&Self::Active>,
    ) -> SwitchResolution<Self::Active>;
}

/// Result of submitting a completion to the serialized controller.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CompletionOutcome {
    Committed,
    Failed(ReasonCode),
    /// The previous resource was invalidated and neither assignment is active.
    PreviousInvalidated(ReasonCode),
    /// Neither assignment can be claimed active until the host resolves the operation.
    Indeterminate(ReasonCode),
    /// Successful stale output was discarded and its owned resources released.
    Stale,
}

/// Stop path. Security and forced paths are distinct from a user-requested transition.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StopKind {
    User,
    Security,
    Forced,
}

/// Token proving which stop request is being acknowledged.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StopToken {
    generation: Generation,
    kind: StopKind,
}

impl StopToken {
    /// Stop kind for this request.
    #[must_use]
    pub const fn kind(self) -> StopKind {
        self.kind
    }
}

/// Single-owner lifecycle controller. All state transitions require exclusive mutable access.
pub struct AssignmentController<A> {
    generation: Generation,
    state: AssignmentState,
    active_assignment: Option<AssignmentId>,
    active_generation: Option<Generation>,
    active: Option<A>,
    pending_assignment: Option<AssignmentId>,
    pending_generation: Option<Generation>,
    preparation_slot: Arc<AtomicBool>,
    preparation_cancellation: Option<Arc<CancellationToken>>,
    blockers: Blockers,
    reason: Option<ReasonCode>,
}

impl<A> Default for AssignmentController<A> {
    fn default() -> Self {
        Self::new()
    }
}

impl<A> Drop for AssignmentController<A> {
    fn drop(&mut self) {
        self.cancel_preparation();
    }
}

impl<A> AssignmentController<A> {
    /// Creates an unloaded controller.
    #[must_use]
    pub fn new() -> Self {
        Self {
            generation: Generation::INITIAL,
            state: AssignmentState::Unloaded,
            active_assignment: None,
            active_generation: None,
            pending_assignment: None,
            pending_generation: None,
            active: None,
            preparation_slot: Arc::new(AtomicBool::new(false)),
            preparation_cancellation: None,
            blockers: Blockers(0),
            reason: None,
        }
    }

    /// Copies only the bounded public state needed by UI or CLI consumers.
    #[must_use]
    pub const fn snapshot(&self) -> AssignmentSnapshot {
        AssignmentSnapshot {
            state: self.state,
            generation: self.generation,
            active_assignment: if self.pending_assignment.is_some() {
                None
            } else {
                self.active_assignment
            },
            active_generation: if self.pending_assignment.is_some() {
                None
            } else {
                self.active_generation
            },
            pending_assignment: self.pending_assignment,
            pending_generation: self.pending_generation,
            blockers: self.blockers,
            reason: self.reason,
        }
    }

    /// Returns the current resource only while its native ownership is not indeterminate.
    #[must_use]
    pub fn active_resource(&self) -> Option<&A> {
        if self.pending_assignment.is_some() {
            None
        } else {
            self.active.as_ref()
        }
    }

    /// Rejects requests while stopping or hard-blocked without calling the host.
    /// Otherwise, validates before invalidating older work and returning a preparation job.
    /// A failed validation leaves the existing active assignment and pending valid work untouched.
    pub fn request<H>(
        &mut self,
        input: ApplyInput<H::Input>,
        host: &mut H,
    ) -> Result<PreparationJob<H::Input>, ReasonCode>
    where
        H: AssignmentHost<Active = A>,
    {
        if self.state == AssignmentState::Stopping {
            return Err(ReasonCode::StopInProgress);
        }
        if self.pending_assignment.is_some() {
            return Err(ReasonCode::ReconciliationRequired);
        }
        if let Some(reason) = hard_blocker_reason(self.blockers) {
            return Err(reason);
        }
        let previous_state = self.state;
        let previous_reason = self.reason;
        self.state = AssignmentState::Validating;
        if let Err(reason) = host.validate(&input.payload) {
            if previous_state == AssignmentState::Preparing {
                self.state = previous_state;
                self.reason = previous_reason;
            } else {
                self.state = AssignmentState::Failed;
                self.reason = Some(reason);
            }
            return Err(reason);
        }
        let Some(generation) = self.generation.checked_next() else {
            self.state = AssignmentState::Failed;
            self.cancel_preparation();
            self.reason = Some(ReasonCode::GenerationExhausted);
            return Err(ReasonCode::GenerationExhausted);
        };
        self.cancel_preparation();
        let cancellation = Arc::new(CancellationToken::new());
        self.preparation_cancellation = Some(Arc::clone(&cancellation));
        self.generation = generation;
        self.state = AssignmentState::Preparing;
        self.reason = None;
        Ok(PreparationJob {
            generation,
            input,
            cancellation,
            slot: Arc::clone(&self.preparation_slot),
        })
    }

    /// Completes current preparation and delegates native outcome classification to the host.
    pub fn complete_preparation<H>(
        &mut self,
        completion: PreparationCompletion<H::Prepared>,
        host: &mut H,
    ) -> CompletionOutcome
    where
        H: AssignmentHost<Active = A>,
    {
        if !Arc::ptr_eq(&completion._slot.0, &self.preparation_slot)
            || completion.generation != self.generation
            || self.state != AssignmentState::Preparing
        {
            return CompletionOutcome::Stale;
        }
        if let Some(reason) = hard_blocker_reason(self.blockers) {
            self.generation = self.generation.checked_next().unwrap_or(self.generation);
            if self.active.is_some() {
                self.state = AssignmentState::Suspended;
                self.reason = Some(reason);
            } else {
                self.state = AssignmentState::Unloaded;
                self.reason = None;
            }
            return CompletionOutcome::Stale;
        }
        let prepared = match completion.result {
            Ok(prepared) => prepared,
            Err(reason) => {
                self.state = AssignmentState::Failed;
                self.reason = Some(reason);
                return CompletionOutcome::Failed(reason);
            }
        };
        self.state = AssignmentState::Attaching;
        let attached = match host.attach_hidden(prepared) {
            Ok(attached) => attached,
            Err(failure) => return self.switch_failed(completion.assignment, failure),
        };
        match host.switch(self.active.as_ref(), attached, completion.transition) {
            Ok(active) => {
                self.active = Some(active);
                self.active_assignment = Some(completion.assignment);
                self.active_generation = Some(completion.generation);
                self.state = state_for(self.blockers);
                self.reason = reason_for(self.blockers);
                CompletionOutcome::Committed
            }
            Err(failure) => self.switch_failed(completion.assignment, failure),
        }
    }

    fn switch_failed(
        &mut self,
        candidate: AssignmentId,
        failure: SwitchFailure,
    ) -> CompletionOutcome {
        match failure {
            SwitchFailure::NotSwitched(reason) => {
                self.state = AssignmentState::Failed;
                self.reason = Some(reason);
                CompletionOutcome::Failed(reason)
            }
            SwitchFailure::PreviousInvalidated(reason) => {
                self.active = None;
                self.active_assignment = None;
                self.active_generation = None;
                self.state = AssignmentState::Failed;
                self.reason = Some(reason);
                CompletionOutcome::PreviousInvalidated(reason)
            }
            SwitchFailure::Indeterminate(reason) => {
                self.pending_assignment = Some(candidate);
                self.pending_generation = Some(self.generation);
                self.state = AssignmentState::Reconciling;
                self.reason = Some(reason);
                CompletionOutcome::Indeterminate(reason)
            }
        }
    }

    /// Reconciles the outstanding native operation. Unknown outcomes remain blocked. During a
    /// stop, resolution does not replace the stop token or reason; the caller still detaches.
    pub fn reconcile_switch<H>(&mut self, host: &mut H) -> ReconciliationOutcome
    where
        H: AssignmentHost<Active = A>,
    {
        let Some(candidate) = self.pending_assignment else {
            return ReconciliationOutcome::NoPending;
        };
        let outcome = match host.reconcile_switch(self.active.as_ref()) {
            SwitchResolution::Indeterminate => return ReconciliationOutcome::StillIndeterminate,
            SwitchResolution::Previous if self.active.is_some() => ReconciliationOutcome::Previous,
            SwitchResolution::Previous | SwitchResolution::Neither => {
                self.active = None;
                self.active_assignment = None;
                self.active_generation = None;
                ReconciliationOutcome::Neither
            }
            SwitchResolution::Candidate(active) => {
                self.active = Some(active);
                self.active_assignment = Some(candidate);
                self.active_generation = self.pending_generation;
                ReconciliationOutcome::Candidate
            }
        };
        self.pending_assignment = None;
        self.pending_generation = None;
        if self.state != AssignmentState::Stopping {
            self.state = if self.active.is_some() {
                state_for(self.blockers)
            } else {
                AssignmentState::Failed
            };
            self.reason = if self.active.is_some() {
                reason_for(self.blockers)
            } else {
                Some(ReasonCode::HostUnavailable)
            };
        }
        outcome
    }

    /// Applies a host retirement for the exact active assignment generation. Late retirement
    /// events cannot retire a newer resource. This cannot resolve an indeterminate candidate.
    pub fn invalidate_active(&mut self, generation: Generation) -> bool {
        if self.active_generation != Some(generation) {
            return false;
        }
        self.active = None;
        self.active_assignment = None;
        self.active_generation = None;
        self.cancel_preparation();
        if self.pending_assignment.is_none() && self.state != AssignmentState::Stopping {
            self.generation = self.generation.checked_next().unwrap_or(self.generation);
            self.state = AssignmentState::Failed;
            self.reason = Some(ReasonCode::HostUnavailable);
        }
        true
    }

    /// Cancels the current, uncommitted Apply. The outstanding preparation token is cancelled
    /// and its generation retired, so a late completion is discarded as stale. The previous
    /// active assignment (if any) is untouched and resumes its blocker-derived state.
    ///
    /// Returns false (changing nothing) unless a preparation is current.
    pub fn cancel_request(&mut self) -> bool {
        if self.state != AssignmentState::Preparing {
            return false;
        }
        let Some(generation) = self.generation.checked_next() else {
            return false;
        };
        self.cancel_preparation();
        self.generation = generation;
        if self.active.is_some() {
            self.state = state_for(self.blockers);
            self.reason = reason_for(self.blockers);
        } else {
            self.state = AssignmentState::Unloaded;
            self.reason = reason_for(self.blockers);
        }
        true
    }

    fn cancel_preparation(&mut self) {
        if let Some(cancellation) = self.preparation_cancellation.take() {
            cancellation.cancel();
        }
    }

    /// Tracks blockers even during stop and detach without changing the stop reason.
    /// Session lock, display off, and host loss immediately invalidate pending preparation.
    pub fn set_blocker(&mut self, blocker: Blocker, present: bool) {
        if present {
            self.blockers.insert(blocker);
        } else {
            self.blockers.remove(blocker);
        }

        if (self.state == AssignmentState::Preparing
            || (self.state == AssignmentState::Failed && self.active.is_some()))
            && let Some(reason) = hard_blocker_reason(self.blockers)
        {
            if self.state == AssignmentState::Preparing {
                self.cancel_preparation();
                self.generation = self.generation.checked_next().unwrap_or(self.generation);
            }
            self.state = if self.active.is_some() {
                AssignmentState::Suspended
            } else {
                AssignmentState::Unloaded
            };
            self.reason = Some(reason);
            return;
        }

        match self.state {
            AssignmentState::Running
            | AssignmentState::Paused
            | AssignmentState::Throttled
            | AssignmentState::Suspended => {
                self.state = state_for(self.blockers);
                self.reason = reason_for(self.blockers);
            }
            AssignmentState::Unloaded => self.reason = reason_for(self.blockers),
            _ => {}
        }
    }

    /// Begins an explicit stop, invalidating all outstanding preparations immediately.
    ///
    /// Security and forced stops supersede a user stop. Repeated requests return the effective
    /// token without changing the stop kind or invalidating its pending detach acknowledgement.
    pub fn begin_stop(&mut self, kind: StopKind) -> StopToken {
        if let Some(current) = self.current_stop()
            && (current.kind != StopKind::User || kind == StopKind::User)
        {
            return current;
        }
        self.cancel_preparation();
        self.generation = self.generation.checked_next().unwrap_or(self.generation);
        self.state = AssignmentState::Stopping;
        self.reason = Some(match kind {
            StopKind::User => ReasonCode::UserStop,
            StopKind::Security => ReasonCode::SecurityStop,
            StopKind::Forced => ReasonCode::ForcedStop,
        });
        StopToken {
            generation: self.generation,
            kind,
        }
    }

    /// Completes detach only for the current token. The caller must first ensure the host has
    /// stopped and released any indeterminate candidate as well as the previous resource.
    pub fn complete_stop(&mut self, token: StopToken) -> bool {
        if self.current_stop() != Some(token) {
            return false;
        }
        self.active = None;
        self.active_assignment = None;
        self.active_generation = None;
        self.pending_assignment = None;
        self.pending_generation = None;
        self.state = AssignmentState::Detached;
        true
    }

    fn current_stop(&self) -> Option<StopToken> {
        if self.state != AssignmentState::Stopping {
            return None;
        }
        let kind = match self.reason {
            Some(ReasonCode::UserStop) => StopKind::User,
            Some(ReasonCode::SecurityStop) => StopKind::Security,
            Some(ReasonCode::ForcedStop) => StopKind::Forced,
            _ => return None,
        };
        Some(StopToken {
            generation: self.generation,
            kind,
        })
    }

    /// Returns a fully detached controller to unloaded while retaining current blockers.
    pub fn reset_unloaded(&mut self) -> bool {
        if self.state != AssignmentState::Detached || self.active.is_some() {
            return false;
        }
        self.state = AssignmentState::Unloaded;
        self.reason = reason_for(self.blockers);
        true
    }
}

#[cfg(test)]
mod dispatch_tests {
    use super::*;
    use std::{
        sync::{
            atomic::{AtomicUsize, Ordering},
            mpsc::sync_channel,
        },
        time::Duration,
    };

    struct Prepared(Arc<AtomicUsize>);

    impl Drop for Prepared {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[derive(Clone)]
    struct Host {
        calls: Arc<AtomicUsize>,
        saw_cancelled: Arc<AtomicBool>,
        drops: Arc<AtomicUsize>,
    }

    impl AssignmentHost for Host {
        type Input = ();
        type Prepared = Prepared;
        type Attached = ();
        type Active = ();

        fn validate(&mut self, _: &()) -> Result<(), ReasonCode> {
            Ok(())
        }

        fn prepare(
            &mut self,
            _: (),
            cancellation: &CancellationToken,
        ) -> Result<Prepared, ReasonCode> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.saw_cancelled
                .store(cancellation.is_cancelled(), Ordering::SeqCst);
            // Simulate late successful work even when cancellation is observed.
            Ok(Prepared(Arc::clone(&self.drops)))
        }

        fn attach_hidden(&mut self, _: Prepared) -> Result<(), SwitchFailure> {
            panic!("cancelled preparation must not attach")
        }

        fn switch(
            &mut self,
            _: Option<&()>,
            _: (),
            _: SwitchTransition,
        ) -> Result<(), SwitchFailure> {
            panic!("cancelled preparation must not switch")
        }

        fn reconcile_switch(&mut self, _: Option<&()>) -> SwitchResolution<()> {
            panic!("no indeterminate switch")
        }
    }

    #[test]
    fn cancellation_and_dispatch_start_have_an_atomic_order() {
        for cancel_before_start in [true, false] {
            let mut host = Host {
                calls: Arc::new(AtomicUsize::new(0)),
                saw_cancelled: Arc::new(AtomicBool::new(false)),
                drops: Arc::new(AtomicUsize::new(0)),
            };
            let mut controller = AssignmentController::<()>::new();
            let job = controller
                .request(
                    ApplyInput {
                        assignment: AssignmentId::new([1; 16]).unwrap(),
                        transition: SwitchTransition::Immediate,
                        payload: (),
                    },
                    &mut host,
                )
                .unwrap();
            let timeout = Duration::from_secs(10);
            let (reached_tx, reached_rx) = sync_channel(1);
            let (resume_tx, resume_rx) = sync_channel(1);
            let (result_tx, result_rx) = sync_channel(1);
            let mut worker_host = host.clone();
            let worker = std::thread::spawn(move || {
                let pause = || {
                    reached_tx.send(()).expect("test coordinator disconnected");
                    resume_rx
                        .recv_timeout(timeout)
                        .expect("dispatch was not resumed");
                };
                let result = if cancel_before_start {
                    job.try_execute_with(&mut worker_host, pause, || {})
                } else {
                    job.try_execute_with(&mut worker_host, || {}, pause)
                };
                assert!(result_tx.send(result).is_ok());
            });
            reached_rx
                .recv_timeout(timeout)
                .expect("worker did not reach the dispatch boundary");
            let (stop_tx, stop_rx) = sync_channel(1);
            let stopper = std::thread::spawn(move || {
                controller.begin_stop(StopKind::Forced);
                assert!(stop_tx.send(controller).is_ok());
            });
            let mut controller = stop_rx
                .recv_timeout(timeout)
                .expect("cancellation did not complete while dispatch was paused");
            stopper.join().expect("stop worker panicked");
            resume_tx.send(()).expect("dispatch worker disconnected");
            let result = result_rx
                .recv_timeout(timeout)
                .expect("dispatch worker did not finish");
            worker.join().expect("dispatch worker panicked");
            if cancel_before_start {
                assert!(matches!(result, Err(PreparationDispatchError::Cancelled)));
                assert_eq!(host.calls.load(Ordering::SeqCst), 0);
                assert_eq!(host.drops.load(Ordering::SeqCst), 0);
            } else {
                let completion = result.unwrap();
                assert_eq!(host.calls.load(Ordering::SeqCst), 1);
                assert!(host.saw_cancelled.load(Ordering::SeqCst));
                assert_eq!(
                    controller.complete_preparation(completion, &mut host),
                    CompletionOutcome::Stale
                );
                assert_eq!(host.drops.load(Ordering::SeqCst), 1);
            }
            assert_eq!(controller.snapshot().state, AssignmentState::Stopping);
        }
    }
}
