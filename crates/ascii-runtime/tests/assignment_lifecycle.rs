use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{Receiver, SyncSender, sync_channel},
    },
    time::Duration,
};

use ascii_core::{AssignmentId, CancellationToken, Generation};
use ascii_runtime::{
    ApplyInput, AssignmentController, AssignmentHost, AssignmentState, Blocker, CompletionOutcome,
    PauseAction, PreparationCompletion, PreparationDispatchError, PreparationJob, ReasonCode,
    ReconciliationOutcome, StopKind, SurfaceDisposition, SuspendPolicy, SuspendResourcePolicy,
    SwitchFailure, SwitchResolution, SwitchTransition, TransitionPolicy, pause_action,
};

fn assignment(value: u8) -> AssignmentId {
    AssignmentId::new([value; 16]).expect("nonzero assignment id")
}

#[derive(Clone)]
struct Drops(Arc<AtomicUsize>);

impl Drops {
    fn count(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }
}

impl Default for Drops {
    fn default() -> Self {
        Self(Arc::new(AtomicUsize::new(0)))
    }
}

struct Owned(Drops);

impl Drop for Owned {
    fn drop(&mut self) {
        self.0.0.fetch_add(1, Ordering::SeqCst);
    }
}

struct Prepared {
    id: u8,
    resource: Owned,
}

struct Attached {
    id: u8,
    resource: Owned,
}

struct Active {
    id: u8,
    transition: SwitchTransition,
    _resource: Owned,
}

#[derive(Clone, Copy)]
struct Input {
    id: u8,
    validation_fails: bool,
}

#[derive(Default)]
struct Host {
    drops: Drops,
    prepare_fails: bool,
    attach_fails: bool,
    switch_fails: bool,
    attach_failure: Option<SwitchFailure>,
    switch_failure: Option<SwitchFailure>,
    pending: Option<Attached>,
    resolution: u8,
    validate_count: usize,
    attach_count: usize,
    switch_count: usize,
    prepare_started: Option<SyncSender<()>>,
    prepare_release: Option<Receiver<()>>,
    cancellation_seen: Option<Arc<AtomicBool>>,
}

impl AssignmentHost for Host {
    type Input = Input;
    type Prepared = Prepared;
    type Attached = Attached;
    type Active = Active;

    fn validate(&mut self, input: &Input) -> Result<(), ReasonCode> {
        self.validate_count += 1;
        if input.validation_fails {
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
        if let (Some(started), Some(release)) = (&self.prepare_started, &self.prepare_release) {
            started.send(()).expect("test coordinator disconnected");
            release
                .recv_timeout(Duration::from_secs(10))
                .expect("preparation was not resumed");
            if let Some(seen) = &self.cancellation_seen {
                seen.store(cancellation.is_cancelled(), Ordering::SeqCst);
            }
        }
        if self.prepare_fails {
            Err(ReasonCode::PreparationFailed)
        } else {
            Ok(Prepared {
                id: input.id,
                resource: Owned(self.drops.clone()),
            })
        }
    }

    fn attach_hidden(&mut self, prepared: Prepared) -> Result<Attached, SwitchFailure> {
        self.attach_count += 1;
        let attached = Attached {
            id: prepared.id,
            resource: prepared.resource,
        };
        if let Some(failure) = self.attach_failure {
            if matches!(failure, SwitchFailure::Indeterminate(_)) {
                self.pending = Some(attached);
            }
            Err(failure)
        } else if self.attach_fails {
            Err(SwitchFailure::NotSwitched(ReasonCode::AttachmentFailed))
        } else {
            Ok(attached)
        }
    }

    fn switch(
        &mut self,
        _previous: Option<&Active>,
        attached: Attached,
        transition: SwitchTransition,
    ) -> Result<Active, SwitchFailure> {
        self.switch_count += 1;
        if let Some(failure) = self.switch_failure {
            if matches!(failure, SwitchFailure::Indeterminate(_)) {
                self.pending = Some(attached);
            }
            Err(failure)
        } else if self.switch_fails {
            Err(SwitchFailure::NotSwitched(ReasonCode::SwitchFailed))
        } else {
            Ok(Active {
                id: attached.id,
                transition,
                _resource: attached.resource,
            })
        }
    }

    fn reconcile_switch(&mut self, _previous: Option<&Active>) -> SwitchResolution<Active> {
        match self.resolution {
            1 => {
                self.pending = None;
                SwitchResolution::Previous
            }
            2 => {
                let attached = self.pending.take().expect("pending candidate");
                SwitchResolution::Candidate(Active {
                    id: attached.id,
                    transition: SwitchTransition::Immediate,
                    _resource: attached.resource,
                })
            }
            3 => {
                self.pending = None;
                SwitchResolution::Neither
            }
            _ => SwitchResolution::Indeterminate,
        }
    }
}

trait ExecuteTestJob {
    fn execute(self, host: &mut Host) -> PreparationCompletion<Prepared>;
}

impl ExecuteTestJob for PreparationJob<Input> {
    fn execute(self, host: &mut Host) -> PreparationCompletion<Prepared> {
        self.try_execute(host)
            .expect("test job should be dispatchable")
    }
}

fn input(id: u8) -> ApplyInput<Input> {
    input_with_transition(id, SwitchTransition::UserRequested)
}

fn input_with_transition(id: u8, transition: SwitchTransition) -> ApplyInput<Input> {
    ApplyInput {
        assignment: assignment(id),
        transition,
        payload: Input {
            id,
            validation_fails: false,
        },
    }
}

fn install_initial(controller: &mut AssignmentController<Active>, host: &mut Host) {
    let job = controller.request(input(1), host).unwrap();
    assert_eq!(
        controller.complete_preparation(job.execute(host), host),
        CompletionOutcome::Committed
    );
    assert_eq!(
        controller.active_resource().map(|resource| resource.id),
        Some(1)
    );
}

fn suspend_policy() -> SuspendPolicy {
    SuspendPolicy {
        resources: SuspendResourcePolicy::ReleaseExpensive,
        surface: SurfaceDisposition::Release,
    }
}

fn immediate_suspend_action() -> PauseAction {
    PauseAction::Suspend {
        resources: SuspendResourcePolicy::ReleaseExpensive,
        surface: SurfaceDisposition::Release,
        transition: TransitionPolicy::Bypass,
    }
}

#[test]
fn pause_blockers_dominate_throttle_during_and_after_replacement() {
    let mut controller = AssignmentController::<Active>::new();
    let mut host = Host::default();
    install_initial(&mut controller, &mut host);
    controller.set_blocker(Blocker::BatterySaver, true);
    controller.set_blocker(Blocker::UserPause, true);
    assert_eq!(controller.snapshot().state, AssignmentState::Paused);
    assert_eq!(controller.snapshot().reason, Some(ReasonCode::UserPause));
    let job = controller.request(input(2), &mut host).unwrap();
    assert_eq!(
        pause_action(controller.snapshot(), suspend_policy()),
        Ok(PauseAction::FreezeSimulation)
    );
    assert_eq!(
        controller.complete_preparation(job.execute(&mut host), &mut host),
        CompletionOutcome::Committed
    );
    assert_eq!(controller.snapshot().state, AssignmentState::Paused);
    controller.set_blocker(Blocker::FullscreenPolicy, true);
    controller.set_blocker(Blocker::UserPause, false);
    assert_eq!(controller.snapshot().state, AssignmentState::Paused);
    assert_eq!(
        controller.snapshot().reason,
        Some(ReasonCode::FullscreenPolicy)
    );
    controller.set_blocker(Blocker::FullscreenPolicy, false);
    assert_eq!(controller.snapshot().state, AssignmentState::Throttled);
    controller.set_blocker(Blocker::BatterySaver, false);
    assert_eq!(controller.snapshot().state, AssignmentState::Running);
}
#[test]
fn hard_blocker_during_initial_preparation_invalidates_and_reports_blocker_reason() {
    let mut controller = AssignmentController::<Active>::new();
    let mut host = Host::default();
    let job = controller.request(input(11), &mut host).unwrap();
    let completion = job.execute(&mut host);
    let generation = controller.snapshot().generation;
    let drops_before_completion = host.drops.count();

    controller.set_blocker(Blocker::DisplayOff, true);
    assert_ne!(controller.snapshot().generation, generation);
    assert_eq!(controller.snapshot().state, AssignmentState::Unloaded);
    assert_eq!(controller.snapshot().reason, Some(ReasonCode::DisplayOff));
    assert_eq!(
        controller.complete_preparation(completion, &mut host),
        CompletionOutcome::Stale
    );
    assert_eq!(host.switch_count, 0);
    assert_eq!(host.drops.count(), drops_before_completion + 1);
    assert_eq!(controller.snapshot().active_assignment, None);
    assert!(controller.active_resource().is_none());

    controller.set_blocker(Blocker::SessionLocked, true);
    assert_eq!(
        controller.snapshot().reason,
        Some(ReasonCode::SessionLocked)
    );
    controller.set_blocker(Blocker::SessionLocked, false);
    assert_eq!(controller.snapshot().reason, Some(ReasonCode::DisplayOff));
    controller.set_blocker(Blocker::DisplayOff, false);
    assert_eq!(controller.snapshot().reason, None);
}

#[test]
fn lock_and_display_off_during_preparation_suspend_old_assignment_and_invalidate_job() {
    let mut controller = AssignmentController::<Active>::new();
    let mut host = Host::default();
    install_initial(&mut controller, &mut host);
    let job = controller.request(input(8), &mut host).unwrap();
    let completion = job.execute(&mut host);

    let mut event_snapshot = controller.snapshot();
    event_snapshot.blockers.insert(Blocker::SessionLocked);
    assert_eq!(
        pause_action(event_snapshot, suspend_policy()),
        Ok(immediate_suspend_action())
    );

    let preparing_generation = controller.snapshot().generation;
    controller.set_blocker(Blocker::SessionLocked, true);
    controller.set_blocker(Blocker::DisplayOff, true);
    let blocked = controller.snapshot();
    assert_ne!(blocked.generation, preparing_generation);
    assert_eq!(blocked.state, AssignmentState::Suspended);
    assert_eq!(blocked.reason, Some(ReasonCode::SessionLocked));
    assert_eq!(blocked.active_assignment, Some(assignment(1)));
    assert_eq!(
        controller.active_resource().map(|resource| resource.id),
        Some(1)
    );
    assert_eq!(
        pause_action(blocked, suspend_policy()),
        Ok(immediate_suspend_action())
    );
    assert_eq!(
        controller.complete_preparation(completion, &mut host),
        CompletionOutcome::Stale
    );
    assert_eq!(
        controller.active_resource().map(|resource| resource.id),
        Some(1)
    );
    assert_eq!(host.drops.count(), 1);
    assert_eq!(
        controller.request(input(10), &mut host).map(|_| ()),
        Err(ReasonCode::SessionLocked)
    );

    controller.set_blocker(Blocker::SessionLocked, false);
    assert_eq!(controller.snapshot().state, AssignmentState::Suspended);
    assert_eq!(controller.snapshot().reason, Some(ReasonCode::DisplayOff));
    controller.set_blocker(Blocker::DisplayOff, false);
    assert_eq!(controller.snapshot().state, AssignmentState::Running);
    assert_eq!(
        controller.active_resource().map(|resource| resource.id),
        Some(1)
    );

    let token = controller.begin_stop(StopKind::User);
    assert_eq!(
        pause_action(controller.snapshot(), suspend_policy()),
        Ok(PauseAction::Stop {
            kind: StopKind::User
        })
    );
    assert_eq!(controller.snapshot().active_assignment, Some(assignment(1)));
    assert!(controller.complete_stop(token));
    assert_eq!(controller.snapshot().state, AssignmentState::Detached);
    assert_eq!(controller.snapshot().active_assignment, None);
    assert_eq!(host.drops.count(), 2);
}

#[test]
fn host_unavailable_during_preparation_suspends_old_assignment_and_invalidates_job() {
    let mut controller = AssignmentController::<Active>::new();
    let mut host = Host::default();
    install_initial(&mut controller, &mut host);
    let job = controller.request(input(6), &mut host).unwrap();
    let completion = job.execute(&mut host);

    let preparing_generation = controller.snapshot().generation;
    controller.set_blocker(Blocker::HostUnavailable, true);
    let blocked = controller.snapshot();
    assert_ne!(blocked.generation, preparing_generation);
    assert_eq!(blocked.state, AssignmentState::Suspended);
    assert_eq!(blocked.reason, Some(ReasonCode::HostUnavailable));
    assert_eq!(blocked.active_assignment, Some(assignment(1)));
    assert_eq!(
        controller.active_resource().map(|resource| resource.id),
        Some(1)
    );
    assert_eq!(
        pause_action(blocked, suspend_policy()),
        Ok(immediate_suspend_action())
    );
    assert_eq!(
        controller.complete_preparation(completion, &mut host),
        CompletionOutcome::Stale
    );
    assert_eq!(
        controller.active_resource().map(|resource| resource.id),
        Some(1)
    );
    assert_eq!(host.drops.count(), 1);
    assert_eq!(
        controller.request(input(12), &mut host).map(|_| ()),
        Err(ReasonCode::HostUnavailable)
    );

    controller.set_blocker(Blocker::HostUnavailable, false);
    assert_eq!(controller.snapshot().state, AssignmentState::Running);
    assert_eq!(controller.snapshot().active_assignment, Some(assignment(1)));
    assert_eq!(
        controller.active_resource().map(|resource| resource.id),
        Some(1)
    );
}

#[test]
fn display_off_during_failed_precommit_suspends_and_then_resumes_old_assignment() {
    let mut controller = AssignmentController::<Active>::new();
    let mut host = Host::default();
    install_initial(&mut controller, &mut host);
    host.prepare_fails = true;

    let job = controller.request(input(7), &mut host).unwrap();
    assert_eq!(
        controller.complete_preparation(job.execute(&mut host), &mut host),
        CompletionOutcome::Failed(ReasonCode::PreparationFailed)
    );
    assert_eq!(controller.snapshot().state, AssignmentState::Failed);
    assert_eq!(
        controller.active_resource().map(|resource| resource.id),
        Some(1)
    );
    assert_eq!(host.drops.count(), 0);

    let mut event_snapshot = controller.snapshot();
    event_snapshot.blockers.insert(Blocker::DisplayOff);
    assert_eq!(
        pause_action(event_snapshot, suspend_policy()),
        Ok(immediate_suspend_action())
    );

    controller.set_blocker(Blocker::DisplayOff, true);
    assert_eq!(controller.snapshot().state, AssignmentState::Suspended);
    assert_eq!(controller.snapshot().reason, Some(ReasonCode::DisplayOff));
    assert_eq!(controller.snapshot().active_assignment, Some(assignment(1)));
    assert_eq!(
        controller.active_resource().map(|resource| resource.id),
        Some(1)
    );
    assert_eq!(
        controller.request(input(11), &mut host).map(|_| ()),
        Err(ReasonCode::DisplayOff)
    );

    controller.set_blocker(Blocker::DisplayOff, false);
    assert_eq!(controller.snapshot().state, AssignmentState::Running);
    assert_eq!(controller.snapshot().active_assignment, Some(assignment(1)));
    assert_eq!(
        controller.active_resource().map(|resource| resource.id),
        Some(1)
    );

    let token = controller.begin_stop(StopKind::Security);
    assert!(controller.complete_stop(token));
    assert_eq!(controller.snapshot().state, AssignmentState::Detached);
    assert_eq!(host.drops.count(), 1);
}

#[test]
fn only_newest_generation_commits_and_stale_preparation_releases_its_resource() {
    let mut controller = AssignmentController::<Active>::new();
    let mut host = Host::default();
    install_initial(&mut controller, &mut host);
    let old = controller.request(input(2), &mut host).unwrap();
    let stale_completion = old.execute(&mut host);
    let new = controller.request(input(3), &mut host).unwrap();
    let new = match new.try_execute(&mut host) {
        Err(PreparationDispatchError::Busy(job)) => job,
        _ => panic!("new preparation must wait for stale resource acknowledgement"),
    };
    assert_eq!(controller.snapshot().active_assignment, Some(assignment(1)));
    assert_eq!(
        controller.complete_preparation(stale_completion, &mut host),
        CompletionOutcome::Stale
    );
    assert_eq!(host.drops.count(), 1);
    assert_eq!(controller.snapshot().active_assignment, Some(assignment(1)));
    let current_completion = new.execute(&mut host);
    assert_eq!(
        controller.complete_preparation(current_completion, &mut host),
        CompletionOutcome::Committed
    );
    assert_eq!(controller.snapshot().generation, Generation::from_value(3));
    assert_eq!(controller.snapshot().active_assignment, Some(assignment(3)));
    assert_eq!(controller.snapshot().state, AssignmentState::Running);
    assert_eq!(
        controller
            .active_resource()
            .map(|resource| resource.transition),
        Some(SwitchTransition::UserRequested)
    );
}

#[test]
fn newest_request_waits_for_cancelled_worker_and_resource_release() {
    let mut controller = AssignmentController::<Active>::new();
    let mut host = Host::default();
    install_initial(&mut controller, &mut host);
    let timeout = Duration::from_secs(10);
    let (started_tx, started_rx) = sync_channel(1);
    let (release_tx, release_rx) = sync_channel(1);
    let (completion_tx, completion_rx) = sync_channel(1);
    let seen = Arc::new(AtomicBool::new(false));
    let mut worker_host = Host {
        drops: host.drops.clone(),
        prepare_started: Some(started_tx),
        prepare_release: Some(release_rx),
        cancellation_seen: Some(seen.clone()),
        ..Host::default()
    };
    let old = controller.request(input(2), &mut host).unwrap();
    let worker = std::thread::spawn(move || {
        let completion = old.execute(&mut worker_host);
        assert!(completion_tx.send(completion).is_ok());
    });
    started_rx
        .recv_timeout(timeout)
        .expect("worker did not start preparation");
    let (request_tx, request_rx) = sync_channel(1);
    let requester = std::thread::spawn(move || {
        let middle = controller.request(input(3), &mut host);
        assert!(request_tx.send((controller, host, middle)).is_ok());
    });
    let (mut controller, mut host, middle) = request_rx
        .recv_timeout(timeout)
        .expect("superseding request did not finish");
    requester.join().expect("requester panicked");
    let middle = middle.unwrap();
    let middle = match middle.try_execute(&mut host) {
        Err(PreparationDispatchError::Busy(job)) => job,
        _ => panic!("worker must retain the only preparation slot"),
    };
    let newest = controller.request(input(4), &mut host).unwrap();
    assert!(matches!(
        middle.try_execute(&mut host),
        Err(PreparationDispatchError::Cancelled)
    ));
    let newest = match newest.try_execute(&mut host) {
        Err(PreparationDispatchError::Busy(job)) => job,
        _ => panic!("newest must wait for cancelled worker cleanup"),
    };
    release_tx
        .send(())
        .expect("preparation worker disconnected");
    let stale = completion_rx
        .recv_timeout(timeout)
        .expect("preparation worker did not finish");
    worker.join().expect("preparation worker panicked");
    assert!(seen.load(Ordering::SeqCst));
    let newest = match newest.try_execute(&mut host) {
        Err(PreparationDispatchError::Busy(job)) => job,
        _ => panic!("completed preparation must retain its slot until released"),
    };
    assert_eq!(host.drops.count(), 0);
    drop(stale);
    assert_eq!(host.drops.count(), 1);
    assert_eq!(
        controller.complete_preparation(newest.execute(&mut host), &mut host),
        CompletionOutcome::Committed
    );
    assert_eq!(controller.snapshot().active_assignment, Some(assignment(4)));
    assert_eq!(host.drops.count(), 2);
}

#[test]
fn stop_and_reset_do_not_release_slot_held_by_old_completion() {
    let mut controller = AssignmentController::<Active>::new();
    let mut host = Host::default();
    install_initial(&mut controller, &mut host);
    let old = controller.request(input(2), &mut host).unwrap();
    let stale = old.execute(&mut host);
    let token = controller.begin_stop(StopKind::Forced);
    assert!(controller.complete_stop(token));
    assert!(controller.reset_unloaded());
    let newest = controller.request(input(3), &mut host).unwrap();
    let newest = match newest.try_execute(&mut host) {
        Err(PreparationDispatchError::Busy(job)) => job,
        _ => panic!("stop cannot release an outstanding preparation"),
    };
    drop(stale);
    assert_eq!(
        controller.complete_preparation(newest.execute(&mut host), &mut host),
        CompletionOutcome::Committed
    );
    assert_eq!(controller.snapshot().active_assignment, Some(assignment(3)));
}

#[test]
fn controller_drop_cancels_undispatched_work() {
    let mut host = Host::default();
    let mut controller = AssignmentController::<Active>::new();
    let job = controller.request(input(1), &mut host).unwrap();
    drop(controller);
    assert!(matches!(
        job.try_execute(&mut host),
        Err(PreparationDispatchError::Cancelled)
    ));
    assert_eq!(host.drops.count(), 0);
}

#[test]
fn completion_from_another_controller_cannot_commit_matching_generation() {
    let mut first = AssignmentController::<Active>::new();
    let mut second = AssignmentController::<Active>::new();
    let mut host = Host::default();
    let first_job = first.request(input(1), &mut host).unwrap();
    let second_job = second.request(input(2), &mut host).unwrap();
    assert_eq!(first_job.generation(), second_job.generation());
    let foreign = first_job.execute(&mut host);
    assert_eq!(
        second.complete_preparation(foreign, &mut host),
        CompletionOutcome::Stale
    );
    assert_eq!(second.snapshot().state, AssignmentState::Preparing);
    assert_eq!(second.snapshot().active_assignment, None);
    assert_eq!(
        second.complete_preparation(second_job.execute(&mut host), &mut host),
        CompletionOutcome::Committed
    );
    assert_eq!(second.snapshot().active_assignment, Some(assignment(2)));
}

#[test]
fn immediate_replacement_is_distinct_from_user_switch_transition() {
    let mut controller = AssignmentController::<Active>::new();
    let mut host = Host::default();
    install_initial(&mut controller, &mut host);
    let job = controller
        .request(
            input_with_transition(2, SwitchTransition::Immediate),
            &mut host,
        )
        .unwrap();
    assert_eq!(
        controller.complete_preparation(job.execute(&mut host), &mut host),
        CompletionOutcome::Committed
    );
    assert_eq!(
        controller
            .active_resource()
            .map(|resource| resource.transition),
        Some(SwitchTransition::Immediate)
    );
}

#[test]
fn validation_failure_keeps_the_current_assignment_and_resource() {
    let mut controller = AssignmentController::<Active>::new();
    let mut host = Host::default();
    install_initial(&mut controller, &mut host);
    let before = host.drops.count();
    let result = controller.request(
        ApplyInput {
            assignment: assignment(4),
            transition: SwitchTransition::UserRequested,
            payload: Input {
                id: 4,
                validation_fails: true,
            },
        },
        &mut host,
    );
    assert!(matches!(result, Err(ReasonCode::InvalidAssignment)));
    assert_eq!(controller.snapshot().active_assignment, Some(assignment(1)));
    assert_eq!(controller.snapshot().state, AssignmentState::Failed);
    assert_eq!(host.drops.count(), before);
}

#[test]
fn invalid_request_does_not_invalidate_older_valid_preparation() {
    let mut controller = AssignmentController::<Active>::new();
    let mut host = Host::default();
    let pending = controller.request(input(1), &mut host).unwrap();
    let pending_generation = pending.generation();

    let invalid = ApplyInput {
        assignment: assignment(2),
        transition: SwitchTransition::UserRequested,
        payload: Input {
            id: 2,
            validation_fails: true,
        },
    };
    assert!(matches!(
        controller.request(invalid, &mut host),
        Err(ReasonCode::InvalidAssignment)
    ));
    assert_eq!(controller.snapshot().generation, pending_generation);
    assert_eq!(controller.snapshot().state, AssignmentState::Preparing);
    assert_eq!(
        controller.complete_preparation(pending.execute(&mut host), &mut host),
        CompletionOutcome::Committed
    );
    assert_eq!(controller.snapshot().active_assignment, Some(assignment(1)));
}

#[test]
fn preparation_failure_keeps_the_current_assignment_and_resource() {
    let mut controller = AssignmentController::<Active>::new();
    let mut host = Host::default();
    install_initial(&mut controller, &mut host);
    let before = host.drops.count();
    host.prepare_fails = true;
    let job = controller.request(input(5), &mut host).unwrap();
    assert_eq!(
        controller.complete_preparation(job.execute(&mut host), &mut host),
        CompletionOutcome::Failed(ReasonCode::PreparationFailed)
    );
    assert_eq!(controller.snapshot().active_assignment, Some(assignment(1)));
    assert_eq!(controller.snapshot().state, AssignmentState::Failed);
    assert_eq!(host.drops.count(), before);
}

#[test]
fn attachment_failure_keeps_the_current_assignment_and_releases_prepared_resource() {
    let mut controller = AssignmentController::<Active>::new();
    let mut host = Host::default();
    install_initial(&mut controller, &mut host);
    let before = host.drops.count();
    host.attach_fails = true;
    let job = controller.request(input(6), &mut host).unwrap();
    assert_eq!(
        controller.complete_preparation(job.execute(&mut host), &mut host),
        CompletionOutcome::Failed(ReasonCode::AttachmentFailed)
    );
    assert_eq!(controller.snapshot().active_assignment, Some(assignment(1)));
    assert_eq!(controller.snapshot().state, AssignmentState::Failed);
    assert_eq!(host.drops.count(), before + 1);
}

#[test]
fn switch_failure_keeps_the_previous_assignment_and_resource() {
    let mut controller = AssignmentController::<Active>::new();
    let mut host = Host::default();
    install_initial(&mut controller, &mut host);
    let before = host.drops.count();
    host.switch_fails = true;
    let job = controller.request(input(7), &mut host).unwrap();
    assert_eq!(
        controller.complete_preparation(job.execute(&mut host), &mut host),
        CompletionOutcome::Failed(ReasonCode::SwitchFailed)
    );
    assert_eq!(controller.snapshot().active_assignment, Some(assignment(1)));
    assert_eq!(controller.snapshot().state, AssignmentState::Failed);
    assert_eq!(host.drops.count(), before + 1);
}

#[test]
fn host_loss_during_attachment_or_switch_retires_previous_resource() {
    for during_attach in [true, false] {
        let mut controller = AssignmentController::<Active>::new();
        let mut host = Host::default();
        install_initial(&mut controller, &mut host);
        let failure = SwitchFailure::PreviousInvalidated(ReasonCode::HostUnavailable);
        if during_attach {
            host.attach_failure = Some(failure);
        } else {
            host.switch_failure = Some(failure);
        }
        let job = controller.request(input(2), &mut host).unwrap();
        assert_eq!(
            controller.complete_preparation(job.execute(&mut host), &mut host),
            CompletionOutcome::PreviousInvalidated(ReasonCode::HostUnavailable)
        );
        assert_eq!(controller.snapshot().state, AssignmentState::Failed);
        assert_eq!(controller.snapshot().active_assignment, None);
        assert_eq!(controller.snapshot().pending_assignment, None);
        assert!(controller.active_resource().is_none());
        assert_eq!(host.drops.count(), 2);
    }
}

#[test]
fn uncertain_replacement_blocks_apply_until_authoritative_resolution() {
    for during_attach in [true, false] {
        for resolution in [1, 2, 3] {
            let mut controller = AssignmentController::<Active>::new();
            let mut host = Host::default();
            install_initial(&mut controller, &mut host);
            let failure = SwitchFailure::Indeterminate(ReasonCode::SwitchFailed);
            if during_attach {
                host.attach_failure = Some(failure);
            } else {
                host.switch_failure = Some(failure);
            }
            let job = controller.request(input(2), &mut host).unwrap();
            assert_eq!(
                controller.complete_preparation(job.execute(&mut host), &mut host),
                CompletionOutcome::Indeterminate(ReasonCode::SwitchFailed)
            );
            let snapshot = controller.snapshot();
            assert_eq!(snapshot.state, AssignmentState::Reconciling);
            assert_eq!(snapshot.active_assignment, None);
            assert_eq!(snapshot.pending_assignment, Some(assignment(2)));
            assert!(controller.active_resource().is_none());
            assert_eq!(host.drops.count(), 0);
            assert_eq!(
                controller.request(input(3), &mut host).map(|_| ()),
                Err(ReasonCode::ReconciliationRequired)
            );
            assert_eq!(
                controller.reconcile_switch(&mut host),
                ReconciliationOutcome::StillIndeterminate
            );
            assert_eq!(controller.snapshot(), snapshot);
            controller.set_blocker(Blocker::SessionLocked, true);
            assert_eq!(controller.snapshot().state, AssignmentState::Reconciling);
            host.resolution = resolution;
            assert_eq!(
                controller.reconcile_switch(&mut host),
                match resolution {
                    1 => ReconciliationOutcome::Previous,
                    2 => ReconciliationOutcome::Candidate,
                    _ => ReconciliationOutcome::Neither,
                }
            );
            let expected = match resolution {
                1 => Some(assignment(1)),
                2 => Some(assignment(2)),
                _ => None,
            };
            assert_eq!(controller.snapshot().active_assignment, expected);
            assert_eq!(controller.snapshot().pending_assignment, None);
            assert_eq!(
                controller.snapshot().state,
                if resolution == 3 {
                    AssignmentState::Failed
                } else {
                    AssignmentState::Suspended
                }
            );
            assert_eq!(host.drops.count(), if resolution == 3 { 2 } else { 1 });
            assert_eq!(
                controller.reconcile_switch(&mut host),
                ReconciliationOutcome::NoPending
            );
        }
    }
}

#[test]
fn stop_keeps_token_and_reason_while_reconciling_uncertain_switch() {
    let mut controller = AssignmentController::<Active>::new();
    let mut host = Host::default();
    install_initial(&mut controller, &mut host);
    host.switch_failure = Some(SwitchFailure::Indeterminate(ReasonCode::SwitchFailed));
    let job = controller.request(input(2), &mut host).unwrap();
    assert_eq!(
        controller.complete_preparation(job.execute(&mut host), &mut host),
        CompletionOutcome::Indeterminate(ReasonCode::SwitchFailed)
    );
    let token = controller.begin_stop(StopKind::Security);
    host.resolution = 2;
    assert_eq!(
        controller.reconcile_switch(&mut host),
        ReconciliationOutcome::Candidate
    );
    assert_eq!(controller.snapshot().state, AssignmentState::Stopping);
    assert_eq!(controller.snapshot().reason, Some(ReasonCode::SecurityStop));
    assert!(controller.complete_stop(token));
    assert_eq!(host.drops.count(), 2);
    assert_eq!(controller.snapshot().active_assignment, None);
}

#[test]
fn authoritative_retirement_cancels_outstanding_preparation() {
    let mut controller = AssignmentController::<Active>::new();
    let mut host = Host::default();
    install_initial(&mut controller, &mut host);
    let active_generation = controller.snapshot().active_generation.unwrap();
    let job = controller.request(input(2), &mut host).unwrap();
    let completion = job.execute(&mut host);
    assert!(controller.invalidate_active(active_generation));
    assert_eq!(controller.snapshot().active_assignment, None);
    assert_eq!(
        controller.snapshot().reason,
        Some(ReasonCode::HostUnavailable)
    );
    assert!(controller.active_resource().is_none());
    assert_eq!(
        controller.complete_preparation(completion, &mut host),
        CompletionOutcome::Stale
    );
    assert_eq!(host.drops.count(), 2);
}

#[test]
fn late_retirement_cannot_invalidate_a_new_assignment() {
    let mut controller = AssignmentController::<Active>::new();
    let mut host = Host::default();
    install_initial(&mut controller, &mut host);
    let old_generation = controller.snapshot().active_generation.unwrap();
    let job = controller.request(input(2), &mut host).unwrap();
    let new_generation = job.generation();
    assert_eq!(
        controller.complete_preparation(job.execute(&mut host), &mut host),
        CompletionOutcome::Committed
    );
    assert!(!controller.invalidate_active(old_generation));
    assert_eq!(
        controller.snapshot().active_generation,
        Some(new_generation)
    );
    assert_eq!(controller.snapshot().active_assignment, Some(assignment(2)));
    assert!(controller.invalidate_active(new_generation));
    assert!(controller.active_resource().is_none());
}

#[test]
fn pending_reconciliation_does_not_revive_retired_prior_generation() {
    let mut controller = AssignmentController::<Active>::new();
    let mut host = Host::default();
    install_initial(&mut controller, &mut host);
    let prior = controller.snapshot().active_generation.unwrap();
    host.switch_failure = Some(SwitchFailure::Indeterminate(ReasonCode::SwitchFailed));
    let job = controller.request(input(2), &mut host).unwrap();
    let candidate = job.generation();
    assert_eq!(
        controller.complete_preparation(job.execute(&mut host), &mut host),
        CompletionOutcome::Indeterminate(ReasonCode::SwitchFailed)
    );
    assert_eq!(controller.snapshot().pending_generation, Some(candidate));
    assert!(controller.invalidate_active(prior));
    host.resolution = 1;
    assert_eq!(
        controller.reconcile_switch(&mut host),
        ReconciliationOutcome::Neither
    );
    assert_eq!(controller.snapshot().active_assignment, None);
    assert_eq!(host.drops.count(), 2);
}

#[test]
fn acknowledged_stop_can_release_an_unresolved_initial_candidate() {
    let mut controller = AssignmentController::<Active>::new();
    let mut host = Host {
        attach_failure: Some(SwitchFailure::Indeterminate(ReasonCode::AttachmentFailed)),
        ..Host::default()
    };
    let job = controller.request(input(1), &mut host).unwrap();
    assert_eq!(
        controller.complete_preparation(job.execute(&mut host), &mut host),
        CompletionOutcome::Indeterminate(ReasonCode::AttachmentFailed)
    );
    let token = controller.begin_stop(StopKind::Forced);
    // The host owner acknowledges stop only after releasing its retained candidate.
    host.pending = None;
    assert!(controller.complete_stop(token));
    assert_eq!(host.drops.count(), 1);
    assert_eq!(controller.snapshot().pending_assignment, None);
    assert_eq!(
        controller.reconcile_switch(&mut host),
        ReconciliationOutcome::NoPending
    );
    assert!(!controller.complete_stop(token));
}

#[test]
fn urgent_stop_supersedes_user_stop_and_keeps_its_acknowledgement_current() {
    for (kind, reason, other_urgent_kind) in [
        (
            StopKind::Security,
            ReasonCode::SecurityStop,
            StopKind::Forced,
        ),
        (StopKind::Forced, ReasonCode::ForcedStop, StopKind::Security),
    ] {
        let mut controller = AssignmentController::<Active>::new();
        let mut host = Host::default();
        install_initial(&mut controller, &mut host);
        let pending = controller
            .request(input(8), &mut host)
            .unwrap()
            .execute(&mut host);

        let user = controller.begin_stop(StopKind::User);
        assert_eq!(controller.begin_stop(StopKind::User), user);
        let urgent = controller.begin_stop(kind);
        assert_eq!(urgent.kind(), kind);
        assert!(!controller.complete_stop(user));

        let stopping = controller.snapshot();
        assert_eq!(stopping.state, AssignmentState::Stopping);
        assert_eq!(stopping.reason, Some(reason));
        assert_eq!(stopping.active_assignment, Some(assignment(1)));
        for repeat in [StopKind::User, kind, other_urgent_kind] {
            assert_eq!(controller.begin_stop(repeat), urgent);
            assert_eq!(controller.snapshot(), stopping);
        }

        assert_eq!(
            controller.complete_preparation(pending, &mut host),
            CompletionOutcome::Stale
        );
        assert_eq!(host.switch_count, 1);
        assert_eq!(host.drops.count(), 1);
        assert!(controller.complete_stop(urgent));
        assert!(!controller.complete_stop(urgent));
        assert_eq!(controller.snapshot().state, AssignmentState::Detached);
        assert_eq!(controller.snapshot().active_assignment, None);
        assert_eq!(host.drops.count(), 2);
    }
}

#[test]
fn forced_stop_invalidates_pending_work_and_releases_active_resource() {
    let mut controller = AssignmentController::<Active>::new();
    let mut host = Host::default();
    install_initial(&mut controller, &mut host);
    let pending = controller
        .request(input(8), &mut host)
        .unwrap()
        .execute(&mut host);
    let before = host.drops.count();
    let token = controller.begin_stop(StopKind::Forced);
    assert_eq!(token.kind(), StopKind::Forced);
    assert_eq!(controller.snapshot().state, AssignmentState::Stopping);
    assert_eq!(controller.snapshot().reason, Some(ReasonCode::ForcedStop));
    assert_eq!(
        controller.complete_preparation(pending, &mut host),
        CompletionOutcome::Stale
    );
    assert_eq!(host.drops.count(), before + 1);
    assert!(controller.complete_stop(token));
    assert_eq!(controller.snapshot().state, AssignmentState::Detached);
    assert_eq!(controller.snapshot().active_assignment, None);
    assert_eq!(host.drops.count(), before + 2);
    assert!(controller.reset_unloaded());
    assert_eq!(controller.snapshot().state, AssignmentState::Unloaded);
}

#[test]
fn user_stop_has_distinct_reason_and_releases_active_resource() {
    let mut controller = AssignmentController::<Active>::new();
    let mut host = Host::default();
    install_initial(&mut controller, &mut host);

    let token = controller.begin_stop(StopKind::User);
    assert_eq!(controller.snapshot().state, AssignmentState::Stopping);
    assert_eq!(controller.snapshot().reason, Some(ReasonCode::UserStop));
    assert!(controller.complete_stop(token));
    assert_eq!(controller.snapshot().state, AssignmentState::Detached);
    assert_eq!(controller.snapshot().active_assignment, None);
    assert_eq!(host.drops.count(), 1);
}

#[test]
fn hard_blockers_invalidate_replacement_before_hidden_attachment() {
    for (blocker, reason) in [
        (Blocker::SessionLocked, ReasonCode::SessionLocked),
        (Blocker::DisplayOff, ReasonCode::DisplayOff),
        (Blocker::HostUnavailable, ReasonCode::HostUnavailable),
    ] {
        let mut controller = AssignmentController::<Active>::new();
        let mut host = Host::default();
        install_initial(&mut controller, &mut host);
        let job = controller.request(input(9), &mut host).unwrap();
        let generation = job.generation();
        let completion = job.execute(&mut host);

        controller.set_blocker(blocker, true);
        let blocked = controller.snapshot();
        assert_ne!(blocked.generation, generation);
        assert_eq!(blocked.state, AssignmentState::Suspended);
        assert_eq!(blocked.reason, Some(reason));
        assert!(blocked.blockers.contains(blocker));
        assert_eq!(blocked.active_assignment, Some(assignment(1)));

        assert_eq!(
            controller.request(input(10), &mut host).map(|_| ()),
            Err(reason)
        );
        assert_eq!(host.validate_count, 2);
        assert_eq!(
            controller.complete_preparation(completion, &mut host),
            CompletionOutcome::Stale
        );
        assert_eq!(controller.snapshot(), blocked);
        assert_eq!(host.attach_count, 1);
        assert_eq!(host.switch_count, 1);
        assert_eq!(host.drops.count(), 1);
        assert_eq!(
            controller.active_resource().map(|resource| resource.id),
            Some(1)
        );

        controller.set_blocker(blocker, false);
        assert_eq!(controller.snapshot().state, AssignmentState::Running);
        assert_eq!(controller.snapshot().active_assignment, Some(assignment(1)));
    }
}

#[test]
fn clearing_hard_blockers_does_not_revive_initial_preparation() {
    let mut controller = AssignmentController::<Active>::new();
    let mut host = Host::default();
    let job = controller.request(input(11), &mut host).unwrap();
    let generation = job.generation();

    controller.set_blocker(Blocker::DisplayOff, true);
    let blocked = controller.snapshot();
    assert_eq!(blocked.state, AssignmentState::Unloaded);
    assert_ne!(blocked.generation, generation);
    assert_eq!(blocked.reason, Some(ReasonCode::DisplayOff));
    assert_eq!(blocked.active_assignment, None);
    controller.set_blocker(Blocker::SessionLocked, true);
    assert_eq!(
        controller.snapshot().reason,
        Some(ReasonCode::SessionLocked)
    );
    controller.set_blocker(Blocker::SessionLocked, false);
    assert_eq!(controller.snapshot().reason, Some(ReasonCode::DisplayOff));
    assert_eq!(
        controller.request(input(12), &mut host).map(|_| ()),
        Err(ReasonCode::DisplayOff)
    );
    assert_eq!(host.validate_count, 1);

    controller.set_blocker(Blocker::DisplayOff, false);
    let unblocked = controller.snapshot();
    assert_eq!(unblocked.state, AssignmentState::Unloaded);
    assert_eq!(unblocked.reason, None);
    assert!(matches!(
        job.try_execute(&mut host),
        Err(PreparationDispatchError::Cancelled)
    ));
    assert_eq!(controller.snapshot(), unblocked);
    assert!(controller.active_resource().is_none());
    assert_eq!(host.attach_count, 0);
    assert_eq!(host.switch_count, 0);
    assert_eq!(host.drops.count(), 0);

    let fresh = controller.request(input(12), &mut host).unwrap();
    assert_eq!(
        controller.complete_preparation(fresh.execute(&mut host), &mut host),
        CompletionOutcome::Committed
    );
    assert_eq!(
        controller.snapshot().active_assignment,
        Some(assignment(12))
    );
    assert_eq!(host.attach_count, 1);
    assert_eq!(host.switch_count, 1);
}

#[test]
fn hard_blocker_suspends_the_active_assignment_after_a_failed_replacement() {
    let mut controller = AssignmentController::<Active>::new();
    let mut host = Host::default();
    install_initial(&mut controller, &mut host);
    host.prepare_fails = true;
    let job = controller.request(input(9), &mut host).unwrap();
    assert_eq!(
        controller.complete_preparation(job.execute(&mut host), &mut host),
        CompletionOutcome::Failed(ReasonCode::PreparationFailed)
    );
    assert_eq!(controller.snapshot().state, AssignmentState::Failed);
    let generation = controller.snapshot().generation;

    controller.set_blocker(Blocker::HostUnavailable, true);
    let blocked = controller.snapshot();
    assert_eq!(blocked.state, AssignmentState::Suspended);
    assert_eq!(blocked.reason, Some(ReasonCode::HostUnavailable));
    assert_eq!(blocked.generation, generation);
    assert_eq!(blocked.active_assignment, Some(assignment(1)));

    controller.set_blocker(Blocker::HostUnavailable, false);
    assert_eq!(controller.snapshot().state, AssignmentState::Running);
    assert_eq!(controller.snapshot().reason, None);
    assert_eq!(
        controller.active_resource().map(|active| active.id),
        Some(1)
    );
    assert_eq!(host.drops.count(), 0);
}

#[test]
fn stop_and_reset_preserve_current_blockers_until_explicitly_cleared() {
    for (kind, stop_reason) in [
        (StopKind::User, ReasonCode::UserStop),
        (StopKind::Security, ReasonCode::SecurityStop),
        (StopKind::Forced, ReasonCode::ForcedStop),
    ] {
        let mut controller = AssignmentController::<Active>::new();
        let mut host = Host::default();
        install_initial(&mut controller, &mut host);
        controller.set_blocker(Blocker::SessionLocked, true);

        let token = controller.begin_stop(kind);
        controller.set_blocker(Blocker::DisplayOff, true);
        let stopping = controller.snapshot();
        assert_eq!(stopping.state, AssignmentState::Stopping);
        assert_eq!(stopping.reason, Some(stop_reason));
        assert!(stopping.blockers.contains(Blocker::SessionLocked));
        assert!(stopping.blockers.contains(Blocker::DisplayOff));
        assert_eq!(
            controller.request(input(2), &mut host).map(|_| ()),
            Err(ReasonCode::StopInProgress)
        );
        assert_eq!(controller.snapshot(), stopping);
        assert!(controller.complete_stop(token));
        assert_eq!(host.drops.count(), 1);

        controller.set_blocker(Blocker::DisplayOff, false);
        controller.set_blocker(Blocker::HostUnavailable, true);
        let detached = controller.snapshot();
        assert_eq!(detached.state, AssignmentState::Detached);
        assert_eq!(detached.reason, Some(stop_reason));
        assert!(detached.blockers.contains(Blocker::SessionLocked));
        assert!(!detached.blockers.contains(Blocker::DisplayOff));
        assert!(detached.blockers.contains(Blocker::HostUnavailable));
        // PWR-001 priority: safety/invalid host outranks lock.
        assert_eq!(
            controller.request(input(2), &mut host).map(|_| ()),
            Err(ReasonCode::HostUnavailable)
        );
        assert_eq!(controller.snapshot(), detached);

        assert!(controller.reset_unloaded());
        let unloaded = controller.snapshot();
        assert_eq!(unloaded.state, AssignmentState::Unloaded);
        assert_eq!(unloaded.blockers, detached.blockers);
        assert_eq!(unloaded.reason, Some(ReasonCode::HostUnavailable));
        assert_eq!(
            controller.request(input(2), &mut host).map(|_| ()),
            Err(ReasonCode::HostUnavailable)
        );
        controller.set_blocker(Blocker::HostUnavailable, false);
        assert_eq!(
            controller.snapshot().reason,
            Some(ReasonCode::SessionLocked)
        );
        assert_eq!(
            controller.request(input(2), &mut host).map(|_| ()),
            Err(ReasonCode::SessionLocked)
        );
        assert_eq!(host.validate_count, 1);
        assert_eq!(host.attach_count, 1);
        assert_eq!(host.switch_count, 1);

        controller.set_blocker(Blocker::SessionLocked, false);
        let fresh = controller.request(input(2), &mut host).unwrap();
        assert_eq!(
            controller.complete_preparation(fresh.execute(&mut host), &mut host),
            CompletionOutcome::Committed
        );
        assert_eq!(controller.snapshot().state, AssignmentState::Running);
        assert_eq!(controller.snapshot().active_assignment, Some(assignment(2)));
    }
}

#[test]
fn preserved_assignment_presents_during_and_after_failed_replacement() {
    let mut controller = AssignmentController::<Active>::new();
    let mut host = Host::default();
    install_initial(&mut controller, &mut host);
    let job = controller.request(input(2), &mut host).unwrap();
    assert_eq!(
        pause_action(controller.snapshot(), suspend_policy()),
        Ok(PauseAction::Continue)
    );
    host.prepare_fails = true;
    assert_eq!(
        controller.complete_preparation(job.execute(&mut host), &mut host),
        CompletionOutcome::Failed(ReasonCode::PreparationFailed)
    );
    let failed = controller.snapshot();
    assert_eq!(failed.state, AssignmentState::Failed);
    assert_eq!(failed.reason, Some(ReasonCode::PreparationFailed));
    assert_eq!(failed.active_assignment, Some(assignment(1)));
    assert_eq!(
        pause_action(failed, suspend_policy()),
        Ok(PauseAction::Continue)
    );
    assert_eq!(controller.snapshot(), failed);
}

#[test]
fn soft_user_pause_during_preparation_does_not_cancel_replacement() {
    let mut controller = AssignmentController::<Active>::new();
    let mut host = Host::default();
    install_initial(&mut controller, &mut host);
    let job = controller.request(input(9), &mut host).unwrap();
    controller.set_blocker(Blocker::UserPause, true);
    assert_eq!(controller.snapshot().state, AssignmentState::Preparing);
    assert_eq!(
        controller.complete_preparation(job.execute(&mut host), &mut host),
        CompletionOutcome::Committed
    );
    assert_eq!(controller.snapshot().active_assignment, Some(assignment(9)));
    assert_eq!(controller.snapshot().state, AssignmentState::Paused);
    assert!(controller.snapshot().blockers.contains(Blocker::UserPause));
    controller.set_blocker(Blocker::UserPause, false);
    assert_eq!(controller.snapshot().state, AssignmentState::Running);
}

#[test]
fn requests_are_rejected_during_security_and_forced_stop() {
    for (kind, reason) in [
        (StopKind::Security, ReasonCode::SecurityStop),
        (StopKind::Forced, ReasonCode::ForcedStop),
    ] {
        let mut controller = AssignmentController::<Active>::new();
        let mut host = Host::default();
        install_initial(&mut controller, &mut host);
        let token = controller.begin_stop(kind);
        assert_eq!(token.kind(), kind);
        assert_eq!(controller.snapshot().reason, Some(reason));
        let stopping = controller.snapshot();

        assert!(matches!(
            controller.request(input(10), &mut host),
            Err(ReasonCode::StopInProgress)
        ));
        assert_eq!(controller.snapshot(), stopping);
        assert_eq!(controller.snapshot().active_assignment, Some(assignment(1)));
        assert_eq!(
            controller.active_resource().map(|resource| resource.id),
            Some(1)
        );

        assert!(controller.complete_stop(token));
        assert_eq!(controller.snapshot().state, AssignmentState::Detached);
        assert_eq!(controller.snapshot().active_assignment, None);
        assert_eq!(host.drops.count(), 1);
    }
}

#[test]
fn blockers_are_independent_and_expose_the_strongest_current_state() {
    let mut controller = AssignmentController::<Active>::new();
    let mut host = Host::default();
    install_initial(&mut controller, &mut host);
    controller.set_blocker(Blocker::ThermalPolicy, true);
    assert_eq!(controller.snapshot().state, AssignmentState::Throttled);
    assert_eq!(
        controller.snapshot().reason,
        Some(ReasonCode::ThermalPolicy)
    );
    assert_eq!(controller.snapshot().active_assignment, Some(assignment(1)));
    controller.set_blocker(Blocker::ThermalPolicy, false);
    assert_eq!(controller.snapshot().state, AssignmentState::Running);
    assert_eq!(controller.snapshot().reason, None);

    controller.set_blocker(Blocker::UserPause, true);
    controller.set_blocker(Blocker::SessionLocked, true);
    assert_eq!(controller.snapshot().state, AssignmentState::Suspended);
    controller.set_blocker(Blocker::SessionLocked, false);
    assert_eq!(controller.snapshot().state, AssignmentState::Paused);
    assert_eq!(controller.snapshot().reason, Some(ReasonCode::UserPause));
    controller.set_blocker(Blocker::UserPause, false);
    assert_eq!(controller.snapshot().state, AssignmentState::Running);
}
