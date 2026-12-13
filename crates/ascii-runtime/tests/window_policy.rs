//! WIN-002: estimated union coverage, per-output fullscreen pause and timed hysteresis.

use ascii_core::coordinates::{
    CharacterGrid, DesktopLogicalRect, DisplayRoutingMode, FitMode, FittedContent, OutputGeometry,
    OutputRotation, OutputScale, OutputTransform, SceneRect, SurfaceRect, TopologySnapshot,
};
use ascii_core::events::{MonotonicEpoch, MonotonicInstant};
use ascii_core::{Generation, MonitorId};
use ascii_runtime::occlusion::{
    CoverageHysteresis, CoverageStatus, CoverageThresholds, FullscreenMode, OcclusionConfig,
    OcclusionError, OcclusionPolicy, UnknownCoverage, UnknownPolicy, coverage, union_coverage,
};
use ascii_runtime::power::{
    EffectiveMode, PauseArbiter, PauseReason, PolicyResponse, PowerResponses, ReasonScope,
};
use ascii_runtime::windows::{
    FeedLossReason, FullscreenSignal, GeometryConfidence, OutputMembership, WindowAttributes,
    WindowError, WindowFeedCapability, WindowHandle, WindowKey, WindowSnapshotEntry, WindowState,
    WindowTracker, WindowTrackerConfig, WorkspaceId,
};

const MS: u64 = 1_000_000;
const TOPOLOGY: Generation = Generation::from_value(3);
const RESPONSES: PowerResponses = PowerResponses::new(
    PolicyResponse::Throttle,
    PolicyResponse::Throttle,
    PolicyResponse::Throttle,
);

fn at(ms: u64) -> MonotonicInstant {
    MonotonicInstant::new(MonotonicEpoch::new(1), ms * MS)
}

fn monitor(byte: u8) -> MonitorId {
    let mut bytes = [0; 16];
    bytes[0] = byte;
    MonitorId::new(bytes).unwrap()
}

fn rect(left: f64, top: f64, width: f64, height: f64) -> DesktopLogicalRect {
    DesktopLogicalRect::new(left, top, width, height).unwrap()
}

fn surface(left: f64, top: f64, width: f64, height: f64) -> SurfaceRect {
    SurfaceRect::new(left, top, width, height).unwrap()
}

fn key(handle: u64) -> WindowKey {
    WindowKey::new(WindowHandle::new(handle), Generation::from_value(1))
}

fn output_geometry(
    id: MonitorId,
    desktop: DesktopLogicalRect,
    scale: f64,
    rotation: OutputRotation,
) -> OutputGeometry {
    let (width, height) = match rotation {
        OutputRotation::None | OutputRotation::Clockwise180 => {
            (desktop.width() * scale, desktop.height() * scale)
        }
        OutputRotation::Clockwise90 | OutputRotation::Clockwise270 => {
            (desktop.height() * scale, desktop.width() * scale)
        }
    };
    let fitted = FittedContent::new(
        surface(0.0, 0.0, width, height),
        SceneRect::new(0.0, 0.0, 1.0, 1.0).unwrap(),
        FitMode::Stretch,
    )
    .unwrap();
    OutputGeometry::new(
        id,
        desktop,
        OutputScale::new(scale, scale).unwrap(),
        rotation,
        fitted,
        CharacterGrid::new(80, 25).unwrap(),
    )
    .unwrap()
}

/// Primary 1000x500 at the origin and a portrait 500x1000 output right of it at 2x, rotated.
fn topology() -> TopologySnapshot<4> {
    TopologySnapshot::new(
        TOPOLOGY,
        DisplayRoutingMode::PerDisplay,
        &[
            output_geometry(
                monitor(1),
                rect(0.0, 0.0, 1000.0, 500.0),
                1.0,
                OutputRotation::None,
            ),
            output_geometry(
                monitor(2),
                rect(1000.0, 0.0, 500.0, 1000.0),
                2.0,
                OutputRotation::Clockwise90,
            ),
        ],
    )
    .unwrap()
}

fn primary() -> OutputTransform {
    topology().output_transform(monitor(1), TOPOLOGY).unwrap()
}

fn portrait() -> OutputTransform {
    topology().output_transform(monitor(2), TOPOLOGY).unwrap()
}

fn tracker() -> WindowTracker {
    let mut tracker = WindowTracker::new(WindowTrackerConfig::default()).unwrap();
    tracker.set_capability(WindowFeedCapability::Geometry);
    tracker
}

fn known_state() -> WindowState {
    WindowState {
        minimized: Some(false),
        cloaked: Some(false),
        fullscreen: Some(false),
        workspace: None,
    }
}

fn app(bounds: DesktopLogicalRect) -> WindowAttributes {
    let mut attributes = WindowAttributes::with_bounds(bounds, GeometryConfidence::Native);
    attributes.state = known_state();
    attributes
}

fn snapshot(tracker: &mut WindowTracker, windows: &[DesktopLogicalRect], ms: u64) {
    let entries: Vec<WindowSnapshotEntry> = windows
        .iter()
        .enumerate()
        .map(|(index, bounds)| WindowSnapshotEntry {
            key: key(index as u64 + 1),
            attributes: app(*bounds),
        })
        .collect();
    tracker.apply_snapshot(&entries, at(ms), at(ms)).unwrap();
}

fn fraction(status: CoverageStatus) -> f64 {
    status.fraction().expect("coverage should be estimated")
}

/// Reference: counts unit cells of an integer grid whose centre lies in any rectangle.
fn grid_reference(rects: &[(i32, i32, i32, i32)], width: i32, height: i32) -> f64 {
    let mut covered = 0_u64;
    for y in 0..height {
        for x in 0..width {
            let (cx, cy) = (f64::from(x) + 0.5, f64::from(y) + 0.5);
            if rects.iter().any(|&(left, top, w, h)| {
                cx > f64::from(left)
                    && cx < f64::from(left + w)
                    && cy > f64::from(top)
                    && cy < f64::from(top + h)
            }) {
                covered += 1;
            }
        }
    }
    covered as f64 / f64::from(width * height)
}

/// Deterministic xorshift generator for reproducible fixtures.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self, bound: i32) -> i32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        i32::try_from(self.0 % u64::try_from(bound).unwrap()).unwrap()
    }
}

#[test]
fn overlapping_sixty_percent_rectangles_never_sum_past_one() {
    // Two 60 percent rectangles overlapping by 20 percent cover 100 percent, not 120.
    let rects = [
        surface(0.0, 0.0, 60.0, 100.0),
        surface(40.0, 0.0, 60.0, 100.0),
    ];
    assert!((union_coverage(&rects, 100.0, 100.0) - 1.0).abs() < 1e-12);
    // Fully identical 60 percent rectangles stay at 60 percent.
    let same = [
        surface(0.0, 0.0, 60.0, 100.0),
        surface(0.0, 0.0, 60.0, 100.0),
    ];
    assert!((union_coverage(&same, 100.0, 100.0) - 0.6).abs() < 1e-12);
    // Offset overlap: 60 + 60 - 36 = 84 percent.
    let offset = [
        surface(0.0, 0.0, 60.0, 60.0),
        surface(40.0, 40.0, 60.0, 60.0),
    ];
    let union = union_coverage(&offset, 100.0, 100.0);
    assert!((union - (0.36 + 0.36 - 0.04)).abs() < 1e-12, "{union}");
}

#[test]
fn union_clips_to_the_surface_and_handles_empty_input() {
    assert_eq!(union_coverage(&[], 100.0, 100.0), 0.0);
    assert_eq!(
        union_coverage(&[surface(0.0, 0.0, 10.0, 10.0)], 0.0, 100.0),
        0.0
    );
    assert_eq!(
        union_coverage(&[surface(0.0, 0.0, 10.0, 10.0)], f64::NAN, 100.0),
        0.0
    );
    // Oversized and off-surface rectangles are clipped, never extrapolated.
    let huge = [surface(-500.0, -500.0, 5000.0, 5000.0)];
    assert_eq!(union_coverage(&huge, 100.0, 100.0), 1.0);
    let outside = [surface(200.0, 200.0, 50.0, 50.0)];
    assert_eq!(union_coverage(&outside, 100.0, 100.0), 0.0);
    let half_out = [surface(50.0, -50.0, 100.0, 100.0)];
    assert!((union_coverage(&half_out, 100.0, 100.0) - 0.25).abs() < 1e-12);
}

#[test]
fn union_matches_clipped_grid_reference_fixtures() {
    let (width, height) = (64, 48);
    let mut random = Lcg(0x9E37_79B9_7F4A_7C15);
    for case in 0..300 {
        let count = 1 + random.next(9);
        let rects: Vec<(i32, i32, i32, i32)> = (0..count)
            .map(|_| {
                let left = random.next(width + 20) - 10;
                let top = random.next(height + 20) - 10;
                (left, top, 1 + random.next(width), 1 + random.next(height))
            })
            .collect();
        let surfaces: Vec<SurfaceRect> = rects
            .iter()
            .map(|&(l, t, w, h)| surface(f64::from(l), f64::from(t), f64::from(w), f64::from(h)))
            .collect();
        let union = union_coverage(&surfaces, f64::from(width), f64::from(height));
        let reference = grid_reference(&rects, width, height);
        assert!((0.0..=1.0).contains(&union), "case {case}: {union}");
        assert!(
            (union - reference).abs() < 1e-9,
            "case {case}: union {union} reference {reference} rects {rects:?}"
        );
    }
}

#[test]
fn tracker_coverage_is_per_output_clipped_and_rotation_invariant() {
    let mut tracker = tracker();
    // 600x500 on the primary, plus a window spanning the seam: x in [800, 1250], y in [0, 500].
    snapshot(
        &mut tracker,
        &[rect(0.0, 0.0, 600.0, 500.0), rect(800.0, 0.0, 450.0, 500.0)],
        0,
    );
    let estimate = coverage(&tracker, &primary(), TOPOLOGY, at(1)).unwrap();
    assert_eq!(estimate.output, monitor(1));
    // Primary: [0,600] and [800,1000] of 1000 wide, full height = 80 percent.
    assert!((fraction(estimate.status) - 0.8).abs() < 1e-12);
    match estimate.status {
        CoverageStatus::Estimated {
            basis,
            windows,
            uncertain_windows,
            decaying_windows,
            ..
        } => {
            assert_eq!(basis, GeometryConfidence::Native);
            assert_eq!((windows, uncertain_windows, decaying_windows), (2, 0, 0));
        }
        CoverageStatus::Unknown(reason) => panic!("unexpected unknown {reason:?}"),
    }
    // Portrait: local x in [0, 250] of 500, y in [0, 500] of 1000 = 25 percent despite 2x scale
    // and rotation.
    let portrait_estimate = coverage(&tracker, &portrait(), TOPOLOGY, at(1)).unwrap();
    assert!((fraction(portrait_estimate.status) - 0.25).abs() < 1e-12);

    // Stale topology generations are rejected.
    assert_eq!(
        coverage(&tracker, &primary(), Generation::from_value(4), at(1)),
        Err(WindowError::StaleTopology)
    );
}

#[test]
fn estimated_rectangles_and_unknown_membership_are_labelled_estimated() {
    let mut tracker = tracker();
    let mut translucent =
        WindowAttributes::with_bounds(rect(0.0, 0.0, 1000.0, 500.0), GeometryConfidence::Estimated);
    translucent.state = known_state();
    let unknown_state =
        WindowAttributes::with_bounds(rect(0.0, 0.0, 100.0, 100.0), GeometryConfidence::Native);
    tracker
        .apply_snapshot(
            &[
                WindowSnapshotEntry {
                    key: key(1),
                    attributes: translucent,
                },
                WindowSnapshotEntry {
                    key: key(2),
                    attributes: unknown_state,
                },
            ],
            at(0),
            at(0),
        )
        .unwrap();
    let estimate = coverage(&tracker, &primary(), TOPOLOGY, at(1)).unwrap();
    match estimate.status {
        CoverageStatus::Estimated {
            fraction,
            basis,
            uncertain_windows,
            ..
        } => {
            assert_eq!(fraction, 1.0);
            assert_eq!(basis, GeometryConfidence::Estimated);
            assert_eq!(uncertain_windows, 2);
        }
        CoverageStatus::Unknown(reason) => panic!("unexpected unknown {reason:?}"),
    }
}

#[test]
fn empty_unknown_and_state_only_feeds_report_explicit_status() {
    // Geometry feed with no windows: estimated zero, not unknown.
    let tracker = tracker();
    assert_eq!(
        fraction(
            coverage(&tracker, &primary(), TOPOLOGY, at(0))
                .unwrap()
                .status
        ),
        0.0
    );

    // No feed.
    let none = WindowTracker::new(WindowTrackerConfig::default()).unwrap();
    assert_eq!(
        coverage(&none, &primary(), TOPOLOGY, at(0)).unwrap().status,
        CoverageStatus::Unknown(UnknownCoverage::NoFeed)
    );

    // State-only feed: a fullscreen window with membership pauses via fullscreen, but there is
    // no coverage estimate and no geometry effect.
    let mut state_only = WindowTracker::new(WindowTrackerConfig::default()).unwrap();
    state_only.set_capability(WindowFeedCapability::StateOnly);
    let mut attributes = app(rect(0.0, 0.0, 1000.0, 500.0));
    attributes.state.fullscreen = Some(true);
    attributes.outputs = Some(OutputMembership::new(&[monitor(1)]).unwrap());
    state_only
        .apply_snapshot(
            &[WindowSnapshotEntry {
                key: key(1),
                attributes,
            }],
            at(0),
            at(0),
        )
        .unwrap();
    assert_eq!(
        coverage(&state_only, &primary(), TOPOLOGY, at(1))
            .unwrap()
            .status,
        CoverageStatus::Unknown(UnknownCoverage::StateOnly)
    );

    let mut policy = OcclusionPolicy::new(OcclusionConfig::default()).unwrap();
    let mut arbiter = PauseArbiter::new(RESPONSES, 4);
    let outputs = [primary(), portrait()];
    for ms in [1, 1000, 2000] {
        let report = policy
            .evaluate(&state_only, &outputs, TOPOLOGY, at(ms), &mut arbiter)
            .unwrap();
        assert!(
            !report[0].coverage_paused,
            "state-only never pauses coverage"
        );
        assert!(report[0].fullscreen_paused);
        assert!(!report[1].fullscreen_paused, "fullscreen is per output");
    }
    let primary_reasons = arbiter.active_reasons(Some(monitor(1)));
    assert!(primary_reasons.contains(PauseReason::Fullscreen));
    assert!(!primary_reasons.contains(PauseReason::Coverage));
    assert!(
        !arbiter
            .active_reasons(Some(monitor(2)))
            .contains(PauseReason::Fullscreen)
    );
}

#[test]
fn hysteresis_pauses_after_sustained_coverage_and_resumes_after_sustained_drop() {
    let mut hysteresis =
        CoverageHysteresis::new(CoverageThresholds::default(), UnknownPolicy::Release).unwrap();
    let estimated = |fraction: f64| CoverageStatus::Estimated {
        fraction,
        basis: GeometryConfidence::Native,
        windows: 1,
        uncertain_windows: 0,
        decaying_windows: 0,
    };
    // Exactly at the threshold counts, but only after 1000 ms sustained.
    assert!(!hysteresis.observe(estimated(0.98), at(0)));
    assert!(!hysteresis.observe(estimated(0.99), at(999)));
    // A dip resets the timer.
    assert!(!hysteresis.observe(estimated(0.97), at(1000)));
    assert!(!hysteresis.observe(estimated(0.99), at(1100)));
    assert!(!hysteresis.observe(estimated(0.99), at(2099)));
    assert!(hysteresis.observe(estimated(0.99), at(2100)));

    // Oscillating in the 90..98 band never resumes or flaps.
    for step in 0..50 {
        let value = if step % 2 == 0 { 0.91 } else { 0.97 };
        assert!(hysteresis.observe(estimated(value), at(2200 + step * 100)));
    }
    // Brief drops below 90 percent shorter than 300 ms do not resume.
    assert!(hysteresis.observe(estimated(0.5), at(8000)));
    assert!(hysteresis.observe(estimated(0.5), at(8299)));
    assert!(hysteresis.observe(estimated(0.95), at(8300)));
    assert!(hysteresis.observe(estimated(0.5), at(8400)));
    assert!(!hysteresis.observe(estimated(0.5), at(8700)));

    // Oscillating around 98 percent with sub-second dips never pauses.
    for step in 0..40 {
        let value = if step % 5 == 4 { 0.979 } else { 0.99 };
        assert!(!hysteresis.observe(estimated(value), at(9000 + step * 200)));
    }
}

#[test]
fn hysteresis_unknown_policy_never_starts_pause_and_bounds_hold() {
    let estimated = |fraction: f64| CoverageStatus::Estimated {
        fraction,
        basis: GeometryConfidence::Native,
        windows: 1,
        uncertain_windows: 0,
        decaying_windows: 0,
    };
    let unknown = CoverageStatus::Unknown(UnknownCoverage::FeedLost);
    let thresholds = CoverageThresholds::default();

    // Unknown never starts a pause, under either policy.
    for policy in [
        UnknownPolicy::Release,
        UnknownPolicy::HoldCurrent {
            max_hold_ns: 500 * MS,
        },
    ] {
        let mut hysteresis = CoverageHysteresis::new(thresholds, policy).unwrap();
        for ms in (0..5000).step_by(100) {
            assert!(!hysteresis.observe(unknown, at(ms)));
        }
        // Unknown interrupts a pending pause.
        assert!(!hysteresis.observe(estimated(1.0), at(6000)));
        assert!(!hysteresis.observe(unknown, at(6500)));
        assert!(!hysteresis.observe(estimated(1.0), at(7000)));
        assert!(!hysteresis.observe(estimated(1.0), at(7999)));
        assert!(hysteresis.observe(estimated(1.0), at(8000)));
    }

    // Release drops an active pause immediately.
    let mut release = CoverageHysteresis::new(thresholds, UnknownPolicy::Release).unwrap();
    release.observe(estimated(1.0), at(0));
    assert!(release.observe(estimated(1.0), at(1000)));
    assert!(!release.observe(unknown, at(1001)));

    // HoldCurrent keeps it for at most the bound, then releases instead of pausing forever.
    let mut hold = CoverageHysteresis::new(
        thresholds,
        UnknownPolicy::HoldCurrent {
            max_hold_ns: 500 * MS,
        },
    )
    .unwrap();
    hold.observe(estimated(1.0), at(0));
    assert!(hold.observe(estimated(1.0), at(1000)));
    assert!(hold.observe(unknown, at(1100)));
    assert!(hold.observe(unknown, at(1599)));
    assert!(!hold.observe(unknown, at(1600)));
    assert!(!hold.observe(unknown, at(60_000)));
}

#[test]
fn hysteresis_clock_discontinuity_restarts_timers() {
    let mut hysteresis =
        CoverageHysteresis::new(CoverageThresholds::default(), UnknownPolicy::Release).unwrap();
    let full = CoverageStatus::Estimated {
        fraction: 1.0,
        basis: GeometryConfidence::Native,
        windows: 1,
        uncertain_windows: 0,
        decaying_windows: 0,
    };
    assert!(!hysteresis.observe(full, at(0)));
    let other_epoch = MonotonicInstant::new(MonotonicEpoch::new(2), 5_000 * MS);
    assert!(!hysteresis.observe(full, other_epoch));
    let later = MonotonicInstant::new(MonotonicEpoch::new(2), 5_999 * MS);
    assert!(!hysteresis.observe(full, later));
    let done = MonotonicInstant::new(MonotonicEpoch::new(2), 6_000 * MS);
    assert!(hysteresis.observe(full, done));
}

#[test]
fn thresholds_are_validated() {
    let invalid = [
        CoverageThresholds {
            pause_at: 0.8,
            resume_below: 0.9,
            ..CoverageThresholds::default()
        },
        CoverageThresholds {
            pause_at: 1.5,
            ..CoverageThresholds::default()
        },
        CoverageThresholds {
            resume_below: 0.0,
            ..CoverageThresholds::default()
        },
        CoverageThresholds {
            pause_at: f64::NAN,
            ..CoverageThresholds::default()
        },
    ];
    for thresholds in invalid {
        assert_eq!(thresholds.validate(), Err(OcclusionError::InvalidConfig));
        assert!(CoverageHysteresis::new(thresholds, UnknownPolicy::Release).is_err());
    }
    assert!(
        OcclusionPolicy::new(OcclusionConfig {
            max_outputs: 0,
            ..OcclusionConfig::default()
        })
        .is_err()
    );
    let defaults = CoverageThresholds::default();
    assert_eq!(
        (
            defaults.pause_at,
            defaults.pause_after_ns,
            defaults.resume_below,
            defaults.resume_after_ns
        ),
        (0.98, 1_000 * MS, 0.90, 300 * MS)
    );
}

#[test]
fn coverage_pause_composes_with_manual_and_lock_pause() {
    let mut tracker = tracker();
    let mut policy = OcclusionPolicy::new(OcclusionConfig::default()).unwrap();
    let mut arbiter = PauseArbiter::new(RESPONSES, 4);
    let outputs = [primary(), portrait()];

    // Two overlapping 60 percent windows fully cover the primary output.
    snapshot(
        &mut tracker,
        &[rect(0.0, 0.0, 600.0, 500.0), rect(400.0, 0.0, 600.0, 500.0)],
        0,
    );
    policy
        .evaluate(&tracker, &outputs, TOPOLOGY, at(0), &mut arbiter)
        .unwrap();
    let report = policy
        .evaluate(&tracker, &outputs, TOPOLOGY, at(1000), &mut arbiter)
        .unwrap();
    assert!(report[0].coverage_paused);
    assert!(!report[1].coverage_paused, "coverage is per output");
    assert_eq!(
        arbiter.decision(Some(monitor(1))).mode,
        EffectiveMode::Paused
    );
    assert_eq!(
        arbiter.decision(Some(monitor(2))).mode,
        EffectiveMode::Playing
    );

    // The user pauses manually and the session locks while coverage holds.
    arbiter
        .acquire(PauseReason::UserPause, ReasonScope::Global, 1)
        .unwrap();
    arbiter
        .acquire(PauseReason::SessionLocked, ReasonScope::Global, 1)
        .unwrap();
    tracker.lock();
    // Lock clears the snapshot: coverage becomes unknown and is released after the bounded hold.
    for ms in [1100, 2000, 3200, 4000] {
        policy
            .evaluate(&tracker, &outputs, TOPOLOGY, at(ms), &mut arbiter)
            .unwrap();
    }
    let active = arbiter.active_reasons(Some(monitor(1)));
    assert!(!active.contains(PauseReason::Coverage));
    assert!(active.contains(PauseReason::UserPause));
    assert!(active.contains(PauseReason::SessionLocked));
    assert_eq!(
        arbiter.decision(Some(monitor(1))).mode,
        EffectiveMode::Suspended
    );

    // Unlock and feed recovery: the windows are gone, nothing clears the manual pause.
    arbiter
        .release(PauseReason::SessionLocked, ReasonScope::Global, 2)
        .unwrap();
    tracker.unlock(at(4100));
    snapshot(&mut tracker, &[], 4200);
    for ms in [4300, 5000, 6000] {
        policy
            .evaluate(&tracker, &outputs, TOPOLOGY, at(ms), &mut arbiter)
            .unwrap();
    }
    let decision = arbiter.decision(Some(monitor(1)));
    assert_eq!(decision.mode, EffectiveMode::Paused);
    assert_eq!(decision.reason.unwrap().reason, PauseReason::UserPause);

    // Coverage pauses again and then clears while the manual pause is still held.
    snapshot(&mut tracker, &[rect(0.0, 0.0, 1000.0, 500.0)], 6100);
    policy
        .evaluate(&tracker, &outputs, TOPOLOGY, at(6100), &mut arbiter)
        .unwrap();
    policy
        .evaluate(&tracker, &outputs, TOPOLOGY, at(7100), &mut arbiter)
        .unwrap();
    assert!(
        arbiter
            .active_reasons(Some(monitor(1)))
            .contains(PauseReason::Coverage)
    );
    snapshot(&mut tracker, &[], 7200);
    policy
        .evaluate(&tracker, &outputs, TOPOLOGY, at(7200), &mut arbiter)
        .unwrap();
    policy
        .evaluate(&tracker, &outputs, TOPOLOGY, at(7500), &mut arbiter)
        .unwrap();
    let decision = arbiter.decision(Some(monitor(1)));
    assert!(!decision.active.contains(PauseReason::Coverage));
    assert_eq!(decision.mode, EffectiveMode::Paused);
    assert_eq!(decision.reason.unwrap().reason, PauseReason::UserPause);
}

#[test]
fn stale_window_data_decays_and_cannot_hold_permanent_pause() {
    let mut tracker = tracker();
    let mut policy = OcclusionPolicy::new(OcclusionConfig::default()).unwrap();
    let mut arbiter = PauseArbiter::new(RESPONSES, 4);
    let outputs = [primary()];
    snapshot(&mut tracker, &[rect(0.0, 0.0, 1000.0, 500.0)], 0);
    policy
        .evaluate(&tracker, &outputs, TOPOLOGY, at(0), &mut arbiter)
        .unwrap();
    assert!(
        policy
            .evaluate(&tracker, &outputs, TOPOLOGY, at(1000), &mut arbiter)
            .unwrap()[0]
            .coverage_paused
    );
    // No confirmation arrives. After `stale_after_ns` (3 s) the record fades and stops counting.
    let mut resumed_at = None;
    for ms in (1100..=6000).step_by(100) {
        tracker.expire(at(ms));
        let report = policy
            .evaluate(&tracker, &outputs, TOPOLOGY, at(ms), &mut arbiter)
            .unwrap();
        if !report[0].coverage_paused && resumed_at.is_none() {
            resumed_at = Some(ms);
        }
    }
    let resumed_at = resumed_at.expect("stale coverage must release");
    assert!(
        (3000..=3500).contains(&resumed_at),
        "released at {resumed_at} ms"
    );
    assert!(
        !arbiter
            .active_reasons(Some(monitor(1)))
            .contains(PauseReason::Coverage)
    );
}

#[test]
fn feed_loss_and_permission_revocation_release_within_bounded_hold() {
    for reason in [
        FeedLossReason::PermissionDenied,
        FeedLossReason::Unavailable,
    ] {
        let mut tracker = tracker();
        let mut policy = OcclusionPolicy::new(OcclusionConfig::default()).unwrap();
        let mut arbiter = PauseArbiter::new(RESPONSES, 4);
        let outputs = [primary()];
        snapshot(&mut tracker, &[rect(0.0, 0.0, 1000.0, 500.0)], 0);
        policy
            .evaluate(&tracker, &outputs, TOPOLOGY, at(0), &mut arbiter)
            .unwrap();
        policy
            .evaluate(&tracker, &outputs, TOPOLOGY, at(1000), &mut arbiter)
            .unwrap();
        tracker.feed_lost(reason, at(1100));
        let report = policy
            .evaluate(&tracker, &outputs, TOPOLOGY, at(1100), &mut arbiter)
            .unwrap();
        assert_eq!(
            report[0].coverage.status,
            CoverageStatus::Unknown(UnknownCoverage::FeedLost)
        );
        assert!(report[0].coverage_paused);
        assert!(
            report[0].held_by_unknown_policy,
            "unknown policy is visible"
        );
        let report = policy
            .evaluate(&tracker, &outputs, TOPOLOGY, at(3100), &mut arbiter)
            .unwrap();
        assert!(!report[0].coverage_paused);
        assert!(!report[0].held_by_unknown_policy);
        assert_eq!(
            arbiter.decision(Some(monitor(1))).mode,
            EffectiveMode::Playing
        );
    }
}

#[test]
fn workspace_rebuild_reports_unknown_and_other_workspaces_do_not_cover() {
    let mut tracker = tracker();
    tracker.workspace_changed(Some(WorkspaceId::new(1)), at(0));
    let mut attributes = app(rect(0.0, 0.0, 1000.0, 500.0));
    attributes.state.workspace = Some(WorkspaceId::new(2));
    tracker
        .apply_snapshot(
            &[WindowSnapshotEntry {
                key: key(1),
                attributes,
            }],
            at(0),
            at(0),
        )
        .unwrap();
    assert!(!tracker.is_rebuilding());
    assert_eq!(
        fraction(
            coverage(&tracker, &primary(), TOPOLOGY, at(1))
                .unwrap()
                .status
        ),
        0.0
    );
    tracker.workspace_changed(Some(WorkspaceId::new(2)), at(10));
    assert_eq!(
        coverage(&tracker, &primary(), TOPOLOGY, at(11))
            .unwrap()
            .status,
        CoverageStatus::Unknown(UnknownCoverage::Rebuilding)
    );
}

#[test]
fn fullscreen_modes_are_per_output_or_any_output() {
    let mut tracker = tracker();
    let mut attributes = app(rect(0.0, 0.0, 1000.0, 500.0));
    attributes.state.fullscreen = Some(true);
    attributes.outputs = Some(OutputMembership::new(&[monitor(1)]).unwrap());
    tracker
        .apply_snapshot(
            &[WindowSnapshotEntry {
                key: key(1),
                attributes,
            }],
            at(0),
            at(0),
        )
        .unwrap();
    let outputs = [primary(), portrait()];

    let mut per_output = OcclusionPolicy::new(OcclusionConfig {
        coverage_enabled: false,
        ..OcclusionConfig::default()
    })
    .unwrap();
    let mut arbiter = PauseArbiter::new(RESPONSES, 4);
    let report = per_output
        .evaluate(&tracker, &outputs, TOPOLOGY, at(1), &mut arbiter)
        .unwrap();
    assert_eq!(report[0].fullscreen, FullscreenSignal::Active);
    assert!(report[0].fullscreen_paused && !report[1].fullscreen_paused);
    assert!(!report[0].coverage_paused, "coverage disabled");
    assert_eq!(
        arbiter.decision(Some(monitor(2))).mode,
        EffectiveMode::Playing
    );

    let mut any_output = OcclusionPolicy::new(OcclusionConfig {
        fullscreen: FullscreenMode::AnyOutput,
        ..OcclusionConfig::default()
    })
    .unwrap();
    let mut arbiter = PauseArbiter::new(RESPONSES, 4);
    let report = any_output
        .evaluate(&tracker, &outputs, TOPOLOGY, at(1), &mut arbiter)
        .unwrap();
    assert!(report[0].fullscreen_paused && report[1].fullscreen_paused);
    assert_eq!(
        arbiter.decision(Some(monitor(2))).mode,
        EffectiveMode::Paused
    );
    // The any-output mode still uses output-scoped fullscreen reasons, never a global one.
    assert!(
        !arbiter
            .active_reasons(None)
            .contains(PauseReason::Fullscreen)
    );

    let mut disabled = OcclusionPolicy::new(OcclusionConfig {
        fullscreen: FullscreenMode::Disabled,
        ..OcclusionConfig::default()
    })
    .unwrap();
    let mut arbiter = PauseArbiter::new(RESPONSES, 4);
    let report = disabled
        .evaluate(&tracker, &outputs, TOPOLOGY, at(1), &mut arbiter)
        .unwrap();
    assert!(!report[0].fullscreen_paused);
}

#[test]
fn clearing_fullscreen_never_resumes_manual_pause_and_removed_outputs_release() {
    let mut tracker = tracker();
    let mut attributes = app(rect(0.0, 0.0, 1000.0, 500.0));
    attributes.state.fullscreen = Some(true);
    tracker
        .apply_snapshot(
            &[WindowSnapshotEntry {
                key: key(1),
                attributes: attributes.clone(),
            }],
            at(0),
            at(0),
        )
        .unwrap();
    let mut policy = OcclusionPolicy::new(OcclusionConfig {
        coverage_enabled: false,
        ..OcclusionConfig::default()
    })
    .unwrap();
    let mut arbiter = PauseArbiter::new(RESPONSES, 4);
    arbiter
        .acquire(PauseReason::UserPause, ReasonScope::Output(monitor(1)), 1)
        .unwrap();
    policy
        .evaluate(&tracker, &[primary()], TOPOLOGY, at(1), &mut arbiter)
        .unwrap();
    assert!(
        arbiter
            .active_reasons(Some(monitor(1)))
            .contains(PauseReason::Fullscreen)
    );
    // Fullscreen ends; the manual pause survives.
    attributes.state.fullscreen = Some(false);
    tracker
        .apply_snapshot(
            &[WindowSnapshotEntry {
                key: key(1),
                attributes,
            }],
            at(10),
            at(10),
        )
        .unwrap();
    policy
        .evaluate(&tracker, &[primary()], TOPOLOGY, at(10), &mut arbiter)
        .unwrap();
    let decision = arbiter.decision(Some(monitor(1)));
    assert!(!decision.active.contains(PauseReason::Fullscreen));
    assert_eq!(decision.mode, EffectiveMode::Paused);
    assert_eq!(decision.reason.unwrap().reason, PauseReason::UserPause);

    // An output removed from evaluation has its visibility reasons released.
    let mut tracker = self::tracker();
    let mut fullscreen = app(rect(1000.0, 0.0, 500.0, 1000.0));
    fullscreen.state.fullscreen = Some(true);
    tracker
        .apply_snapshot(
            &[WindowSnapshotEntry {
                key: key(5),
                attributes: fullscreen,
            }],
            at(20),
            at(20),
        )
        .unwrap();
    policy
        .evaluate(
            &tracker,
            &[primary(), portrait()],
            TOPOLOGY,
            at(20),
            &mut arbiter,
        )
        .unwrap();
    assert!(
        arbiter
            .active_reasons(Some(monitor(2)))
            .contains(PauseReason::Fullscreen)
    );
    policy
        .evaluate(&tracker, &[primary()], TOPOLOGY, at(30), &mut arbiter)
        .unwrap();
    assert!(
        !arbiter
            .active_reasons(Some(monitor(2)))
            .contains(PauseReason::Fullscreen)
    );
}

#[test]
fn evaluate_rejects_duplicate_or_excess_outputs() {
    let tracker = tracker();
    let mut arbiter = PauseArbiter::new(RESPONSES, 4);
    let mut policy = OcclusionPolicy::new(OcclusionConfig {
        max_outputs: 1,
        ..OcclusionConfig::default()
    })
    .unwrap();
    assert_eq!(
        policy.evaluate(
            &tracker,
            &[primary(), portrait()],
            TOPOLOGY,
            at(0),
            &mut arbiter
        ),
        Err(OcclusionError::InvalidOutputs)
    );
    let mut policy = OcclusionPolicy::new(OcclusionConfig::default()).unwrap();
    assert_eq!(
        policy.evaluate(
            &tracker,
            &[primary(), primary()],
            TOPOLOGY,
            at(0),
            &mut arbiter
        ),
        Err(OcclusionError::InvalidOutputs)
    );
    assert_eq!(
        policy.evaluate(
            &tracker,
            &[primary()],
            Generation::from_value(9),
            at(0),
            &mut arbiter
        ),
        Err(OcclusionError::Window(WindowError::StaleTopology))
    );
}
