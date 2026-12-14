#[allow(dead_code)]
mod synthetic_font {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../ascii-convert/tests/support/synthetic_font.rs"
    ));
}

#[path = "support/generated_viewports.rs"]
mod viewports;

use std::time::{Duration, Instant};

use ascii_convert::{GlyphConfig, GlyphRepertoire, GlyphTable, build_glyph_table};
use ascii_core::{
    Budget, CancellationToken, Error, FrameMetadata, GlyphTableId, MalformedReason, validate_frame,
};
use ascii_scene::{
    ApprovedSnapshots, CUBE_WIREFRAME_DESCRIPTOR, CUBE_WIREFRAME_PRESETS, CubeWireframeConfig,
    CubeWireframeControls, CubeWireframeGenerator, ExportContext, ExportSignalTrack,
    NormalizedPoint, ParameterDefault, ParameterKind, RecordedEvent, RecordedEventKind,
    SceneDimensions, SceneParameters, SceneResourceBudget, SceneRuntime, SnapshotCandidates,
    SnapshotCapabilities,
};

const STEP: Duration = Duration::from_micros(16_667);

fn table() -> GlyphTable {
    let font = synthetic_font::synthetic_font(false);
    let repertoire = GlyphRepertoire::new("BA ").unwrap();
    let geometry = GlyphConfig::new(8.0, 8, 12, 9).unwrap();
    build_glyph_table(
        &font,
        &repertoire,
        &geometry,
        &Budget::new(1_000_000, 1_000_000, 1_000_000),
        &CancellationToken::new(),
    )
    .unwrap()
}

fn parameters(motion: bool) -> SceneParameters {
    SceneParameters::new(0x0155, 1.0, 2_000, 60, motion).unwrap()
}

fn runtime<'a>(
    glyphs: &'a GlyphTable,
    config: CubeWireframeConfig,
    controls: CubeWireframeControls,
    columns: u32,
    rows: u32,
    motion: bool,
) -> SceneRuntime<CubeWireframeGenerator<'a>> {
    SceneRuntime::try_new(
        parameters(motion),
        SceneDimensions::new(columns, rows).unwrap(),
        CubeWireframeGenerator::new(glyphs, config).with_controls(controls),
        &SceneResourceBudget::default(),
    )
    .unwrap()
}

fn default_runtime(
    glyphs: &GlyphTable,
    config: CubeWireframeConfig,
    columns: u32,
    rows: u32,
) -> SceneRuntime<CubeWireframeGenerator<'_>> {
    runtime(
        glyphs,
        config,
        CubeWireframeControls::default(),
        columns,
        rows,
        true,
    )
}

fn hash(frame: &[char]) -> u64 {
    frame.iter().fold(0xcbf2_9ce4_8422_2325, |hash, character| {
        (hash ^ u64::from(*character as u32)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

fn ink(frame: &[char]) -> usize {
    frame.iter().filter(|c| **c != ' ').count()
}

fn run(runtime: &mut SceneRuntime<CubeWireframeGenerator<'_>>, steps: u32) {
    for _ in 0..steps {
        runtime.advance(STEP, &ApprovedSnapshots::empty()).unwrap();
    }
}

fn bounding_box(frame: &[char], columns: usize) -> (usize, usize, usize, usize) {
    let mut bounds = (usize::MAX, usize::MAX, 0, 0);
    for (index, character) in frame.iter().enumerate() {
        if *character != ' ' {
            let (x, y) = (index % columns, index / columns);
            bounds = (
                bounds.0.min(x),
                bounds.1.min(y),
                bounds.2.max(x),
                bounds.3.max(y),
            );
        }
    }
    bounds
}

#[test]
fn descriptor_and_presets_match_draft_v1_bounds() {
    let names: Vec<_> = CUBE_WIREFRAME_DESCRIPTOR
        .parameters
        .iter()
        .map(|p| (p.name, p.minimum, p.maximum))
        .collect();
    assert_eq!(
        names,
        [
            ("speed", Some(0.0), Some(10.0)),
            ("scale", Some(0.05), Some(1.0)),
            ("color", None, None)
        ]
    );
    assert_eq!(
        CUBE_WIREFRAME_DESCRIPTOR.parameters[2].kind,
        ParameterKind::ColorRgba
    );
    assert_eq!(
        CUBE_WIREFRAME_DESCRIPTOR.parameters[2].default,
        ParameterDefault::ColorRgba(0xaadd_ffff)
    );
    assert_eq!(CUBE_WIREFRAME_DESCRIPTOR.id, "builtin.cube-wireframe");
    assert_eq!(CUBE_WIREFRAME_PRESETS.len(), 3);
    let preset = |name: &str| {
        CUBE_WIREFRAME_PRESETS
            .iter()
            .find(|p| p.name == name)
            .unwrap()
            .config
    };
    assert_eq!(
        preset("ambient"),
        CubeWireframeConfig::from_hex_rgba(0.25, 0.5, "#aaddffff").unwrap()
    );
    assert_eq!(
        preset("full frame"),
        CubeWireframeConfig::from_hex_rgba(1.0, 1.0, "#ffffffff").unwrap()
    );
    assert_eq!(preset("still").speed_q16(), 0);
    assert!(CUBE_WIREFRAME_PRESETS.iter().all(|p| p.cost_is_estimate));
}

#[test]
fn configuration_rejects_out_of_range_and_malformed_values() {
    for (speed, scale) in [
        (-0.1, 0.5),
        (10.1, 0.5),
        (f32::NAN, 0.5),
        (1.0, 0.049),
        (1.0, 1.01),
        (1.0, f32::INFINITY),
        (1.0, f32::NAN),
    ] {
        assert!(matches!(
            CubeWireframeConfig::new(speed, scale, 0),
            Err(Error::Malformed(MalformedReason::InvalidConfiguration))
        ));
    }
    for color in [
        "",
        "ffffffff",
        "#ffffff",
        "#fffffffff",
        "#gggggggg",
        "#+fffffff",
    ] {
        assert!(
            CubeWireframeConfig::from_hex_rgba(1.0, 0.5, color).is_err(),
            "{color}"
        );
    }
    assert!(CubeWireframeConfig::new(0.0, 0.05, 0).is_ok());
    assert!(CubeWireframeConfig::new(10.0, 1.0, u32::MAX).is_ok());
    for (camera, aspect) in [
        (0.4, 0.5),
        (8.1, 0.5),
        (4.0, 0.2),
        (4.0, 2.1),
        (f32::NAN, 0.5),
    ] {
        assert!(CubeWireframeControls::new(camera, aspect, true).is_err());
    }
}

#[test]
fn deterministic_600_step_timelines_for_each_preset_match_pinned_hashes() {
    let glyphs = table();
    let mut observed = Vec::new();
    for preset in CUBE_WIREFRAME_PRESETS {
        let mut first = default_runtime(&glyphs, preset.config, 48, 24);
        let mut second = default_runtime(&glyphs, preset.config, 48, 24);
        let mut hashes = vec![hash(first.frame())];
        for step in 1..=600 {
            let a = first.advance(STEP, &ApprovedSnapshots::empty()).unwrap();
            let b = second.advance(STEP, &ApprovedSnapshots::empty()).unwrap();
            assert_eq!(a.simulation_steps(), b.simulation_steps());
            assert_eq!(first.frame(), second.frame(), "{} step {step}", preset.name);
            if step % 200 == 0 {
                hashes.push(hash(first.frame()));
            }
        }
        assert!(ink(first.frame()) > 0, "{}", preset.name);
        observed.push((preset.name, hashes));
    }
    // Regression pins captured from this implementation (steps 0, 200, 400, 600); they detect
    // drift but are not an independent oracle.
    let expected: [(&str, [u64; 4]); 3] = PINNED;
    for ((name, hashes), (expected_name, expected_hashes)) in observed.iter().zip(expected) {
        assert_eq!(*name, expected_name);
        assert_eq!(hashes.as_slice(), expected_hashes, "{name}: {hashes:x?}");
    }
}

const PINNED: [(&str, [u64; 4]); 3] = [
    (
        "ambient",
        [
            0xce6e214c85d04d6b,
            0x92405343793d28e2,
            0x4bc904ec607cc9e8,
            0xb143787b13676dde,
        ],
    ),
    (
        "full frame",
        [
            0xd93cf82179d38c39,
            0x7ab917354a2d5f04,
            0x397324110d360eb5,
            0x032b1d4549ab2079,
        ],
    ),
    ("still", [0xce6e214c85d04d6b; 4]),
];

#[test]
fn speed_zero_stops_rotation_and_ignores_pointer_orbit() {
    let glyphs = table();
    let mut still = default_runtime(&glyphs, CubeWireframeConfig::still(), 40, 20);
    let initial = still.frame().to_vec();
    assert!(ink(&initial) > 0);
    let candidates = SnapshotCandidates::new(Some(NormalizedPoint::new(0, 0)), None, None, None);
    let approved = ApprovedSnapshots::filter(
        SnapshotCapabilities::new(true, false, false, false),
        candidates,
    );
    for _ in 0..120 {
        let report = still.advance(STEP, &approved).unwrap();
        assert!(!report.output_refreshed());
    }
    assert_eq!(still.frame(), initial);
    assert_eq!(still.simulation_step_count(), 0);
}

#[test]
fn motion_changes_the_frame_and_reduced_motion_freezes_it() {
    let glyphs = table();
    let mut moving = default_runtime(&glyphs, CubeWireframeConfig::full_frame(), 40, 20);
    let initial = moving.frame().to_vec();
    run(&mut moving, 120);
    assert_ne!(moving.frame(), initial);
    let mut reduced = runtime(
        &glyphs,
        CubeWireframeConfig::full_frame(),
        CubeWireframeControls::default(),
        40,
        20,
        false,
    );
    let frozen = reduced.frame().to_vec();
    run(&mut reduced, 120);
    assert_eq!(reduced.frame(), frozen);
}

#[test]
fn every_edge_is_drawn_bounded_and_inside_the_grid() {
    let glyphs = table();
    // Straight-on view at scale .5 has a visible front face and back face: 12 edges form a
    // connected figure, so ink cells are at least the front-face perimeter.
    let r = default_runtime(&glyphs, CubeWireframeConfig::ambient(), 80, 40);
    assert!(ink(r.frame()) >= 40, "{}", ink(r.frame()));
    assert!(ink(r.frame()) <= 80 * 40 / 2);
}

#[test]
fn projection_preserves_apparent_cube_proportions_across_cell_aspect() {
    let glyphs = table();
    let config = CubeWireframeConfig::ambient();
    let half_aspect = CubeWireframeControls::new(4.0, 0.5, true).unwrap();
    let square = CubeWireframeControls::new(4.0, 1.0, true).unwrap();
    let narrow = runtime(&glyphs, config, half_aspect, 80, 40, true);
    let wide = runtime(&glyphs, config, square, 40, 40, true);
    let a = bounding_box(narrow.frame(), 80);
    let b = bounding_box(wide.frame(), 40);
    let physical_width_a = (a.2 - a.0 + 1) as f64 * 0.5;
    let physical_width_b = (b.2 - b.0 + 1) as f64;
    let height_a = (a.3 - a.1 + 1) as f64;
    let height_b = (b.3 - b.1 + 1) as f64;
    assert!(
        (physical_width_a - physical_width_b).abs() <= 1.5,
        "{a:?} {b:?}"
    );
    assert!((height_a - height_b).abs() <= 1.5, "{a:?} {b:?}");
    // The projected cube is roughly as tall as it is wide in physical units.
    assert!(
        (physical_width_b / height_b - 1.0).abs() < 0.35,
        "{a:?} {b:?}"
    );
}

#[test]
fn tiny_grids_near_plane_maximum_scale_and_rapid_orbit_stay_bounded() {
    let glyphs = table();
    let near = CubeWireframeControls::new(0.5, 0.5, true).unwrap();
    let configs = [
        CubeWireframeConfig::new(10.0, 1.0, 0xffff_ffff).unwrap(),
        CubeWireframeConfig::new(10.0, 0.05, 0xffff_ffff).unwrap(),
        CubeWireframeConfig::new(0.3, 1.0, 0).unwrap(),
    ];
    for (columns, rows) in [(1, 1), (2, 1), (1, 2), (3, 3), (1_024, 64), (64, 1_024)] {
        for config in configs {
            for controls in [CubeWireframeControls::default(), near] {
                let mut r = runtime(&glyphs, config, controls, columns, rows, true);
                for step in 0..90_u32 {
                    let x = if step % 2 == 0 { 0 } else { u16::MAX };
                    let point = NormalizedPoint::new(x, u16::MAX - x);
                    let approved = ApprovedSnapshots::filter(
                        SnapshotCapabilities::new(true, false, false, false),
                        SnapshotCandidates::new(Some(point), None, None, None),
                    );
                    r.advance(STEP, &approved).unwrap();
                    assert_eq!(r.frame().len(), (columns * rows) as usize);
                }
            }
        }
    }
    // The near-plane camera with the maximum scale still draws the part in front of the plane.
    let r = runtime(
        &glyphs,
        CubeWireframeConfig::full_frame(),
        near,
        60,
        30,
        true,
    );
    assert!(ink(r.frame()) > 0);
}

#[test]
fn orbit_uses_only_approved_pointer_snapshots_and_is_slew_limited() {
    let glyphs = table();
    let make = |orbit: bool| {
        runtime(
            &glyphs,
            CubeWireframeConfig::full_frame(),
            CubeWireframeControls::new(4.0, 0.5, orbit).unwrap(),
            60,
            30,
            true,
        )
    };
    let corner = SnapshotCandidates::new(Some(NormalizedPoint::new(0, 0)), None, None, None);
    let approved =
        ApprovedSnapshots::filter(SnapshotCapabilities::new(true, false, false, false), corner);
    let denied = ApprovedSnapshots::filter(
        SnapshotCapabilities::new(false, false, false, false),
        corner,
    );
    let (mut baseline, mut allowed, mut refused, mut disabled) =
        (make(true), make(true), make(true), make(false));
    for _ in 0..30 {
        baseline.advance(STEP, &ApprovedSnapshots::empty()).unwrap();
        allowed.advance(STEP, &approved).unwrap();
        refused.advance(STEP, &denied).unwrap();
        disabled.advance(STEP, &approved).unwrap();
    }
    assert_ne!(allowed.frame(), baseline.frame());
    assert_eq!(refused.frame(), baseline.frame());
    assert_eq!(disabled.frame(), baseline.frame());
    // One step moves the orbit by far less than its target, so a jump cannot teleport the cube.
    let (mut jump, mut idle) = (make(true), make(true));
    jump.advance(STEP, &approved).unwrap();
    idle.advance(STEP, &ApprovedSnapshots::empty()).unwrap();
    let differing = jump
        .frame()
        .iter()
        .zip(idle.frame())
        .filter(|(a, b)| a != b)
        .count();
    assert!(differing < ink(idle.frame()), "{differing}");
}

#[test]
fn reduced_motion_ignores_pointer_orbit() {
    let glyphs = table();
    let mut r = runtime(
        &glyphs,
        CubeWireframeConfig::full_frame(),
        CubeWireframeControls::default(),
        40,
        20,
        false,
    );
    let initial = r.frame().to_vec();
    let approved = ApprovedSnapshots::filter(
        SnapshotCapabilities::new(true, false, false, false),
        SnapshotCandidates::new(Some(NormalizedPoint::new(0, 0)), None, None, None),
    );
    run_with(&mut r, 60, &approved);
    assert_eq!(r.frame(), initial);
}

fn run_with(
    runtime: &mut SceneRuntime<CubeWireframeGenerator<'_>>,
    steps: u32,
    snapshots: &ApprovedSnapshots<'_>,
) {
    for _ in 0..steps {
        runtime.advance(STEP, snapshots).unwrap();
    }
}

#[test]
fn resource_estimate_is_checked_before_activation_and_released_after() {
    let glyphs = table();
    let budget = SceneResourceBudget::default();
    let dimensions = SceneDimensions::new(40, 20).unwrap();
    let r = SceneRuntime::try_new(
        parameters(true),
        dimensions,
        CubeWireframeGenerator::new(&glyphs, CubeWireframeConfig::ambient()),
        &budget,
    )
    .unwrap();
    // One shade byte per cell plus a fixed 32-byte state record.
    assert_eq!(r.resource_estimate().generator_scratch_bytes(), 800 + 32);
    assert_eq!(budget.reserved_bytes(), r.resource_estimate().total_bytes());
    drop(r);
    assert_eq!(budget.reserved_bytes(), 0);
    let tiny = SceneResourceBudget::new(64);
    assert!(
        SceneRuntime::try_new(
            parameters(true),
            dimensions,
            CubeWireframeGenerator::new(&glyphs, CubeWireframeConfig::ambient()),
            &tiny,
        )
        .is_err()
    );
    assert_eq!(tiny.reserved_bytes(), 0);
}

#[test]
fn colored_snapshot_binds_glyph_table_and_marks_only_wire_cells() {
    let glyphs = table();
    let id = GlyphTableId::new(*glyphs.fingerprint());
    let mut r = default_runtime(&glyphs, CubeWireframeConfig::ambient(), 40, 20);
    run(&mut r, 10);
    let budget = Budget::new(1_000_000, 1_000_000, 1_000_000);
    let token = CancellationToken::new();
    let frame = r
        .render_ascii_frame(FrameMetadata::new(id, 60, 1, 0, 16_667), &budget, &token)
        .unwrap();
    validate_frame(&frame, id, glyphs.glyphs().len() as u32, &budget, &token).unwrap();
    let characters: Vec<char> = frame
        .cells()
        .iter()
        .map(|cell| glyphs.glyphs()[cell.glyph() as usize].character())
        .collect();
    assert_eq!(characters, r.frame());
    for (cell, character) in frame.cells().iter().zip(r.frame()) {
        if *character == ' ' {
            assert_eq!(cell.fg_srgba8(), [0; 4]);
        } else {
            assert_eq!(cell.fg_srgba8(), [0xaa, 0xdd, 0xff, 0xff]);
        }
    }
    let other = GlyphTableId::new([9; 32]);
    assert!(matches!(
        r.render_ascii_frame(FrameMetadata::new(other, 60, 1, 0, 16_667), &budget, &token),
        Err(Error::Malformed(MalformedReason::GlyphTableMismatch))
    ));
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert!(
        r.render_ascii_frame(
            FrameMetadata::new(id, 60, 1, 0, 16_667),
            &budget,
            &cancelled
        )
        .is_err()
    );
}

#[test]
fn offline_export_matches_live_timeline_and_replays_recorded_pointer() {
    let glyphs = table();
    let dimensions = SceneDimensions::new(40, 20).unwrap();
    let config = CubeWireframeConfig::full_frame();
    let events = [
        RecordedEvent::new(
            5,
            RecordedEventKind::PointerPosition(NormalizedPoint::new(0, 65_535)),
        ),
        RecordedEvent::new(
            30,
            RecordedEventKind::PointerPosition(NormalizedPoint::new(65_535, 0)),
        ),
    ];
    for track in [
        ExportSignalTrack::IdleFallback,
        ExportSignalTrack::Recorded(&events),
    ] {
        let export =
            ExportContext::new(parameters(true), 123, [7; 32], *glyphs.fingerprint(), track)
                .unwrap();
        let frames: Vec<_> = (0..2)
            .map(|_| {
                export
                    .execute_frame_with(
                        dimensions,
                        90,
                        &SceneResourceBudget::default(),
                        CubeWireframeGenerator::new(&glyphs, config),
                    )
                    .unwrap()
            })
            .collect();
        assert_eq!(frames[0].cells(), frames[1].cells());
        assert_eq!(
            frames[0].generator_descriptor().id,
            "builtin.cube-wireframe"
        );
        let metadata =
            FrameMetadata::new(GlyphTableId::new(*glyphs.fingerprint()), 60, 90, 0, 16_667);
        let budget = Budget::new(1_000_000, 1_000_000, 1_000_000);
        let snapshot = frames[0]
            .render_ascii_frame(metadata, &budget, &CancellationToken::new())
            .unwrap();
        assert_eq!(snapshot.cells().len(), 800);
    }
    // Without a recorded pointer the export equals an uninterrupted live run.
    let mut live = default_runtime(&glyphs, config, 40, 20);
    run(&mut live, 90);
    let idle = ExportContext::new(
        parameters(true),
        0,
        [0; 32],
        *glyphs.fingerprint(),
        ExportSignalTrack::IdleFallback,
    )
    .unwrap()
    .execute_frame_with(
        dimensions,
        90,
        &SceneResourceBudget::default(),
        CubeWireframeGenerator::new(&glyphs, config),
    )
    .unwrap();
    assert_eq!(idle.cells(), live.frame());
    // Button events are not a declared signal and are rejected.
    let buttons = [RecordedEvent::new(
        1,
        RecordedEventKind::PointerButton {
            button: 1,
            pressed: true,
        },
    )];
    let rejected = ExportContext::new(
        parameters(true),
        0,
        [0; 32],
        *glyphs.fingerprint(),
        ExportSignalTrack::Recorded(&buttons),
    )
    .unwrap()
    .execute_frame_with(
        dimensions,
        90,
        &SceneResourceBudget::default(),
        CubeWireframeGenerator::new(&glyphs, config),
    );
    assert!(rejected.is_err());
}

#[test]
#[ignore = "benchmark; run on an isolated measurement host"]
fn benchmark_presets_600_step_timelines() {
    let glyphs = table();
    for preset in CUBE_WIREFRAME_PRESETS {
        for (columns, rows) in [(80, 24), (240, 67)] {
            let mut r = default_runtime(&glyphs, preset.config, columns, rows);
            let mut samples = Vec::with_capacity(600);
            for _ in 0..600 {
                let start = Instant::now();
                r.advance(STEP, &ApprovedSnapshots::empty()).unwrap();
                samples.push(start.elapsed().as_nanos());
            }
            samples.sort_unstable();
            let pick = |q: usize| samples[(samples.len() * q / 100).min(samples.len() - 1)];
            println!(
                "{} {columns}x{rows}: p50={}ns p95={}ns p99={}ns state_bytes={}",
                preset.name,
                pick(50),
                pick(95),
                pick(99),
                r.resource_estimate().generator_scratch_bytes()
            );
        }
    }
}

fn hosted_cube(
    glyphs: &GlyphTable,
    controls: CubeWireframeControls,
    dimensions: SceneDimensions,
    snapshots: &ApprovedSnapshots<'_>,
) -> Vec<char> {
    let mut scene = SceneRuntime::try_new(
        parameters(true),
        dimensions,
        CubeWireframeGenerator::new(glyphs, CubeWireframeConfig::ambient()).with_controls(controls),
        &SceneResourceBudget::default(),
    )
    .unwrap();
    for _ in 0..20 {
        scene.advance(STEP, snapshots).unwrap();
    }
    scene.frame().to_vec()
}

/// Ink bounding box in physical pixels: (left, top, right, bottom) cell edges.
fn box_px(frame: &[char], columns: u32, cell: (f64, f64)) -> (f64, f64, f64, f64) {
    let (x0, y0, x1, y1) = bounding_box(frame, columns as usize);
    (
        x0 as f64 * cell.0,
        y0 as f64 * cell.1,
        (x1 + 1) as f64 * cell.0,
        (y1 + 1) as f64 * cell.1,
    )
}

#[test]
fn hosted_cube_uses_the_measured_cell_aspect_on_generated_viewports() {
    // MON-004: with a viewport the projection uses the layout's measured cell aspect, not the
    // configured one, so the cube covers the same physical pixels on any grid over an output.
    let glyphs = table();
    let configured = [
        CubeWireframeControls::new(4.0, 0.5, true).unwrap(),
        CubeWireframeControls::new(4.0, 1.5, true).unwrap(),
    ];
    for output in viewports::generated(24, 0x0004_0006, 20_000, 512) {
        let (columns, rows) = (output.columns, output.rows);
        let cell = output.cell_px();
        let empty = ApprovedSnapshots::empty();
        let base = hosted_cube(&glyphs, configured[0], output.dimensions(), &empty);
        assert_eq!(
            hosted_cube(&glyphs, configured[1], output.dimensions(), &empty),
            base,
            "the configured cell aspect is ignored when hosted: {output:?}"
        );
        let wide = hosted_cube(
            &glyphs,
            configured[0],
            output.grid(columns * 2, rows),
            &empty,
        );
        let a = box_px(&base, columns, cell);
        let b = box_px(&wide, columns * 2, (cell.0 / 2.0, cell.1));
        let tolerance = (cell.0 + cell.1) * 1.5;
        for (edge_a, edge_b) in [(a.0, b.0), (a.1, b.1), (a.2, b.2), (a.3, b.3)] {
            assert!(
                (edge_a - edge_b).abs() <= tolerance,
                "{a:?} {b:?} on {output:?}"
            );
        }
        // The contain frame keeps the cube inside the shorter side, centred.
        let (width, height) = (a.2 - a.0, a.3 - a.1);
        assert!(
            width <= output.vmin() * 1.02 && height <= output.vmin() * 1.02,
            "{a:?} on {output:?}"
        );
        let centre = ((a.0 + a.2) / 2.0, (a.1 + a.3) / 2.0);
        let middle = (
            f64::from(output.width) / 2.0,
            f64::from(output.height) / 2.0,
        );
        assert!(
            (centre.0 - middle.0).abs() <= 0.15 * output.vmin(),
            "{a:?} on {output:?}"
        );
        assert!(
            (centre.1 - middle.1).abs() <= 0.15 * output.vmin(),
            "{a:?} on {output:?}"
        );
    }
}
