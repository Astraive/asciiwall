//! Transactional Apply with expected revisions, newest-wins generations and host-safe commit
//! (WPH-002).
//!
//! [`ApplyTransaction`] layers the saved-assignment revision on top of the generation-ordered
//! [`AssignmentController`]:
//!
//! * [`ApplyTransaction::apply`] rejects a stale `expected_revision` with
//!   [`ApplyError::Conflict`] *before* any side effect: the host is not asked to validate, no
//!   generation is consumed, and in-flight work for the current revision keeps running. A stale UI
//!   therefore cannot overwrite a newer CLI revision.
//! * Each [`ApplyJob`] carries its assignment generation and a [`SettingsFingerprint`]. A newer
//!   Apply, [`ApplyTransaction::cancel`], a settings change, a hard blocker (lock, display off,
//!   host loss) or a stop retires the generation, so a late completion is discarded and releases
//!   its resources; the newest valid request wins regardless of completion order.
//! * Preparation is admitted against an aggregate byte budget that also counts the retained
//!   active presentation, so at most two presentation states (active plus one candidate) are live.
//!   When the cosmetic transition overlap does not fit, the job falls back to an immediate cut.
//! * The saved assignment and revision change only after the candidate is prepared, attached
//!   hidden and switched. An [`AssignmentJournal`] stages the record once resources are ready and
//!   publishes it only after the native switch succeeds; every failure or cancellation aborts the
//!   staged record, so the saved assignment and the old valid wallpaper stay consistent.
//! * Lock, forced and security stops take the immediate safety path; only a healthy user stop may
//!   animate an exit through the optional FX-013 [`TransitionController`].
//!
//! Hosts still validate display/`SurfaceLease` generations inside [`AssignmentHost::switch`]; a
//! hotplug, shell loss or permission loss signal is reported through
//! [`ApplyTransaction::set_blocker`] and cancels dead-surface work.

use ascii_core::{AssignmentId, Generation};

use crate::assignment::{
    ApplyInput, AssignmentController, AssignmentHost, AssignmentSnapshot, Blocker,
    CompletionOutcome, PreparationCompletion, PreparationDispatchError, PreparationJob, ReasonCode,
    ReconciliationOutcome, StopKind, StopToken, SwitchFailure, SwitchResolution, SwitchTransition,
};
use crate::clock::MonoTime;
use crate::transition::{HostHealth, Scene, TransitionController};

/// Digest of the effective settings a job was prepared against.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct SettingsFingerprint(pub [u8; 32]);

/// Byte estimates a candidate declares before preparation starts.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CandidateCost {
    /// Bytes retained by the prepared presentation (source, conversion, atlas, surface frames).
    pub prepared_bytes: u64,
    /// Extra bytes a cosmetic transition overlap needs (blend output); zero for none.
    pub overlap_bytes: u64,
}

/// A candidate assignment submitted for Apply.
pub struct AssignmentDraft<I> {
    /// Assignment identity to commit.
    pub assignment: AssignmentId,
    /// Effective settings the candidate is prepared with.
    pub settings: SettingsFingerprint,
    /// Requested presentation policy; may be downgraded to an immediate cut.
    pub transition: SwitchTransition,
    /// Declared resource cost.
    pub cost: CandidateCost,
    /// Host-specific preparation input.
    pub payload: I,
}

/// Aggregate presentation budget shared by the active and candidate presentation states.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ApplyBudget {
    /// Maximum bytes retained by the active presentation, the candidate and any overlap.
    pub aggregate_bytes: u64,
}

/// The saved (effective) assignment record.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CommittedAssignment {
    /// Committed assignment.
    pub assignment: AssignmentId,
    /// Settings the presentation was prepared with.
    pub settings: SettingsFingerprint,
    /// Saved-assignment revision; strictly increasing per commit.
    pub revision: u64,
    /// Assignment generation that produced this commit.
    pub generation: Generation,
}

/// Two-phase durable record of the saved assignment.
///
/// [`Self::stage`] is called once the candidate's resources are ready and it is attached hidden,
/// before the native switch. Exactly one of [`Self::commit`] or [`Self::abort`] follows for the
/// same revision. `commit` must be an atomic publish of an already staged record (for example a
/// rename) so it cannot fail after a successful stage; a loader that finds only a staged record
/// keeps the previously published one.
pub trait AssignmentJournal {
    /// Durably stages `next` without making it effective.
    ///
    /// # Errors
    /// Any error keeps the old wallpaper and revision; the candidate is discarded.
    fn stage(&mut self, next: &CommittedAssignment) -> Result<(), ReasonCode>;
    /// Publishes the staged record for `revision`.
    fn commit(&mut self, revision: u64);
    /// Discards the staged record for `revision`; the published record stays effective.
    fn abort(&mut self, revision: u64);
}

/// In-memory journal: published plus at most one staged record.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct MemoryJournal {
    published: Option<CommittedAssignment>,
    staged: Option<CommittedAssignment>,
}

impl MemoryJournal {
    /// The effective saved assignment.
    #[must_use]
    pub const fn published(&self) -> Option<CommittedAssignment> {
        self.published
    }

    /// A staged record awaiting commit or abort.
    #[must_use]
    pub const fn staged(&self) -> Option<CommittedAssignment> {
        self.staged
    }
}

impl AssignmentJournal for MemoryJournal {
    fn stage(&mut self, next: &CommittedAssignment) -> Result<(), ReasonCode> {
        self.staged = Some(*next);
        Ok(())
    }

    fn commit(&mut self, revision: u64) {
        if let Some(staged) = self.staged.take_if(|staged| staged.revision == revision) {
            self.published = Some(staged);
        }
    }

    fn abort(&mut self, revision: u64) {
        self.staged.take_if(|staged| staged.revision == revision);
    }
}

/// Journal that keeps nothing; for hosts whose saved assignment lives elsewhere.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoJournal;

impl AssignmentJournal for NoJournal {
    fn stage(&mut self, _next: &CommittedAssignment) -> Result<(), ReasonCode> {
        Ok(())
    }

    fn commit(&mut self, _revision: u64) {}

    fn abort(&mut self, _revision: u64) {}
}

/// Apply admission failures. None of them changes the active wallpaper or the saved revision.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ApplyError {
    /// `expected_revision` is stale. Nothing was validated, cancelled or replaced.
    Conflict {
        /// The current saved revision.
        current_revision: u64,
    },
    /// The candidate was rejected before preparation (validation, blocker, stop, budget).
    Rejected {
        /// Sanitized reason.
        reason: ReasonCode,
        /// The unchanged saved revision.
        current_revision: u64,
    },
    /// The revision counter cannot advance.
    RevisionExhausted,
}

/// How the candidate replaces the active presentation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OverlapMode {
    /// No active presentation: the candidate appears directly.
    Entrance,
    /// The requested transition overlap fits the aggregate budget.
    Overlap,
    /// The overlap does not fit (or none was requested); the candidate replaces without delay.
    Cut,
}

/// An admitted Apply ready for dispatch on a worker.
pub struct ApplyJob<I> {
    preparation: PreparationJob<I>,
    expected_revision: u64,
    settings: SettingsFingerprint,
    overlap: OverlapMode,
}

impl<I> ApplyJob<I> {
    /// Assignment generation captured at admission.
    #[must_use]
    pub const fn generation(&self) -> Generation {
        self.preparation.generation()
    }

    /// Revision this job expects to replace.
    #[must_use]
    pub const fn expected_revision(&self) -> u64 {
        self.expected_revision
    }

    /// Settings fingerprint captured at admission.
    #[must_use]
    pub const fn settings(&self) -> SettingsFingerprint {
        self.settings
    }

    /// Admitted overlap policy.
    #[must_use]
    pub const fn overlap(&self) -> OverlapMode {
        self.overlap
    }

    /// Runs preparation without blocking on another in-flight preparation.
    ///
    /// # Errors
    /// `Busy` returns this job for retry; `Cancelled` means a newer request, cancellation or stop
    /// retired it before the host was called.
    pub fn try_execute<H>(
        self,
        host: &mut H,
    ) -> Result<ApplyCompletion<H::Prepared>, ApplyDispatchError<I>>
    where
        H: AssignmentHost<Input = I>,
    {
        let Self {
            preparation,
            expected_revision,
            settings,
            overlap,
        } = self;
        match preparation.try_execute(host) {
            Ok(inner) => Ok(ApplyCompletion {
                inner,
                expected_revision,
                settings,
            }),
            Err(PreparationDispatchError::Busy(preparation)) => {
                Err(ApplyDispatchError::Busy(Self {
                    preparation,
                    expected_revision,
                    settings,
                    overlap,
                }))
            }
            Err(PreparationDispatchError::Cancelled) => Err(ApplyDispatchError::Cancelled),
        }
    }
}

/// Dispatch could not start.
pub enum ApplyDispatchError<I> {
    /// Another preparation still holds the single preparation slot.
    Busy(ApplyJob<I>),
    /// The job was superseded or cancelled before preparation started.
    Cancelled,
}

impl<I> core::fmt::Debug for ApplyDispatchError<I> {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Busy(_) => formatter.write_str("Busy"),
            Self::Cancelled => formatter.write_str("Cancelled"),
        }
    }
}

/// Result of a dispatched preparation, carried back to the serialized transaction.
pub struct ApplyCompletion<P> {
    inner: PreparationCompletion<P>,
    expected_revision: u64,
    settings: SettingsFingerprint,
}

impl<P> ApplyCompletion<P> {
    /// Generation captured by the originating job.
    #[must_use]
    pub const fn generation(&self) -> Generation {
        self.inner.generation()
    }
}

/// Outcome of completing an Apply.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ApplyOutcome {
    /// The candidate is presented and saved.
    Committed(CommittedAssignment),
    /// The completion was superseded, cancelled or prepared with stale settings; its resources
    /// were released and nothing changed.
    Discarded {
        /// The unchanged saved revision.
        current_revision: u64,
    },
    /// Preparation, attachment, staging or switching failed; the old wallpaper and revision stay.
    Failed {
        /// Sanitized reason.
        reason: ReasonCode,
        /// The unchanged saved revision.
        current_revision: u64,
    },
    /// The host lost the previous presentation too; nothing is presented. The saved revision is
    /// unchanged so recovery re-applies the last saved assignment.
    PreviousInvalidated {
        /// Sanitized reason.
        reason: ReasonCode,
        /// The unchanged saved revision.
        current_revision: u64,
    },
    /// The native effect is unknown; call [`ApplyTransaction::reconcile`].
    Indeterminate {
        /// Sanitized reason.
        reason: ReasonCode,
        /// The unchanged saved revision.
        current_revision: u64,
    },
}

/// Stop plan returned to the host lifecycle.
#[derive(Debug, Eq, PartialEq)]
pub struct StopPlan {
    /// Token to acknowledge once the host has detached.
    pub token: StopToken,
    /// True only for a healthy user stop whose exit animation was admitted.
    pub animated: bool,
    /// Transition scenes to release immediately.
    pub released: Vec<Scene>,
}

/// Counters for audit and tests.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TransactionStats {
    /// Applies rejected for a stale expected revision.
    pub conflicts: u64,
    /// Admitted Applies.
    pub admitted: u64,
    /// Commits.
    pub committed: u64,
    /// Completions discarded as stale.
    pub discarded: u64,
    /// Failed completions.
    pub failed: u64,
    /// Admissions downgraded to a cut by the overlap budget.
    pub cut_fallbacks: u64,
}

#[derive(Clone, Copy, Debug)]
struct Pending {
    generation: Generation,
    assignment: AssignmentId,
    settings: SettingsFingerprint,
    expected_revision: u64,
    prepared_bytes: u64,
}

/// Serialized Apply transaction owner for one display assignment.
pub struct ApplyTransaction<A> {
    controller: AssignmentController<A>,
    budget: ApplyBudget,
    revision: u64,
    committed: Option<CommittedAssignment>,
    active_bytes: u64,
    pending: Option<Pending>,
    /// Revision staged with the journal while the native outcome is indeterminate.
    staged: Option<(CommittedAssignment, u64)>,
    stats: TransactionStats,
}

impl<A> ApplyTransaction<A> {
    /// Creates an unloaded transaction at revision zero.
    #[must_use]
    pub fn new(budget: ApplyBudget) -> Self {
        Self::resume_from(budget, None)
    }

    /// Creates an unloaded transaction whose revision continues from a published record, so
    /// revisions stay monotonic across restarts. No presentation is active until an Apply.
    #[must_use]
    pub fn resume_from(budget: ApplyBudget, published: Option<CommittedAssignment>) -> Self {
        Self {
            controller: AssignmentController::new(),
            budget,
            revision: published.map_or(0, |record| record.revision),
            committed: published,
            active_bytes: 0,
            pending: None,
            staged: None,
            stats: TransactionStats::default(),
        }
    }

    /// Current saved revision.
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// Current saved assignment record.
    #[must_use]
    pub const fn committed(&self) -> Option<CommittedAssignment> {
        self.committed
    }

    /// Lifecycle snapshot of the underlying controller.
    #[must_use]
    pub const fn snapshot(&self) -> AssignmentSnapshot {
        self.controller.snapshot()
    }

    /// The active presentation resource, unless its ownership is indeterminate.
    #[must_use]
    pub fn active_resource(&self) -> Option<&A> {
        self.controller.active_resource()
    }

    /// Generation of the Apply currently admitted and not yet completed.
    #[must_use]
    pub fn pending_generation(&self) -> Option<Generation> {
        self.pending.map(|pending| pending.generation)
    }

    /// Bytes charged to the active presentation.
    #[must_use]
    pub const fn active_bytes(&self) -> u64 {
        self.active_bytes
    }

    /// Audit counters.
    #[must_use]
    pub const fn stats(&self) -> TransactionStats {
        self.stats
    }

    /// Admits a candidate against `expected_revision`.
    ///
    /// The revision check runs first and has no side effects. Budget admission follows, then the
    /// host's bounded validation; an invalid candidate keeps both the active presentation and any
    /// older valid in-flight Apply. On success the previous in-flight Apply is retired.
    ///
    /// # Errors
    /// [`ApplyError::Conflict`] for a stale revision, [`ApplyError::Rejected`] for budget,
    /// validation, stop or blocker rejection, [`ApplyError::RevisionExhausted`] at `u64::MAX`.
    pub fn apply<H>(
        &mut self,
        candidate: AssignmentDraft<H::Input>,
        expected_revision: u64,
        host: &mut H,
    ) -> Result<ApplyJob<H::Input>, ApplyError>
    where
        H: AssignmentHost<Active = A>,
    {
        if expected_revision != self.revision {
            self.stats.conflicts = self.stats.conflicts.saturating_add(1);
            return Err(ApplyError::Conflict {
                current_revision: self.revision,
            });
        }
        if self.revision == u64::MAX {
            return Err(ApplyError::RevisionExhausted);
        }
        let reject = |reason| ApplyError::Rejected {
            reason,
            current_revision: expected_revision,
        };
        let cost = candidate.cost;
        let retained = self
            .active_bytes
            .checked_add(cost.prepared_bytes)
            .ok_or(reject(ReasonCode::BudgetExceeded))?;
        if retained > self.budget.aggregate_bytes {
            return Err(reject(ReasonCode::BudgetExceeded));
        }
        let has_active = self.controller.active_resource().is_some();
        let overlap = if !has_active {
            OverlapMode::Entrance
        } else if candidate.transition == SwitchTransition::UserRequested
            && retained
                .checked_add(cost.overlap_bytes)
                .is_some_and(|total| total <= self.budget.aggregate_bytes)
        {
            OverlapMode::Overlap
        } else {
            OverlapMode::Cut
        };
        let transition = if overlap == OverlapMode::Cut {
            SwitchTransition::Immediate
        } else {
            candidate.transition
        };
        let preparation = self
            .controller
            .request(
                ApplyInput {
                    assignment: candidate.assignment,
                    transition,
                    payload: candidate.payload,
                },
                host,
            )
            .map_err(reject)?;
        if overlap == OverlapMode::Cut
            && has_active
            && candidate.transition == SwitchTransition::UserRequested
        {
            self.stats.cut_fallbacks = self.stats.cut_fallbacks.saturating_add(1);
        }
        self.stats.admitted = self.stats.admitted.saturating_add(1);
        self.pending = Some(Pending {
            generation: preparation.generation(),
            assignment: candidate.assignment,
            settings: candidate.settings,
            expected_revision,
            prepared_bytes: cost.prepared_bytes,
        });
        Ok(ApplyJob {
            preparation,
            expected_revision,
            settings: candidate.settings,
            overlap,
        })
    }

    /// Cancels the in-flight Apply. Its late completion is discarded; the old wallpaper and saved
    /// revision are untouched. Returns false when nothing was pending.
    pub fn cancel(&mut self) -> bool {
        if self.pending.is_none() || !self.controller.cancel_request() {
            return false;
        }
        self.pending = None;
        true
    }

    /// Reports the current effective settings; an in-flight job prepared with other settings is
    /// cancelled so it cannot commit stale output. Returns true when a job was cancelled.
    pub fn settings_changed(&mut self, current: SettingsFingerprint) -> bool {
        if self
            .pending
            .is_some_and(|pending| pending.settings != current)
        {
            return self.cancel();
        }
        false
    }

    /// Tracks a blocker. Lock, display off, suspend and host loss cancel in-flight preparation.
    pub fn set_blocker(&mut self, blocker: Blocker, present: bool) {
        self.controller.set_blocker(blocker, present);
        self.forget_retired_pending();
    }

    /// Lock or suspend: tracks the blocker and takes the transition safety path immediately,
    /// skipping any cosmetic delay. Returns transition scenes to release now.
    pub fn lock(
        &mut self,
        transitions: Option<&mut TransitionController>,
        now: MonoTime,
    ) -> Vec<Scene> {
        self.set_blocker(Blocker::SessionLocked, true);
        transitions.map_or_else(Vec::new, |transitions| transitions.enter_safety(now))
    }

    /// Unlock: clears the lock blocker and leaves the transition safety path.
    pub fn unlock(&mut self, transitions: Option<&mut TransitionController>) {
        self.set_blocker(Blocker::SessionLocked, false);
        if let Some(transitions) = transitions {
            transitions.leave_safety();
        }
    }

    /// Retires an active presentation the host reported lost (exact generation only).
    pub fn invalidate_active(&mut self, generation: Generation) -> bool {
        let invalidated = self.controller.invalidate_active(generation);
        if invalidated {
            self.active_bytes = 0;
            self.forget_retired_pending();
        }
        invalidated
    }

    fn forget_retired_pending(&mut self) {
        let snapshot = self.controller.snapshot();
        if self
            .pending
            .is_some_and(|pending| pending.generation != snapshot.generation)
        {
            self.pending = None;
        }
    }

    /// Completes a dispatched preparation: attaches hidden, stages the saved record, switches and
    /// publishes, or rolls back. Stale, cancelled and stale-settings completions are discarded.
    pub fn complete<H, J>(
        &mut self,
        completion: ApplyCompletion<H::Prepared>,
        host: &mut H,
        journal: &mut J,
    ) -> ApplyOutcome
    where
        H: AssignmentHost<Active = A>,
        J: AssignmentJournal,
    {
        let current_revision = self.revision;
        let pending = match self.pending {
            Some(pending)
                if pending.generation == completion.generation()
                    && pending.expected_revision == completion.expected_revision
                    && pending.settings == completion.settings
                    && pending.expected_revision == current_revision =>
            {
                pending
            }
            _ => {
                drop(completion);
                self.stats.discarded = self.stats.discarded.saturating_add(1);
                return ApplyOutcome::Discarded { current_revision };
            }
        };
        let Some(next_revision) = current_revision.checked_add(1) else {
            return ApplyOutcome::Failed {
                reason: ReasonCode::GenerationExhausted,
                current_revision,
            };
        };
        let record = CommittedAssignment {
            assignment: pending.assignment,
            settings: pending.settings,
            revision: next_revision,
            generation: pending.generation,
        };
        let mut gate = JournalGate {
            host,
            journal,
            record,
            staged: false,
        };
        let outcome = self
            .controller
            .complete_preparation(completion.inner, &mut gate);
        let staged = gate.staged;
        self.pending = None;
        match outcome {
            CompletionOutcome::Committed => {
                self.commit_record(record, pending.prepared_bytes);
                ApplyOutcome::Committed(record)
            }
            CompletionOutcome::Stale => {
                self.stats.discarded = self.stats.discarded.saturating_add(1);
                ApplyOutcome::Discarded { current_revision }
            }
            CompletionOutcome::Failed(reason) => {
                self.stats.failed = self.stats.failed.saturating_add(1);
                ApplyOutcome::Failed {
                    reason,
                    current_revision,
                }
            }
            CompletionOutcome::PreviousInvalidated(reason) => {
                self.active_bytes = 0;
                self.stats.failed = self.stats.failed.saturating_add(1);
                ApplyOutcome::PreviousInvalidated {
                    reason,
                    current_revision,
                }
            }
            CompletionOutcome::Indeterminate(reason) => {
                if staged {
                    self.staged = Some((record, pending.prepared_bytes));
                }
                ApplyOutcome::Indeterminate {
                    reason,
                    current_revision,
                }
            }
        }
    }

    fn commit_record(&mut self, record: CommittedAssignment, prepared_bytes: u64) {
        self.revision = record.revision;
        self.committed = Some(record);
        self.active_bytes = prepared_bytes;
        self.stats.committed = self.stats.committed.saturating_add(1);
    }

    /// Resolves an indeterminate switch. A confirmed candidate publishes its staged record; a
    /// confirmed previous or lost presentation aborts it and keeps the saved revision.
    pub fn reconcile<H, J>(&mut self, host: &mut H, journal: &mut J) -> ReconciliationOutcome
    where
        H: AssignmentHost<Active = A>,
        J: AssignmentJournal,
    {
        let outcome = self.controller.reconcile_switch(host);
        match outcome {
            ReconciliationOutcome::Candidate => {
                if let Some((record, bytes)) = self.staged.take() {
                    journal.commit(record.revision);
                    self.commit_record(record, bytes);
                }
            }
            ReconciliationOutcome::Previous => {
                if let Some((record, _)) = self.staged.take() {
                    journal.abort(record.revision);
                }
            }
            ReconciliationOutcome::Neither => {
                if let Some((record, _)) = self.staged.take() {
                    journal.abort(record.revision);
                }
                self.active_bytes = 0;
            }
            ReconciliationOutcome::NoPending | ReconciliationOutcome::StillIndeterminate => {}
        }
        outcome
    }

    /// Begins a stop. Security and forced stops, and any stop of an unhealthy host, release
    /// transition scenes at once without a cosmetic delay; only a healthy user stop may animate.
    pub fn begin_stop(
        &mut self,
        kind: StopKind,
        health: HostHealth,
        transitions: Option<&mut TransitionController>,
        now: MonoTime,
    ) -> StopPlan {
        let token = self.controller.begin_stop(kind);
        self.pending = None;
        let (animated, released) = match transitions {
            Some(transitions) if kind == StopKind::User && health == HostHealth::Healthy => {
                let exit = transitions.request_exit(health, None, now);
                (exit.animated, exit.released)
            }
            Some(transitions) => (false, transitions.shutdown()),
            None => (false, Vec::new()),
        };
        StopPlan {
            token,
            animated,
            released,
        }
    }

    /// Acknowledges a detached stop. Any staged indeterminate record is aborted; the saved
    /// assignment remains the last published one for the next start.
    pub fn complete_stop<J: AssignmentJournal>(
        &mut self,
        token: StopToken,
        journal: &mut J,
    ) -> bool {
        if !self.controller.complete_stop(token) {
            return false;
        }
        if let Some((record, _)) = self.staged.take() {
            journal.abort(record.revision);
        }
        self.active_bytes = 0;
        true
    }
}

/// Host adapter that stages the saved record between hidden attachment and the native switch.
struct JournalGate<'a, H, J> {
    host: &'a mut H,
    journal: &'a mut J,
    record: CommittedAssignment,
    staged: bool,
}

impl<H, J> AssignmentHost for JournalGate<'_, H, J>
where
    H: AssignmentHost,
    J: AssignmentJournal,
{
    type Input = H::Input;
    type Prepared = H::Prepared;
    type Attached = H::Attached;
    type Active = H::Active;

    fn validate(&mut self, input: &Self::Input) -> Result<(), ReasonCode> {
        self.host.validate(input)
    }

    fn prepare(
        &mut self,
        input: Self::Input,
        cancellation: &ascii_core::CancellationToken,
    ) -> Result<Self::Prepared, ReasonCode> {
        self.host.prepare(input, cancellation)
    }

    fn attach_hidden(&mut self, prepared: Self::Prepared) -> Result<Self::Attached, SwitchFailure> {
        self.host.attach_hidden(prepared)
    }

    fn switch(
        &mut self,
        previous: Option<&Self::Active>,
        attached: Self::Attached,
        transition: SwitchTransition,
    ) -> Result<Self::Active, SwitchFailure> {
        // Resources are ready and attached hidden: stage before anything becomes visible.
        if let Err(reason) = self.journal.stage(&self.record) {
            drop(attached);
            return Err(SwitchFailure::NotSwitched(reason));
        }
        self.staged = true;
        let result = self.host.switch(previous, attached, transition);
        match &result {
            Ok(_) => self.journal.commit(self.record.revision),
            Err(SwitchFailure::Indeterminate(_)) => {}
            Err(_) => self.journal.abort(self.record.revision),
        }
        result
    }

    fn reconcile_switch(
        &mut self,
        previous: Option<&Self::Active>,
    ) -> SwitchResolution<Self::Active> {
        self.host.reconcile_switch(previous)
    }
}
