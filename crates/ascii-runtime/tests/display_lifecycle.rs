//! MON-003 contract: hotplug versus Apply, ambiguous identities, parking and grace expiry.
//!
//! All topology here is synthetic; no native display is enumerated.

use std::{
    sync::{Arc, Barrier, mpsc},
    thread,
    time::Duration,
};

use ascii_core::{
    AssignmentId, Generation, MonitorFallbackMatch, MonitorId, coordinates::OutputScale,
};
use ascii_runtime::outputs::{
    AttachRefresh, ConnectorName, DisplayStatus, HardwareFingerprint, HostSnapshot,
    NativeOutputHandle, OutputAction, OutputError, OutputObservation, OutputPolicy, OutputState,
    ParkReason, PlanDisposition, PlatformDisplayId, RemapChoice, TopologyCause, UserLabel,
    reconcile_outputs,
};

const GRACE: Duration = Duration::from_secs(5);

fn at(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

fn assignment(value: u8) -> AssignmentId {
    AssignmentId::new([value; 16]).expect("nonzero assignment")
}

fn hardware(value: u8) -> HardwareFingerprint {
    HardwareFingerprint::from_local_digest([value; 32]).expect("nonzero digest")
}

fn platform(value: u8) -> PlatformDisplayId {
    PlatformDisplayId::from_local_digest([value; 32]).expect("nonzero digest")
}

fn connector(name: &str) -> ConnectorName {
    ConnectorName::new(name).expect("connector")
}

fn output(native: u64, x: i32) -> OutputObservation {
    OutputObservation::new(
        NativeOutputHandle::new(native),
        MonitorFallbackMatch::new(x, 0, 1920, 1080).expect("geometry"),
    )
}

fn snapshot(generation: u64, epoch: u64, outputs: Vec<OutputObservation>) -> HostSnapshot {
    HostSnapshot::new(
        Generation::from_value(generation),
        epoch,
        TopologyCause::Hotplug,
        outputs,
    )
    .expect("valid snapshot")
}

fn refresh(package_available: bool) -> AttachRefresh {
    AttachRefresh {
        scale: OutputScale::new(1.5, 1.5).expect("scale"),
        backend_available: true,
        package_available,
    }
}

fn state() -> OutputState {
    OutputState::new(OutputPolicy::new(GRACE).expect("bounded grace"))
}

fn apply(state: &mut OutputState, snapshot: &HostSnapshot, now: Duration) -> Vec<MonitorId> {
    let plan = reconcile_outputs(state, snapshot);
    state.apply_plan(snapshot, &plan, now).expect("apply plan")
}

/// Discovers one display, assigns it and attaches it.
fn attached_display(
    state: &mut OutputState,
    snapshot: &HostSnapshot,
    native: u64,
    value: u8,
) -> MonitorId {
    let display = state
        .display_for_native(NativeOutputHandle::new(native))
        .expect("discovered display");
    state
        .assign(display, Some(assignment(value)))
        .expect("assign");
    state.attach(display, refresh(true), at(0)).expect("attach");
    assert_eq!(state.generation(), Some(snapshot.generation()));
    display
}

fn lease_of(state: &OutputState, display: MonitorId) -> ascii_runtime::outputs::LeaseId {
    match state.status(display) {
        Some(DisplayStatus::Attached { lease }) => lease,
        other => panic!("expected attached display, got {other:?}"),
    }
}

#[test]
fn hotplug_during_preparation_cancels_dead_surface_work() {
    let mut state = state();
    let first = snapshot(1, 1, vec![output(10, 0).with_hardware(hardware(1))]);
    apply(&mut state, &first, at(0));
    let display = attached_display(&mut state, &first, 10, 7);

    // Apply begins preparing a frame for the attached lease on a worker.
    let ticket = state.begin_surface_work(display).expect("ticket");
    let worker_ticket = ticket.clone();
    let started = Arc::new(Barrier::new(2));
    let worker_started = Arc::clone(&started);
    let (cancelled_tx, cancelled_rx) = mpsc::channel();
    let worker = thread::spawn(move || {
        worker_started.wait();
        while !worker_ticket.is_cancelled() {
            thread::yield_now();
        }
        cancelled_tx.send(()).expect("report cancellation");
    });
    started.wait();

    // Unplug while preparation is in flight.
    let unplugged = snapshot(2, 1, Vec::new());
    let plan = reconcile_outputs(&state, &unplugged);
    assert_eq!(plan.retired_leases(), vec![ticket.lease()]);
    state.apply_plan(&unplugged, &plan, at(1)).expect("apply");
    cancelled_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("worker observes cancellation");
    worker.join().expect("worker");

    let mut presented = false;
    assert_eq!(
        state.commit_present(&ticket, |_| presented = true),
        Err(OutputError::RetiredLease)
    );
    assert!(!presented, "dead surface must never be targeted");
    assert_eq!(state.assignment(display), Some(assignment(7)));
    assert_eq!(
        state.status(display),
        Some(DisplayStatus::Parked {
            reason: ParkReason::Disconnected,
            resources_held: true,
        })
    );
    println!("retired lease {:?}; preparation cancelled", ticket.lease());
}

#[test]
fn old_completion_cannot_target_replacement_lease_after_replug() {
    let mut state = state();
    let first = snapshot(1, 1, vec![output(10, 0).with_hardware(hardware(1))]);
    apply(&mut state, &first, at(0));
    let display = attached_display(&mut state, &first, 10, 7);
    let old_ticket = state.begin_surface_work(display).expect("ticket");

    // Commit-time hotplug: unplug and replug (new native handle) before the old commit lands.
    apply(&mut state, &snapshot(2, 1, Vec::new()), at(1));
    let replugged = snapshot(3, 1, vec![output(11, 0).with_hardware(hardware(1))]);
    let plan = reconcile_outputs(&state, &replugged);
    assert!(plan.actions().contains(&OutputAction::Attach {
        display,
        native: NativeOutputHandle::new(11),
    }));
    state.apply_plan(&replugged, &plan, at(2)).expect("apply");
    let attached = state.attach(display, refresh(true), at(2)).expect("attach");
    assert_ne!(attached.lease, old_ticket.lease());
    assert_eq!(attached.generation, Generation::from_value(3));

    assert_eq!(
        state.accept_completion(&old_ticket),
        Err(OutputError::RetiredLease)
    );
    assert_eq!(
        state.commit_present(&old_ticket, |lease| lease),
        Err(OutputError::RetiredLease)
    );
    let fresh = state.begin_surface_work(display).expect("fresh ticket");
    assert_eq!(
        state.commit_present(&fresh, |lease| lease),
        Ok(attached.lease)
    );
}

#[test]
fn native_handle_change_in_same_topology_retires_the_lease() {
    let mut state = state();
    let first = snapshot(1, 1, vec![output(10, 0).with_platform_id(platform(1))]);
    apply(&mut state, &first, at(0));
    let display = attached_display(&mut state, &first, 10, 7);
    let lease = lease_of(&state, display);
    let ticket = state.begin_surface_work(display).expect("ticket");

    let moved = snapshot(2, 1, vec![output(12, 0).with_platform_id(platform(1))]);
    let plan = reconcile_outputs(&state, &moved);
    assert_eq!(plan.retired_leases(), vec![lease]);
    state.apply_plan(&moved, &plan, at(1)).expect("apply");
    assert!(ticket.is_cancelled());
    assert_eq!(
        state.status(display),
        Some(DisplayStatus::Parked {
            reason: ParkReason::PendingAttach,
            resources_held: false,
        })
    );
}

#[test]
fn connector_rename_with_unique_hardware_preserves_assignment() {
    let mut state = state();
    let first = snapshot(
        1,
        1,
        vec![
            output(10, 0)
                .with_platform_id(platform(1))
                .with_hardware(hardware(1))
                .with_connector(connector("DISPLAY1")),
        ],
    );
    apply(&mut state, &first, at(0));
    let display = attached_display(&mut state, &first, 10, 7);

    // Docked: new connector name, new platform path, same panel.
    let docked = snapshot(
        2,
        1,
        vec![
            output(20, 0)
                .with_platform_id(platform(9))
                .with_hardware(hardware(1))
                .with_connector(connector("DISPLAY5")),
        ],
    );
    let plan = reconcile_outputs(&state, &docked);
    assert!(plan.remap_request().is_none());
    assert!(
        !plan
            .actions()
            .iter()
            .any(|action| matches!(action, OutputAction::Discover { .. }))
    );
    state.apply_plan(&docked, &plan, at(1)).expect("apply");
    let attached = state.attach(display, refresh(true), at(1)).expect("attach");
    assert_eq!(attached.assignment, assignment(7));
    assert_eq!(state.displays(), vec![display]);

    // The learned platform ID now matches even without the hardware fingerprint.
    let edid_lost = snapshot(3, 1, vec![output(20, 0).with_platform_id(platform(9))]);
    let plan = reconcile_outputs(&state, &edid_lost);
    assert_eq!(
        plan.actions(),
        &[OutputAction::Keep {
            display,
            lease: attached.lease,
        }]
    );
}

#[test]
fn duplicate_edid_after_rename_requests_remap_and_stays_parked() {
    let mut state = state();
    let first = snapshot(
        1,
        1,
        vec![
            output(10, 0)
                .with_platform_id(platform(1))
                .with_hardware(hardware(3))
                .with_connector(connector("DISPLAY1")),
            output(11, 1920)
                .with_platform_id(platform(2))
                .with_hardware(hardware(3))
                .with_connector(connector("DISPLAY2")),
        ],
    );
    apply(&mut state, &first, at(0));
    let left = attached_display(&mut state, &first, 10, 1);
    let right = attached_display(&mut state, &first, 11, 2);
    state
        .set_label(left, Some(UserLabel::new("Left").expect("label")))
        .expect("label");

    // Two identical panels reappear behind a dock under new platform paths and connector names.
    let docked = snapshot(
        2,
        1,
        vec![
            output(30, 0)
                .with_platform_id(platform(7))
                .with_hardware(hardware(3))
                .with_connector(connector("DISPLAY7")),
            output(31, 1920)
                .with_platform_id(platform(8))
                .with_hardware(hardware(3))
                .with_connector(connector("DISPLAY8")),
        ],
    );
    let plan = reconcile_outputs(&state, &docked);
    let request = plan
        .remap_request()
        .expect("ambiguous identity requests remap");
    assert_eq!(request.outputs.len(), 2);
    let candidates: Vec<_> = request.candidates.iter().map(|c| c.display).collect();
    assert_eq!(candidates, vec![left, right]);
    assert_eq!(
        request.candidates[0].label.as_ref().map(UserLabel::as_str),
        Some("Left")
    );
    assert!(
        !plan
            .actions()
            .iter()
            .any(|action| matches!(action, OutputAction::Attach { .. }))
    );
    state.apply_plan(&docked, &plan, at(1)).expect("apply");
    for display in [left, right] {
        assert_eq!(
            state.status(display),
            Some(DisplayStatus::Parked {
                reason: ParkReason::AwaitingRemap,
                resources_held: true,
            })
        );
    }

    // Ambiguity persists across a duplicate notification and a fresh identical enumeration.
    assert_eq!(
        reconcile_outputs(&state, &docked).disposition(),
        PlanDisposition::Duplicate
    );
    let again = snapshot(3, 1, docked.outputs().to_vec());
    let plan = reconcile_outputs(&state, &again);
    assert!(plan.remap_request().is_some());
    state.apply_plan(&again, &plan, at(2)).expect("apply");

    // The user picks: the left-hand output is "Left" (left), the other is right.
    let chosen = state
        .resolve_remap(
            NativeOutputHandle::new(30),
            RemapChoice::Existing(left),
            at(3),
        )
        .expect("remap");
    assert_eq!(chosen, left);
    assert!(state.pending_remap().is_some());
    state
        .resolve_remap(
            NativeOutputHandle::new(31),
            RemapChoice::Existing(right),
            at(3),
        )
        .expect("remap");
    assert!(state.pending_remap().is_none());
    assert_eq!(
        state
            .attach(left, refresh(true), at(3))
            .expect("attach")
            .assignment,
        assignment(1)
    );
    assert_eq!(
        state
            .attach(right, refresh(true), at(3))
            .expect("attach")
            .assignment,
        assignment(2)
    );

    // The explicit choice is remembered locally; the next enumeration matches without asking.
    let later = snapshot(4, 1, docked.outputs().to_vec());
    assert!(reconcile_outputs(&state, &later).remap_request().is_none());
}

#[test]
fn missing_edid_never_forces_a_match() {
    let mut state = state();
    let first = snapshot(
        1,
        1,
        vec![output(10, 0).with_connector(connector("DISPLAY1"))],
    );
    apply(&mut state, &first, at(0));
    let display = attached_display(&mut state, &first, 10, 4);

    // Same geometry, no identifiers, different connector after a dock: ambiguous, not matched.
    apply(&mut state, &snapshot(2, 1, Vec::new()), at(1));
    let returned = snapshot(
        3,
        1,
        vec![output(40, 0).with_connector(connector("DISPLAY9"))],
    );
    let plan = reconcile_outputs(&state, &returned);
    let request = plan.remap_request().expect("remap");
    assert_eq!(request.candidates[0].display, display);
    state.apply_plan(&returned, &plan, at(2)).expect("apply");
    assert_eq!(state.display_for_native(NativeOutputHandle::new(40)), None);
    assert_eq!(state.assignment(display), Some(assignment(4)));

    // Choosing "new display" keeps the parked assignment untouched.
    let fresh = state
        .resolve_remap(NativeOutputHandle::new(40), RemapChoice::NewDisplay, at(3))
        .expect("remap");
    assert_ne!(fresh, display);
    assert_eq!(state.assignment(fresh), None);
    assert_eq!(
        state.status(display),
        Some(DisplayStatus::Parked {
            reason: ParkReason::Disconnected,
            resources_held: true,
        })
    );
}

#[test]
fn grace_expiry_releases_resources_and_reconnect_restores_only_valid_assignments() {
    let mut state = state();
    let first = snapshot(
        1,
        1,
        vec![
            output(10, 0).with_hardware(hardware(1)),
            output(11, 1920).with_hardware(hardware(2)),
        ],
    );
    apply(&mut state, &first, at(0));
    let a = attached_display(&mut state, &first, 10, 1);
    let b = attached_display(&mut state, &first, 11, 2);
    assert_eq!(state.held_resource_count(), 2);

    apply(&mut state, &snapshot(2, 1, Vec::new()), at(10));
    assert_eq!(state.held_resource_count(), 2, "held within grace");
    assert!(state.expire_parked(at(14)).is_empty());
    let released = state.expire_parked(at(15));
    assert_eq!(released.len(), 2);
    assert_eq!(state.held_resource_count(), 0);
    assert!(
        state.expire_parked(at(100)).is_empty(),
        "release is idempotent"
    );
    assert_eq!(state.assignment(a), Some(assignment(1)));
    assert_eq!(state.assignment(b), Some(assignment(2)));

    let back = snapshot(3, 1, first.outputs().to_vec());
    apply(&mut state, &back, at(20));
    // A's package is still installed; B's package was removed while disconnected.
    let restored = state
        .attach(a, refresh(true), at(20))
        .expect("valid restore");
    assert_eq!(restored.assignment, assignment(1));
    assert_eq!(
        state.attach(b, refresh(false), at(20)),
        Err(OutputError::PackageUnavailable)
    );
    assert_eq!(
        state.status(b),
        Some(DisplayStatus::Parked {
            reason: ParkReason::PackageUnavailable,
            resources_held: false,
        })
    );
    assert_eq!(state.assignment(b), Some(assignment(2)), "settings kept");
    assert_eq!(state.held_resource_count(), 1);
    println!("released {} parked outputs after grace", released.len());
}

#[test]
fn compositor_recovery_and_lid_are_reenumeration_only() {
    let mut state = state();
    let outputs = vec![
        output(10, 0).with_platform_id(platform(1)),
        output(11, 1920).with_platform_id(platform(2)),
    ];
    let first = snapshot(1, 1, outputs.clone());
    apply(&mut state, &first, at(0));
    let internal = attached_display(&mut state, &first, 10, 1);
    let external = attached_display(&mut state, &first, 11, 2);

    // A lid notification whose enumeration still contains the panel changes nothing.
    let lid_noise = HostSnapshot::new(
        Generation::from_value(2),
        1,
        TopologyCause::LidOrClamshell,
        outputs.clone(),
    )
    .expect("snapshot");
    let plan = reconcile_outputs(&state, &lid_noise);
    assert!(plan.retired_leases().is_empty());
    state.apply_plan(&lid_noise, &plan, at(1)).expect("apply");

    // Clamshell: the internal panel leaves the enumeration and parks; the external keeps its lease.
    let clamshell = HostSnapshot::new(
        Generation::from_value(3),
        1,
        TopologyCause::LidOrClamshell,
        vec![outputs[1].clone()],
    )
    .expect("snapshot");
    let external_lease = lease_of(&state, external);
    let plan = reconcile_outputs(&state, &clamshell);
    assert_eq!(plan.retired_leases(), vec![lease_of(&state, internal)]);
    state.apply_plan(&clamshell, &plan, at(2)).expect("apply");
    assert_eq!(lease_of(&state, external), external_lease);

    // Compositor recovery invalidates every native handle even when identities are unchanged.
    let recovered = HostSnapshot::new(
        Generation::from_value(4),
        2,
        TopologyCause::CompositorRecovery,
        vec![outputs[1].clone()],
    )
    .expect("snapshot");
    let plan = reconcile_outputs(&state, &recovered);
    assert_eq!(plan.retired_leases(), vec![external_lease]);
    state.apply_plan(&recovered, &plan, at(3)).expect("apply");
    let reattached = state
        .attach(external, refresh(true), at(3))
        .expect("attach");
    assert_ne!(reattached.lease, external_lease);
    assert_eq!(reattached.generation, Generation::from_value(4));
}

#[test]
fn mirror_target_parks_and_cause_does_not_change_the_plan() {
    let mut state = state();
    let first = snapshot(
        1,
        1,
        vec![
            output(10, 0).with_hardware(hardware(1)),
            output(11, 1920).with_hardware(hardware(2)),
        ],
    );
    apply(&mut state, &first, at(0));
    let source = attached_display(&mut state, &first, 10, 1);
    let target = attached_display(&mut state, &first, 11, 2);

    let mirrored_outputs = vec![
        output(10, 0).with_hardware(hardware(1)),
        output(11, 0)
            .with_hardware(hardware(2))
            .mirroring(NativeOutputHandle::new(10)),
    ];
    let plans: Vec<_> = [TopologyCause::MirrorChange, TopologyCause::Unknown]
        .into_iter()
        .map(|cause| {
            let snapshot = HostSnapshot::new(
                Generation::from_value(2),
                1,
                cause,
                mirrored_outputs.clone(),
            )
            .expect("snapshot");
            reconcile_outputs(&state, &snapshot).actions().to_vec()
        })
        .collect();
    assert_eq!(plans[0], plans[1], "cause is diagnostic only");

    let mirrored = snapshot(2, 1, mirrored_outputs);
    apply(&mut state, &mirrored, at(1));
    assert!(matches!(
        state.status(source),
        Some(DisplayStatus::Attached { .. })
    ));
    assert_eq!(
        state.status(target),
        Some(DisplayStatus::Parked {
            reason: ParkReason::MirrorTarget,
            resources_held: true,
        })
    );

    // Unmirror: the target returns to its own assignment.
    let unmirrored = snapshot(3, 1, first.outputs().to_vec());
    apply(&mut state, &unmirrored, at(2));
    assert_eq!(
        state
            .attach(target, refresh(true), at(2))
            .expect("attach")
            .assignment,
        assignment(2)
    );
}

#[test]
fn stale_and_duplicate_snapshots_are_idempotent() {
    let mut state = state();
    let first = snapshot(5, 1, vec![output(10, 0).with_hardware(hardware(1))]);
    apply(&mut state, &first, at(0));
    let display = attached_display(&mut state, &first, 10, 1);
    let lease = lease_of(&state, display);

    let duplicate = reconcile_outputs(&state, &first);
    assert_eq!(duplicate.disposition(), PlanDisposition::Duplicate);
    assert!(
        state
            .apply_plan(&first, &duplicate, at(1))
            .expect("noop")
            .is_empty()
    );

    let stale = snapshot(4, 1, Vec::new());
    let plan = reconcile_outputs(&state, &stale);
    assert_eq!(plan.disposition(), PlanDisposition::Stale);
    assert_eq!(
        state.apply_plan(&stale, &plan, at(1)),
        Err(OutputError::StaleGeneration)
    );
    assert_eq!(lease_of(&state, display), lease);

    // A plan computed against an older state cannot be applied after the state moved.
    let next = snapshot(6, 1, vec![output(10, 0).with_hardware(hardware(1))]);
    let old_plan = reconcile_outputs(&state, &next);
    let newer = snapshot(7, 1, Vec::new());
    let unplug_plan = reconcile_outputs(&state, &newer);
    state
        .apply_plan(&newer, &unplug_plan, at(2))
        .expect("apply");
    assert_eq!(
        state.apply_plan(&next, &old_plan, at(2)),
        Err(OutputError::StaleGeneration)
    );
}

#[test]
fn snapshots_are_validated_and_bounded() {
    let duplicate = HostSnapshot::new(
        Generation::from_value(1),
        1,
        TopologyCause::Hotplug,
        vec![output(1, 0), output(1, 1920)],
    );
    assert!(matches!(duplicate, Err(OutputError::InvalidSnapshot(_))));
    let orphan_mirror = HostSnapshot::new(
        Generation::from_value(1),
        1,
        TopologyCause::Hotplug,
        vec![output(1, 0).mirroring(NativeOutputHandle::new(9))],
    );
    assert!(matches!(
        orphan_mirror,
        Err(OutputError::InvalidSnapshot(_))
    ));
    let too_many = HostSnapshot::new(
        Generation::from_value(1),
        1,
        TopologyCause::Hotplug,
        (0..=ascii_runtime::outputs::MAX_SNAPSHOT_OUTPUTS as u64)
            .map(|native| output(native, 0))
            .collect(),
    );
    assert!(matches!(too_many, Err(OutputError::InvalidSnapshot(_))));
}

/// PWR-002 contract: lock, suspend, session switch, shell/compositor loss and stop priority.
///
/// Every notification, probe and completion is synthetic and injected in a chosen order; no
/// native session, power or shell notification is subscribed.
mod lifecycle_safety {
    use std::num::NonZeroU64;

    use ascii_core::Generation;
    use ascii_runtime::cancel::{
        CancelLevel, CancelReason, CancelScope, CommitOutcome, JobKind, ObservationPermission,
        ObserverRegistry, SensitiveHistory,
    };
    use ascii_runtime::clock::{MediaClock, MonoTime, PlaybackRate};
    use ascii_runtime::outputs::{HostSnapshot, TopologyCause, reconcile_outputs};
    use ascii_runtime::pause::PlaybackPositionPolicy;
    use ascii_runtime::power::{
        EffectiveMode, PauseReason, PolicyResponse, PowerResponses, ReasonScope,
    };
    use ascii_runtime::scheduler::{
        RuntimeAction, RuntimeInputs, Scheduler, SchedulerConfig, StreamContent, StreamId,
        StreamSpec,
    };
    use ascii_runtime::session::{
        FeedSet, FrameStep, LifecycleActions, LifecycleCoordinator, LifecycleError,
        LifecyclePolicy, ObserverFeed, RecoveryPolicy, RecoveryStep, ReprobeReport, SessionKey,
        SessionSignal, ShellComponent, StopCause, resume_media_position,
    };
    use ascii_runtime::transition::HostHealth;
    use ascii_runtime::{MemoryUsage, ResourceBudget, ResourceLimits, StopKind};

    use super::{apply, attached_display, lease_of, output, platform, refresh, snapshot, state};

    const MS: u64 = 1_000_000;
    const HOUR_MS: u64 = 3_600_000;

    fn t(ms: u64) -> MonoTime {
        MonoTime::from_nanos(ms * MS)
    }

    fn responses() -> PowerResponses {
        PowerResponses::new(
            PolicyResponse::Throttle,
            PolicyResponse::Static,
            PolicyResponse::Throttle,
        )
    }

    fn key(user: u8, session: u32) -> SessionKey {
        SessionKey::new([user; 32], session).expect("nonzero user digest")
    }

    fn coordinator(policy: LifecyclePolicy) -> LifecycleCoordinator {
        LifecycleCoordinator::new(policy, key(1, 1), t(0)).expect("valid policy")
    }

    fn report(topology_generation: u64) -> ReprobeReport {
        ReprobeReport {
            topology_generation,
            latest_external_event: 0,
        }
    }

    const ALL_FEEDS: [ObserverFeed; 4] = ObserverFeed::ALL;

    fn permission(feed: ObserverFeed) -> ObservationPermission {
        match feed {
            ObserverFeed::PointerPosition | ObserverFeed::PointerButtons => {
                ObservationPermission::Pointer
            }
            ObserverFeed::WindowRectangles | ObserverFeed::WindowState => {
                ObservationPermission::Window
            }
        }
    }

    /// Minimal host: real observer scopes with sensitive histories and a cancellable job tree.
    struct Host {
        app: CancelScope,
        observers: ObserverRegistry,
        histories: Vec<(ObserverFeed, SensitiveHistory<u64>)>,
        source: CancelScope,
    }

    impl Host {
        fn new() -> Self {
            let app = CancelScope::application();
            let assignment = app.child(CancelLevel::Assignment).expect("assignment");
            let source = assignment.child(CancelLevel::Source).expect("source");
            Self {
                observers: ObserverRegistry::new(app.clone()),
                app,
                histories: Vec::new(),
                source,
            }
        }

        fn start(&mut self, feed: ObserverFeed) {
            let history = self
                .observers
                .subscribe::<u64>(permission(feed), 8)
                .expect("subscribe");
            for sample in 0..4 {
                history.record(sample).expect("record");
            }
            self.histories.push((feed, history));
        }

        fn running(&self) -> FeedSet {
            let feeds: Vec<ObserverFeed> = self
                .histories
                .iter()
                .filter(|(_, history)| !history.scope().is_cancelled())
                .map(|(feed, _)| *feed)
                .collect();
            FeedSet::of(&feeds)
        }

        fn retained_samples(&self) -> usize {
            self.histories
                .iter()
                .map(|(_, history)| history.len())
                .sum()
        }

        /// Executes the coordinator's synchronous actions; nothing here waits.
        fn execute(&mut self, actions: &LifecycleActions) {
            if actions.clear_histories || !actions.stop_feeds.is_empty() {
                self.observers.unsubscribe_all(CancelReason::Superseded);
            }
            if let Some(reason) = actions.cancel_nonessential {
                self.source
                    .cancel_children(reason, |level| matches!(level, CancelLevel::Job(_)));
            }
        }
    }

    #[test]
    fn lock_during_apply_seek_and_exit_stops_feeds_and_decode_before_the_next_frame() {
        let mut lifecycle = coordinator(LifecyclePolicy::new(responses()));
        let mut host = Host::new();
        let granted = FeedSet::of(&[
            ObserverFeed::PointerPosition,
            ObserverFeed::WindowRectangles,
        ]);
        lifecycle.set_feed_grants(granted);
        for feed in granted.iter() {
            lifecycle.start_feed(feed).expect("granted feed starts");
            host.start(feed);
        }
        assert_eq!(
            lifecycle.start_feed(ObserverFeed::PointerButtons),
            Err(LifecycleError::FeedNotGranted)
        );

        // Apply, seek and conversion work is in flight under the current epoch.
        let FrameStep::Render { epoch: before, .. } = lifecycle.begin_frame(t(16)) else {
            panic!("open coordinator renders");
        };
        assert!(lifecycle.admit_decode(before));
        let apply_job = host.source.child(CancelLevel::Job(JobKind::Frame)).unwrap();
        let seek_job = host
            .source
            .child(CancelLevel::Job(JobKind::Conversion))
            .unwrap();

        // Lock arrives mid-Apply/seek.
        let actions = lifecycle.signal(SessionSignal::Locked, t(20)).unwrap();
        assert!(actions.stop_decode && actions.clear_histories);
        assert_eq!(actions.stop_feeds, granted);
        assert!(
            !actions.release_surfaces,
            "lock keeps the surface; it only stops work"
        );
        host.execute(&actions);

        // Immediate safety: nothing is admitted after the signal, before any later frame.
        assert_eq!(lifecycle.begin_frame(t(21)), FrameStep::Blocked);
        assert!(!lifecycle.admit_decode(before));
        assert!(!lifecycle.admit_decode(lifecycle.epoch()));
        assert!(!lifecycle.admit_completion(before));
        assert_eq!(host.running(), FeedSet::EMPTY);
        assert_eq!(
            host.retained_samples(),
            0,
            "no capture or input data crosses lock"
        );
        assert_eq!(host.observers.active(ObservationPermission::Pointer), 0);
        assert!(matches!(
            apply_job.commit((), |()| ()),
            CommitOutcome::Discarded(_)
        ));
        assert!(matches!(
            seek_job.commit((), |()| ()),
            CommitOutcome::Discarded(_)
        ));
        assert_eq!(
            lifecycle.start_feed(ObserverFeed::PointerPosition),
            Err(LifecycleError::Blocked)
        );
        let decision = lifecycle.arbiter().decision(None);
        assert_eq!(decision.mode, EffectiveMode::Suspended);
        assert_eq!(decision.reason.unwrap().reason, PauseReason::SessionLocked);

        // A user stop requested while locked never animates.
        let mut probe = lifecycle.clone();
        let (exit, _) = probe.plan_exit(StopCause::User);
        assert!(!exit.animate);
        assert_eq!(exit.health, HostHealth::Locked);

        // The window-rectangle grant is withdrawn while locked.
        lifecycle.set_feed_grants(FeedSet::of(&[ObserverFeed::PointerPosition]));

        // Unlock reopens without restoring anything by itself.
        let actions = lifecycle
            .signal(SessionSignal::Unlocked, t(2 * HOUR_MS))
            .unwrap();
        assert!(lifecycle.is_open());
        assert!(actions.reset_temporal_history);
        assert_eq!(
            actions.revalidate_feeds,
            FeedSet::of(&[ObserverFeed::PointerPosition])
        );
        assert_eq!(lifecycle.running_feeds(), FeedSet::EMPTY);
        assert_eq!(
            lifecycle.start_feed(ObserverFeed::PointerPosition),
            Err(LifecycleError::RevalidationRequired)
        );
        // The OS now reports only pointer position as permitted.
        let restarted = lifecycle
            .revalidate_feeds(FeedSet::of(&[ObserverFeed::PointerPosition]))
            .unwrap();
        assert_eq!(restarted, FeedSet::of(&[ObserverFeed::PointerPosition]));
        assert!(
            !lifecycle
                .running_feeds()
                .contains(ObserverFeed::WindowRectangles)
        );
        assert_eq!(
            lifecycle.start_feed(ObserverFeed::WindowRectangles),
            Err(LifecycleError::FeedNotGranted)
        );

        // Stale Apply/seek completions stay dead; the first frame does not replay the lock.
        assert!(!lifecycle.admit_completion(before));
        match lifecycle.begin_frame(t(2 * HOUR_MS)) {
            FrameStep::Render { epoch, delta_ns } => {
                assert!(epoch > before);
                assert_eq!(delta_ns, 0);
                assert!(lifecycle.admit_decode(epoch));
            }
            FrameStep::Blocked => panic!("unlocked coordinator renders"),
        }
        assert!(!host.app.is_cancelled());
    }

    #[test]
    fn multi_hour_sleep_resumes_with_bounded_delta_current_topology_and_no_backlog() {
        let mut policy = LifecyclePolicy::new(responses());
        policy.position = PlaybackPositionPolicy::RealignToClock;
        let mut lifecycle = coordinator(policy);
        let mut outputs = state();
        let before = snapshot(1, 1, vec![output(10, 0).with_platform_id(platform(1))]);
        apply(&mut outputs, &before, super::at(0));
        let display = attached_display(&mut outputs, &before, 10, 1);
        let old_lease = lease_of(&outputs, display);
        lifecycle.observe_topology(1);

        let budget = ResourceBudget::new(ResourceLimits::new(4, 4, 4, 1 << 20, 0));
        let mut scheduler = Scheduler::new(budget, SchedulerConfig::new(), t(0)).unwrap();
        let sim = StreamSpec {
            stream: StreamId(1),
            source: 7,
            timeline: 1,
            seek_epoch: 0,
            start_us: 0,
            rate: PlaybackRate::new(1, 1).unwrap(),
            settings_epoch: 0,
            content: StreamContent::Simulation {
                step_ns: NonZeroU64::new(16 * MS).unwrap(),
            },
            frame_cost: MemoryUsage::new(1024, 0),
            scratch_cost: MemoryUsage::new(512, 0),
            transition_cost: None,
        };
        let tick = |scheduler: &mut Scheduler, ms: u64, epoch: u64| {
            scheduler.tick(
                t(ms),
                &RuntimeInputs {
                    topology_epoch: epoch,
                    streams: vec![sim],
                    events: Vec::new(),
                },
            )
        };
        tick(&mut scheduler, 0, 1);
        let mut media = MediaClock::new(0, t(0), PlaybackRate::new(1, 1).unwrap()).unwrap();

        // Suspend: persist bounded state, release fragile surfaces, stop everything now.
        let suspend = lifecycle
            .signal(SessionSignal::Suspending, t(1_000))
            .unwrap();
        assert!(suspend.stop_decode && suspend.persist_state && suspend.release_surfaces);
        assert_eq!(lifecycle.begin_frame(t(1_001)), FrameStep::Blocked);
        media.pause(t(1_000)).unwrap();
        let paused_at = media.media_time_at(t(1_000)).unwrap();

        // Five hours later the machine wakes with a different display arrangement.
        let wake = 1_000 + 5 * HOUR_MS;
        let resumed = lifecycle.signal(SessionSignal::Resumed, t(wake)).unwrap();
        assert!(resumed.reprobe_required && resumed.retire_leases);
        assert_eq!(lifecycle.begin_frame(t(wake)), FrameStep::Blocked);
        let unlock_early = lifecycle.signal(SessionSignal::DisplayOn, t(wake)).unwrap();
        assert!(
            unlock_early.resume.is_none(),
            "no presentation before reprobe"
        );

        // A reprobe that only repeats the pre-sleep topology is rejected.
        assert_eq!(
            lifecycle.reprobe_completed(report(1), t(wake + 5)),
            Err(LifecycleError::StaleTopology)
        );
        assert!(!lifecycle.is_open());

        let after = HostSnapshot::new(
            Generation::from_value(2),
            2,
            TopologyCause::ResumeReprobe,
            vec![
                output(20, 0).with_platform_id(platform(1)),
                output(21, 1920).with_platform_id(platform(2)),
            ],
        )
        .unwrap();
        let plan = reconcile_outputs(&outputs, &after);
        assert_eq!(
            plan.retired_leases(),
            vec![old_lease],
            "stale handle retired"
        );
        outputs
            .apply_plan(&after, &plan, super::at(wake / 1_000))
            .unwrap();
        let reattached = outputs
            .attach(display, refresh(true), super::at(wake / 1_000))
            .unwrap();
        assert_ne!(reattached.lease, old_lease);

        let reopen = wake + 40;
        let actions = lifecycle
            .reprobe_completed(
                ReprobeReport {
                    topology_generation: 2,
                    latest_external_event: 9,
                },
                t(reopen),
            )
            .unwrap();
        let plan = actions.resume.expect("reopened with a resume plan");
        assert_eq!(plan.monotonic_baseline_ns, t(reopen).as_nanos());
        assert_eq!(plan.discard_external_events_through, 9);
        assert_eq!(plan.position, PlaybackPositionPolicy::RealignToClock);
        assert!(actions.reset_temporal_history);

        // Bounded delta: zero on the first frame, real cadence next, clamped after a stall.
        let FrameStep::Render { delta_ns, .. } = lifecycle.begin_frame(t(reopen)) else {
            panic!("renders after reprobe");
        };
        assert_eq!(delta_ns, 0);
        let FrameStep::Render { delta_ns, .. } = lifecycle.begin_frame(t(reopen + 16)) else {
            panic!("renders");
        };
        assert_eq!(delta_ns, 16 * MS);
        let FrameStep::Render { delta_ns, .. } = lifecycle.begin_frame(t(reopen + 60_016)) else {
            panic!("renders");
        };
        assert_eq!(delta_ns, policy.max_frame_delta_ns.get());

        // The scheduler sees the new topology, resets history and never replays five hours.
        let actions = tick(&mut scheduler, reopen, 2);
        let steps: u32 = actions
            .actions
            .iter()
            .filter_map(|action| match action {
                RuntimeAction::Simulate { steps, .. } => Some(*steps),
                _ => None,
            })
            .sum();
        assert!(steps <= SchedulerConfig::new().max_simulation_steps);
        assert!(
            actions
                .actions
                .iter()
                .any(|action| matches!(action, RuntimeAction::ResetHistory { .. }))
        );
        assert!(actions.actions.len() <= 4, "no frame catch-up backlog");

        // Realign seeks once to the wrapped position instead of decoding the gap.
        let loop_us = NonZeroU64::new(10_000_000).unwrap();
        let target = resume_media_position(
            plan.position,
            paused_at,
            (reopen - 1_000) * MS,
            Some(loop_us),
        );
        assert_eq!(
            target,
            ((paused_at as u64 + (reopen - 1_000) * 1_000) % loop_us) as i64
        );
        media.seek(target, t(reopen)).unwrap();
        media.resume(t(reopen)).unwrap();
        assert_eq!(media.media_time_at(t(reopen)).unwrap(), target);
        assert_eq!(
            resume_media_position(
                PlaybackPositionPolicy::RestoreSavedPosition,
                paused_at,
                5 * HOUR_MS * MS,
                Some(loop_us),
            ),
            paused_at
        );
    }

    #[test]
    fn wake_without_a_suspend_notification_still_waits_for_reprobe() {
        let mut lifecycle = coordinator(LifecyclePolicy::new(responses()));
        lifecycle.observe_topology(4);
        let actions = lifecycle.signal(SessionSignal::Resumed, t(10)).unwrap();
        assert!(actions.stop_decode && actions.reprobe_required);
        assert!(
            lifecycle
                .arbiter()
                .active_reasons(None)
                .contains(PauseReason::SystemSuspend)
        );
        assert_eq!(lifecycle.begin_frame(t(11)), FrameStep::Blocked);
        assert_eq!(
            lifecycle.signal(SessionSignal::ReprobeCompleted, t(12)),
            Err(LifecycleError::ReprobeNeedsReport)
        );
        lifecycle.reprobe_completed(report(5), t(12)).unwrap();
        assert!(lifecycle.is_open());
        assert_eq!(
            lifecycle.reprobe_completed(report(6), t(13)),
            Err(LifecycleError::NoReprobePending)
        );
    }

    #[test]
    fn session_switch_never_shares_writable_ipc_or_observation_history() {
        assert_eq!(
            SessionKey::new([0; 32], 1),
            Err(LifecycleError::InvalidSessionKey)
        );
        let mut lifecycle = coordinator(LifecyclePolicy::new(responses()));
        let mut host = Host::new();
        lifecycle.set_feed_grants(FeedSet::of(&ALL_FEEDS));
        for feed in ALL_FEEDS {
            lifecycle.start_feed(feed).unwrap();
            host.start(feed);
        }
        let owner = lifecycle.owner();
        let grant = lifecycle.authorize_ipc_writer(owner).unwrap();
        assert!(lifecycle.ipc_writer_valid(grant));

        // Another user, and the same user in another session, never get a writer.
        assert_eq!(
            lifecycle.authorize_ipc_writer(key(2, 2)),
            Err(LifecycleError::CrossSession)
        );
        assert_eq!(
            lifecycle.authorize_ipc_writer(key(1, 2)),
            Err(LifecycleError::CrossSession)
        );

        // Fast user switch away: revoke writers and clear transient history now.
        let actions = lifecycle.signal(SessionSignal::Disconnected, t(5)).unwrap();
        assert!(actions.revoke_ipc_writers && actions.clear_histories);
        assert!(actions.persist_state && actions.release_surfaces);
        assert_eq!(actions.stop_feeds, FeedSet::of(&ALL_FEEDS));
        host.execute(&actions);
        assert_eq!(host.retained_samples(), 0);
        assert_eq!(host.observers.active(ObservationPermission::Window), 0);
        assert!(!lifecycle.ipc_writer_valid(grant));
        assert_eq!(
            lifecycle.authorize_ipc_writer(owner),
            Err(LifecycleError::Blocked)
        );
        assert_eq!(
            lifecycle.authorize_ipc_writer(key(2, 1)),
            Err(LifecycleError::CrossSession)
        );

        // An unlock observed while switched away does not reopen anything.
        lifecycle.signal(SessionSignal::Locked, t(6)).unwrap();
        lifecycle.signal(SessionSignal::Unlocked, t(7)).unwrap();
        assert!(!lifecycle.is_open());

        // Switching back requires a reprobe and a fresh writer grant.
        lifecycle.observe_topology(3);
        let back = lifecycle.signal(SessionSignal::Reconnected, t(8)).unwrap();
        assert!(back.reprobe_required);
        assert!(!lifecycle.is_open());
        let reopened = lifecycle.reprobe_completed(report(4), t(9)).unwrap();
        assert!(lifecycle.is_open());
        assert_eq!(reopened.revalidate_feeds, FeedSet::of(&ALL_FEEDS));
        assert!(
            !lifecycle.ipc_writer_valid(grant),
            "old writer stays revoked"
        );
        let fresh = lifecycle.authorize_ipc_writer(owner).unwrap();
        assert!(lifecycle.ipc_writer_valid(fresh));
        assert_ne!(fresh, grant);
        assert_eq!(lifecycle.running_feeds(), FeedSet::EMPTY);
        assert_eq!(
            host.retained_samples(),
            0,
            "nothing reappears after switching back"
        );
    }

    #[test]
    fn overlapping_session_facts_reopen_only_after_the_last_clear() {
        let facts = [
            (SessionSignal::Locked, SessionSignal::Unlocked),
            (SessionSignal::DisplayOff, SessionSignal::DisplayOn),
            (
                SessionSignal::SecureDesktopEntered,
                SessionSignal::SecureDesktopLeft,
            ),
            (SessionSignal::Disconnected, SessionSignal::Reconnected),
        ];
        let orders: [[usize; 4]; 4] = [[0, 1, 2, 3], [3, 2, 1, 0], [1, 3, 0, 2], [2, 0, 3, 1]];
        for mask in 1u8..16 {
            for order in orders {
                let mut lifecycle = coordinator(LifecyclePolicy::new(responses()));
                let chosen: Vec<usize> = order
                    .into_iter()
                    .filter(|index| mask & (1 << index) != 0)
                    .collect();
                let mut now = 1;
                let mut epoch = lifecycle.epoch();
                for &index in &chosen {
                    lifecycle.signal(facts[index].0, t(now)).unwrap();
                    assert!(lifecycle.epoch() > epoch);
                    epoch = lifecycle.epoch();
                    now += 1;
                }
                for (position, &index) in chosen.iter().rev().enumerate() {
                    let actions = lifecycle.signal(facts[index].1, t(now)).unwrap();
                    now += 1;
                    if actions.reprobe_required {
                        lifecycle.observe_topology(now);
                        assert!(!lifecycle.is_open());
                        lifecycle
                            .reprobe_completed(report(now + 1), t(now))
                            .unwrap();
                    }
                    let last = position + 1 == chosen.len();
                    assert_eq!(
                        lifecycle.is_open(),
                        last,
                        "mask {mask:#06b} order {order:?}"
                    );
                    assert_eq!(lifecycle.admit_decode(epoch), last);
                }
            }
        }
    }

    #[test]
    fn shell_loss_retires_leases_and_recovery_is_bounded_and_stoppable() {
        let mut policy = LifecyclePolicy::new(responses());
        policy.recovery = RecoveryPolicy {
            max_attempts: 3,
            initial_backoff_ns: NonZeroU64::new(100 * MS).unwrap(),
            max_backoff_ns: NonZeroU64::new(250 * MS).unwrap(),
        };
        let mut lifecycle = coordinator(policy);
        lifecycle.observe_topology(7);
        let FrameStep::Render { epoch: live, .. } = lifecycle.begin_frame(t(1)) else {
            panic!("renders");
        };

        let lost = lifecycle
            .host_lost(ShellComponent::Explorer, t(10))
            .unwrap();
        assert!(lost.retire_leases && lost.release_surfaces && lost.stop_decode);
        assert!(
            !lifecycle.admit_completion(live),
            "stale jobs cannot resurrect surfaces"
        );
        let decision = lifecycle.arbiter().decision(None);
        assert_eq!(decision.reason.unwrap().reason, PauseReason::InvalidHost);
        assert_eq!(decision.reason.unwrap().scope, ReasonScope::Global);

        assert_eq!(
            lifecycle.poll_recovery(t(50)).unwrap(),
            RecoveryStep::Wait { until: t(110) }
        );
        let RecoveryStep::Attempt {
            attempt: 1,
            epoch: first,
            component: ShellComponent::Explorer,
        } = lifecycle.poll_recovery(t(110)).unwrap()
        else {
            panic!("first attempt is due");
        };
        // Only one attempt per poll, then backoff doubles (bounded by the maximum).
        assert_eq!(
            lifecycle.poll_recovery(t(110)).unwrap(),
            RecoveryStep::Wait { until: t(310) }
        );

        // The compositor is lost again before the first attempt reports success.
        lifecycle
            .host_lost(ShellComponent::Compositor, t(120))
            .unwrap();
        assert_eq!(
            lifecycle.host_recovered(first, report(8), t(130)),
            Err(LifecycleError::StaleRecoveryAttempt)
        );
        let RecoveryStep::Attempt {
            attempt: 2,
            epoch: second,
            component: ShellComponent::Compositor,
        } = lifecycle.poll_recovery(t(400)).unwrap()
        else {
            panic!("second attempt keeps the attempt count");
        };
        assert_eq!(
            lifecycle.host_recovered(second, report(7), t(401)),
            Err(LifecycleError::StaleTopology)
        );
        let actions = lifecycle.host_recovered(second, report(8), t(402)).unwrap();
        assert!(lifecycle.is_open());
        assert!(actions.reset_temporal_history);
        assert_eq!(lifecycle.poll_recovery(t(403)).unwrap(), RecoveryStep::Idle);
        assert!(lifecycle.arbiter().decision(None).is_playing());

        // Exhaustion leaves a host fault instead of retrying forever.
        lifecycle
            .host_lost(ShellComponent::DisplayManager, t(1_000))
            .unwrap();
        let mut now = 1_000;
        let mut attempts = 0;
        loop {
            now += 300;
            match lifecycle.poll_recovery(t(now)).unwrap() {
                RecoveryStep::Attempt { .. } => attempts += 1,
                RecoveryStep::Wait { .. } => {}
                RecoveryStep::Exhausted => break,
                other => panic!("unexpected {other:?}"),
            }
            assert!(now < 10_000, "recovery is bounded");
        }
        assert_eq!(attempts, 3);
        assert!(
            lifecycle
                .arbiter()
                .active_reasons(None)
                .contains(PauseReason::HostFault)
        );
        assert!(!lifecycle.is_open());
        // A user retry restarts recovery; stopping it is honored immediately.
        lifecycle.restart_recovery(t(now)).unwrap();
        assert!(
            !lifecycle
                .arbiter()
                .active_reasons(None)
                .contains(PauseReason::HostFault)
        );
        lifecycle.stop_recovery();
        assert_eq!(
            lifecycle.poll_recovery(t(now + 1_000)).unwrap(),
            RecoveryStep::Stopped
        );
        assert_eq!(
            lifecycle.host_recovered(lifecycle.epoch(), report(9), t(now + 1_001)),
            Err(LifecycleError::NotRecovering)
        );
        assert!(!lifecycle.is_open());
    }

    #[test]
    fn only_a_healthy_user_stop_may_play_an_exit_animation() {
        let causes = [
            (StopCause::User, true, HostHealth::Healthy, StopKind::User),
            (
                StopCause::Forced,
                false,
                HostHealth::ShuttingDown,
                StopKind::Forced,
            ),
            (
                StopCause::PermissionLost,
                false,
                HostHealth::ShuttingDown,
                StopKind::Security,
            ),
            (
                StopCause::OsShutdown,
                false,
                HostHealth::ShuttingDown,
                StopKind::Forced,
            ),
            (
                StopCause::Crash,
                false,
                HostHealth::SurfaceBroken,
                StopKind::Forced,
            ),
        ];
        for (cause, animate, health, kind) in causes {
            let mut lifecycle = coordinator(LifecyclePolicy::new(responses()));
            lifecycle.set_feed_grants(FeedSet::of(&[ObserverFeed::PointerPosition]));
            lifecycle.start_feed(ObserverFeed::PointerPosition).unwrap();
            let epoch = lifecycle.epoch();
            let (plan, actions) = lifecycle.plan_exit(cause);
            assert_eq!(plan.animate, animate, "{cause:?}");
            assert_eq!(plan.health, health, "{cause:?}");
            assert_eq!(plan.stop_kind, kind, "{cause:?}");
            // Every stop is immediately safe regardless of any animation.
            assert!(actions.stop_decode && actions.revoke_ipc_writers);
            assert_eq!(
                actions.stop_feeds,
                FeedSet::of(&[ObserverFeed::PointerPosition])
            );
            assert_eq!(actions.persist_state, cause != StopCause::Crash);
            assert_eq!(lifecycle.begin_frame(t(5)), FrameStep::Blocked);
            assert!(!lifecycle.admit_completion(epoch));
            assert_eq!(
                lifecycle.start_feed(ObserverFeed::PointerPosition),
                Err(LifecycleError::Stopped)
            );
            assert_eq!(
                lifecycle.authorize_ipc_writer(lifecycle.owner()),
                Err(LifecycleError::Stopped)
            );
        }

        // Invalid host: even a user stop takes the immediate path.
        let mut lifecycle = coordinator(LifecyclePolicy::new(responses()));
        lifecycle.host_lost(ShellComponent::Explorer, t(1)).unwrap();
        let (plan, _) = lifecycle.plan_exit(StopCause::User);
        assert!(!plan.animate);
        assert_eq!(plan.health, HostHealth::SurfaceBroken);
        assert_eq!(
            lifecycle.poll_recovery(t(10_000)).unwrap(),
            RecoveryStep::Stopped
        );
    }

    #[test]
    fn invalid_policies_are_rejected() {
        let mut policy = LifecyclePolicy::new(responses());
        policy.recovery.max_attempts = 0;
        assert!(matches!(
            LifecycleCoordinator::new(policy, key(1, 1), t(0)),
            Err(LifecycleError::InvalidPolicy)
        ));
        policy.recovery.max_attempts = RecoveryPolicy::MAX_ATTEMPTS + 1;
        assert!(LifecycleCoordinator::new(policy, key(1, 1), t(0)).is_err());
        let mut policy = LifecyclePolicy::new(responses());
        policy.recovery.initial_backoff_ns = NonZeroU64::new(10 * MS).unwrap();
        policy.recovery.max_backoff_ns = NonZeroU64::new(MS).unwrap();
        assert!(LifecycleCoordinator::new(policy, key(1, 1), t(0)).is_err());
    }
}
