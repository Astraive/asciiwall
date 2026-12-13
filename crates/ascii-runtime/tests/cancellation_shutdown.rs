//! COR-006: hierarchical cancellation and bounded shutdown.
//!
//! Scenarios from the test plan: cancel an export, revoke observation during a transition, and kill
//! the controller during an output hotplug. A fake monotonic clock drives every grace period.

use std::{
    cell::{Cell, RefCell},
    sync::{
        Arc, Barrier,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread::{self, ThreadId},
};

use ascii_runtime::{
    cancel::{
        CancelError, CancelLevel, CancelReason, CancelScope, CommitOutcome, EventPriority,
        HUNG_WORKER_HEARTBEAT_TIMEOUT_NS, InboxRejection, JobKind, ObservationPermission,
        ObserverRegistry, PriorityInbox, Supervisor, SupervisorPolicy, Termination,
        TerminationCause, WORKER_CANCEL_GRACE_NS,
    },
    clock::MonoTime,
    shutdown::{
        GracePeriods, PhaseOutcome, ResourceLedger, SHUTDOWN_ORDER, ShutdownHost, ShutdownMode,
        ShutdownParticipants, ShutdownPhase, ShutdownSequence, SlotDrain, TrackedGuard,
        TrackedResource, WaitOutcome,
    },
    transition::{Generations, Scene, SceneId, TransitionConfig, TransitionController},
};

const MS: u64 = 1_000_000;

fn at(ms: u64) -> MonoTime {
    MonoTime::from_nanos(ms * MS)
}

struct DropCounter(Arc<AtomicU64>);

impl Drop for DropCounter {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

fn job_chain(kind: JobKind) -> (CancelScope, CancelScope, CancelScope, CancelScope) {
    let app = CancelScope::application();
    let assignment = app.child(CancelLevel::Assignment).unwrap();
    let source = assignment.child(CancelLevel::Source).unwrap();
    let job = source.child(CancelLevel::Job(kind)).unwrap();
    (app, assignment, source, job)
}

#[test]
fn cancelled_export_discards_noninterruptible_output_and_refuses_new_work() {
    let (app, assignment, source, export) = job_chain(JobKind::Export);
    let started = Arc::new(Barrier::new(2));
    let (finish_tx, finish_rx) = mpsc::channel::<()>();
    let drops = Arc::new(AtomicU64::new(0));
    let published = Arc::new(AtomicU64::new(0));

    let worker = {
        let export = export.clone();
        let started = Arc::clone(&started);
        let drops = Arc::clone(&drops);
        let published = Arc::clone(&published);
        thread::spawn(move || {
            started.wait();
            // A small noninterruptible native write: it runs to completion regardless.
            finish_rx.recv().unwrap();
            let encoded = DropCounter(drops);
            export.commit(encoded, |_file| {
                published.fetch_add(1, Ordering::SeqCst);
            })
        })
    };

    started.wait();
    assignment.cancel(CancelReason::Stop);
    finish_tx.send(()).unwrap();
    let outcome = worker.join().unwrap();

    assert_eq!(outcome, CommitOutcome::Discarded(CancelReason::Stop));
    assert_eq!(published.load(Ordering::SeqCst), 0, "no post-cancel commit");
    assert_eq!(drops.load(Ordering::SeqCst), 1, "stale output was dropped");
    for scope in [&assignment, &source, &export] {
        assert_eq!(scope.cancel_reason(), Some(CancelReason::Stop));
        assert_eq!(
            scope.check(),
            Err(CancelError::Cancelled(CancelReason::Stop))
        );
    }
    assert_eq!(
        source
            .child(CancelLevel::Job(JobKind::Conversion))
            .unwrap_err(),
        CancelError::Cancelled(CancelReason::Stop)
    );
    assert_eq!(
        assignment.child(CancelLevel::Source).unwrap_err(),
        CancelError::Cancelled(CancelReason::Stop)
    );
    assert!(!app.is_cancelled(), "cancellation flows down, never up");
    assert_eq!(app.live_children(), 0);
    let stats = app.commit_stats();
    assert_eq!((stats.committed, stats.discarded), (0, 1));
}

#[test]
fn parent_cancellation_reaches_every_level_of_the_hierarchy() {
    let (app, assignment, source, frame) = job_chain(JobKind::Frame);
    let conversion = source.child(CancelLevel::Job(JobKind::Conversion)).unwrap();
    app.cancel(CancelReason::Shutdown);
    for scope in [&app, &assignment, &source, &frame, &conversion] {
        assert!(scope.token().is_cancelled());
        assert_eq!(scope.cancel_reason(), Some(CancelReason::Shutdown));
        assert!(!scope.commit((), |()| ()).is_committed());
    }
    assert!(app.child(CancelLevel::Assignment).is_err());
}

#[test]
fn invalidated_child_generation_supersedes_old_source_but_not_parent() {
    let (_app, assignment, old_source, old_frame) = job_chain(JobKind::Frame);
    assert_eq!(old_source.generation().value(), 0);

    let next = assignment
        .invalidate_children(CancelReason::Superseded)
        .unwrap();
    assert_eq!(next.value(), 1);
    assert_eq!(assignment.child_generation(), next);
    assert!(!assignment.is_cancelled());

    assert_eq!(
        old_frame.commit("old", |frame| frame),
        CommitOutcome::Discarded(CancelReason::Superseded)
    );
    assert!(old_source.child(CancelLevel::Job(JobKind::Frame)).is_err());

    let new_source = assignment.child(CancelLevel::Source).unwrap();
    assert_eq!(new_source.generation(), next);
    let new_frame = new_source.child(CancelLevel::Job(JobKind::Frame)).unwrap();
    assert_eq!(
        new_frame.commit("new", |frame| frame),
        CommitOutcome::Committed("new")
    );
}

#[test]
fn no_descendant_commits_after_cancel_returns_under_contention() {
    let app = CancelScope::application();
    let assignment = app.child(CancelLevel::Assignment).unwrap();
    let committed = Arc::new(AtomicU64::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let ready = Arc::new(Barrier::new(5));
    let workers: Vec<_> = (0..4)
        .map(|_| {
            let source = assignment.child(CancelLevel::Source).unwrap();
            let job = source.child(CancelLevel::Job(JobKind::Conversion)).unwrap();
            let committed = Arc::clone(&committed);
            let stop = Arc::clone(&stop);
            let ready = Arc::clone(&ready);
            thread::spawn(move || {
                ready.wait();
                let mut late_commits = 0_u64;
                while !stop.load(Ordering::SeqCst) {
                    let was_cancelled = job.is_cancelled();
                    if job
                        .commit((), |()| committed.fetch_add(1, Ordering::SeqCst))
                        .is_committed()
                        && was_cancelled
                    {
                        late_commits += 1;
                    }
                }
                late_commits
            })
        })
        .collect();

    ready.wait();
    while committed.load(Ordering::SeqCst) < 64 {
        thread::yield_now();
    }
    app.cancel(CancelReason::Shutdown);
    let at_cancel = committed.load(Ordering::SeqCst);
    for _ in 0..1_000 {
        thread::yield_now();
    }
    stop.store(true, Ordering::SeqCst);
    let late: u64 = workers.into_iter().map(|w| w.join().unwrap()).sum();

    assert_eq!(late, 0);
    assert_eq!(committed.load(Ordering::SeqCst), at_cancel);
    assert!(app.commit_stats().discarded > 0);
}

fn scene(id: u64) -> Scene {
    Scene {
        id: SceneId(id),
        generations: Generations {
            atlas: id,
            device: 1,
            surface: id,
        },
        bytes: 100,
        decoders: 1,
    }
}

#[test]
fn revoking_observation_during_transition_clears_sensitive_history_immediately() {
    let app = CancelScope::application();
    let assignment = app.child(CancelLevel::Assignment).unwrap();
    let observers = ObserverRegistry::new(assignment.clone());
    let pointer = observers
        .subscribe::<(i32, i32)>(ObservationPermission::Pointer, 4)
        .unwrap();
    let window = observers
        .subscribe::<u64>(ObservationPermission::Window, 4)
        .unwrap();
    for position in 0..6 {
        pointer.record((position, -position)).unwrap();
    }
    window.record(7).unwrap();
    assert_eq!(pointer.len(), 4, "history is bounded");
    assert_eq!(pointer.snapshot().first(), Some(&(2, -2)));

    // A cosmetic transition is in flight: an old and a new scene are both active.
    let mut transitions = TransitionController::new(TransitionConfig::new(1_000, 100)).unwrap();
    let first = transitions.begin_apply();
    transitions.cut_in(first, scene(1)).unwrap();
    transitions.candidate_presented(first).unwrap();
    transitions.take_commit(first).unwrap();
    let _ = transitions.tick(at(0));
    let second = transitions.begin_apply();
    transitions.candidate_ready(second, scene(2)).unwrap();
    let states_mid_transition = transitions.active_states();
    assert!(states_mid_transition >= 2);

    assert_eq!(observers.revoke(ObservationPermission::Pointer), 1);

    // Revocation took effect without ticking or finishing the transition.
    assert_eq!(transitions.active_states(), states_mid_transition);
    assert!(pointer.is_empty(), "no sensitive history remains");
    assert_eq!(
        pointer.record((9, 9)),
        Err(CancelError::Cancelled(CancelReason::PermissionRevoked))
    );
    assert!(pointer.is_empty());
    assert_eq!(observers.active(ObservationPermission::Pointer), 0);
    assert_eq!(observers.revoke(ObservationPermission::Pointer), 0);

    // Other permissions are untouched; cancelling their parent clears them too.
    assert_eq!(observers.active(ObservationPermission::Window), 1);
    assert_eq!(window.len(), 1);
    assignment.cancel(CancelReason::Stop);
    assert!(window.is_empty());
    assert!(
        observers
            .subscribe::<u64>(ObservationPermission::Window, 1)
            .is_err()
    );
}

#[test]
fn concurrent_records_never_survive_revocation() {
    let app = CancelScope::application();
    let observers = ObserverRegistry::new(app.clone());
    let history = Arc::new(
        observers
            .subscribe::<u64>(ObservationPermission::Pointer, 16)
            .unwrap(),
    );
    let recorder = {
        let history = Arc::clone(&history);
        thread::spawn(move || {
            let mut sample = 0;
            while history.record(sample).is_ok() {
                sample += 1;
            }
            sample
        })
    };
    while history.is_empty() {
        thread::yield_now();
    }
    assert_eq!(observers.revoke(ObservationPermission::Pointer), 1);
    let recorded = recorder.join().unwrap();
    assert!(recorded > 0);
    assert!(history.is_empty());
}

#[test]
fn stop_outranks_cosmetic_events() {
    #[derive(Debug, Eq, PartialEq)]
    enum Event {
        Stop,
        Revoke,
        Apply,
        Ripple(u32),
    }
    let mut inbox = PriorityInbox::new(4).unwrap();
    for ripple in 0..4 {
        inbox
            .push(EventPriority::Cosmetic, Event::Ripple(ripple))
            .unwrap();
    }
    inbox.push(EventPriority::State, Event::Apply).unwrap();
    inbox
        .push(EventPriority::Revocation, Event::Revoke)
        .unwrap();
    inbox.push(EventPriority::Stop, Event::Stop).unwrap();

    assert!(inbox.stop_pending());
    assert_eq!(
        inbox.push(EventPriority::Cosmetic, Event::Ripple(9)),
        Err(InboxRejection::StopPending(Event::Ripple(9)))
    );
    assert_eq!(inbox.discarded_cosmetic(), 5);
    assert_eq!(inbox.pop(), Some((EventPriority::Stop, Event::Stop)));
    assert_eq!(
        inbox.pop(),
        Some((EventPriority::Revocation, Event::Revoke))
    );
    assert_eq!(inbox.pop(), Some((EventPriority::State, Event::Apply)));
    assert_eq!(inbox.pop(), None);
    inbox
        .push(EventPriority::Cosmetic, Event::Ripple(10))
        .unwrap();
}

#[test]
fn supervisor_terminates_hung_workers_after_documented_timeout() {
    assert_eq!(SupervisorPolicy::DEFAULT.heartbeat_timeout_ns, 2_000 * MS);
    assert_eq!(SupervisorPolicy::DEFAULT.cancel_grace_ns, 500 * MS);
    let (_app, assignment, source, _job) = job_chain(JobKind::Frame);
    let mut supervisor = Supervisor::default();
    let silent_scope = source.child(CancelLevel::Job(JobKind::Conversion)).unwrap();
    let silent = supervisor.register(silent_scope.clone(), at(0));
    let healthy = supervisor.register(
        source.child(CancelLevel::Job(JobKind::Frame)).unwrap(),
        at(0),
    );

    supervisor.heartbeat(healthy, at(1_500)).unwrap();
    assert!(
        supervisor
            .poll(MonoTime::from_nanos(HUNG_WORKER_HEARTBEAT_TIMEOUT_NS))
            .is_empty()
    );
    let hung = supervisor.poll(MonoTime::from_nanos(HUNG_WORKER_HEARTBEAT_TIMEOUT_NS + 1));
    assert_eq!(
        hung,
        [Termination {
            worker: silent,
            cause: TerminationCause::MissedHeartbeat
        }]
    );
    assert_eq!(
        silent_scope.cancel_reason(),
        Some(CancelReason::WorkerTimeout)
    );
    assert!(!silent_scope.commit((), |()| ()).is_committed());
    assert!(supervisor.heartbeat(silent, at(2_001)).is_err());

    // A worker that ignores cancellation gets the cancellation grace, then is terminated.
    let ignoring_scope = assignment.child(CancelLevel::Source).unwrap();
    let ignoring = supervisor.register(ignoring_scope.clone(), at(2_000));
    ignoring_scope.cancel(CancelReason::Stop);
    supervisor.heartbeat(healthy, at(2_100)).unwrap();
    supervisor.heartbeat(ignoring, at(2_100)).unwrap();
    assert!(supervisor.poll(at(2_100)).is_empty());
    assert!(
        supervisor
            .poll(MonoTime::from_nanos(
                2_100 * MS + WORKER_CANCEL_GRACE_NS - 1
            ))
            .is_empty()
    );
    assert_eq!(
        supervisor.poll(MonoTime::from_nanos(2_100 * MS + WORKER_CANCEL_GRACE_NS)),
        [Termination {
            worker: ignoring,
            cause: TerminationCause::IgnoredCancellation
        }]
    );
    assert_eq!(supervisor.active(), 1);
    assert!(supervisor.exited(healthy));
    assert_eq!(supervisor.active(), 0);
}

/// Fake host: time advances only when a phase spends it.
struct FakeHost {
    now: Cell<u64>,
    owner: ThreadId,
    log: RefCell<Vec<&'static str>>,
    export_never_finishes: bool,
    gpu_slot_never_completes: bool,
    overrun_detach_by_ms: u64,
    windows: Vec<TrackedGuard>,
    buffers: Vec<TrackedGuard>,
    worker_resources: Vec<TrackedGuard>,
    ipc: Vec<TrackedGuard>,
    detach_thread: Option<ThreadId>,
    terminated: Vec<Termination>,
    deadlines: Vec<(&'static str, MonoTime)>,
}

impl FakeHost {
    fn new(ledger: &ResourceLedger) -> Self {
        Self {
            now: Cell::new(10_000 * MS),
            owner: thread::current().id(),
            log: RefCell::new(Vec::new()),
            export_never_finishes: false,
            gpu_slot_never_completes: false,
            overrun_detach_by_ms: 0,
            windows: vec![
                ledger.track(TrackedResource::NativeWindow),
                ledger.track(TrackedResource::NativeWindow),
            ],
            buffers: vec![
                ledger.track(TrackedResource::SharedBuffer),
                ledger.track(TrackedResource::SharedBuffer),
                ledger.track(TrackedResource::AtlasPage),
            ],
            worker_resources: vec![
                ledger.track(TrackedResource::Thread),
                ledger.track(TrackedResource::Decoder),
            ],
            ipc: vec![ledger.track(TrackedResource::FileHandle)],
            detach_thread: None,
            terminated: Vec::new(),
            deadlines: Vec::new(),
        }
    }

    fn spend_ms(&self, ms: u64) {
        self.now.set(self.now.get() + ms * MS);
    }

    fn spend_until(&self, deadline: MonoTime) {
        self.now.set(self.now.get().max(deadline.as_nanos()));
    }

    fn log(&self, step: &'static str) {
        self.log.borrow_mut().push(step);
    }
}

impl ShutdownHost for FakeHost {
    fn now(&self) -> MonoTime {
        MonoTime::from_nanos(self.now.get())
    }

    fn stop_accepting_commands(&mut self) {
        self.log("stop-commands");
    }

    fn mark_assignments_stopping(&mut self) {
        self.log("mark-stopping");
    }

    fn wait_for_jobs(&mut self, deadline: MonoTime) -> WaitOutcome {
        self.log("wait-jobs");
        self.deadlines.push(("jobs", deadline));
        if self.export_never_finishes {
            self.spend_until(deadline);
            WaitOutcome::TimedOut
        } else {
            // Cooperative jobs exit and release their thread and decoder.
            self.worker_resources.clear();
            self.spend_ms(5);
            WaitOutcome::Completed
        }
    }

    fn unsubscribe_native_observers(&mut self) {
        self.log("unsubscribe");
    }

    fn request_native_detach(&mut self, deadline: MonoTime) -> WaitOutcome {
        self.log("detach");
        self.deadlines.push(("detach", deadline));
        // The fake owner thread is the thread that created the host.
        self.detach_thread = Some(thread::current().id());
        assert_eq!(self.detach_thread, Some(self.owner));
        self.windows.clear();
        if self.overrun_detach_by_ms > 0 {
            self.spend_until(deadline);
            self.spend_ms(self.overrun_detach_by_ms);
        } else {
            self.spend_ms(20);
        }
        WaitOutcome::Completed
    }

    fn drain_slots(&mut self, deadline: MonoTime) -> SlotDrain {
        self.log("drain");
        self.deadlines.push(("drain", deadline));
        let total = self.buffers.len();
        self.buffers.clear();
        if self.gpu_slot_never_completes {
            // GPU never signals: abandon the in-flight slot at the deadline.
            self.spend_until(deadline);
            SlotDrain {
                drained: total - 1,
                abandoned: 1,
            }
        } else {
            self.spend_ms(1);
            SlotDrain {
                drained: total,
                abandoned: 0,
            }
        }
    }

    fn terminate_worker(&mut self, termination: Termination) {
        self.log("terminate");
        self.terminated.push(termination);
        self.worker_resources.clear();
    }

    fn persist_validated_state(&mut self, deadline: MonoTime) -> WaitOutcome {
        self.log("persist");
        self.deadlines.push(("persist", deadline));
        self.spend_ms(10);
        WaitOutcome::Completed
    }

    fn close_ipc(&mut self) {
        self.log("close-ipc");
        self.ipc.clear();
    }
}

const FULL_LOG: [&str; 9] = [
    "stop-commands",
    "mark-stopping",
    "wait-jobs",
    "unsubscribe",
    "detach",
    "drain",
    "terminate",
    "persist",
    "close-ipc",
];

#[test]
fn normal_shutdown_runs_documented_order_and_returns_to_baseline() {
    let ledger = ResourceLedger::new();
    let baseline = ledger.snapshot();
    let app = CancelScope::application();
    let assignment = app.child(CancelLevel::Assignment).unwrap();
    let export = assignment
        .child(CancelLevel::Source)
        .unwrap()
        .child(CancelLevel::Job(JobKind::Export))
        .unwrap();
    let observers = ObserverRegistry::new(app.clone());
    let pointer = observers
        .subscribe::<u32>(ObservationPermission::Pointer, 2)
        .unwrap();
    pointer.record(1).unwrap();
    let mut supervisor = Supervisor::default();
    let mut host = FakeHost::new(&ledger);
    let _worker = supervisor.register(export.clone(), host.now());

    let report = ShutdownSequence::new(ShutdownMode::Normal).run(
        &mut host,
        ShutdownParticipants {
            root: &app,
            observers: Some(&observers),
            supervisor: &mut supervisor,
            ledger: Some((&ledger, baseline)),
        },
    );

    let phases: Vec<_> = report.phases.iter().map(|record| record.phase).collect();
    assert_eq!(phases, SHUTDOWN_ORDER);
    assert_eq!(*host.log.borrow(), FULL_LOG);
    assert!(report.phases.iter().all(|record| matches!(
        record.outcome,
        PhaseOutcome::Completed | PhaseOutcome::TimedOut
    )));
    assert_eq!(report.cancelled_jobs, 1);
    assert_eq!(report.stopped_observers, 1);
    assert!(pointer.is_empty());
    assert_eq!(export.cancel_reason(), Some(CancelReason::Shutdown));
    assert!(!export.commit((), |()| ()).is_committed());
    assert!(app.is_cancelled());
    assert_eq!(report.terminated_workers.len(), 1);
    assert_eq!(
        report.terminated_workers[0].cause,
        TerminationCause::Shutdown
    );
    assert!(report.within_budget());
    assert!(report.returned_to_baseline(), "leaks: {:?}", report.leaks);
    assert_eq!(ledger.snapshot(), baseline);
}

#[test]
fn logout_never_waits_for_export_or_gpu_completion() {
    let ledger = ResourceLedger::new();
    let baseline = ledger.snapshot();
    let app = CancelScope::application();
    let export = app
        .child(CancelLevel::Assignment)
        .unwrap()
        .child(CancelLevel::Source)
        .unwrap()
        .child(CancelLevel::Job(JobKind::Export))
        .unwrap();
    let mut supervisor = Supervisor::default();
    let mut host = FakeHost::new(&ledger);
    host.export_never_finishes = true;
    let _exporter = supervisor.register(export, host.now());
    host.gpu_slot_never_completes = true;
    let start = host.now();

    let report = ShutdownSequence::new(ShutdownMode::Logout).run(
        &mut host,
        ShutdownParticipants {
            root: &app,
            observers: None,
            supervisor: &mut supervisor,
            ledger: Some((&ledger, baseline)),
        },
    );

    let grace = GracePeriods::LOGOUT;
    assert_eq!(grace.export_ns, 0);
    let jobs_deadline = host.deadlines[0];
    assert_eq!(jobs_deadline.0, "jobs");
    assert_eq!(
        jobs_deadline.1.as_nanos(),
        start.as_nanos() + grace.job_cancel_ns,
        "export finalization gets no extra time on logout"
    );
    let cancel_jobs = report.phase(ShutdownPhase::CancelJobs).unwrap();
    assert_eq!(cancel_jobs.outcome, PhaseOutcome::TimedOut);
    let drain = report.phase(ShutdownPhase::DrainSlots).unwrap();
    assert_eq!(drain.outcome, PhaseOutcome::TimedOut);
    assert_eq!(
        drain.finished.as_nanos() - drain.started.as_nanos(),
        grace.slot_drain_ns + grace.gpu_completion_ns
    );
    assert_eq!(report.slots.abandoned, 1);
    assert_eq!(host.log.borrow().as_slice(), &FULL_LOG);
    assert_eq!(report.terminated_workers.len(), 1);
    assert!(report.within_budget());
    assert!(report.elapsed_ns() <= 2_000 * MS);
    assert!(report.returned_to_baseline(), "leaks: {:?}", report.leaks);
}

#[test]
fn overrunning_host_is_recorded_and_later_deadlines_stay_within_total() {
    let ledger = ResourceLedger::new();
    let app = CancelScope::application();
    let mut supervisor = Supervisor::default();
    let mut host = FakeHost::new(&ledger);
    host.overrun_detach_by_ms = 2_000;
    let start = host.now();

    let report = ShutdownSequence::new(ShutdownMode::Logout).run(
        &mut host,
        ShutdownParticipants {
            root: &app,
            observers: None,
            supervisor: &mut supervisor,
            ledger: None,
        },
    );

    assert_eq!(
        report.phase(ShutdownPhase::DetachNative).unwrap().outcome,
        PhaseOutcome::Overran
    );
    let end = start.as_nanos() + GracePeriods::LOGOUT.total_ns;
    for (_, deadline) in &host.deadlines {
        assert!(deadline.as_nanos() <= end);
    }
    assert!(
        !report.within_budget(),
        "a misbehaving host is reported, not hidden"
    );
    assert!(report.leaks.is_empty());
}

#[test]
fn controller_killed_during_hotplug_bounds_exit_and_returns_to_baseline() {
    let ledger = ResourceLedger::new();
    let baseline = ledger.snapshot();
    let app = CancelScope::application();
    let assignment = app.child(CancelLevel::Assignment).unwrap();
    let observers = ObserverRegistry::new(assignment.clone());
    let window_history = observers
        .subscribe::<u64>(ObservationPermission::Window, 8)
        .unwrap();
    window_history.record(42).unwrap();

    // Hotplug: a new output's source and first frame are being prepared by a worker that will
    // never exit on its own.
    let hotplug_source = assignment.child(CancelLevel::Source).unwrap();
    let hotplug_frame = hotplug_source
        .child(CancelLevel::Job(JobKind::Frame))
        .unwrap();
    let mut supervisor = Supervisor::default();
    let mut host = FakeHost::new(&ledger);
    let hung = supervisor.register(hotplug_frame.clone(), host.now());

    // Controller channel drops: the host shuts down on its own.
    let report = ShutdownSequence::new(ShutdownMode::ControllerLost).run(
        &mut host,
        ShutdownParticipants {
            root: &app,
            observers: Some(&observers),
            supervisor: &mut supervisor,
            ledger: Some((&ledger, baseline)),
        },
    );

    // The hung worker finishes its frame late; it is never published.
    assert_eq!(
        hotplug_frame.commit("frame for new output", |frame| frame),
        CommitOutcome::Discarded(CancelReason::ControllerLost)
    );
    assert!(window_history.is_empty());
    assert_eq!(
        host.terminated,
        [Termination {
            worker: hung,
            cause: TerminationCause::Shutdown
        }]
    );
    assert_eq!(host.detach_thread, Some(host.owner));
    assert_eq!(
        report.phase(ShutdownPhase::PersistState).unwrap().outcome,
        PhaseOutcome::Skipped
    );
    assert!(!host.log.borrow().contains(&"persist"));
    assert_eq!(host.log.borrow().last(), Some(&"close-ipc"));
    assert!(report.within_budget());
    assert!(report.elapsed_ns() <= GracePeriods::CONTROLLER_LOST.total_ns);
    assert!(report.returned_to_baseline(), "leaks: {:?}", report.leaks);
    assert_eq!(supervisor.active(), 0);
}

#[test]
fn leak_is_reported_when_a_resource_outlives_shutdown() {
    let ledger = ResourceLedger::new();
    let baseline = ledger.snapshot();
    let leaked_atlas = ledger.track(TrackedResource::AtlasPage);
    let app = CancelScope::application();
    let mut supervisor = Supervisor::default();
    let mut host = FakeHost::new(&ledger);
    let report = ShutdownSequence::new(ShutdownMode::Normal).run(
        &mut host,
        ShutdownParticipants {
            root: &app,
            observers: None,
            supervisor: &mut supervisor,
            ledger: Some((&ledger, baseline)),
        },
    );
    assert!(!report.returned_to_baseline());
    assert_eq!(report.leaks.len(), 1);
    assert_eq!(report.leaks[0].resource, TrackedResource::AtlasPage);
    drop(leaked_atlas);
}
