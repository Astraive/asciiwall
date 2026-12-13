//! WPH-002 transactional Apply: expected revisions, newest-wins generations, two live
//! presentation states, journal rollback and the immediate safety path.

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc::{Receiver, SyncSender, sync_channel},
    },
    thread,
    time::Duration,
};

use ascii_core::{AssignmentId, CancellationToken};
use ascii_runtime::{
    ApplyBudget, ApplyCompletion, ApplyDispatchError, ApplyError, ApplyJob, ApplyOutcome,
    ApplyTransaction, AssignmentDraft, AssignmentHost, AssignmentJournal, AssignmentState, Blocker,
    CandidateCost, CommittedAssignment, MemoryJournal, OverlapMode, ReasonCode,
    ReconciliationOutcome, SettingsFingerprint, StopKind, SwitchFailure, SwitchResolution,
    SwitchTransition,
    clock::MonoTime,
    transition::{
        Generations, HostHealth, MidTransitionPolicy, Scene, SceneId, TransitionConfig,
        TransitionController,
    },
};

fn id(value: u8) -> AssignmentId {
    AssignmentId::new([value; 16]).expect("nonzero assignment id")
}

const SETTINGS: SettingsFingerprint = SettingsFingerprint([7; 32]);
const BUDGET: ApplyBudget = ApplyBudget {
    aggregate_bytes: 1_000,
};

/// Counts live presentation states: prepared, attached hidden and active resources.
#[derive(Clone, Default)]
struct Live {
    now: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
}

impl Live {
    fn acquire(&self) -> Token {
        let now = self.now.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(now, Ordering::SeqCst);
        Token(self.clone())
    }

    fn current(&self) -> usize {
        self.now.load(Ordering::SeqCst)
    }

    fn peak(&self) -> usize {
        self.peak.load(Ordering::SeqCst)
    }
}

struct Token(Live);

impl Drop for Token {
    fn drop(&mut self) {
        self.0.now.fetch_sub(1, Ordering::SeqCst);
    }
}

struct Prepared {
    id: u8,
    /// Display lease generation the candidate was prepared for.
    lease: u64,
    _token: Token,
}

struct Attached {
    id: u8,
    lease: u64,
    _token: Token,
}

struct Active {
    id: u8,
    transition: SwitchTransition,
    _token: Token,
}

#[derive(Clone, Copy)]
struct Input {
    id: u8,
    invalid: bool,
}

#[derive(Default)]
struct Host {
    live: Live,
    validate_calls: usize,
    prepare_failure: Option<ReasonCode>,
    attach_failure: Option<SwitchFailure>,
    switch_failure: Option<SwitchFailure>,
    resolution: Option<u8>,
    held: Option<Attached>,
    /// Current display lease generation; a hotplug bumps it.
    lease: u64,
    gate: Option<(SyncSender<u8>, Receiver<()>)>,
}

impl AssignmentHost for Host {
    type Input = Input;
    type Prepared = Prepared;
    type Attached = Attached;
    type Active = Active;

    fn validate(&mut self, input: &Input) -> Result<(), ReasonCode> {
        self.validate_calls += 1;
        if input.invalid {
            Err(ReasonCode::InvalidAssignment)
        } else {
            Ok(())
        }
    }

    fn prepare(
        &mut self,
        input: Input,
        cancellation: &CancellationToken,
    ) -> Result<Prepared, ReasonCode> {
        // Intermediate resources are owned for the whole preparation and released on failure.
        let token = self.live.acquire();
        if let Some((started, release)) = &self.gate {
            started.send(input.id).expect("coordinator alive");
            release
                .recv_timeout(Duration::from_secs(10))
                .expect("preparation resumed");
        }
        if cancellation.is_cancelled() {
            return Err(ReasonCode::ApplyCancelled);
        }
        if let Some(reason) = self.prepare_failure {
            return Err(reason);
        }
        Ok(Prepared {
            id: input.id,
            lease: self.lease,
            _token: token,
        })
    }

    fn attach_hidden(&mut self, prepared: Prepared) -> Result<Attached, SwitchFailure> {
        if let Some(failure) = self.attach_failure {
            return Err(failure);
        }
        Ok(Attached {
            id: prepared.id,
            lease: prepared.lease,
            _token: prepared._token,
        })
    }

    fn switch(
        &mut self,
        _previous: Option<&Active>,
        attached: Attached,
        transition: SwitchTransition,
    ) -> Result<Active, SwitchFailure> {
        // Validate the lease generation before presenting: a hotplug retired the surface.
        if attached.lease != self.lease {
            return Err(SwitchFailure::NotSwitched(ReasonCode::HostUnavailable));
        }
        if let Some(failure) = self.switch_failure {
            if matches!(failure, SwitchFailure::Indeterminate(_)) {
                self.held = Some(attached);
            }
            return Err(failure);
        }
        Ok(Active {
            id: attached.id,
            transition,
            _token: attached._token,
        })
    }

    fn reconcile_switch(&mut self, _previous: Option<&Active>) -> SwitchResolution<Active> {
        match self.resolution {
            None => SwitchResolution::Indeterminate,
            Some(0) => {
                self.held = None;
                SwitchResolution::Previous
            }
            Some(1) => {
                let attached = self.held.take().expect("held candidate");
                SwitchResolution::Candidate(Active {
                    id: attached.id,
                    transition: SwitchTransition::Immediate,
                    _token: attached._token,
                })
            }
            Some(_) => {
                self.held = None;
                SwitchResolution::Neither
            }
        }
    }
}

fn draft(value: u8) -> AssignmentDraft<Input> {
    draft_with(value, 100, 0, SwitchTransition::UserRequested)
}

fn draft_with(
    value: u8,
    prepared_bytes: u64,
    overlap_bytes: u64,
    transition: SwitchTransition,
) -> AssignmentDraft<Input> {
    AssignmentDraft {
        assignment: id(value),
        settings: SETTINGS,
        transition,
        cost: CandidateCost {
            prepared_bytes,
            overlap_bytes,
        },
        payload: Input {
            id: value,
            invalid: false,
        },
    }
}

fn run(
    tx: &mut ApplyTransaction<Active>,
    host: &mut Host,
    journal: &mut MemoryJournal,
    value: u8,
) -> ApplyOutcome {
    let revision = tx.revision();
    let job = tx.apply(draft(value), revision, host).expect("admitted");
    let completion = job.try_execute(host).expect("dispatched");
    tx.complete(completion, host, journal)
}

fn active_id(tx: &ApplyTransaction<Active>) -> Option<u8> {
    tx.active_resource().map(|active| active.id)
}

fn installed() -> (ApplyTransaction<Active>, Host, MemoryJournal) {
    let mut tx = ApplyTransaction::new(BUDGET);
    let mut host = Host::default();
    let mut journal = MemoryJournal::default();
    let outcome = run(&mut tx, &mut host, &mut journal, 1);
    assert!(matches!(outcome, ApplyOutcome::Committed(record) if record.revision == 1));
    (tx, host, journal)
}

#[test]
fn commit_advances_revision_and_publishes_the_saved_record() {
    let (tx, host, journal) = installed();
    let record = tx.committed().expect("committed");
    assert_eq!(record.assignment, id(1));
    assert_eq!(record.settings, SETTINGS);
    assert_eq!(tx.revision(), 1);
    assert_eq!(journal.published(), Some(record));
    assert_eq!(journal.staged(), None);
    assert_eq!(active_id(&tx), Some(1));
    assert_eq!(tx.active_bytes(), 100);
    assert_eq!(host.live.current(), 1);
}

#[test]
fn stale_expected_revision_conflicts_without_side_effects() {
    let (mut tx, mut host, mut journal) = installed();
    // An in-flight Apply for the current revision.
    let job = tx.apply(draft(2), 1, &mut host).expect("admitted");
    let generation = tx.snapshot().generation;
    let validations = host.validate_calls;

    let conflict = tx.apply(draft(3), 0, &mut host).err();
    assert_eq!(
        conflict,
        Some(ApplyError::Conflict {
            current_revision: 1
        })
    );
    assert_eq!(
        host.validate_calls, validations,
        "conflict must not validate"
    );
    assert_eq!(
        tx.snapshot().generation,
        generation,
        "conflict must not retire work"
    );
    assert_eq!(tx.stats().conflicts, 1);

    // The in-flight job for the current revision still commits.
    let completion = job.try_execute(&mut host).expect("dispatched");
    let outcome = tx.complete(completion, &mut host, &mut journal);
    assert!(matches!(outcome, ApplyOutcome::Committed(record) if record.assignment == id(2)));
    assert_eq!(tx.revision(), 2);
}

#[test]
fn stale_ui_cannot_overwrite_a_newer_cli_revision() {
    let (mut tx, mut host, mut journal) = installed();
    let ui_seen = tx.revision();
    // CLI applies first against the same revision and commits.
    let cli = tx
        .apply(draft(5), ui_seen, &mut host)
        .expect("cli admitted");
    let completion = cli.try_execute(&mut host).expect("dispatched");
    assert!(matches!(
        tx.complete(completion, &mut host, &mut journal),
        ApplyOutcome::Committed(_)
    ));
    // The UI's stale view is rejected with the current revision.
    let ui = tx.apply(draft(6), ui_seen, &mut host).err();
    assert_eq!(
        ui,
        Some(ApplyError::Conflict {
            current_revision: 2
        })
    );
    assert_eq!(active_id(&tx), Some(5));
    assert_eq!(journal.published().map(|r| r.assignment), Some(id(5)));
}

#[test]
fn bad_candidate_keeps_old_wallpaper_revision_and_in_flight_work() {
    let (mut tx, mut host, mut journal) = installed();
    let valid = tx.apply(draft(2), 1, &mut host).expect("admitted");
    let mut bad = draft(3);
    bad.payload.invalid = true;
    assert_eq!(
        tx.apply(bad, 1, &mut host).err(),
        Some(ApplyError::Rejected {
            reason: ReasonCode::InvalidAssignment,
            current_revision: 1,
        })
    );
    assert_eq!(active_id(&tx), Some(1));
    assert_eq!(tx.revision(), 1);
    // The older valid preparation was not invalidated by the bad candidate.
    let completion = valid.try_execute(&mut host).expect("dispatched");
    assert!(matches!(
        tx.complete(completion, &mut host, &mut journal),
        ApplyOutcome::Committed(record) if record.assignment == id(2)
    ));
}

#[test]
fn decoder_font_and_gpu_preparation_failures_keep_old_wallpaper_and_revision() {
    for reason in [
        ReasonCode::DecoderFailed,
        ReasonCode::FontUnavailable,
        ReasonCode::GpuPreparationFailed,
    ] {
        let (mut tx, mut host, mut journal) = installed();
        let published = journal.published();
        host.prepare_failure = Some(reason);
        let outcome = run(&mut tx, &mut host, &mut journal, 2);
        assert_eq!(
            outcome,
            ApplyOutcome::Failed {
                reason,
                current_revision: 1
            }
        );
        assert_eq!(
            active_id(&tx),
            Some(1),
            "{reason:?} must keep the old wallpaper"
        );
        assert_eq!(tx.revision(), 1);
        assert_eq!(tx.committed().map(|r| r.assignment), Some(id(1)));
        assert_eq!(journal.published(), published);
        assert_eq!(journal.staged(), None);
        assert_eq!(
            host.live.current(),
            1,
            "failed preparation released its resources"
        );
        // The old wallpaper can still be replaced afterwards.
        host.prepare_failure = None;
        assert!(matches!(
            run(&mut tx, &mut host, &mut journal, 3),
            ApplyOutcome::Committed(record) if record.revision == 2
        ));
    }
}

#[test]
fn attach_and_switch_failures_roll_back_the_staged_record() {
    let (mut tx, mut host, mut journal) = installed();
    host.attach_failure = Some(SwitchFailure::NotSwitched(ReasonCode::AttachmentFailed));
    assert!(matches!(
        run(&mut tx, &mut host, &mut journal, 2),
        ApplyOutcome::Failed {
            reason: ReasonCode::AttachmentFailed,
            ..
        }
    ));
    host.attach_failure = None;
    host.switch_failure = Some(SwitchFailure::NotSwitched(ReasonCode::SwitchFailed));
    assert!(matches!(
        run(&mut tx, &mut host, &mut journal, 3),
        ApplyOutcome::Failed {
            reason: ReasonCode::SwitchFailed,
            ..
        }
    ));
    assert_eq!(
        journal.staged(),
        None,
        "a failed switch aborts the staged record"
    );
    assert_eq!(journal.published().map(|r| r.revision), Some(1));
    assert_eq!(active_id(&tx), Some(1));
    assert_eq!(host.live.current(), 1);
}

struct FailingJournal(MemoryJournal);

impl AssignmentJournal for FailingJournal {
    fn stage(&mut self, _next: &CommittedAssignment) -> Result<(), ReasonCode> {
        Err(ReasonCode::PersistenceFailed)
    }
    fn commit(&mut self, revision: u64) {
        self.0.commit(revision);
    }
    fn abort(&mut self, revision: u64) {
        self.0.abort(revision);
    }
}

#[test]
fn journal_staging_failure_never_reveals_the_candidate() {
    let (mut tx, mut host, journal) = installed();
    let mut failing = FailingJournal(journal);
    let job = tx.apply(draft(2), 1, &mut host).expect("admitted");
    let completion = job.try_execute(&mut host).expect("dispatched");
    assert_eq!(
        tx.complete(completion, &mut host, &mut failing),
        ApplyOutcome::Failed {
            reason: ReasonCode::PersistenceFailed,
            current_revision: 1
        }
    );
    assert_eq!(active_id(&tx), Some(1));
    assert_eq!(failing.0.published().map(|r| r.assignment), Some(id(1)));
    assert_eq!(host.live.current(), 1, "unrevealed candidate released");
}

#[test]
fn cancelled_apply_keeps_old_wallpaper_before_and_during_preparation() {
    let (mut tx, mut host, mut journal) = installed();
    // Cancelled before dispatch: the host is never called.
    let job = tx.apply(draft(2), 1, &mut host).expect("admitted");
    assert!(tx.cancel());
    assert!(!tx.cancel(), "nothing left to cancel");
    assert!(matches!(
        job.try_execute(&mut host),
        Err(ApplyDispatchError::Cancelled)
    ));
    assert_eq!(tx.snapshot().state, AssignmentState::Running);

    // Cancelled while preparation runs on a worker: the late completion is discarded.
    let (started_tx, started) = sync_channel(1);
    let (release, release_rx) = sync_channel(1);
    let mut worker = Host {
        live: host.live.clone(),
        gate: Some((started_tx, release_rx)),
        ..Host::default()
    };
    let job = tx.apply(draft(3), 1, &mut host).expect("admitted");
    let handle = thread::spawn(move || {
        let completion = job.try_execute(&mut worker).ok();
        (completion, worker)
    });
    assert_eq!(started.recv().expect("started"), 3);
    assert!(tx.cancel());
    release.send(()).expect("release");
    let (completion, _worker) = handle.join().expect("worker joined");
    let completion = completion.expect("dispatched before cancellation");
    assert_eq!(
        tx.complete(completion, &mut host, &mut journal),
        ApplyOutcome::Discarded {
            current_revision: 1
        }
    );
    assert_eq!(active_id(&tx), Some(1));
    assert_eq!(tx.revision(), 1);
    assert_eq!(host.live.current(), 1);
}

type Worker = thread::JoinHandle<(Option<ApplyCompletion<Prepared>>, Host)>;

fn spawn(job: ApplyJob<Input>, live: &Live) -> (Worker, Receiver<u8>, SyncSender<()>) {
    let (started_tx, started) = sync_channel(1);
    let (release, release_rx) = sync_channel(1);
    let mut worker = Host {
        live: live.clone(),
        gate: Some((started_tx, release_rx)),
        ..Host::default()
    };
    let handle = thread::spawn(move || {
        let completion = job.try_execute(&mut worker).ok();
        (completion, worker)
    });
    (handle, started, release)
}

#[test]
fn rapid_apply_abc_with_out_of_order_completions_commits_only_the_newest() {
    let (mut tx, mut host, mut journal) = installed();
    let live = host.live.clone();

    // A starts preparing on a worker.
    let a = tx.apply(draft(0xA), 1, &mut host).expect("A admitted");
    let (a_worker, a_started, a_release) = spawn(a, &live);
    assert_eq!(a_started.recv().expect("A started"), 0xA);

    // B and C arrive while A is still running; each supersedes the previous one.
    let b = tx.apply(draft(0xB), 1, &mut host).expect("B admitted");
    let c = tx.apply(draft(0xC), 1, &mut host).expect("C admitted");
    assert!(b.generation() < c.generation());
    // B was superseded before it could start.
    assert!(matches!(
        b.try_execute(&mut host),
        Err(ApplyDispatchError::Cancelled)
    ));
    // C cannot start while A's stale resources are still held: at most two live states.
    let c = match c.try_execute(&mut host) {
        Err(ApplyDispatchError::Busy(c)) => c,
        Err(ApplyDispatchError::Cancelled) => panic!("C is the newest request"),
        Ok(_) => panic!("C must wait for A's slot"),
    };
    assert!(live.peak() <= 2, "peak {} live states", live.peak());

    // A completes late (after C was requested): it is discarded and releases its resources.
    a_release.send(()).expect("release A");
    let (a_completion, _) = a_worker.join().expect("A joined");
    if let Some(a_completion) = a_completion {
        assert_eq!(
            tx.complete(a_completion, &mut host, &mut journal),
            ApplyOutcome::Discarded {
                current_revision: 1
            }
        );
    }
    assert_eq!(live.current(), 1, "only the old wallpaper remains live");

    // C, the newest valid request, now runs and commits exactly once.
    let (c_worker, c_started, c_release) = spawn(c, &live);
    assert_eq!(c_started.recv().expect("C started"), 0xC);
    c_release.send(()).expect("release C");
    let (c_completion, _) = c_worker.join().expect("C joined");
    let outcome = tx.complete(c_completion.expect("C prepared"), &mut host, &mut journal);
    assert!(
        matches!(outcome, ApplyOutcome::Committed(record) if record.assignment == id(0xC) && record.revision == 2)
    );
    assert_eq!(active_id(&tx), Some(0xC));
    assert_eq!(journal.published().map(|r| r.assignment), Some(id(0xC)));
    assert_eq!(live.current(), 1, "old wallpaper retired after the switch");
    assert!(live.peak() <= 2, "peak {} live states", live.peak());
    let stats = tx.stats();
    assert_eq!(stats.committed, 2, "the initial install and C");
    assert_eq!(stats.admitted, 4, "install, A, B and C");
}

#[test]
fn completion_arriving_after_a_newer_commit_cannot_override_it() {
    let (mut tx, mut host, mut journal) = installed();
    let live = host.live.clone();
    let old = tx.apply(draft(2), 1, &mut host).expect("admitted");
    let (worker, started, release) = spawn(old, &live);
    started.recv().expect("started");
    release.send(()).expect("release");
    let (old_completion, _) = worker.join().expect("joined");
    // A newer Apply is admitted before the old completion is delivered.
    let newer = tx.apply(draft(3), 1, &mut host).expect("admitted");
    assert_eq!(
        tx.complete(old_completion.expect("prepared"), &mut host, &mut journal),
        ApplyOutcome::Discarded {
            current_revision: 1
        }
    );
    let completion = newer.try_execute(&mut host).expect("dispatched");
    assert!(matches!(
        tx.complete(completion, &mut host, &mut journal),
        ApplyOutcome::Committed(record) if record.assignment == id(3)
    ));
    assert_eq!(active_id(&tx), Some(3));
}

#[test]
fn settings_change_discards_a_job_prepared_with_old_settings() {
    let (mut tx, mut host, mut journal) = installed();
    let job = tx.apply(draft(2), 1, &mut host).expect("admitted");
    assert!(!tx.settings_changed(SETTINGS), "same settings keep the job");
    assert!(tx.settings_changed(SettingsFingerprint([9; 32])));
    assert!(matches!(
        job.try_execute(&mut host),
        Err(ApplyDispatchError::Cancelled)
    ));
    assert_eq!(active_id(&tx), Some(1));
    assert_eq!(tx.revision(), 1);
    // A fresh job with the new settings commits them.
    let mut fresh = draft(3);
    fresh.settings = SettingsFingerprint([9; 32]);
    let job = tx.apply(fresh, 1, &mut host).expect("admitted");
    let completion = job.try_execute(&mut host).expect("dispatched");
    assert!(matches!(
        tx.complete(completion, &mut host, &mut journal),
        ApplyOutcome::Committed(record) if record.settings == SettingsFingerprint([9; 32])
    ));
}

#[test]
fn hotplug_and_host_loss_cancel_dead_surface_work() {
    let (mut tx, mut host, mut journal) = installed();
    // Host loss during preparation retires the job.
    let job = tx.apply(draft(2), 1, &mut host).expect("admitted");
    tx.set_blocker(Blocker::HostUnavailable, true);
    assert!(matches!(
        job.try_execute(&mut host),
        Err(ApplyDispatchError::Cancelled)
    ));
    assert_eq!(tx.pending_generation(), None);
    assert!(matches!(
        tx.apply(draft(3), 1, &mut host),
        Err(ApplyError::Rejected {
            reason: ReasonCode::HostUnavailable,
            ..
        })
    ));
    tx.set_blocker(Blocker::HostUnavailable, false);

    // A hotplug after preparation retires the lease; the switch refuses the dead surface.
    let job = tx.apply(draft(4), 1, &mut host).expect("admitted");
    let completion = job.try_execute(&mut host).expect("dispatched");
    host.lease += 1;
    assert!(matches!(
        tx.complete(completion, &mut host, &mut journal),
        ApplyOutcome::Failed {
            reason: ReasonCode::HostUnavailable,
            current_revision: 1
        }
    ));
    assert_eq!(active_id(&tx), Some(1));
    assert_eq!(journal.staged(), None);
}

#[test]
fn indeterminate_switch_publishes_only_after_authoritative_resolution() {
    for (resolution, expected, revision) in [
        (1, ReconciliationOutcome::Candidate, 2),
        (0, ReconciliationOutcome::Previous, 1),
        (2, ReconciliationOutcome::Neither, 1),
    ] {
        let (mut tx, mut host, mut journal) = installed();
        host.switch_failure = Some(SwitchFailure::Indeterminate(ReasonCode::SwitchFailed));
        assert!(matches!(
            run(&mut tx, &mut host, &mut journal, 2),
            ApplyOutcome::Indeterminate {
                current_revision: 1,
                ..
            }
        ));
        assert_eq!(journal.staged().map(|r| r.revision), Some(2));
        assert_eq!(journal.published().map(|r| r.revision), Some(1));
        assert!(matches!(
            tx.apply(draft(3), 1, &mut host),
            Err(ApplyError::Rejected {
                reason: ReasonCode::ReconciliationRequired,
                ..
            })
        ));
        assert_eq!(
            tx.reconcile(&mut host, &mut journal),
            ReconciliationOutcome::StillIndeterminate
        );
        host.resolution = Some(resolution);
        assert_eq!(tx.reconcile(&mut host, &mut journal), expected);
        assert_eq!(tx.revision(), revision);
        assert_eq!(journal.published().map(|r| r.revision), Some(revision));
        assert_eq!(journal.staged(), None);
    }
}

#[test]
fn aggregate_budget_rejects_oversized_candidates_and_cuts_when_overlap_does_not_fit() {
    let (mut tx, mut host, mut journal) = installed();
    // 100 active + 950 candidate > 1000: rejected, old wallpaper intact.
    assert_eq!(
        tx.apply(
            draft_with(2, 950, 0, SwitchTransition::UserRequested),
            1,
            &mut host
        )
        .err(),
        Some(ApplyError::Rejected {
            reason: ReasonCode::BudgetExceeded,
            current_revision: 1
        })
    );
    // Overlap fits: the requested transition is kept.
    let job = tx
        .apply(
            draft_with(3, 400, 300, SwitchTransition::UserRequested),
            1,
            &mut host,
        )
        .expect("admitted");
    assert_eq!(job.overlap(), OverlapMode::Overlap);
    let completion = job.try_execute(&mut host).expect("dispatched");
    tx.complete(completion, &mut host, &mut journal);
    assert_eq!(
        tx.active_resource().map(|a| a.transition),
        Some(SwitchTransition::UserRequested)
    );
    // 400 active + 400 candidate + 300 overlap > 1000: cut fallback, no cosmetic overlap.
    let job = tx
        .apply(
            draft_with(4, 400, 300, SwitchTransition::UserRequested),
            2,
            &mut host,
        )
        .expect("admitted");
    assert_eq!(job.overlap(), OverlapMode::Cut);
    let completion = job.try_execute(&mut host).expect("dispatched");
    tx.complete(completion, &mut host, &mut journal);
    assert_eq!(
        tx.active_resource().map(|a| a.transition),
        Some(SwitchTransition::Immediate)
    );
    assert_eq!(tx.stats().cut_fallbacks, 1);
    assert!(host.live.peak() <= 2);
}

fn transitions() -> TransitionController {
    let mut config = TransitionConfig::new(10_000, 10);
    config.mid_transition = MidTransitionPolicy::Snapshot;
    let mut controller = TransitionController::new(config).expect("valid config");
    for scene in [1, 2] {
        let ticket = controller.begin_apply();
        controller
            .candidate_ready(
                ticket,
                Scene {
                    id: SceneId(scene),
                    generations: Generations::default(),
                    bytes: 10,
                    decoders: 0,
                },
            )
            .expect("admitted");
        controller.candidate_presented(ticket).expect("presented");
        controller.take_commit(ticket).expect("committed");
    }
    assert_eq!(controller.active_states(), 2, "a transition is running");
    controller
}

#[test]
fn lock_and_forced_stop_skip_the_cosmetic_delay() {
    let now = MonoTime::from_nanos(1_000);
    // Lock takes the safety path: the running transition finishes immediately.
    let (mut tx, mut host, _journal) = installed();
    let mut fx = transitions();
    let job = tx.apply(draft(2), 1, &mut host).expect("admitted");
    let released = tx.lock(Some(&mut fx), now);
    assert_eq!(released.len(), 1, "outgoing scene released at once");
    assert_eq!(fx.active_states(), 1);
    assert!(matches!(
        job.try_execute(&mut host),
        Err(ApplyDispatchError::Cancelled)
    ));
    assert_eq!(tx.snapshot().state, AssignmentState::Suspended);
    tx.unlock(Some(&mut fx));
    assert_eq!(tx.snapshot().state, AssignmentState::Running);

    // Forced and security stops release everything without animation.
    for kind in [StopKind::Forced, StopKind::Security] {
        let (mut tx, _host, mut journal) = installed();
        let mut fx = transitions();
        let plan = tx.begin_stop(kind, HostHealth::Healthy, Some(&mut fx), now);
        assert!(!plan.animated, "{kind:?} must not animate");
        assert_eq!(plan.released.len(), 2);
        assert_eq!(fx.active_states(), 0);
        assert!(tx.complete_stop(plan.token, &mut journal));
        assert_eq!(tx.snapshot().state, AssignmentState::Detached);
        assert_eq!(journal.published().map(|r| r.revision), Some(1));
    }

    // A user stop on a locked or broken host also skips the delay.
    let (mut tx, _host, _journal) = installed();
    let mut fx = transitions();
    let plan = tx.begin_stop(StopKind::User, HostHealth::Locked, Some(&mut fx), now);
    assert!(!plan.animated);

    // Only a healthy user stop may animate its exit.
    let (mut tx, _host, _journal) = installed();
    let mut fx = transitions();
    let _ = fx.tick(MonoTime::from_nanos(10_000_000_000));
    let plan = tx.begin_stop(StopKind::User, HostHealth::Healthy, Some(&mut fx), now);
    assert!(plan.animated);
}

#[test]
fn revisions_resume_monotonically_and_exhaustion_is_rejected() {
    let record = CommittedAssignment {
        assignment: id(1),
        settings: SETTINGS,
        revision: 41,
        generation: ascii_core::Generation::INITIAL,
    };
    let mut tx: ApplyTransaction<Active> = ApplyTransaction::resume_from(BUDGET, Some(record));
    let mut host = Host::default();
    let mut journal = MemoryJournal::default();
    assert_eq!(tx.revision(), 41);
    assert!(matches!(
        tx.apply(draft(2), 0, &mut host),
        Err(ApplyError::Conflict {
            current_revision: 41
        })
    ));
    assert!(matches!(
        run(&mut tx, &mut host, &mut journal, 2),
        ApplyOutcome::Committed(record) if record.revision == 42
    ));

    let exhausted = CommittedAssignment {
        revision: u64::MAX,
        ..record
    };
    let mut tx: ApplyTransaction<Active> = ApplyTransaction::resume_from(BUDGET, Some(exhausted));
    assert_eq!(
        tx.apply(draft(3), u64::MAX, &mut host).err(),
        Some(ApplyError::RevisionExhausted)
    );
}
