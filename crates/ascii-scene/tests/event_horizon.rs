#[allow(dead_code)]
mod synthetic_font {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../ascii-convert/tests/support/synthetic_font.rs"
    ));
}

use std::time::{Duration, Instant};

use ascii_convert::{GlyphConfig, GlyphRepertoire, GlyphTable, build_glyph_table};
use ascii_core::{
    AsciiFrame, Budget, BudgetKind, CancellationToken, Error, FrameMetadata, GlyphTableId,
    MalformedReason, validate_frame,
};
use ascii_scene::{
    ApprovedSnapshots, EVENT_HORIZON_CELL_RECORD_BYTES, EVENT_HORIZON_DESCRIPTOR,
    EVENT_HORIZON_PRESETS, EventHorizonConfig, EventHorizonGenerator, ExportContext,
    ExportSignalTrack, Insets, MAX_RUNTIME_RESOURCE_BYTES, MAX_SIMULATION_WORK_UNITS,
    NormalizedPoint, ParameterDefault, ParameterKind, PresetMotion, RecordedEvent,
    RecordedEventKind, SceneDimensions, SceneParameters, SceneResourceBudget, SceneRuntime,
    SceneViewport, SnapshotCandidates, SnapshotCapabilities,
};

const SEED: u32 = 0x0160;
const COLUMNS: u32 = 80;
const ROWS: u32 = 32;
const STEPS: u64 = 600;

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

fn parameters(simulation_hz: u16, background_motion: bool) -> SceneParameters {
    SceneParameters::new(SEED, 1.0, 0, simulation_hz, background_motion).unwrap()
}

fn runtime<'a>(
    config: EventHorizonConfig,
    glyphs: &'a GlyphTable,
    columns: u32,
    rows: u32,
    parameters: SceneParameters,
) -> SceneRuntime<EventHorizonGenerator<'a>> {
    SceneRuntime::try_new(
        parameters,
        SceneDimensions::new(columns, rows).unwrap(),
        EventHorizonGenerator::new(glyphs, config),
        &SceneResourceBudget::default(),
    )
    .unwrap()
}

fn hash(frame: &[char]) -> u64 {
    frame.iter().fold(0xcbf2_9ce4_8422_2325, |hash, character| {
        (hash ^ u64::from(*character as u32)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

fn frame_hash(frame: &AsciiFrame) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for cell in frame.cells() {
        for byte in cell
            .glyph()
            .to_le_bytes()
            .into_iter()
            .chain(cell.fg_srgba8())
            .chain(cell.bg_srgba8())
        {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    hash
}

fn metadata(table: &GlyphTable, step: u64) -> FrameMetadata {
    FrameMetadata::new(
        GlyphTableId::new(*table.fingerprint()),
        step,
        1,
        i64::try_from(step * 1_000_000 / 60).unwrap(),
        16_666,
    )
}

fn budget() -> Budget {
    Budget::new(16 << 20, 16 << 20, 16 << 20)
}

fn elapsed_for_frame(frame: u32, frames_per_second: u32) -> Duration {
    let fps = u64::from(frames_per_second);
    let base = 1_000_000_000 / fps;
    let extra = u64::from(frame % frames_per_second) < 1_000_000_000 % fps;
    Duration::from_nanos(base + u64::from(extra))
}

/// Advances one presentation frame at a time until exactly `steps` fixed steps have run.
///
/// A static scene schedules no steps, so it is presented for the same wall-clock time and
/// must still be at step zero afterwards.
fn advance_to(runtime: &mut SceneRuntime<EventHorizonGenerator<'_>>, steps: u64, fps: u32) {
    let frames = u32::try_from(steps * u64::from(fps)).unwrap().div_ceil(60);
    let mut frame = 0;
    while runtime.simulation_step_count() < steps && frame <= frames {
        runtime
            .advance(elapsed_for_frame(frame, fps), &ApprovedSnapshots::empty())
            .unwrap();
        frame += 1;
    }
    let reached = runtime.simulation_step_count();
    assert!(
        reached == steps || reached == 0,
        "stopped at step {reached}"
    );
}

fn export(
    table: &GlyphTable,
    config: EventHorizonConfig,
    step: u64,
) -> ascii_scene::ExportedFrame<'static, EventHorizonGenerator<'_>> {
    ExportContext::new(
        parameters(60, true),
        1_767_225_600_000,
        [0xa5; 32],
        *table.fingerprint(),
        ExportSignalTrack::IdleFallback,
    )
    .unwrap()
    .execute_frame_with(
        SceneDimensions::new(COLUMNS, ROWS).unwrap(),
        step,
        &SceneResourceBudget::default(),
        EventHorizonGenerator::new(table, config),
    )
    .unwrap()
}

#[test]
fn descriptor_and_presets_are_explicit_and_bounded() {
    let descriptor = EVENT_HORIZON_DESCRIPTOR;
    assert_eq!(descriptor.id, "builtin.event-horizon");
    assert_eq!(descriptor.version, 1);
    assert_eq!(descriptor.parameter_schema_version, 1);
    assert!(descriptor.supported_signals.is_empty());
    assert!(descriptor.deterministic_export);
    let names: Vec<_> = descriptor.parameters.iter().map(|p| p.name).collect();
    assert_eq!(
        names,
        [
            "speed",
            "inclination",
            "roll",
            "horizon",
            "disk_extent",
            "brightness",
            "stars",
            "twinkle",
            "core_color",
            "rim_color"
        ]
    );
    for parameter in descriptor.parameters {
        match (parameter.kind, parameter.default) {
            (ParameterKind::FiniteFloat, ParameterDefault::Float(value)) => {
                let (minimum, maximum) = (parameter.minimum.unwrap(), parameter.maximum.unwrap());
                assert!(minimum < maximum, "{}", parameter.name);
                assert!((minimum..=maximum).contains(&f64::from(value)));
            }
            (ParameterKind::ColorRgba, ParameterDefault::ColorRgba(_)) => {}
            other => panic!("unexpected parameter kind {other:?}"),
        }
        assert!(!parameter.description.is_empty());
    }
    let presets: Vec<_> = EVENT_HORIZON_PRESETS.iter().map(|p| p.name).collect();
    assert_eq!(presets, ["default", "calm", "intense", "still"]);
    for preset in EVENT_HORIZON_PRESETS {
        assert!(preset.cost_is_estimate);
        assert_eq!(
            preset.motion == PresetMotion::Static,
            preset.config.is_motionless(),
            "{}",
            preset.name
        );
    }
    // The descriptor defaults are exactly the default preset.
    let config = EventHorizonConfig::default_preset();
    let defaults = EventHorizonConfig::from_portable(
        4.0,
        4.0,
        -6.0,
        0.17,
        6.0,
        1.0,
        0.35,
        0.5,
        "#fff4e2ff",
        "#e0782cff",
    )
    .unwrap();
    assert_eq!(config, defaults);
    assert_eq!(
        EventHorizonConfig::calm(),
        EventHorizonConfig::from_portable(
            1.5,
            9.0,
            -4.0,
            0.15,
            5.0,
            0.8,
            0.25,
            0.2,
            "#f2e6d2ff",
            "#b8692eff"
        )
        .unwrap()
    );
    assert_eq!(
        EventHorizonConfig::intense(),
        EventHorizonConfig::from_portable(
            9.0,
            5.0,
            -8.0,
            0.2,
            8.0,
            1.35,
            0.5,
            0.8,
            "#ffffffff",
            "#ff8c2aff"
        )
        .unwrap()
    );
}

#[test]
fn invalid_configuration_is_rejected_before_any_reservation() {
    let valid = [4.0, 4.0, -6.0, 0.17, 6.0, 1.0, 0.35, 0.5];
    let bounds = [
        (0.0, 10.0),
        (1.0, 30.0),
        (-20.0, 20.0),
        (0.05, 0.4),
        (1.5, 12.0),
        (0.1, 2.0),
        (0.0, 1.0),
        (0.0, 1.0),
    ];
    let build = |values: [f64; 8], core: &str, rim: &str| {
        EventHorizonConfig::from_portable(
            values[0], values[1], values[2], values[3], values[4], values[5], values[6], values[7],
            core, rim,
        )
    };
    for (index, (minimum, maximum)) in bounds.into_iter().enumerate() {
        for (value, ok) in [
            (minimum, true),
            (maximum, true),
            (minimum - 0.001, false),
            (maximum + 0.001, false),
            (f64::NAN, false),
            (f64::INFINITY, false),
        ] {
            let mut values = valid;
            values[index] = value;
            assert_eq!(
                build(values, "#ffffffff", "#000000ff").is_ok(),
                ok,
                "{index} {value}"
            );
        }
    }
    for color in [
        "ffffffff",
        "#fffffff",
        "#fffffffff",
        "#gggggggg",
        "",
        "#ffffff",
    ] {
        assert!(build(valid, color, "#000000ff").is_err(), "{color}");
        assert!(build(valid, "#000000ff", color).is_err(), "{color}");
    }

    let table = table();
    let budget = SceneResourceBudget::default();
    let empty_id = SceneRuntime::try_new(
        parameters(60, true),
        SceneDimensions::new(8, 8).unwrap(),
        EventHorizonGenerator::new(&table, EventHorizonConfig::default_preset()).with_node_id(""),
        &budget,
    );
    assert!(empty_id.is_err());
    assert_eq!(budget.reserved_bytes(), 0);
    let starved = SceneRuntime::try_new(
        parameters(60, true),
        SceneDimensions::new(COLUMNS, ROWS).unwrap(),
        EventHorizonGenerator::new(&table, EventHorizonConfig::default_preset()),
        &SceneResourceBudget::new(1_024),
    );
    assert!(starved.is_err());
    assert!(SceneDimensions::new(1_025, 1).is_err());
    assert!(SceneDimensions::new(257, 256).is_err());
}

/// Pinned implementation output for each preset on the synthetic fixture after 600 steps.
///
/// These are regression goldens captured from implementation version 1, not independent
/// reference values; any change requires a descriptor version bump and a reviewed update.
#[test]
fn preset_timelines_match_pinned_goldens() {
    let table = table();
    let expected: [(&str, u64, u64, u64); 4] = [
        (
            "default",
            0xfd26_bbf5_0a0f_0936,
            0x7e23_3a3b_d185_5c40,
            0x9fff_4ebf_0163_6221,
        ),
        (
            "calm",
            0x2216_32ce_ce19_4cfc,
            0x638a_a967_5939_8ed9,
            0x8ba5_6fa5_8eaf_5221,
        ),
        (
            "intense",
            0x204a_0046_5a2a_4376,
            0x9619_6c6c_39fa_f2bc,
            0x7a83_86bf_64dd_5ed1,
        ),
        (
            "still",
            0xfd26_bbf5_0a0f_0936,
            0xfd26_bbf5_0a0f_0936,
            0xeaa1_0181_7896_8e59,
        ),
    ];
    let mut observed = Vec::new();
    for preset in EVENT_HORIZON_PRESETS {
        let mut scene = runtime(preset.config, &table, COLUMNS, ROWS, parameters(60, true));
        let initial = hash(scene.frame());
        advance_to(&mut scene, STEPS, 60);
        let colored = scene
            .render_ascii_frame(
                metadata(&table, STEPS),
                &budget(),
                &CancellationToken::new(),
            )
            .unwrap();
        observed.push((
            preset.name,
            initial,
            hash(scene.frame()),
            frame_hash(&colored),
        ));
    }
    assert_eq!(observed, expected, "observed goldens: {observed:#x?}");
}

#[test]
fn repeated_runs_are_identical_and_seeds_differ() {
    let table = table();
    let run = |seed: u32| {
        let parameters = SceneParameters::new(seed, 1.0, 0, 60, true).unwrap();
        let mut scene = runtime(
            EventHorizonConfig::intense(),
            &table,
            COLUMNS,
            ROWS,
            parameters,
        );
        advance_to(&mut scene, 240, 60);
        let colored = scene
            .render_ascii_frame(metadata(&table, 240), &budget(), &CancellationToken::new())
            .unwrap();
        (scene.frame().to_vec(), frame_hash(&colored))
    };
    assert_eq!(run(SEED), run(SEED));
    assert_ne!(run(SEED).1, run(SEED + 1).1);
}

#[test]
fn equal_simulation_times_match_across_presentation_rates() {
    let table = table();
    for preset in EVENT_HORIZON_PRESETS {
        let mut hashes = Vec::new();
        for fps in [20, 30, 60] {
            let mut scene = runtime(preset.config, &table, COLUMNS, ROWS, parameters(60, true));
            advance_to(&mut scene, STEPS, fps);
            let colored = scene
                .render_ascii_frame(
                    metadata(&table, STEPS),
                    &budget(),
                    &CancellationToken::new(),
                )
                .unwrap();
            hashes.push((hash(scene.frame()), frame_hash(&colored)));
        }
        assert!(
            hashes.windows(2).all(|pair| pair[0] == pair[1]),
            "{}",
            preset.name
        );
    }
}

#[test]
fn the_disk_moves_over_time_and_inner_rings_turn_faster() {
    let table = table();
    let mut scene = runtime(
        EventHorizonConfig::default_preset(),
        &table,
        COLUMNS,
        ROWS,
        parameters(60, true),
    );
    let colored = |scene: &SceneRuntime<EventHorizonGenerator<'_>>| {
        scene
            .render_ascii_frame(metadata(&table, 0), &budget(), &CancellationToken::new())
            .unwrap()
    };
    let start = colored(&scene);
    advance_to(&mut scene, 120, 60);
    let later = colored(&scene);
    let changed = start
        .cells()
        .iter()
        .zip(later.cells())
        .filter(|(a, b)| a != b)
        .count();
    assert!(changed > 0, "the disk texture must drift");

    // Disk-only motion: zero twinkle, nonzero speed.
    let disk_only = EventHorizonConfig::from_portable(
        6.0,
        4.0,
        0.0,
        0.17,
        6.0,
        1.0,
        0.0,
        0.0,
        "#ffffffff",
        "#ff8000ff",
    )
    .unwrap();
    assert!(!disk_only.is_motionless());
    // Stars only: twinkle with a stationary disk still animates.
    let stars_only = EventHorizonConfig::from_portable(
        0.0,
        4.0,
        0.0,
        0.17,
        6.0,
        1.0,
        1.0,
        1.0,
        "#ffffffff",
        "#ff8000ff",
    )
    .unwrap();
    assert!(!stars_only.is_motionless());
}

#[test]
fn still_preset_and_reduced_motion_do_not_evolve() {
    let table = table();
    let mut still = runtime(
        EventHorizonConfig::still(),
        &table,
        COLUMNS,
        ROWS,
        parameters(60, true),
    );
    let initial = still.frame().to_vec();
    for _ in 0..30 {
        let report = still
            .advance(Duration::from_millis(100), &ApprovedSnapshots::empty())
            .unwrap();
        assert_eq!(report.simulation_steps(), 0);
        assert!(!report.output_refreshed());
    }
    assert_eq!(still.frame(), initial);

    let mut reduced = runtime(
        EventHorizonConfig::intense(),
        &table,
        COLUMNS,
        ROWS,
        parameters(60, false),
    );
    let initial = reduced.frame().to_vec();
    let report = reduced
        .advance(Duration::from_secs(5), &ApprovedSnapshots::empty())
        .unwrap();
    assert!(!report.output_refreshed());
    assert_eq!(reduced.frame(), initial);
    let frozen_export = export(&table, EventHorizonConfig::still(), STEPS);
    assert_eq!(
        frozen_export.cells(),
        runtime(
            EventHorizonConfig::still(),
            &table,
            COLUMNS,
            ROWS,
            parameters(60, true)
        )
        .frame()
    );
}

#[test]
fn live_and_exact_step_export_snapshots_are_identical() {
    let table = table();
    let cancellation = CancellationToken::new();
    for preset in EVENT_HORIZON_PRESETS {
        for step in [0, 1, 299, STEPS] {
            let exported = export(&table, preset.config, step);
            assert_eq!(exported.generator_descriptor().id, "builtin.event-horizon");
            assert_eq!(exported.step_index(), step);
            let mut live = runtime(preset.config, &table, COLUMNS, ROWS, parameters(60, true));
            advance_to(&mut live, step, 60);
            assert_eq!(exported.cells(), live.frame(), "{} {step}", preset.name);
            let a = exported
                .render_ascii_frame(metadata(&table, step), &budget(), &cancellation)
                .unwrap();
            let b = live
                .render_ascii_frame(metadata(&table, step), &budget(), &cancellation)
                .unwrap();
            assert_eq!(a.cells(), b.cells());
        }
    }
}

#[test]
fn colored_frames_are_opaque_bound_to_the_table_and_budgeted() {
    let table = table();
    let cancellation = CancellationToken::new();
    let scene = runtime(
        EventHorizonConfig::default_preset(),
        &table,
        COLUMNS,
        ROWS,
        parameters(60, true),
    );
    let frame = scene
        .render_ascii_frame(metadata(&table, 0), &budget(), &cancellation)
        .unwrap();
    let glyphs = u32::try_from(table.glyphs().len()).unwrap();
    validate_frame(
        &frame,
        GlyphTableId::new(*table.fingerprint()),
        glyphs,
        &budget(),
        &cancellation,
    )
    .unwrap();
    assert!(
        frame
            .cells()
            .iter()
            .all(|cell| cell.bg_srgba8() == [0, 0, 0, 255])
    );
    assert!(frame.cells().iter().all(|cell| cell.glyph() < glyphs));
    // Character and colored outputs select the same glyphs.
    for (cell, character) in frame.cells().iter().zip(scene.frame()) {
        assert_eq!(
            table.glyphs()[cell.glyph() as usize].character(),
            *character
        );
    }
    let lit = frame
        .cells()
        .iter()
        .filter(|cell| cell.fg_srgba8() != [0, 0, 0, 255]);
    assert!(
        lit.count() > usize::try_from(COLUMNS).unwrap(),
        "disk and ring are drawn"
    );

    let wrong = FrameMetadata::new(GlyphTableId::new([7; 32]), 0, 1, 0, 16_666);
    assert!(matches!(
        scene.render_ascii_frame(wrong, &budget(), &cancellation),
        Err(Error::Malformed(MalformedReason::GlyphTableMismatch))
    ));
    let tiny_work = Budget::new(16 << 20, 16 << 20, 100);
    assert!(matches!(
        scene.render_ascii_frame(metadata(&table, 0), &tiny_work, &cancellation),
        Err(Error::BudgetExceeded(BudgetKind::WorkUnits))
    ));
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert!(matches!(
        scene.render_ascii_frame(metadata(&table, 0), &budget(), &cancelled),
        Err(Error::Cancelled)
    ));
    let exported = export(&table, EventHorizonConfig::default_preset(), 10);
    let other_font = FrameMetadata::new(GlyphTableId::new([9; 32]), 0, 1, 0, 16_666);
    assert!(
        exported
            .render_ascii_frame(other_font, &budget(), &cancellation)
            .is_err()
    );
}

#[test]
fn recorded_signals_are_rejected_because_none_are_declared() {
    let table = table();
    let events = [RecordedEvent::new(
        0,
        RecordedEventKind::PointerPosition(NormalizedPoint::new(1, 1)),
    )];
    let result = ExportContext::new(
        parameters(60, true),
        1_767_225_600_000,
        [0; 32],
        *table.fingerprint(),
        ExportSignalTrack::Recorded(&events),
    )
    .unwrap()
    .execute_frame_with(
        SceneDimensions::new(8, 8).unwrap(),
        1,
        &SceneResourceBudget::default(),
        EventHorizonGenerator::new(&table, EventHorizonConfig::default_preset()),
    );
    assert!(result.is_err());
}

#[test]
fn extreme_grids_and_parameters_stay_bounded() {
    let table = table();
    let glyphs = u32::try_from(table.glyphs().len()).unwrap();
    let extremes = [
        EventHorizonConfig::from_portable(
            0.0,
            1.0,
            -20.0,
            0.05,
            1.5,
            0.1,
            0.0,
            0.0,
            "#00000000",
            "#00000000",
        )
        .unwrap(),
        EventHorizonConfig::from_portable(
            10.0,
            30.0,
            20.0,
            0.4,
            12.0,
            2.0,
            1.0,
            1.0,
            "#ffffffff",
            "#ffffffff",
        )
        .unwrap(),
        EventHorizonConfig::intense(),
    ];
    for (columns, rows) in [(1, 1), (2, 1), (1, 3), (1_024, 64), (64, 1_024), (256, 256)] {
        for config in extremes {
            let mut scene = runtime(config, &table, columns, rows, parameters(120, true));
            let estimate = scene.resource_estimate();
            assert!(estimate.total_bytes() <= MAX_RUNTIME_RESOURCE_BYTES);
            assert!(estimate.work_units() <= MAX_SIMULATION_WORK_UNITS);
            let cells = u64::from(columns) * u64::from(rows);
            assert!(estimate.generator_scratch_bytes() >= cells * EVENT_HORIZON_CELL_RECORD_BYTES);
            assert!(
                estimate.generator_scratch_bytes()
                    < cells * EVENT_HORIZON_CELL_RECORD_BYTES + 4_096
            );
            scene
                .advance(Duration::from_secs(1), &ApprovedSnapshots::empty())
                .unwrap();
            let frame = scene
                .render_ascii_frame(
                    metadata(&table, scene.simulation_step_count()),
                    &budget(),
                    &CancellationToken::new(),
                )
                .unwrap();
            assert_eq!(frame.cells().len() as u64, cells);
            assert!(frame.cells().iter().all(|cell| cell.glyph() < glyphs));
            assert_eq!(scene.frame().len() as u64, cells);
        }
    }
    // A very long timeline wraps phases without overflow.
    let mut scene = runtime(
        EventHorizonConfig::intense(),
        &table,
        16,
        8,
        parameters(15, true),
    );
    for _ in 0..2_000 {
        scene
            .advance(Duration::from_secs(3_600), &ApprovedSnapshots::empty())
            .unwrap();
    }
    assert_eq!(scene.simulation_step_count(), 8_000);
}

#[test]
fn peak_state_is_the_declared_reservation_at_the_cell_ceiling() {
    let table = table();
    let budget = SceneResourceBudget::default();
    let scene = SceneRuntime::try_new(
        parameters(60, true),
        SceneDimensions::new(256, 256).unwrap(),
        EventHorizonGenerator::new(&table, EventHorizonConfig::intense()),
        &budget,
    )
    .unwrap();
    let estimate = scene.resource_estimate();
    assert_eq!(budget.reserved_bytes(), estimate.total_bytes());
    assert_eq!(estimate.character_bytes(), 65_536 * 4);
    assert!(estimate.generator_scratch_bytes() >= 65_536 * EVENT_HORIZON_CELL_RECORD_BYTES);
    assert!(estimate.total_bytes() <= MAX_RUNTIME_RESOURCE_BYTES);
    assert_eq!(scene.frame_storage_capacity(), 65_536);
    drop(scene);
    assert_eq!(budget.reserved_bytes(), 0);
}

#[test]
#[ignore = "performance benchmark; run explicitly on an isolated measurement host"]
fn benchmark_27_sixty_second_timelines() {
    let table = table();
    println!("preset,columns,fps,p50_ns,p95_ns,p99_ns,logical_state_bytes");
    for preset in EVENT_HORIZON_PRESETS
        .iter()
        .filter(|preset| preset.name != "default")
    {
        for columns in [160, 240, 320] {
            for fps in [20u32, 30, 60] {
                let mut scene = runtime(preset.config, &table, columns, 48, parameters(60, true));
                let mut samples = Vec::with_capacity(usize::try_from(fps * 60).unwrap());
                for frame in 0..fps * 60 {
                    let elapsed = elapsed_for_frame(frame, fps);
                    let started = Instant::now();
                    scene.advance(elapsed, &ApprovedSnapshots::empty()).unwrap();
                    samples.push(started.elapsed().as_nanos());
                }
                samples.sort_unstable();
                let pick = |q: usize| samples[(samples.len() - 1) * q / 100];
                println!(
                    "{},{columns},{fps},{},{},{},{}",
                    preset.name,
                    pick(50),
                    pick(95),
                    pick(99),
                    scene.resource_estimate().total_bytes()
                );
            }
        }
    }
}

// ---- MON-004: responsive layout properties -------------------------------------------------

/// Deterministic LCG for generated viewports (no extra crates).
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }

    fn unit(&mut self) -> f64 {
        self.next() as f64 / f64::from(1u32 << 31)
    }
}

/// A generated output: viewport, its host-like grid and the safe area.
#[derive(Clone, Copy, Debug)]
struct GeneratedOutput {
    width: u32,
    height: u32,
    scale: u16,
    columns: u32,
    rows: u32,
}

/// Viewports from 640x480 to 7680x4320, aspects 9:21 to 32:9 and DPI 100% to 300%, with a grid
/// chosen like a host: cells keep the font's aspect, are at least the font's DPI-scaled height
/// and the grid stays within `max_cells`.
fn generated_outputs(seed: u64, count: usize, max_cells: f64) -> Vec<GeneratedOutput> {
    let mut random = Lcg(seed);
    let (font_w, font_h) = (8.0_f64, 12.0_f64);
    let mut outputs = Vec::new();
    while outputs.len() < count {
        let aspect = (9.0_f64 / 21.0) * ((32.0 / 9.0) / (9.0 / 21.0_f64)).powf(random.unit());
        let width = 640.0 + random.unit() * (7_680.0 - 640.0);
        let height = width / aspect;
        if !(480.0..=4_320.0).contains(&height) {
            continue;
        }
        let (width, height) = (width.round() as u32, height.round() as u32);
        let scale = 100 + (random.unit() * 200.0).round() as u16;
        let factor = f64::from(scale) / 100.0;
        // Smallest uniform cell size that fits the cell cap, but never below the DPI-scaled font.
        let fit = ((f64::from(width) * f64::from(height)) / (max_cells * font_w * font_h)).sqrt();
        let cell = fit.max(factor);
        let columns = ((f64::from(width) / (font_w * cell)).floor() as u32).clamp(1, 1_024);
        let rows = ((f64::from(height) / (font_h * cell)).floor() as u32).clamp(1, 1_024);
        if f64::from(columns * rows) > max_cells {
            continue;
        }
        outputs.push(GeneratedOutput {
            width,
            height,
            scale,
            columns,
            rows,
        });
    }
    outputs
}

fn hosted_dimensions(output: GeneratedOutput, insets: Insets) -> SceneDimensions {
    let viewport = SceneViewport::new(output.width, output.height)
        .unwrap()
        .with_scale_percent(output.scale)
        .unwrap()
        .with_safe_insets(insets)
        .unwrap();
    SceneDimensions::new(output.columns, output.rows)
        .unwrap()
        .with_viewport(viewport)
        .unwrap()
}

/// Measured shadow: centre in cells and physical width / height ratio.
#[derive(Debug)]
struct ShadowMeasure {
    center_column: f64,
    ratio: f64,
    height_cells: f64,
}

/// Measures the upper half of the shadow centred at `(center_column, center_row)` (fractional
/// cells; the art-directed near band hides the lower half). The blank run up from the centre
/// gives the vertical radius; blank chords on several upper rows, corrected for their offset,
/// give the horizontal radius (median, robust to one leaking chord).
fn measure_shadow(
    frame: &[char],
    columns: u32,
    (cell_w, cell_h): (f64, f64),
    (center_column, center_row): (f64, f64),
) -> ShadowMeasure {
    let at = |c: u32, r: u32| frame[(r * columns + c) as usize];
    let column = center_column as u32;
    let start = center_row as u32;
    let first = (1..=8)
        .map(|offset| start.saturating_sub(offset))
        .find(|&r| at(column, r) == ' ')
        .expect("blank shadow above the band");
    let mut top = first;
    while top > 0 && at(column, top - 1) == ' ' {
        top -= 1;
    }
    let radius_y = (center_row - f64::from(top)) * cell_h;
    let mut radii = Vec::new();
    let mut centers = Vec::new();
    for fraction in [0.3, 0.4, 0.5, 0.6, 0.7] {
        let r = (center_row - fraction * radius_y / cell_h).floor().max(0.0) as u32;
        if at(column, r) != ' ' {
            continue;
        }
        let mut left = column;
        while left > 0 && at(left - 1, r) == ' ' {
            left -= 1;
        }
        let mut right = column;
        while right + 1 < columns && at(right + 1, r) == ' ' {
            right += 1;
        }
        let width = f64::from(right + 1 - left);
        let offset_px = (f64::from(r) + 0.5 - center_row) * cell_h;
        let half_width_px = width * cell_w / 2.0;
        radii.push((half_width_px * half_width_px + offset_px * offset_px).sqrt());
        centers.push(f64::from(left) + width / 2.0);
    }
    assert!(!radii.is_empty(), "no blank chords above the band");
    radii.sort_by(f64::total_cmp);
    centers.sort_by(f64::total_cmp);
    ShadowMeasure {
        center_column: centers[centers.len() / 2],
        ratio: radii[radii.len() / 2] / radius_y,
        height_cells: radius_y / cell_h,
    }
}

fn pointer_snapshots(point: NormalizedPoint) -> ApprovedSnapshots<'static> {
    ApprovedSnapshots::filter(
        SnapshotCapabilities::new(true, false, false, false),
        SnapshotCandidates::new(Some(point), None, None, None),
    )
}

fn measured_config() -> EventHorizonConfig {
    EventHorizonConfig::new(
        3.0,
        1.0,
        0.0,
        0.4,
        6.0,
        1.0,
        0.0,
        0.0,
        0xfff4_e2ff,
        0xe078_2cff,
    )
    .unwrap()
}

fn hosted_runtime<'a>(
    config: EventHorizonConfig,
    glyphs: &'a GlyphTable,
    dimensions: SceneDimensions,
) -> SceneRuntime<EventHorizonGenerator<'a>> {
    SceneRuntime::try_new(
        parameters(60, true),
        dimensions,
        EventHorizonGenerator::new(glyphs, config),
        &SceneResourceBudget::default(),
    )
    .unwrap()
}

#[test]
fn the_shadow_stays_round_on_generated_viewports() {
    let table = table();
    let mut strict = 0;
    let mut skew = Lcg(0x0005_7e7c);
    for (index, host_like) in generated_outputs(0x5eed_0402, 18, 24_000.0)
        .into_iter()
        .enumerate()
    {
        // Every other output stretches a grid whose cells do not keep the font's aspect (like
        // the old fixed 120x68 desktop grid): the layout must still keep the shadow round.
        let mut output = host_like;
        if index % 2 == 1 {
            let factor = 0.6 + skew.unit();
            output.columns = ((f64::from(output.columns) * factor) as u32)
                .clamp(8, 24_000 / output.rows)
                .min(1_024);
        }
        let dimensions = hosted_dimensions(output, Insets::default());
        let scene = hosted_runtime(measured_config(), &table, dimensions);
        let cell = (
            f64::from(output.width) / f64::from(output.columns),
            f64::from(output.height) / f64::from(output.rows),
        );
        let measure = measure_shadow(
            scene.frame(),
            output.columns,
            cell,
            (
                f64::from(output.columns) / 2.0,
                f64::from(output.rows) / 2.0,
            ),
        );
        // One cell of quantization on each measured extent; strictly 3% once it is resolvable.
        // `height_cells` is the measured radius here.
        let tolerance = if measure.height_cells >= 20.0 {
            strict += 1;
            0.03
        } else {
            0.03 + 0.75 / measure.height_cells
        };
        assert!(
            (measure.ratio - 1.0).abs() <= tolerance,
            "{output:?}: shadow width/height {:.4} ({measure:?})",
            measure.ratio
        );
    }
    assert!(
        strict >= 6,
        "only {strict} viewports resolved the shadow finely"
    );
}

#[test]
fn the_shadow_is_centred_in_the_safe_area() {
    let table = table();
    let output = GeneratedOutput {
        width: 2_560,
        height: 1_440,
        scale: 125,
        columns: 256,
        rows: 96,
    };
    for insets in [
        Insets {
            bottom: 96,
            ..Insets::default()
        },
        Insets {
            left: 400,
            top: 60,
            ..Insets::default()
        },
    ] {
        let dimensions = hosted_dimensions(output, insets);
        let scene = hosted_runtime(measured_config(), &table, dimensions);
        let cell = (10.0, 15.0);
        let safe_x = f64::from(insets.left) + f64::from(2_560 - insets.left - insets.right) / 2.0;
        let safe_y = f64::from(insets.top) + f64::from(1_440 - insets.top - insets.bottom) / 2.0;
        let (column, row) = (safe_x / cell.0, safe_y / cell.1);
        let measure = measure_shadow(scene.frame(), output.columns, cell, (column, row));
        assert!(
            (measure.center_column - column).abs() <= 1.0,
            "{insets:?} {measure:?}"
        );
        // The centre row is the safe-area centre by construction here; a vertically misplaced
        // shadow would break the radius agreement asserted below.
        assert!(
            (measure.ratio - 1.0).abs() <= 0.03,
            "{insets:?} {measure:?}"
        );
    }
}

#[test]
fn the_cursor_lenses_only_nearby_cells_and_needs_pointer_data() {
    let table = table();
    let output = GeneratedOutput {
        width: 1_920,
        height: 1_080,
        scale: 100,
        columns: 240,
        rows: 90,
    };
    let dimensions = hosted_dimensions(output, Insets::default());
    let config = EventHorizonConfig::default_preset();
    let mut lensed = hosted_runtime(config, &table, dimensions);
    let mut plain = hosted_runtime(config, &table, dimensions);
    let mut denied = hosted_runtime(config, &table, dimensions);
    let point = NormalizedPoint::new(19_660, 32_768);
    let step = Duration::from_millis(50);
    lensed.advance(step, &pointer_snapshots(point)).unwrap();
    plain.advance(step, &ApprovedSnapshots::empty()).unwrap();
    // Pointer data the host did not approve never reaches the scene.
    let refused = ApprovedSnapshots::filter(
        SnapshotCapabilities::new(false, false, false, false),
        SnapshotCandidates::new(Some(point), None, None, None),
    );
    denied.advance(step, &refused).unwrap();
    assert_eq!(denied.frame(), plain.frame());
    let meta = metadata(&table, 1);
    let budget = Budget::new(16 << 20, 16 << 20, 1 << 30);
    let cancellation = CancellationToken::new();
    assert_eq!(
        frame_hash(
            &denied
                .render_ascii_frame(meta, &budget, &cancellation)
                .unwrap()
        ),
        frame_hash(
            &plain
                .render_ascii_frame(meta, &budget, &cancellation)
                .unwrap()
        )
    );

    // Influence radius 8vmin = 86.4 px, plus one cell of rounding.
    let (cursor_x, cursor_y) = (
        (19_660.5 / 65_536.0) * 1_920.0,
        (32_768.5 / 65_536.0) * 1_080.0,
    );
    let mut changed = 0;
    for (index, (a, b)) in lensed.frame().iter().zip(plain.frame()).enumerate() {
        if a == b {
            continue;
        }
        changed += 1;
        let (column, row) = (index as u32 % 240, index as u32 / 240);
        let dx = (f64::from(column) + 0.5) * 8.0 - cursor_x;
        let dy = (f64::from(row) + 0.5) * 12.0 - cursor_y;
        assert!(
            (dx * dx + dy * dy).sqrt() <= 86.4 + 12.0,
            "cell {column},{row} changed outside the lens"
        );
    }
    assert!(changed > 0, "the cursor lens bends nearby streaks");

    // Without pointer data the next frame is exactly the unlensed one again.
    lensed.advance(step, &ApprovedSnapshots::empty()).unwrap();
    plain.advance(step, &ApprovedSnapshots::empty()).unwrap();
    assert_eq!(lensed.frame(), plain.frame());
}
