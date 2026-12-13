//! MON-001 typed output transforms as the runtime consumes them: round trips under a declared
//! subpixel tolerance, 100/125/150/200 percent scales, left-of-primary negative origins, portrait
//! rotation, mirrored outputs, seam crossing without double scaling, and stale-generation refusal
//! for transforms, events and window obstacles.

use ascii_core::coordinates::{
    CharacterGrid, CoordinateError, DesktopLogicalPoint, DesktopLogicalRect, DisplayRoutingMode,
    EventFreshnessGate, FitMode, FittedContent, OutputGeometry, OutputRotation, OutputScale,
    OutputTransform, SceneClockGroupId, ScenePoint, SceneRect, SurfaceRect, TopologySnapshot,
    TopologyState,
};
use ascii_core::events::{
    CapabilityScope, DesktopPoint, EventEnvelope, EventPayload, EventSequence, EventSourceId,
    MonotonicEpoch, MonotonicInstant, Observation, PointerMotion,
};
use ascii_core::{Generation, MonitorId};
use ascii_runtime::windows::{
    GeometryConfidence, WindowAttributes, WindowError, WindowFeedCapability, WindowHandle,
    WindowKey, WindowSnapshotEntry, WindowTracker, WindowTrackerConfig,
};

/// Declared subpixel tolerance away from final presentation rounding.
const TOLERANCE: f64 = 1.0e-9;
const SCALES: [f64; 4] = [1.0, 1.25, 1.5, 2.0];

fn monitor(byte: u8) -> MonitorId {
    MonitorId::new([byte; 16]).expect("nonzero monitor id")
}

fn rect(left: f64, top: f64, width: f64, height: f64) -> DesktopLogicalRect {
    DesktopLogicalRect::new(left, top, width, height).expect("valid rect")
}

fn point(x: f64, y: f64) -> DesktopLogicalPoint {
    DesktopLogicalPoint::new(x, y).expect("finite point")
}

fn output(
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
    OutputGeometry::new(
        id,
        desktop,
        OutputScale::new(scale, scale).expect("valid scale"),
        rotation,
        FittedContent::new(
            SurfaceRect::new(0.0, 0.0, width, height).expect("surface"),
            SceneRect::new(0.0, 0.0, 1.0, 1.0).expect("scene"),
            FitMode::Stretch,
        )
        .expect("fitted"),
        CharacterGrid::new(80, 25).expect("grid"),
    )
    .expect("geometry")
}

fn single(generation: u64, geometry: OutputGeometry) -> TopologySnapshot<4> {
    TopologySnapshot::new(
        Generation::from_value(generation),
        DisplayRoutingMode::PerDisplay,
        &[geometry],
    )
    .expect("topology")
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() <= TOLERANCE
}

fn assert_scene(scene: ScenePoint, x: f64, y: f64) {
    assert!(
        close(scene.x(), x) && close(scene.y(), y),
        "{scene:?} != ({x}, {y})"
    );
}

fn round_trip(transform: &OutputTransform, generation: Generation, desktop: DesktopLogicalPoint) {
    let scene = transform
        .desktop_to_scene(generation, desktop)
        .expect("maps");
    let back = transform
        .scene_to_desktop(generation, scene)
        .expect("maps back");
    assert!(
        close(back.x(), desktop.x()) && close(back.y(), desktop.y()),
        "{desktop:?} -> {scene:?} -> {back:?}"
    );
    // Character cells own half-open ranges, so the far closed edges have no cell.
    if scene.x() < 1.0 && scene.y() < 1.0 {
        let cell = transform
            .scene_to_character(generation, scene)
            .expect("cell");
        let cell_scene = transform
            .character_to_scene(generation, cell)
            .expect("cell scene");
        assert!(close(cell_scene.x(), scene.x()) && close(cell_scene.y(), scene.y()));
    }
}

#[test]
fn every_supported_scale_maps_corner_markers_and_round_trips() {
    let generation = Generation::from_value(1);
    for scale in SCALES {
        let topology = single(
            1,
            output(
                monitor(1),
                rect(0.0, 0.0, 1920.0, 1080.0),
                scale,
                OutputRotation::None,
            ),
        );
        let transform = topology
            .output_transform(monitor(1), generation)
            .expect("transform");
        // Surface pixels scale; the scene and desktop logical spaces do not (no double scale).
        let surface = transform
            .output_logical_to_surface(
                generation,
                transform
                    .desktop_to_output_logical(generation, point(1920.0, 1080.0))
                    .expect("local"),
            )
            .expect("surface");
        assert!(close(surface.x(), 1920.0 * scale) && close(surface.y(), 1080.0 * scale));
        for (desktop, sx, sy) in [
            (point(0.0, 0.0), 0.0, 0.0),
            (point(1920.0, 0.0), 1.0, 0.0),
            (point(0.0, 1080.0), 0.0, 1.0),
            (point(1920.0, 1080.0), 1.0, 1.0),
            (point(960.0, 540.0), 0.5, 0.5),
        ] {
            assert_scene(
                transform
                    .desktop_to_scene(generation, desktop)
                    .expect("maps"),
                sx,
                sy,
            );
            round_trip(&transform, generation, desktop);
        }
        // Fractional desktop positions survive: rounding happens only at presentation.
        round_trip(&transform, generation, point(1_234.567_8, 321.123_4));
    }
}

/// Primary at the origin, a left-of-primary 150% output at negative x, and a portrait 125%
/// output above-left with a negative y origin.
fn mixed() -> TopologySnapshot<4> {
    TopologySnapshot::new(
        Generation::from_value(3),
        DisplayRoutingMode::PerDisplay,
        &[
            output(
                monitor(1),
                rect(0.0, 0.0, 1920.0, 1080.0),
                1.0,
                OutputRotation::None,
            ),
            output(
                monitor(2),
                rect(-2560.0, 0.0, 2560.0, 1440.0),
                1.5,
                OutputRotation::None,
            ),
            output(
                monitor(3),
                rect(1920.0, -840.0, 1080.0, 1920.0),
                1.25,
                OutputRotation::Clockwise90,
            ),
        ],
    )
    .expect("mixed topology")
}

#[test]
fn left_of_primary_and_portrait_outputs_map_corners_without_discontinuity() {
    let topology = mixed();
    let generation = Generation::from_value(3);
    let left = topology
        .output_transform(monitor(2), generation)
        .expect("left");
    assert_scene(
        left.desktop_to_scene(generation, point(-2560.0, 0.0))
            .expect("tl"),
        0.0,
        0.0,
    );
    assert_scene(
        left.desktop_to_scene(generation, point(0.0, 1440.0))
            .expect("br"),
        1.0,
        1.0,
    );
    round_trip(&left, generation, point(-1.5, 719.25));

    let portrait = topology
        .output_transform(monitor(3), generation)
        .expect("portrait");
    for corner in [
        point(1920.0, -840.0),
        point(3000.0, -840.0),
        point(1920.0, 1080.0),
        point(3000.0, 1080.0),
    ] {
        round_trip(&portrait, generation, corner);
    }
    // Scene corners stay scene corners after rotation: the desktop rectangle covers [0,1]^2.
    let mut seen = Vec::new();
    for corner in [point(1920.0, -840.0), point(3000.0, 1080.0)] {
        let scene = portrait
            .desktop_to_scene(generation, corner)
            .expect("corner");
        seen.push((scene.x().round(), scene.y().round()));
    }
    assert_ne!(seen[0], seen[1]);
}

#[test]
fn pointer_crossing_a_mixed_dpi_seam_moves_continuously_in_scene_space() {
    let topology = mixed();
    let generation = Generation::from_value(3);
    // Sweep from deep in the left 150% output across x = 0 into the 100% primary.
    let mut previous: Option<(MonitorId, f64)> = None;
    let mut x = -40.0;
    while x < 40.0 {
        let desktop = point(x, 500.0);
        let route = topology
            .route_desktop_point(desktop, generation)
            .expect("routed");
        let owner = route.outputs().next().expect("one owner");
        assert_eq!(route.len(), 1, "half-open seams never double-route");
        assert_eq!(owner, if x < 0.0 { monitor(2) } else { monitor(1) });
        let scene = topology
            .desktop_to_scene(owner, desktop, generation)
            .expect("scene");
        if let Some((last_owner, last_x)) = previous
            && last_owner == owner
        {
            // Within one output, one logical pixel always moves by 1/width of the scene,
            // independent of the output's DPI scale: no double scaling.
            let width = if owner == monitor(2) { 2560.0 } else { 1920.0 };
            assert!(
                close(scene.x() - last_x, 0.5 / width),
                "step {}",
                scene.x() - last_x
            );
        }
        previous = Some((owner, scene.x()));
        x += 0.5;
    }
    // The seam itself belongs to exactly one output, and both sides reach their scene edges.
    assert_scene(
        topology
            .desktop_to_scene(monitor(2), point(0.0, 0.0), generation)
            .expect("left edge"),
        1.0,
        0.0,
    );
    assert_scene(
        topology
            .desktop_to_scene(monitor(1), point(0.0, 0.0), generation)
            .expect("right edge"),
        0.0,
        0.0,
    );
    // Gaps between outputs are explicit, not snapped to the nearest output.
    assert_eq!(
        topology
            .route_desktop_point(point(-100.0, 1500.0), generation)
            .err(),
        Some(CoordinateError::DisplayGap)
    );
}

#[test]
fn mirrored_outputs_share_one_scene_clock_and_scene_point() {
    let clock = SceneClockGroupId::new(9);
    let topology: TopologySnapshot<4> = TopologySnapshot::new(
        Generation::from_value(4),
        DisplayRoutingMode::Mirror { clock_group: clock },
        &[
            output(
                monitor(1),
                rect(0.0, 0.0, 1920.0, 1080.0),
                1.0,
                OutputRotation::None,
            ),
            output(
                monitor(2),
                rect(0.0, 0.0, 1920.0, 1080.0),
                2.0,
                OutputRotation::None,
            ),
        ],
    )
    .expect("mirror topology");
    let generation = Generation::from_value(4);
    let desktop = point(480.0, 270.0);
    let route = topology
        .route_desktop_point(desktop, generation)
        .expect("routed");
    assert_eq!(route.len(), 2);
    let a = topology
        .desktop_to_scene(monitor(1), desktop, generation)
        .expect("a");
    let b = topology
        .desktop_to_scene(monitor(2), desktop, generation)
        .expect("b");
    assert!(
        close(a.x(), b.x()) && close(a.y(), b.y()),
        "mirrors share scene space"
    );
    assert_eq!(
        topology.scene_clock_group(monitor(2), generation),
        Ok(Some(clock))
    );
}

fn motion(generation: u64, sequence: u64) -> EventEnvelope {
    EventEnvelope::new(
        EventSourceId::new(1),
        MonotonicInstant::new(MonotonicEpoch::new(1), sequence * 1_000_000),
        EventSequence::new(sequence),
        Generation::from_value(generation),
        CapabilityScope::Application,
        EventPayload::PointerMotion(PointerMotion {
            position: Observation::known(DesktopPoint::new(10.0, 10.0).expect("point")),
        }),
    )
}

#[test]
fn stale_topology_generation_is_unavailable_for_transforms_events_and_obstacles() {
    let old = mixed();
    let mut state = TopologyState::new(old.clone());
    let old_transform = old
        .output_transform(monitor(1), Generation::from_value(3))
        .expect("old");
    let replacement = TopologySnapshot::new(
        Generation::from_value(4),
        DisplayRoutingMode::PerDisplay,
        &[output(
            monitor(1),
            rect(0.0, 0.0, 2560.0, 1440.0),
            1.5,
            OutputRotation::None,
        )],
    )
    .expect("replacement");
    assert_eq!(state.replace(replacement), Ok(Generation::from_value(4)));
    assert_eq!(
        state.replace(old.clone()),
        Err(CoordinateError::NonMonotonicGeneration)
    );
    let current = state.generation();

    // An old transform cannot map against the new generation, and vice versa.
    assert_eq!(
        old_transform.desktop_to_scene(current, point(10.0, 10.0)),
        Err(CoordinateError::StaleGeneration)
    );
    assert_eq!(
        old.route_desktop_point(point(10.0, 10.0), current).err(),
        Some(CoordinateError::StaleGeneration)
    );

    // Events stamped with the old generation are refused, not transformed with the new mapping.
    let mut gate = EventFreshnessGate::new(current, MonotonicEpoch::new(1), 250_000_000);
    assert!(
        gate.accept(
            motion(3, 1),
            MonotonicInstant::new(MonotonicEpoch::new(1), 2_000_000)
        )
        .is_err()
    );
    assert!(
        gate.accept(
            motion(4, 2),
            MonotonicInstant::new(MonotonicEpoch::new(1), 3_000_000)
        )
        .is_ok()
    );

    // Window obstacles are refused for a stale output transform instead of misplaced.
    let mut tracker = WindowTracker::new(WindowTrackerConfig::default()).expect("tracker");
    tracker.set_capability(WindowFeedCapability::Geometry);
    let now = MonotonicInstant::new(MonotonicEpoch::new(1), 1);
    tracker
        .apply_snapshot(
            &[WindowSnapshotEntry {
                key: WindowKey::new(WindowHandle::new(1), Generation::from_value(1)),
                attributes: WindowAttributes::with_bounds(
                    rect(100.0, 100.0, 400.0, 300.0),
                    GeometryConfidence::Native,
                ),
            }],
            now,
            now,
        )
        .expect("snapshot");
    assert_eq!(
        tracker.obstacles(&old_transform, current, now).err(),
        Some(WindowError::StaleTopology)
    );
    let fresh = state
        .snapshot()
        .output_transform(monitor(1), current)
        .expect("fresh transform");
    let obstacles = tracker.obstacles(&fresh, current, now).expect("obstacles");
    assert_eq!(obstacles.len(), 1);
    // Obstacles are in the output's surface pixels: desktop logical x 1.5 for the 150% output.
    assert!(close(obstacles[0].surface.left(), 150.0));
}
