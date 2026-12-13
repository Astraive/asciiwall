//! ARC-003 process composition contract: ownership, decoder sharing, bounded budget, fault
//! containment, untrusted-media gating, and orphan-host detach.
//!
//! Run with `cargo test -p ascii-ipc --test process_composition`. The fault-injection scenario is
//! modeled headlessly; it is not evidence about real process exits on a real desktop.

use std::time::{Duration, Instant};

use ascii_core::AssignmentId;
use ascii_ipc::composition::{
    Component, Composition, CompositionError, DecodeKey, HostSlot, ORPHAN_HOST_GRACE, Placement,
    Responsibility, RunState,
};
use ascii_media::{ConfinementEvidence, IsolationState, MediaOrigin};
use ascii_runtime::{ResourceBudget, ResourceLimits};

fn id(n: u8) -> AssignmentId {
    AssignmentId::new([n; 16]).expect("nonzero id")
}

fn key(source: u64, epoch: u64, period: u64, offset: i64) -> DecodeKey {
    DecodeKey {
        source,
        playback_epoch: epoch,
        frame_period_ns: period,
        start_offset_ns: offset,
    }
}

fn budget(decoders: usize) -> ResourceBudget {
    ResourceBudget::new(ResourceLimits::new(4, decoders, 8, 1 << 30, 1 << 30))
}

fn place(n: u8, host: u32, stream: DecodeKey) -> Placement {
    Placement {
        assignment: id(n),
        host: HostSlot(host),
        stream,
    }
}

#[test]
fn each_responsibility_has_the_documented_single_owner() {
    use Responsibility::*;
    for r in [Persistence, InstallTransactions, Policy, Supervision] {
        assert_eq!(r.owner(), Component::Controller);
    }
    assert_eq!(Drafts.owner(), Component::Ui);
    assert_eq!(NativeSurface.owner(), Component::Host);
    assert_eq!(GpuDeviceGroup.owner(), Component::Host);
    assert_eq!(DecodeState.owner(), Component::MediaWorker);
    // The UI owns drafts only: it owns no handle-bearing responsibility.
    let ui_owned: Vec<_> = Responsibility::ALL
        .into_iter()
        .filter(|r| r.owner() == Component::Ui)
        .collect();
    assert_eq!(ui_owned, [Drafts]);
}

#[test]
fn identical_streams_share_one_decoder_and_differing_ones_do_not() {
    let shared = key(1, 7, 33_333_333, 0);
    let other_epoch = key(1, 8, 33_333_333, 0);
    let other_timing = key(1, 7, 16_666_666, 0);
    let other_offset = key(1, 7, 33_333_333, 500);
    let other_source = key(2, 7, 33_333_333, 0);
    // Three monitors with identical playback: one decoder.
    let fleet = Composition::new(
        &budget(8),
        &[
            place(1, 0, shared),
            place(2, 0, shared),
            place(3, 0, shared),
        ],
    )
    .unwrap();
    assert_eq!(fleet.decoder_count(), 1);
    // Any mismatch in epoch, timing, offset or source needs independent decode state.
    for different in [other_epoch, other_timing, other_offset, other_source] {
        let fleet =
            Composition::new(&budget(8), &[place(1, 0, shared), place(2, 0, different)]).unwrap();
        assert_eq!(fleet.decoder_count(), 2);
    }
}

#[test]
fn decoders_and_hosts_do_not_scale_with_monitors_or_effects() {
    let shared = key(1, 1, 33_333_333, 0);
    let placements: Vec<_> = (1..=6).map(|n| place(n, 0, shared)).collect();
    let fleet = Composition::new(&budget(8), &placements).unwrap();
    assert_eq!(fleet.decoder_count(), 1);
    assert_eq!(fleet.host_count(), 1);
}

#[test]
fn aggregate_decode_budget_bounds_independent_playback() {
    let a = key(1, 1, 1, 0);
    let b = key(2, 1, 1, 0);
    let c = key(3, 1, 1, 0);
    let limited = budget(2);
    let err = Composition::new(&limited, &[place(1, 0, a), place(2, 0, b), place(3, 0, c)])
        .err()
        .expect("three independent streams exceed two decode permits");
    assert!(matches!(err, CompositionError::DecodeBudget(_)));
    // The failed plan released everything it acquired.
    assert!(Composition::new(&limited, &[place(1, 0, a), place(2, 0, b)]).is_ok());
}

#[test]
fn duplicate_assignment_is_rejected() {
    let k = key(1, 1, 1, 0);
    let err = Composition::new(&budget(2), &[place(1, 0, k), place(1, 1, k)])
        .err()
        .unwrap();
    assert_eq!(err, CompositionError::DuplicateAssignment);
}

#[test]
fn decoder_exit_affects_only_its_stream_and_keeps_the_safe_frame() {
    let a = key(1, 1, 1, 0);
    let b = key(2, 1, 1, 0);
    let limited = budget(2);
    let mut fleet = Composition::new(&limited, &[place(1, 0, a), place(2, 0, b)]).unwrap();
    let affected = fleet.decoder_exited(a);
    assert_eq!(affected, [id(1)]);
    assert_eq!(fleet.state(id(1)), Some(RunState::DecoderLost));
    assert!(fleet.safe_frame_retained(id(1)));
    assert_eq!(fleet.state(id(2)), Some(RunState::Running));
    // The lost decoder's permit is free for the replacement; the bound is never exceeded.
    fleet.decoder_restored(a).unwrap();
    assert_eq!(fleet.state(id(1)), Some(RunState::Running));
    assert!(limited.try_acquire_decode().is_err());
}

#[test]
fn host_exit_affects_only_its_own_assignments() {
    let a = key(1, 1, 1, 0);
    let b = key(2, 1, 1, 0);
    let mut fleet = Composition::new(&budget(2), &[place(1, 0, a), place(2, 1, b)]).unwrap();
    let t0 = Instant::now();
    assert_eq!(fleet.host_exited(HostSlot(0), t0), [id(1)]);
    assert!(matches!(
        fleet.state(id(1)),
        Some(RunState::HostRestarting(_))
    ));
    assert_eq!(fleet.state(id(2)), Some(RunState::Running));
}

#[test]
fn controller_loss_detaches_orphan_hosts_after_the_grace_period() {
    let a = key(1, 1, 1, 0);
    let limited = budget(1);
    let mut fleet = Composition::new(&limited, &[place(1, 0, a), place(2, 1, a)]).unwrap();
    let t0 = Instant::now();
    fleet.controller_lost(t0);
    assert!(!fleet.advance(t0 + ORPHAN_HOST_GRACE - Duration::from_millis(1)));
    assert_eq!(fleet.state(id(1)), Some(RunState::Running));
    assert!(fleet.advance(t0 + ORPHAN_HOST_GRACE));
    assert_eq!(fleet.state(id(1)), Some(RunState::Detached));
    assert_eq!(fleet.state(id(2)), Some(RunState::Detached));
    // Decode permits are returned: no orphan keeps charging the global budget.
    assert!(limited.try_acquire_decode().is_ok());
}

#[test]
fn untrusted_community_video_is_gated_unless_confinement_is_proven() {
    // No confinement evidence recorded: reduced isolation, community video refused, trusted ok.
    let state = ConfinementEvidence::not_run().isolation_state();
    assert_ne!(state, IsolationState::Confined);
    assert!(state.is_degraded());
    assert!(state.admit(MediaOrigin::UntrustedCommunity).is_err());
    assert!(state.admit(MediaOrigin::Trusted).is_ok());
}

#[test]
fn full_fault_sequence_two_independent_assignments() {
    // Decoder, then host, then controller, in turn, with two independent assignments.
    let a = key(1, 1, 1, 0);
    let b = key(2, 1, 1, 0);
    let limited = budget(2);
    let mut fleet = Composition::new(&limited, &[place(1, 0, a), place(2, 1, b)]).unwrap();
    let t0 = Instant::now();

    fleet.decoder_exited(a);
    assert!(fleet.safe_frame_retained(id(1)));
    assert_eq!(fleet.state(id(2)), Some(RunState::Running));
    fleet.decoder_restored(a).unwrap();

    fleet.host_exited(HostSlot(1), t0);
    assert_eq!(fleet.state(id(1)), Some(RunState::Running));
    assert!(matches!(
        fleet.state(id(2)),
        Some(RunState::HostRestarting(_))
    ));

    fleet.controller_lost(t0);
    assert!(fleet.advance(t0 + ORPHAN_HOST_GRACE));
    assert_eq!(fleet.state(id(1)), Some(RunState::Detached));
    assert!(limited.try_acquire_decode().is_ok());
}
