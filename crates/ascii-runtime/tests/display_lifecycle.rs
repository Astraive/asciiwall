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
