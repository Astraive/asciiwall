//! WIN-001: generation-safe ephemeral window snapshots, stale repair and conservative decay.

use ascii_core::coordinates::{
    CharacterGrid, DesktopLogicalRect, DisplayRoutingMode, FitMode, FittedContent, OutputGeometry,
    OutputRotation, OutputScale, OutputTransform, SceneRect, SurfaceRect, TopologySnapshot,
};
use ascii_core::events::{MonotonicEpoch, MonotonicInstant};
use ascii_core::{Generation, MonitorId};
use ascii_runtime::windows::{
    FeedLossReason, FullscreenSignal, GeometryConfidence, OutputMembership, WindowAttributes,
    WindowClass, WindowEffect, WindowError, WindowEvent, WindowEventKind, WindowFeedCapability,
    WindowHandle, WindowKey, WindowSnapshotEntry, WindowState, WindowStatePatch, WindowTracker,
    WindowTrackerConfig, WorkspaceId,
};

const MS: u64 = 1_000_000;
const TOPOLOGY: Generation = Generation::from_value(7);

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

fn key(handle: u64, generation: u64) -> WindowKey {
    WindowKey::new(
        WindowHandle::new(handle),
        Generation::from_value(generation),
    )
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
        SurfaceRect::new(0.0, 0.0, width, height).unwrap(),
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

/// Primary 1920x1080 at the origin and a portrait 1080x1920 output left of it at 2x scale.
fn topology() -> TopologySnapshot<4> {
    TopologySnapshot::new(
        TOPOLOGY,
        DisplayRoutingMode::PerDisplay,
        &[
            output_geometry(
                monitor(1),
                rect(0.0, 0.0, 1920.0, 1080.0),
                1.0,
                OutputRotation::None,
            ),
            output_geometry(
                monitor(2),
                rect(-1080.0, 0.0, 1080.0, 1920.0),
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

fn app(bounds: DesktopLogicalRect) -> WindowAttributes {
    WindowAttributes::with_bounds(bounds, GeometryConfidence::Native)
}

fn entry(key: WindowKey, attributes: WindowAttributes) -> WindowSnapshotEntry {
    WindowSnapshotEntry { key, attributes }
}

fn event(key: WindowKey, ms: u64, kind: WindowEventKind) -> WindowEvent {
    WindowEvent {
        key,
        at: at(ms),
        kind,
    }
}

fn moved(bounds: DesktopLogicalRect) -> WindowEventKind {
    WindowEventKind::Moved {
        bounds,
        confidence: GeometryConfidence::Native,
        outputs: None,
    }
}

#[test]
fn initial_snapshot_filters_own_and_shell_windows_without_effects() {
    let mut tracker = tracker();
    let mut own = app(rect(0.0, 0.0, 100.0, 100.0));
    own.class = WindowClass::OwnProcess;
    let mut shell = app(rect(0.0, 1040.0, 1920.0, 40.0));
    shell.class = WindowClass::ShellChrome;
    let report = tracker
        .apply_snapshot(
            &[
                entry(key(1, 1), app(rect(100.0, 100.0, 800.0, 600.0))),
                entry(key(2, 1), own),
                entry(key(3, 1), shell),
            ],
            at(0),
            at(0),
        )
        .unwrap();
    assert_eq!(report.inserted, 1);
    assert_eq!(report.filtered, 2);
    assert_eq!(tracker.len(), 1);
    assert!(!tracker.needs_repair(at(10)));
    let obstacles = tracker.obstacles(&primary(), TOPOLOGY, at(10)).unwrap();
    assert_eq!(obstacles.len(), 1);
    assert_eq!(obstacles[0].weight, 1.0);
}

#[test]
fn destroyed_or_reused_handle_cannot_update_new_window() {
    let mut tracker = tracker();
    let old = key(42, 1);
    let new = key(42, 2);
    assert_eq!(
        tracker
            .apply_event(
                &event(
                    old,
                    0,
                    WindowEventKind::Created(app(rect(0.0, 0.0, 400.0, 300.0)))
                ),
                at(0)
            )
            .unwrap(),
        Some(WindowEffect::Opened(old))
    );
    tracker
        .apply_event(&event(old, 10, WindowEventKind::Destroyed), at(10))
        .unwrap();
    tracker
        .apply_event(
            &event(
                new,
                20,
                WindowEventKind::Created(app(rect(500.0, 500.0, 200.0, 200.0))),
            ),
            at(20),
        )
        .unwrap();

    // Delayed events for the destroyed generation are rejected and leave the new window intact.
    let stale_move = event(old, 25, moved(rect(0.0, 0.0, 10.0, 10.0)));
    assert_eq!(
        tracker.apply_event(&stale_move, at(25)),
        Err(WindowError::StaleGeneration)
    );
    assert_eq!(
        tracker.apply_event(&event(old, 26, WindowEventKind::Destroyed), at(26)),
        Err(WindowError::StaleGeneration)
    );
    assert_eq!(
        tracker.apply_event(
            &event(
                old,
                27,
                WindowEventKind::Created(app(rect(0.0, 0.0, 10.0, 10.0)))
            ),
            at(27)
        ),
        Err(WindowError::StaleGeneration)
    );
    let window = tracker.window(WindowHandle::new(42)).unwrap();
    assert_eq!(window.key(), new);
    assert_eq!(window.bounds(), Some(rect(500.0, 500.0, 200.0, 200.0)));
    assert!(tracker.counters().stale_generation >= 3);
}

#[test]
fn reuse_without_observed_destroy_replaces_and_tombstones_old_generation() {
    let mut tracker = tracker();
    tracker
        .apply_snapshot(
            &[entry(key(9, 3), app(rect(0.0, 0.0, 100.0, 100.0)))],
            at(0),
            at(0),
        )
        .unwrap();
    tracker
        .apply_event(
            &event(
                key(9, 4),
                5,
                WindowEventKind::Created(app(rect(50.0, 50.0, 60.0, 60.0))),
            ),
            at(5),
        )
        .unwrap();
    assert_eq!(
        tracker.apply_event(
            &event(
                key(9, 3),
                6,
                WindowEventKind::StateChanged(WindowStatePatch::default())
            ),
            at(6)
        ),
        Err(WindowError::StaleGeneration)
    );
    // A repair snapshot captured before the reuse cannot resurrect generation 3.
    let report = tracker
        .apply_snapshot(
            &[entry(key(9, 3), app(rect(0.0, 0.0, 100.0, 100.0)))],
            at(4),
            at(8),
        )
        .unwrap();
    assert_eq!(report.stale, 1);
    assert_eq!(report.kept_newer, 1);
    assert_eq!(
        tracker.window(WindowHandle::new(9)).unwrap().key(),
        key(9, 4)
    );
}

#[test]
fn missing_properties_stay_unknown_and_never_become_zero_obstacles() {
    let mut tracker = tracker();
    tracker
        .apply_snapshot(
            &[entry(key(1, 1), WindowAttributes::unknown())],
            at(0),
            at(0),
        )
        .unwrap();
    let window = tracker.window(WindowHandle::new(1)).unwrap();
    assert_eq!(window.bounds(), None);
    assert_eq!(window.state(), WindowState::default());
    assert_eq!(window.z_order(), None);
    assert!(
        tracker
            .obstacles(&primary(), TOPOLOGY, at(1))
            .unwrap()
            .is_empty()
    );
    // A first move with real geometry has no prior rectangle, so it fabricates no wake effect.
    let effect = tracker
        .apply_event(
            &event(key(1, 1), 2, moved(rect(10.0, 10.0, 50.0, 50.0))),
            at(2),
        )
        .unwrap();
    assert_eq!(effect, None);

    // Oversized geometry is invalid: snapshots record it as unknown, events are rejected.
    let report = tracker
        .apply_snapshot(
            &[
                entry(key(1, 1), app(rect(10.0, 10.0, 50.0, 50.0))),
                entry(key(2, 1), app(rect(0.0, 0.0, 1.0e6, 10.0))),
            ],
            at(3),
            at(3),
        )
        .unwrap();
    assert_eq!(report.invalid_geometry, 1);
    assert_eq!(tracker.window(WindowHandle::new(2)).unwrap().bounds(), None);
    assert_eq!(
        tracker.apply_event(
            &event(key(1, 1), 4, moved(rect(2.0e6, 0.0, 10.0, 10.0))),
            at(4)
        ),
        Err(WindowError::InvalidGeometry)
    );
    assert_eq!(
        tracker.window(WindowHandle::new(1)).unwrap().bounds(),
        Some(rect(10.0, 10.0, 50.0, 50.0))
    );
}

#[test]
fn stale_records_fade_and_expire_instead_of_freezing() {
    let config = WindowTrackerConfig::default();
    let mut tracker = tracker();
    tracker
        .apply_snapshot(
            &[entry(key(1, 1), app(rect(0.0, 0.0, 500.0, 500.0)))],
            at(0),
            at(0),
        )
        .unwrap();
    let hold_ms = config.stale_after_ns / MS;
    let fade_ms = config.stale_fade_ns / MS;
    assert_eq!(tracker.influence(WindowHandle::new(1), at(hold_ms)), 1.0);
    let half = tracker.influence(WindowHandle::new(1), at(hold_ms + fade_ms / 2));
    assert!((half - 0.5).abs() < 1e-9, "half-way fade was {half}");
    let obstacles = tracker
        .obstacles(&primary(), TOPOLOGY, at(hold_ms + fade_ms / 2))
        .unwrap();
    assert!((obstacles[0].weight - 0.5).abs() < 1e-9);
    assert!(tracker.needs_repair(at(hold_ms)));

    let end = at(hold_ms + fade_ms);
    assert!(
        tracker
            .obstacles(&primary(), TOPOLOGY, end)
            .unwrap()
            .is_empty()
    );
    assert_eq!(tracker.expire(end), 1);
    assert!(tracker.is_empty());
    assert_eq!(tracker.counters().expired, 1);
}

#[test]
fn repair_snapshot_tolerates_query_races() {
    let mut tracker = tracker();
    tracker
        .apply_snapshot(
            &[
                entry(key(1, 1), app(rect(0.0, 0.0, 100.0, 100.0))),
                entry(key(2, 1), app(rect(200.0, 0.0, 100.0, 100.0))),
                entry(key(3, 1), app(rect(400.0, 0.0, 100.0, 100.0))),
            ],
            at(0),
            at(0),
        )
        .unwrap();
    // Events newer than the next query: window 1 moved, window 4 created, window 3 destroyed.
    tracker
        .apply_event(
            &event(key(1, 1), 50, moved(rect(10.0, 10.0, 100.0, 100.0))),
            at(50),
        )
        .unwrap();
    tracker
        .apply_event(
            &event(
                key(4, 1),
                51,
                WindowEventKind::Created(app(rect(600.0, 0.0, 50.0, 50.0))),
            ),
            at(51),
        )
        .unwrap();
    tracker
        .apply_event(&event(key(3, 1), 52, WindowEventKind::Destroyed), at(52))
        .unwrap();

    // Query captured at 40 ms (before those events) lists old geometry, window 3, and drops 2.
    let report = tracker
        .apply_snapshot(
            &[
                entry(key(1, 1), app(rect(0.0, 0.0, 100.0, 100.0))),
                entry(key(3, 1), app(rect(400.0, 0.0, 100.0, 100.0))),
            ],
            at(40),
            at(60),
        )
        .unwrap();
    assert_eq!(report.kept_newer, 2);
    assert_eq!(report.stale, 1);
    assert_eq!(report.removed, 1);
    assert_eq!(
        tracker.window(WindowHandle::new(1)).unwrap().bounds(),
        Some(rect(10.0, 10.0, 100.0, 100.0))
    );
    assert!(tracker.window(WindowHandle::new(2)).is_none());
    assert!(tracker.window(WindowHandle::new(3)).is_none());
    assert!(tracker.window(WindowHandle::new(4)).is_some());

    // An event older than the latest applied observation is out of order.
    assert_eq!(
        tracker.apply_event(
            &event(key(1, 1), 45, moved(rect(0.0, 0.0, 100.0, 100.0))),
            at(61)
        ),
        Err(WindowError::OutOfOrder)
    );
}

#[test]
fn permission_loss_decays_while_lock_clears_immediately() {
    let config = WindowTrackerConfig::default();
    let mut tracker = tracker();
    tracker
        .apply_snapshot(
            &[entry(key(1, 1), app(rect(0.0, 0.0, 800.0, 600.0)))],
            at(0),
            at(0),
        )
        .unwrap();

    tracker.feed_lost(FeedLossReason::PermissionDenied, at(100));
    assert_eq!(tracker.capability(), WindowFeedCapability::Unavailable);
    assert_eq!(
        tracker.loss_reason(),
        Some(FeedLossReason::PermissionDenied)
    );
    let half = at(100 + config.loss_fade_ns / MS / 2);
    let obstacles = tracker.obstacles(&primary(), TOPOLOGY, half).unwrap();
    assert_eq!(obstacles.len(), 1);
    assert!((obstacles[0].weight - 0.5).abs() < 1e-9);
    assert_eq!(
        tracker.fullscreen(&primary(), TOPOLOGY, half).unwrap(),
        FullscreenSignal::Unknown
    );
    assert_eq!(
        tracker.apply_event(
            &event(key(1, 1), 150, moved(rect(1.0, 1.0, 10.0, 10.0))),
            half
        ),
        Err(WindowError::Denied)
    );
    let faded = at(100 + config.loss_fade_ns / MS);
    assert!(
        tracker
            .obstacles(&primary(), TOPOLOGY, faded)
            .unwrap()
            .is_empty()
    );
    assert_eq!(tracker.expire(faded), 1);

    // Lock clears everything at once, regardless of decay settings.
    let mut tracker = self::tracker();
    tracker
        .apply_snapshot(
            &[entry(key(1, 1), app(rect(0.0, 0.0, 800.0, 600.0)))],
            at(0),
            at(0),
        )
        .unwrap();
    tracker.lock();
    assert!(tracker.is_empty());
    assert!(
        tracker
            .obstacles(&primary(), TOPOLOGY, at(1))
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        tracker.fullscreen(&primary(), TOPOLOGY, at(1)).unwrap(),
        FullscreenSignal::Unknown
    );
    assert_eq!(
        tracker.apply_snapshot(&[], at(2), at(2)),
        Err(WindowError::Locked)
    );
    tracker.unlock(at(3));
    assert!(tracker.is_rebuilding());
    // Windows re-announced after unlock are membership, not fresh lifecycle effects.
    assert_eq!(
        tracker
            .apply_event(
                &event(
                    key(1, 2),
                    4,
                    WindowEventKind::Created(app(rect(0.0, 0.0, 10.0, 10.0)))
                ),
                at(4)
            )
            .unwrap(),
        None
    );
}

#[test]
fn workspace_change_rebuilds_membership_without_effect_burst() {
    let mut tracker = tracker();
    let one = WorkspaceId::new(1);
    let two = WorkspaceId::new(2);
    let on = |workspace| {
        let mut attributes = app(rect(0.0, 0.0, 300.0, 300.0));
        attributes.state.workspace = Some(workspace);
        attributes
    };
    tracker.workspace_changed(Some(one), at(0));
    tracker
        .apply_snapshot(
            &[
                entry(key(1, 1), on(one)),
                entry(key(2, 1), on(two)),
                entry(key(3, 1), on(two)),
            ],
            at(0),
            at(0),
        )
        .unwrap();
    assert_eq!(
        tracker
            .obstacles(&primary(), TOPOLOGY, at(1))
            .unwrap()
            .len(),
        1
    );

    // The desktop switch: the adapter floods show/move/hide events for both workspaces.
    tracker.workspace_changed(Some(two), at(100));
    assert_eq!(
        tracker
            .obstacles(&primary(), TOPOLOGY, at(100))
            .unwrap()
            .iter()
            .map(|obstacle| obstacle.key)
            .collect::<Vec<_>>(),
        vec![key(2, 1), key(3, 1)]
    );
    let mut effects = 0;
    for step in 0..40_u64 {
        let handle = 1 + step % 3;
        let offset = step as f64;
        if let Some(_effect) = tracker
            .apply_event(
                &event(
                    key(handle, 1),
                    101 + step,
                    moved(rect(offset, offset, 300.0, 300.0)),
                ),
                at(101 + step),
            )
            .unwrap()
        {
            effects += 1;
        }
    }
    let created = tracker
        .apply_event(
            &event(key(9, 1), 150, WindowEventKind::Created(on(two))),
            at(150),
        )
        .unwrap();
    assert_eq!(effects, 0);
    assert_eq!(created, None);
    assert!(tracker.counters().suppressed_effects > 0);

    // A repair snapshot completes the rebuild; later genuine moves produce effects again.
    tracker
        .apply_snapshot(
            &[
                entry(key(2, 1), on(two)),
                entry(key(3, 1), on(two)),
                entry(key(9, 1), on(two)),
            ],
            at(160),
            at(160),
        )
        .unwrap();
    assert!(!tracker.is_rebuilding());
    let effect = tracker
        .apply_event(
            &event(key(2, 1), 200, moved(rect(50.0, 50.0, 300.0, 300.0))),
            at(200),
        )
        .unwrap();
    assert!(matches!(effect, Some(WindowEffect::Moved { key: k, .. }) if k == key(2, 1)));
}

#[test]
fn workspace_rebuild_is_bounded_without_repair() {
    let mut tracker = tracker();
    tracker
        .apply_snapshot(
            &[entry(key(1, 1), app(rect(0.0, 0.0, 300.0, 300.0)))],
            at(0),
            at(0),
        )
        .unwrap();
    tracker.workspace_changed(Some(WorkspaceId::new(5)), at(10));
    let settle = WindowTrackerConfig::default().rebuild_settle_ns / MS;
    assert_eq!(tracker.expire(at(10 + settle)), 0);
    assert!(!tracker.is_rebuilding());
    let effect = tracker
        .apply_event(
            &event(key(1, 1), 20 + settle, moved(rect(5.0, 5.0, 300.0, 300.0))),
            at(20 + settle),
        )
        .unwrap();
    assert!(effect.is_some());
}

#[test]
fn state_only_feed_pauses_fullscreen_but_never_enables_geometry_effects() {
    let mut tracker = WindowTracker::new(WindowTrackerConfig::default()).unwrap();
    tracker.set_capability(WindowFeedCapability::StateOnly);
    let mut attributes = app(rect(0.0, 0.0, 1920.0, 1080.0));
    attributes.state.fullscreen = Some(true);
    attributes.outputs = Some(OutputMembership::new(&[monitor(2), monitor(2)]).unwrap());
    tracker
        .apply_snapshot(&[entry(key(1, 1), attributes)], at(0), at(0))
        .unwrap();
    assert!(
        tracker
            .obstacles(&primary(), TOPOLOGY, at(1))
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        tracker.fullscreen(&portrait(), TOPOLOGY, at(1)).unwrap(),
        FullscreenSignal::Active
    );
    assert_eq!(
        tracker.fullscreen(&primary(), TOPOLOGY, at(1)).unwrap(),
        FullscreenSignal::Inactive
    );
    let effect = tracker
        .apply_event(
            &event(key(1, 1), 50, moved(rect(10.0, 10.0, 500.0, 500.0))),
            at(50),
        )
        .unwrap();
    assert_eq!(effect, None);

    // Minimized fullscreen windows do not pause.
    tracker
        .apply_event(
            &event(
                key(1, 1),
                60,
                WindowEventKind::StateChanged(WindowStatePatch {
                    minimized: Some(true),
                    ..WindowStatePatch::default()
                }),
            ),
            at(60),
        )
        .unwrap();
    assert_eq!(
        tracker.fullscreen(&portrait(), TOPOLOGY, at(61)).unwrap(),
        FullscreenSignal::Inactive
    );
}

#[test]
fn obstacles_are_clipped_and_rotated_per_output_with_typed_transforms() {
    let mut tracker = tracker();
    // Spans the seam between the portrait output (left) and the primary output.
    tracker
        .apply_snapshot(
            &[entry(key(1, 1), app(rect(-100.0, 50.0, 300.0, 200.0)))],
            at(0),
            at(0),
        )
        .unwrap();
    let on_primary = tracker.obstacles(&primary(), TOPOLOGY, at(1)).unwrap();
    assert_eq!(on_primary.len(), 1);
    let surface = on_primary[0].surface;
    assert_eq!(
        (
            surface.left(),
            surface.top(),
            surface.width(),
            surface.height()
        ),
        (0.0, 50.0, 200.0, 200.0)
    );

    // Portrait output: local x in [980, 1080], y in [50, 250], scale 2, rotated 90 degrees.
    let on_portrait = tracker.obstacles(&portrait(), TOPOLOGY, at(1)).unwrap();
    assert_eq!(on_portrait.len(), 1);
    let surface = on_portrait[0].surface;
    assert_eq!(
        (
            surface.left(),
            surface.top(),
            surface.width(),
            surface.height()
        ),
        ((1920.0 - 250.0) * 2.0, 980.0 * 2.0, 400.0, 200.0)
    );

    // A window fully off the output is skipped, not clamped into an edge sliver.
    tracker
        .apply_event(
            &event(key(1, 1), 5, moved(rect(3000.0, 0.0, 100.0, 100.0))),
            at(5),
        )
        .unwrap();
    assert!(
        tracker
            .obstacles(&primary(), TOPOLOGY, at(6))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn stale_topology_generation_is_rejected() {
    let tracker = tracker();
    assert_eq!(
        tracker.obstacles(&primary(), Generation::from_value(8), at(0)),
        Err(WindowError::StaleTopology)
    );
    assert_eq!(
        tracker.fullscreen(&primary(), Generation::from_value(8), at(0)),
        Err(WindowError::StaleTopology)
    );
}

#[test]
fn resize_storm_updates_latest_shape_with_spaced_effects() {
    let mut tracker = tracker();
    tracker
        .apply_snapshot(
            &[entry(key(1, 1), app(rect(0.0, 0.0, 100.0, 100.0)))],
            at(0),
            at(0),
        )
        .unwrap();
    let mut effects = 0;
    for step in 1..=30_u64 {
        let size = 100.0 + step as f64;
        if tracker
            .apply_event(
                &event(key(1, 1), 100 + step, moved(rect(0.0, 0.0, size, size))),
                at(100 + step),
            )
            .unwrap()
            .is_some()
        {
            effects += 1;
        }
    }
    assert_eq!(effects, 1);
    assert_eq!(
        tracker.window(WindowHandle::new(1)).unwrap().bounds(),
        Some(rect(0.0, 0.0, 130.0, 130.0))
    );
}

#[test]
fn window_count_and_event_rate_are_bounded() {
    let config = WindowTrackerConfig {
        max_windows: 2,
        max_events_per_second: 10,
        event_burst: 3,
        ..WindowTrackerConfig::default()
    };
    let mut tracker = WindowTracker::new(config).unwrap();
    tracker.set_capability(WindowFeedCapability::Geometry);
    let report = tracker
        .apply_snapshot(
            &[
                entry(key(1, 1), app(rect(0.0, 0.0, 10.0, 10.0))),
                entry(key(2, 1), app(rect(0.0, 0.0, 10.0, 10.0))),
                entry(key(3, 1), app(rect(0.0, 0.0, 10.0, 10.0))),
            ],
            at(0),
            at(0),
        )
        .unwrap();
    assert_eq!(report.over_capacity, 1);
    assert_eq!(tracker.len(), 2);
    assert!(!tracker.needs_repair(at(0)));

    let create = event(
        key(4, 1),
        1,
        WindowEventKind::Created(app(rect(0.0, 0.0, 10.0, 10.0))),
    );
    assert_eq!(
        tracker.apply_event(&create, at(1)),
        Err(WindowError::CapacityExceeded)
    );
    let nudge = |ms: u64| event(key(1, 1), ms, moved(rect(ms as f64, 0.0, 10.0, 10.0)));
    tracker.apply_event(&nudge(2), at(2)).unwrap();
    tracker.apply_event(&nudge(3), at(3)).unwrap();
    assert_eq!(
        tracker.apply_event(&nudge(4), at(4)),
        Err(WindowError::RateLimited)
    );
    assert!(tracker.needs_repair(at(4)));
    // Tokens refill at the sustained rate.
    tracker.apply_event(&nudge(200), at(200)).unwrap();
    assert_eq!(tracker.counters().rate_limited, 1);

    assert_eq!(
        OutputMembership::new(&(1..=17).map(monitor).collect::<Vec<_>>()),
        Err(WindowError::CapacityExceeded)
    );
    assert_eq!(
        WindowTracker::new(WindowTrackerConfig {
            repair_interval_ns: Some(WindowTrackerConfig::default().stale_after_ns),
            ..WindowTrackerConfig::default()
        })
        .err(),
        Some(WindowError::InvalidConfig)
    );
}

#[test]
fn no_feed_reports_unavailable_and_unknown() {
    let mut tracker = WindowTracker::new(WindowTrackerConfig::default()).unwrap();
    assert_eq!(
        tracker.apply_snapshot(&[], at(0), at(0)),
        Err(WindowError::Unavailable)
    );
    assert_eq!(
        tracker.fullscreen(&primary(), TOPOLOGY, at(0)).unwrap(),
        FullscreenSignal::Unknown
    );
    assert!(!tracker.needs_repair(at(0)));
    tracker.set_capability(WindowFeedCapability::Geometry);
    assert!(tracker.needs_repair(at(0)));
    assert_eq!(
        tracker.apply_event(&event(key(1, 1), 0, moved(rect(0.0, 0.0, 1.0, 1.0))), at(0)),
        Err(WindowError::UnknownWindow)
    );
}
