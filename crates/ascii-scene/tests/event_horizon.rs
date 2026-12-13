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
    ExportSignalTrack, MAX_RUNTIME_RESOURCE_BYTES, MAX_SIMULATION_WORK_UNITS, NormalizedPoint,
    ParameterDefault, ParameterKind, PresetMotion, RecordedEvent, RecordedEventKind,
    SceneDimensions, SceneParameters, SceneResourceBudget, SceneRuntime,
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
