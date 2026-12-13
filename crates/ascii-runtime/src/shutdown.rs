//! Bounded, ordered shutdown and diagnostic resource baselines (COR-006).
//!
//! [`ShutdownSequence`] runs the documented sequence: stop accepting commands, mark assignments
//! stopping, cancel jobs, unsubscribe observers, request native detach on the owner thread, drain
//! or abandon in-flight slots, terminate unresponsive workers, persist already validated state, and
//! close IPC. Each waiting phase receives a deadline from [`GracePeriods`]; the whole sequence is
//! bounded by [`GracePeriods::total_ns`]. Logout and controller loss never wait for export
//! finalization, and GPU completion waits are short and bounded in every mode.
//!
//! The sequence calls a [`ShutdownHost`] for native work. A host MUST return from each waiting call
//! by its deadline (abandoning work if needed); the sequence records any overrun and shortens later
//! deadlines so the remaining budget is never exceeded by the sequence itself. Workers that ignore
//! cancellation are reported by the [`Supervisor`] and terminated by the host.
//!
//! [`ResourceLedger`] counts owned native windows, threads, decoders, shared buffers, atlas pages,
//! and file handles so diagnostic builds and tests can prove that shutdown returns every count to
//! its captured baseline.
//!
//! [`WallpaperOwnership`] (PWR-004) governs the operating system's static wallpaper on exit: a
//! normal exit destroys only AsciiWall's own surfaces, and restores a prior static wallpaper only
//! when AsciiWall changed it, the user consented, and the setting still holds what AsciiWall wrote.

use std::{
    fmt,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use crate::{
    cancel::{
        CancelLevel, CancelReason, CancelScope, ObserverRegistry, Supervisor, Termination,
        TerminationCause,
    },
    clock::MonoTime,
};

const NANOS_PER_MILLI: u64 = 1_000_000;

/// Why the process is shutting down.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ShutdownMode {
    /// User-requested exit. A short out-transition may already have run.
    Normal,
    /// Session logout or operating-system shutdown. Cleanup must not delay the session.
    Logout,
    /// The host lost its controller channel; it leaves the desktop safe without persisting.
    ControllerLost,
}

impl ShutdownMode {
    /// The cancellation reason recorded on cancelled scopes.
    #[must_use]
    pub const fn cancel_reason(self) -> CancelReason {
        match self {
            Self::Normal => CancelReason::Shutdown,
            Self::Logout => CancelReason::Logout,
            Self::ControllerLost => CancelReason::ControllerLost,
        }
    }
}

/// Documented grace periods, in nanoseconds of [`MonoTime`].
///
/// | Phase budget              | Normal  | Logout | Controller lost |
/// |---------------------------|---------|--------|-----------------|
/// | Job cancellation          | 500 ms  | 200 ms | 200 ms          |
/// | Export finalization       | 1000 ms | 0      | 0               |
/// | Native detach             | 1000 ms | 500 ms | 500 ms          |
/// | Slot drain                | 250 ms  | 100 ms | 100 ms          |
/// | GPU completion            | 500 ms  | 100 ms | 100 ms          |
/// | Worker termination        | 500 ms  | 200 ms | 200 ms          |
/// | Persist validated state   | 1000 ms | 500 ms | skipped         |
/// | Total sequence            | 5000 ms | 2000 ms| 1500 ms         |
/// | Resource baseline         | 5000 ms | 2000 ms| 1500 ms         |
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GracePeriods {
    /// Wait for cancelled jobs to quiesce.
    pub job_cancel_ns: u64,
    /// Additional wait for an export to finalize its file; zero abandons it.
    pub export_ns: u64,
    /// Wait for the native owner thread to detach surfaces.
    pub native_detach_ns: u64,
    /// Wait for in-flight shared-buffer slots to drain.
    pub slot_drain_ns: u64,
    /// Additional wait for GPU completion of in-flight slots before abandoning them.
    pub gpu_completion_ns: u64,
    /// Time allowed for terminating unresponsive workers.
    pub worker_termination_ns: u64,
    /// Wait for persisting already validated state.
    pub persist_ns: u64,
    /// Upper bound for the whole sequence.
    pub total_ns: u64,
    /// Time from shutdown start by which owned resources must be back at baseline.
    pub resource_baseline_ns: u64,
}

const fn ms(value: u64) -> u64 {
    value * NANOS_PER_MILLI
}

impl GracePeriods {
    /// Normal exit.
    pub const NORMAL: Self = Self {
        job_cancel_ns: ms(500),
        export_ns: ms(1_000),
        native_detach_ns: ms(1_000),
        slot_drain_ns: ms(250),
        gpu_completion_ns: ms(500),
        worker_termination_ns: ms(500),
        persist_ns: ms(1_000),
        total_ns: ms(5_000),
        resource_baseline_ns: ms(5_000),
    };

    /// Logout or operating-system shutdown: no export wait and short GPU wait.
    pub const LOGOUT: Self = Self {
        job_cancel_ns: ms(200),
        export_ns: 0,
        native_detach_ns: ms(500),
        slot_drain_ns: ms(100),
        gpu_completion_ns: ms(100),
        worker_termination_ns: ms(200),
        persist_ns: ms(500),
        total_ns: ms(2_000),
        resource_baseline_ns: ms(2_000),
    };

    /// Controller loss: like logout, without persistence (the controller owns saved state).
    pub const CONTROLLER_LOST: Self = Self {
        job_cancel_ns: ms(200),
        export_ns: 0,
        native_detach_ns: ms(500),
        slot_drain_ns: ms(100),
        gpu_completion_ns: ms(100),
        worker_termination_ns: ms(200),
        persist_ns: 0,
        total_ns: ms(1_500),
        resource_baseline_ns: ms(1_500),
    };

    /// Returns the documented periods for `mode`.
    #[must_use]
    pub const fn for_mode(mode: ShutdownMode) -> Self {
        match mode {
            ShutdownMode::Normal => Self::NORMAL,
            ShutdownMode::Logout => Self::LOGOUT,
            ShutdownMode::ControllerLost => Self::CONTROLLER_LOST,
        }
    }

    /// Sum of every per-phase budget.
    #[must_use]
    pub const fn phase_sum_ns(&self) -> u64 {
        self.job_cancel_ns
            .saturating_add(self.export_ns)
            .saturating_add(self.native_detach_ns)
            .saturating_add(self.slot_drain_ns)
            .saturating_add(self.gpu_completion_ns)
            .saturating_add(self.worker_termination_ns)
            .saturating_add(self.persist_ns)
    }

    /// Returns whether the per-phase budgets fit in the total and baseline bounds.
    #[must_use]
    pub const fn is_consistent(&self) -> bool {
        self.phase_sum_ns() <= self.total_ns && self.total_ns <= self.resource_baseline_ns
    }
}

/// One step of the shutdown sequence, in execution order.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum ShutdownPhase {
    /// Refuse new commands.
    StopCommands,
    /// Mark assignments stopping so no new apply or transition starts.
    MarkStopping,
    /// Cancel assignment/source/job scopes and wait (bounded) for jobs to quiesce.
    CancelJobs,
    /// Cancel observers and clear their sensitive history.
    UnsubscribeObservers,
    /// Detach native surfaces on their owner thread.
    DetachNative,
    /// Drain or abandon in-flight shared-buffer slots.
    DrainSlots,
    /// Terminate workers that did not exit.
    TerminateWorkers,
    /// Persist state that was already validated.
    PersistState,
    /// Close IPC channels and controller resources.
    CloseIpc,
}

/// The documented phase order.
pub const SHUTDOWN_ORDER: [ShutdownPhase; 9] = [
    ShutdownPhase::StopCommands,
    ShutdownPhase::MarkStopping,
    ShutdownPhase::CancelJobs,
    ShutdownPhase::UnsubscribeObservers,
    ShutdownPhase::DetachNative,
    ShutdownPhase::DrainSlots,
    ShutdownPhase::TerminateWorkers,
    ShutdownPhase::PersistState,
    ShutdownPhase::CloseIpc,
];

/// Result of a bounded host wait.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WaitOutcome {
    /// The work finished before the deadline.
    Completed,
    /// The deadline passed; the work was abandoned.
    TimedOut,
}

/// Result of draining in-flight shared-buffer slots.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SlotDrain {
    /// Slots whose completion was acknowledged and released.
    pub drained: usize,
    /// Slots abandoned (generation-invalidated) after their deadline.
    pub abandoned: usize,
}

/// Outcome recorded for each phase.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PhaseOutcome {
    /// The phase finished within its budget.
    Completed,
    /// The phase reached its deadline and abandoned remaining work.
    TimedOut,
    /// The host returned after the phase deadline.
    Overran,
    /// The phase does not apply in this mode.
    Skipped,
}

/// Diagnostic record of one phase.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PhaseRecord {
    /// The phase.
    pub phase: ShutdownPhase,
    /// Host time when the phase started.
    pub started: MonoTime,
    /// Host time when the phase finished.
    pub finished: MonoTime,
    /// The deadline given to the host, if the phase waits.
    pub deadline: Option<MonoTime>,
    /// What happened.
    pub outcome: PhaseOutcome,
}

/// Native and controller work performed during shutdown.
///
/// Every method is called once, in [`SHUTDOWN_ORDER`]. Methods given a deadline MUST return by it,
/// abandoning unfinished work, so logout is never held up by export or GPU completion.
pub trait ShutdownHost {
    /// Monotonic host time.
    fn now(&self) -> MonoTime;
    /// Stop accepting commands from UI and IPC.
    fn stop_accepting_commands(&mut self);
    /// Mark every assignment stopping.
    fn mark_assignments_stopping(&mut self);
    /// Wait until cancelled jobs (including export) have stopped, or the deadline passes.
    fn wait_for_jobs(&mut self, deadline: MonoTime) -> WaitOutcome;
    /// Unsubscribe native observer callbacks. Histories are already cleared by the registry.
    fn unsubscribe_native_observers(&mut self);
    /// Detach native surfaces. The host MUST run detach on each surface's native owner thread
    /// (marshalling to it if needed) and return by the deadline.
    fn request_native_detach(&mut self, deadline: MonoTime) -> WaitOutcome;
    /// Release acknowledged slots and abandon the rest by the deadline.
    fn drain_slots(&mut self, deadline: MonoTime) -> SlotDrain;
    /// Terminate one unresponsive worker process or thread.
    fn terminate_worker(&mut self, termination: Termination);
    /// Persist already validated state by the deadline. Not called on controller loss.
    fn persist_validated_state(&mut self, deadline: MonoTime) -> WaitOutcome;
    /// Close IPC channels and controller resources.
    fn close_ipc(&mut self);
}

/// The runtime objects a shutdown cancels.
pub struct ShutdownParticipants<'a> {
    /// The application root scope. It is cancelled when the sequence ends.
    pub root: &'a CancelScope,
    /// Observer registry, if this process runs observers.
    pub observers: Option<&'a ObserverRegistry>,
    /// Worker supervisor.
    pub supervisor: &'a mut Supervisor,
    /// Resource ledger and the baseline it must return to, if diagnostics are enabled.
    pub ledger: Option<(&'a ResourceLedger, ResourceSnapshot)>,
}

impl fmt::Debug for ShutdownParticipants<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ShutdownParticipants")
            .field("root", self.root)
            .finish_non_exhaustive()
    }
}

/// What a shutdown did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ShutdownReport {
    /// The mode.
    pub mode: ShutdownMode,
    /// The periods that bounded it.
    pub grace: GracePeriods,
    /// Host time when the sequence started.
    pub started: MonoTime,
    /// Host time when the sequence finished.
    pub finished: MonoTime,
    /// One record per phase, in execution order.
    pub phases: Vec<PhaseRecord>,
    /// Job scopes cancelled.
    pub cancelled_jobs: usize,
    /// Observers stopped.
    pub stopped_observers: usize,
    /// Slot drain result.
    pub slots: SlotDrain,
    /// Workers the host was told to terminate.
    pub terminated_workers: Vec<Termination>,
    /// Resources above baseline when the sequence ended (empty when none or not tracked).
    pub leaks: Vec<ResourceLeak>,
}

impl ShutdownReport {
    /// Elapsed host time.
    #[must_use]
    pub fn elapsed_ns(&self) -> u64 {
        self.finished
            .as_nanos()
            .saturating_sub(self.started.as_nanos())
    }

    /// Returns whether the sequence finished within its total budget.
    #[must_use]
    pub fn within_budget(&self) -> bool {
        self.elapsed_ns() <= self.grace.total_ns
    }

    /// Returns whether every tracked resource was back at baseline within the documented grace.
    #[must_use]
    pub fn returned_to_baseline(&self) -> bool {
        self.leaks.is_empty() && self.elapsed_ns() <= self.grace.resource_baseline_ns
    }

    /// Returns the record for `phase`.
    #[must_use]
    pub fn phase(&self, phase: ShutdownPhase) -> Option<&PhaseRecord> {
        self.phases.iter().find(|record| record.phase == phase)
    }
}

/// A one-shot, bounded shutdown.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ShutdownSequence {
    mode: ShutdownMode,
    grace: GracePeriods,
}

impl ShutdownSequence {
    /// Creates a sequence with the documented periods for `mode`.
    #[must_use]
    pub const fn new(mode: ShutdownMode) -> Self {
        Self {
            mode,
            grace: GracePeriods::for_mode(mode),
        }
    }

    /// Creates a sequence with custom periods. Inconsistent periods fall back to the documented
    /// ones so a misconfiguration cannot unbound shutdown.
    #[must_use]
    pub const fn with_grace(mode: ShutdownMode, grace: GracePeriods) -> Self {
        Self {
            mode,
            grace: if grace.is_consistent() {
                grace
            } else {
                GracePeriods::for_mode(mode)
            },
        }
    }

    /// Returns the mode.
    #[must_use]
    pub const fn mode(&self) -> ShutdownMode {
        self.mode
    }

    /// Returns the periods in effect.
    #[must_use]
    pub const fn grace(&self) -> GracePeriods {
        self.grace
    }

    /// Runs every phase in [`SHUTDOWN_ORDER`] and cancels the root scope.
    pub fn run(
        self,
        host: &mut dyn ShutdownHost,
        participants: ShutdownParticipants<'_>,
    ) -> ShutdownReport {
        let reason = self.mode.cancel_reason();
        let started = host.now();
        let end = started.as_nanos().saturating_add(self.grace.total_ns);
        let mut run = PhaseRunner {
            host,
            phases: Vec::with_capacity(SHUTDOWN_ORDER.len()),
            end,
        };
        let ShutdownParticipants {
            root,
            observers,
            supervisor,
            ledger,
        } = participants;

        run.instant(ShutdownPhase::StopCommands, |host| {
            host.stop_accepting_commands();
        });
        run.instant(ShutdownPhase::MarkStopping, |host| {
            host.mark_assignments_stopping();
        });

        let mut cancelled_jobs = 0;
        let job_budget = self
            .grace
            .job_cancel_ns
            .saturating_add(self.grace.export_ns);
        run.waiting(ShutdownPhase::CancelJobs, job_budget, |host, deadline| {
            cancelled_jobs = root.cancel_children(reason, |level| level != CancelLevel::Observer);
            host.wait_for_jobs(deadline)
        });

        let mut stopped_observers = 0;
        run.instant(ShutdownPhase::UnsubscribeObservers, |host| {
            stopped_observers = observers.map_or(0, |registry| registry.unsubscribe_all(reason));
            stopped_observers += root.cancel_children(reason, |_| true);
            host.unsubscribe_native_observers();
        });

        run.waiting(
            ShutdownPhase::DetachNative,
            self.grace.native_detach_ns,
            |host, deadline| host.request_native_detach(deadline),
        );

        let mut slots = SlotDrain::default();
        let drain_budget = self
            .grace
            .slot_drain_ns
            .saturating_add(self.grace.gpu_completion_ns);
        run.waiting(ShutdownPhase::DrainSlots, drain_budget, |host, deadline| {
            slots = host.drain_slots(deadline);
            if slots.abandoned == 0 {
                WaitOutcome::Completed
            } else {
                WaitOutcome::TimedOut
            }
        });

        let mut terminated_workers = Vec::new();
        run.waiting(
            ShutdownPhase::TerminateWorkers,
            self.grace.worker_termination_ns,
            |host, _deadline| {
                // Every job was cancelled and given its grace in CancelJobs: whatever is still
                // registered is unresponsive.
                let now = host.now();
                terminated_workers = supervisor.poll(now);
                terminated_workers
                    .extend(supervisor.terminate_remaining(TerminationCause::Shutdown));
                for termination in &terminated_workers {
                    host.terminate_worker(*termination);
                }
                if terminated_workers.is_empty() {
                    WaitOutcome::Completed
                } else {
                    WaitOutcome::TimedOut
                }
            },
        );

        if self.mode == ShutdownMode::ControllerLost {
            run.skip(ShutdownPhase::PersistState);
        } else {
            run.waiting(
                ShutdownPhase::PersistState,
                self.grace.persist_ns,
                |host, deadline| host.persist_validated_state(deadline),
            );
        }

        run.instant(ShutdownPhase::CloseIpc, |host| host.close_ipc());
        root.cancel(reason);

        let finished = run.host.now();
        let leaks = ledger.map_or_else(Vec::new, |(ledger, baseline)| {
            ledger.snapshot().leaks_against(&baseline)
        });
        ShutdownReport {
            mode: self.mode,
            grace: self.grace,
            started,
            finished,
            phases: run.phases,
            cancelled_jobs,
            stopped_observers,
            slots,
            terminated_workers,
            leaks,
        }
    }
}

struct PhaseRunner<'h> {
    host: &'h mut dyn ShutdownHost,
    phases: Vec<PhaseRecord>,
    end: u64,
}

impl PhaseRunner<'_> {
    fn instant(&mut self, phase: ShutdownPhase, step: impl FnOnce(&mut dyn ShutdownHost)) {
        let started = self.host.now();
        step(&mut *self.host);
        let finished = self.host.now();
        self.phases.push(PhaseRecord {
            phase,
            started,
            finished,
            deadline: None,
            outcome: PhaseOutcome::Completed,
        });
    }

    fn waiting(
        &mut self,
        phase: ShutdownPhase,
        budget_ns: u64,
        step: impl FnOnce(&mut dyn ShutdownHost, MonoTime) -> WaitOutcome,
    ) {
        let started = self.host.now();
        // Never hand out a deadline beyond the total budget, even after earlier overruns.
        let deadline =
            MonoTime::from_nanos(started.as_nanos().saturating_add(budget_ns).min(self.end));
        let waited = step(&mut *self.host, deadline);
        let finished = self.host.now();
        let outcome = if finished > deadline {
            PhaseOutcome::Overran
        } else if waited == WaitOutcome::TimedOut {
            PhaseOutcome::TimedOut
        } else {
            PhaseOutcome::Completed
        };
        self.phases.push(PhaseRecord {
            phase,
            started,
            finished,
            deadline: Some(deadline),
            outcome,
        });
    }

    fn skip(&mut self, phase: ShutdownPhase) {
        let now = self.host.now();
        self.phases.push(PhaseRecord {
            phase,
            started: now,
            finished: now,
            deadline: None,
            outcome: PhaseOutcome::Skipped,
        });
    }
}

/// A resource class tracked by the diagnostic ledger.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum TrackedResource {
    /// Owned native window.
    NativeWindow,
    /// Owned thread.
    Thread,
    /// Decoder instance.
    Decoder,
    /// Shared-buffer slot or mapped region.
    SharedBuffer,
    /// Glyph atlas page.
    AtlasPage,
    /// Open file handle.
    FileHandle,
}

const TRACKED_COUNT: usize = 6;

/// Every tracked resource class.
pub const TRACKED_RESOURCES: [TrackedResource; TRACKED_COUNT] = [
    TrackedResource::NativeWindow,
    TrackedResource::Thread,
    TrackedResource::Decoder,
    TrackedResource::SharedBuffer,
    TrackedResource::AtlasPage,
    TrackedResource::FileHandle,
];

const fn resource_index(resource: TrackedResource) -> usize {
    match resource {
        TrackedResource::NativeWindow => 0,
        TrackedResource::Thread => 1,
        TrackedResource::Decoder => 2,
        TrackedResource::SharedBuffer => 3,
        TrackedResource::AtlasPage => 4,
        TrackedResource::FileHandle => 5,
    }
}

/// Shared diagnostic counts of owned resources. Clones share the counts.
#[derive(Clone, Debug, Default)]
pub struct ResourceLedger {
    counts: Arc<[AtomicU64; TRACKED_COUNT]>,
}

impl ResourceLedger {
    /// Creates an empty ledger.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Counts one owned resource until the returned guard drops.
    #[must_use = "dropping the guard immediately releases the tracked resource"]
    pub fn track(&self, resource: TrackedResource) -> TrackedGuard {
        self.counts[resource_index(resource)].fetch_add(1, Ordering::AcqRel);
        TrackedGuard {
            counts: Arc::clone(&self.counts),
            resource,
        }
    }

    /// Captures the current counts.
    #[must_use]
    pub fn snapshot(&self) -> ResourceSnapshot {
        ResourceSnapshot {
            counts: TRACKED_RESOURCES
                .map(|resource| self.counts[resource_index(resource)].load(Ordering::Acquire)),
        }
    }
}

/// RAII registration of one owned resource in a [`ResourceLedger`].
#[derive(Debug)]
pub struct TrackedGuard {
    counts: Arc<[AtomicU64; TRACKED_COUNT]>,
    resource: TrackedResource,
}

impl TrackedGuard {
    /// Returns the tracked class.
    #[must_use]
    pub fn resource(&self) -> TrackedResource {
        self.resource
    }
}

impl Drop for TrackedGuard {
    fn drop(&mut self) {
        self.counts[resource_index(self.resource)].fetch_sub(1, Ordering::AcqRel);
    }
}

/// Counts captured from a [`ResourceLedger`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ResourceSnapshot {
    counts: [u64; TRACKED_COUNT],
}

impl ResourceSnapshot {
    /// Returns the count for `resource`.
    #[must_use]
    pub const fn count(&self, resource: TrackedResource) -> u64 {
        self.counts[resource_index(resource)]
    }

    /// Returns every class above `baseline`.
    #[must_use]
    pub fn leaks_against(&self, baseline: &Self) -> Vec<ResourceLeak> {
        TRACKED_RESOURCES
            .into_iter()
            .filter_map(|resource| {
                let current = self.count(resource);
                let expected = baseline.count(resource);
                (current > expected).then_some(ResourceLeak {
                    resource,
                    baseline: expected,
                    current,
                })
            })
            .collect()
    }
}

/// A resource class above its baseline.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ResourceLeak {
    /// The class.
    pub resource: TrackedResource,
    /// The baseline count.
    pub baseline: u64,
    /// The count observed.
    pub current: u64,
}

// ---------------------------------------------------------------------------------------------
// Static wallpaper ownership on exit (PWR-004)
// ---------------------------------------------------------------------------------------------

/// Largest accepted static wallpaper observation, in UTF-8 bytes.
pub const MAX_WALLPAPER_REVISION_BYTES: usize = 4096;

/// An observation of the operating system's static wallpaper setting (path plus any revision the
/// platform exposes). Equality means "unchanged since observed".
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct WallpaperRevision(String);

impl WallpaperRevision {
    /// Validates a bounded observation. An empty string is valid (no wallpaper / solid colour).
    ///
    /// # Errors
    ///
    /// Returns [`WallpaperError::Invalid`] for oversized or control-character text.
    pub fn new(value: impl Into<String>) -> Result<Self, WallpaperError> {
        let value = value.into();
        if value.len() > MAX_WALLPAPER_REVISION_BYTES || value.chars().any(char::is_control) {
            return Err(WallpaperError::Invalid);
        }
        Ok(Self(value))
    }

    /// The observed value.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Native access to the operating system's static wallpaper setting.
pub trait StaticWallpaperHost {
    /// Reads the current static wallpaper setting.
    ///
    /// # Errors
    ///
    /// Returns [`WallpaperError`] when the setting cannot be read.
    fn observe(&mut self) -> Result<WallpaperRevision, WallpaperError>;
    /// Writes the static wallpaper setting.
    ///
    /// # Errors
    ///
    /// Returns [`WallpaperError`] when the setting cannot be written.
    fn write(&mut self, value: &WallpaperRevision) -> Result<(), WallpaperError>;
}

/// Static wallpaper failures.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WallpaperError {
    /// The observation is oversized or malformed.
    Invalid,
    /// The platform denied access.
    Denied,
    /// The setting is unavailable in this session.
    Unavailable,
    /// Any other platform failure, with a bounded description.
    Unknown(String),
}

impl fmt::Display for WallpaperError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid => formatter.write_str("invalid static wallpaper observation"),
            Self::Denied => formatter.write_str("static wallpaper access denied"),
            Self::Unavailable => formatter.write_str("static wallpaper setting unavailable"),
            Self::Unknown(detail) => write!(formatter, "static wallpaper access failed: {detail}"),
        }
    }
}

impl std::error::Error for WallpaperError {}

/// Record of whether AsciiWall changed the OS static wallpaper, and what restoring it may do.
///
/// Destroying AsciiWall's own surfaces always reveals whatever background the OS shows; this
/// record only governs the optional *restore* write. A restore requires all of: AsciiWall itself
/// changed the setting ([`Self::record_change`]), the user explicitly consented to restoration,
/// the exit is a normal user exit, and the setting still holds exactly what AsciiWall wrote. A
/// newer external choice always wins.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WallpaperOwnership {
    change: Option<OwnedChange>,
    restore_consent: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct OwnedChange {
    prior: WallpaperRevision,
    written: WallpaperRevision,
}

/// Why an exit leaves the OS wallpaper setting alone.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum WallpaperKeepReason {
    /// AsciiWall never changed the setting.
    NeverChanged,
    /// The user did not consent to restoration.
    NoRestoreConsent,
    /// The setting no longer holds what AsciiWall wrote; the newer choice wins.
    ExternalChange,
    /// Logout, shutdown, or controller loss takes the immediate safety path; no restore write.
    ImmediateSafetyPath,
    /// The setting could not be observed, so ownership cannot be proven.
    ObservationUnavailable,
}

/// What the exit did to the OS wallpaper setting.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WallpaperExitOutcome {
    /// No write was made.
    Kept(WallpaperKeepReason),
    /// The prior wallpaper was restored.
    Restored(WallpaperRevision),
}

impl WallpaperOwnership {
    /// No change recorded and no consent.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records that AsciiWall replaced `prior` with `written`. If a change is already recorded, the
    /// original prior value is kept so restoration returns to the user's own choice.
    pub fn record_change(&mut self, prior: WallpaperRevision, written: WallpaperRevision) {
        let prior = self.change.take().map_or(prior, |change| change.prior);
        self.change = Some(OwnedChange { prior, written });
    }

    /// Sets explicit user consent to restore the prior wallpaper on normal exit.
    pub fn set_restore_consent(&mut self, consent: bool) {
        self.restore_consent = consent;
    }

    /// Whether AsciiWall has a recorded change.
    #[must_use]
    pub fn changed(&self) -> bool {
        self.change.is_some()
    }

    /// Decides the exit action without touching the host when no write could be allowed.
    fn precheck(&self, mode: ShutdownMode) -> Result<&OwnedChange, WallpaperKeepReason> {
        let Some(change) = &self.change else {
            return Err(WallpaperKeepReason::NeverChanged);
        };
        if mode != ShutdownMode::Normal {
            return Err(WallpaperKeepReason::ImmediateSafetyPath);
        }
        if !self.restore_consent {
            return Err(WallpaperKeepReason::NoRestoreConsent);
        }
        Ok(change)
    }

    /// Runs the exit step: observes the setting and restores the prior wallpaper only when every
    /// ownership condition holds. A setting AsciiWall never changed is never read or written.
    ///
    /// The observation and write are two native calls; an external change landing between them
    /// cannot be excluded by this policy. Forced termination, crashes, and OS shutdown may skip this
    /// step entirely, so restoration is never guaranteed.
    ///
    /// # Errors
    ///
    /// Returns the host's write error. Observation failures keep the setting instead.
    pub fn finish_on_exit(
        &mut self,
        mode: ShutdownMode,
        host: &mut dyn StaticWallpaperHost,
    ) -> Result<WallpaperExitOutcome, WallpaperError> {
        let change = match self.precheck(mode) {
            Ok(change) => change.clone(),
            Err(reason) => return Ok(WallpaperExitOutcome::Kept(reason)),
        };
        let Ok(observed) = host.observe() else {
            return Ok(WallpaperExitOutcome::Kept(
                WallpaperKeepReason::ObservationUnavailable,
            ));
        };
        if observed != change.written {
            // The user (or another program) chose a newer wallpaper: forget ownership.
            self.change = None;
            return Ok(WallpaperExitOutcome::Kept(
                WallpaperKeepReason::ExternalChange,
            ));
        }
        host.write(&change.prior)?;
        self.change = None;
        Ok(WallpaperExitOutcome::Restored(change.prior))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn documented_periods_are_consistent_and_logout_skips_export() {
        for mode in [
            ShutdownMode::Normal,
            ShutdownMode::Logout,
            ShutdownMode::ControllerLost,
        ] {
            let grace = GracePeriods::for_mode(mode);
            assert!(grace.is_consistent(), "{mode:?}");
        }
        assert_eq!(GracePeriods::LOGOUT.export_ns, 0);
        assert_eq!(GracePeriods::CONTROLLER_LOST.export_ns, 0);
        const {
            assert!(
                GracePeriods::LOGOUT.gpu_completion_ns < GracePeriods::NORMAL.gpu_completion_ns
            );
        }
    }

    #[test]
    fn inconsistent_custom_periods_fall_back() {
        let unbounded = GracePeriods {
            export_ns: u64::MAX,
            ..GracePeriods::LOGOUT
        };
        assert_eq!(
            ShutdownSequence::with_grace(ShutdownMode::Logout, unbounded).grace(),
            GracePeriods::LOGOUT
        );
    }

    #[test]
    fn ledger_guards_return_to_baseline() {
        let ledger = ResourceLedger::new();
        let baseline = ledger.snapshot();
        let window = ledger.track(TrackedResource::NativeWindow);
        let handle = ledger.track(TrackedResource::FileHandle);
        let leaks = ledger.snapshot().leaks_against(&baseline);
        assert_eq!(leaks.len(), 2);
        assert_eq!(window.resource(), TrackedResource::NativeWindow);
        drop((window, handle));
        assert!(ledger.snapshot().leaks_against(&baseline).is_empty());
    }
}
