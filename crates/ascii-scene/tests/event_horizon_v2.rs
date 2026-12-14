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
    ApprovedSnapshots, EVENT_HORIZON_V2_CELL_RECORD_BYTES, EVENT_HORIZON_V2_DESCRIPTOR,
    EVENT_HORIZON_V2_LUT_BYTES, EVENT_HORIZON_V2_MAX_PREPARE_SAMPLES, EVENT_HORIZON_V2_PRESETS,
    EventHorizonQuality, EventHorizonSpin, EventHorizonV2Config, EventHorizonV2Generator,
    EventHorizonV2Params, ExportContext, ExportSignalTrack, MAX_RUNTIME_RESOURCE_BYTES,
    MAX_SIMULATION_WORK_UNITS, NormalizedPoint, ParameterDefault, ParameterKind, PresetMotion,
    RecordedEvent, RecordedEventKind, SceneDimensions, SceneParameters, SceneResourceBudget,
    SceneRuntime,
};

const SEED: u32 = 0x0161;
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
    config: EventHorizonV2Config,
    glyphs: &'a GlyphTable,
    columns: u32,
    rows: u32,
    parameters: SceneParameters,
) -> SceneRuntime<EventHorizonV2Generator<'a>> {
    SceneRuntime::try_new(
        parameters,
        SceneDimensions::new(columns, rows).unwrap(),
        EventHorizonV2Generator::new(glyphs, config),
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
fn advance_to(runtime: &mut SceneRuntime<EventHorizonV2Generator<'_>>, steps: u64, fps: u32) {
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
    config: EventHorizonV2Config,
    step: u64,
) -> ascii_scene::ExportedFrame<'static, EventHorizonV2Generator<'_>> {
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
        EventHorizonV2Generator::new(table, config),
    )
    .unwrap()
}

#[allow(clippy::too_many_arguments)]
fn portable(
    speed: f64,
    inclination: f64,
    roll: f64,
    spin: &str,
    horizon: f64,
    disk_inner: f64,
    disk_outer: f64,
    temperature: f64,
    beaming: f64,
    exposure: f64,
    stars: f64,
    twinkle: f64,
    quality: &str,
) -> EventHorizonV2Config {
    EventHorizonV2Config::from_portable(
        speed,
        inclination,
        roll,
        spin,
        horizon,
        disk_inner,
        disk_outer,
        temperature,
        beaming,
        exposure,
        stars,
        twinkle,
        quality,
    )
    .unwrap()
}

#[test]
fn descriptor_and_presets_are_explicit_and_bounded() {
    let descriptor = EVENT_HORIZON_V2_DESCRIPTOR;
    assert_eq!(descriptor.id, "builtin.event-horizon");
    assert_eq!(descriptor.version, 3);
    assert!(descriptor.supported_signals.is_empty());
    assert!(descriptor.deterministic_export);
    let names: Vec<_> = descriptor.parameters.iter().map(|p| p.name).collect();
    assert_eq!(
        names,
        [
            "speed",
            "inclination",
            "roll",
            "spin",
            "horizon",
            "disk_inner",
            "disk_outer",
            "temperature",
            "beaming",
            "exposure",
            "stars",
            "twinkle",
            "quality"
        ]
    );
    for parameter in descriptor.parameters {
        let (minimum, maximum) = (parameter.minimum.unwrap(), parameter.maximum.unwrap());
        assert!(minimum < maximum, "{}", parameter.name);
        match (parameter.kind, parameter.default) {
            (ParameterKind::FiniteFloat, ParameterDefault::Float(value)) => {
                assert!((minimum..=maximum).contains(&f64::from(value)));
            }
            (ParameterKind::U16, ParameterDefault::U16(value)) => {
                assert!((minimum..=maximum).contains(&f64::from(value)));
            }
            other => panic!("unexpected parameter kind {other:?}"),
        }
        assert!(!parameter.description.is_empty());
    }
    let presets: Vec<_> = EVENT_HORIZON_V2_PRESETS.iter().map(|p| p.name).collect();
    assert_eq!(
        presets,
        [
            "default",
            "calm",
            "intense",
            "still",
            "low-power",
            "reduced-motion"
        ]
    );
    for preset in EVENT_HORIZON_V2_PRESETS {
        assert!(preset.cost_is_estimate);
        assert_eq!(
            preset.motion == PresetMotion::Static,
            preset.config.is_motionless(),
            "{}",
            preset.name
        );
    }
    // The descriptor defaults and every preset are exactly their portable spellings.
    let expected = [
        portable(
            3.0,
            6.0,
            -4.0,
            "counterclockwise",
            0.2,
            6.0,
            20.0,
            5_200.0,
            0.8,
            1.0,
            0.35,
            0.5,
            "high",
        ),
        portable(
            1.2,
            10.0,
            -3.0,
            "counterclockwise",
            0.18,
            6.0,
            18.0,
            6_000.0,
            0.45,
            0.8,
            0.25,
            0.2,
            "high",
        ),
        portable(
            7.0,
            4.0,
            -6.0,
            "counterclockwise",
            0.19,
            6.0,
            28.0,
            10_000.0,
            1.0,
            1.4,
            0.5,
            0.8,
            "high",
        ),
        portable(
            0.0,
            6.0,
            -4.0,
            "counterclockwise",
            0.2,
            6.0,
            20.0,
            5_200.0,
            0.8,
            1.0,
            0.35,
            0.0,
            "high",
        ),
        portable(
            2.0,
            6.0,
            -4.0,
            "counterclockwise",
            0.2,
            6.0,
            20.0,
            5_200.0,
            0.8,
            1.0,
            0.25,
            0.0,
            "low",
        ),
        portable(
            0.0,
            6.0,
            -4.0,
            "counterclockwise",
            0.2,
            6.0,
            20.0,
            5_200.0,
            0.8,
            0.9,
            0.35,
            0.0,
            "standard",
        ),
    ];
    for (preset, expected) in EVENT_HORIZON_V2_PRESETS.iter().zip(expected) {
        assert_eq!(preset.config, expected, "{}", preset.name);
    }
    let defaults: Vec<f64> = descriptor
        .parameters
        .iter()
        .map(|parameter| match parameter.default {
            ParameterDefault::Float(value) => f64::from(value),
            ParameterDefault::U16(value) => f64::from(value),
            _ => unreachable!(),
        })
        .collect();
    assert_eq!(
        EventHorizonV2Config::default_preset(),
        EventHorizonV2Config::new(EventHorizonV2Params {
            speed: defaults[0],
            inclination: defaults[1],
            roll: defaults[2],
            spin: EventHorizonSpin::Counterclockwise,
            horizon: defaults[4],
            disk_inner: defaults[5],
            disk_outer: defaults[6],
            temperature: defaults[7],
            beaming: defaults[8],
            exposure: defaults[9],
            stars: defaults[10],
            twinkle: defaults[11],
            quality: EventHorizonQuality::High,
        })
        .unwrap()
    );
    assert_eq!(defaults[3], 0.0);
    assert_eq!(defaults[12], 2.0);
}

#[test]
fn invalid_configuration_is_rejected_before_any_reservation() {
    let valid = [3.0, 6.0, -4.0, 0.2, 6.0, 20.0, 5_200.0, 0.8, 1.0, 0.35, 0.5];
    let bounds = [
        (0.0, 10.0),
        (1.0, 30.0),
        (-20.0, 20.0),
        (0.05, 0.4),
        (6.0, 20.0),
        (10.0, 60.0),
        (1_500.0, 30_000.0),
        (0.0, 1.0),
        (0.1, 4.0),
        (0.0, 1.0),
        (0.0, 1.0),
    ];
    let build = |v: [f64; 11], spin: &str, quality: &str| {
        EventHorizonV2Config::from_portable(
            v[0], v[1], v[2], spin, v[3], v[4], v[5], v[6], v[7], v[8], v[9], v[10], quality,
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
            (f64::NEG_INFINITY, false),
        ] {
            let mut values = valid;
            values[index] = value;
            // Keep the disk-width rule satisfied while probing a single edge.
            if index == 4 {
                values[5] = 60.0;
            }
            if index == 5 {
                values[4] = 6.0;
            }
            assert_eq!(
                build(values, "clockwise", "low").is_ok(),
                ok,
                "{index} {value}"
            );
        }
    }
    // The outer edge must lie at least 4 M beyond the inner edge.
    let mut narrow = valid;
    narrow[4] = 12.0;
    narrow[5] = 15.999;
    assert!(build(narrow, "counterclockwise", "high").is_err());
    narrow[5] = 16.0;
    assert!(build(narrow, "counterclockwise", "high").is_ok());
    for spin in ["", "ccw", "Clockwise", "counter-clockwise"] {
        assert!(build(valid, spin, "high").is_err(), "{spin}");
    }
    for quality in ["", "ultra", "High", "medium"] {
        assert!(build(valid, "clockwise", quality).is_err(), "{quality}");
    }

    let table = table();
    let budget = SceneResourceBudget::default();
    let empty_id = SceneRuntime::try_new(
        parameters(60, true),
        SceneDimensions::new(8, 8).unwrap(),
        EventHorizonV2Generator::new(&table, EventHorizonV2Config::default_preset())
            .with_node_id(""),
        &budget,
    );
    assert!(empty_id.is_err());
    assert_eq!(budget.reserved_bytes(), 0);
    // The shared deflection table is charged to every runtime, so a small budget is refused.
    let starved = SceneRuntime::try_new(
        parameters(60, true),
        SceneDimensions::new(8, 8).unwrap(),
        EventHorizonV2Generator::new(&table, EventHorizonV2Config::default_preset()),
        &SceneResourceBudget::new(EVENT_HORIZON_V2_LUT_BYTES),
    );
    assert!(starved.is_err());
    assert!(SceneDimensions::new(257, 256).is_err());
}

/// Pinned implementation output for each preset on the synthetic fixture after 600 steps.
///
/// These are regression goldens captured from implementation version 3, not independent
/// reference values; any change requires a descriptor version bump and a reviewed update.
/// Version 3 integrates the photon ring on at least 3 x 3 sub-cell samples, so only the
/// low-power (1 x 1) and reduced-motion (2 x 2) presets differ from version 2.
#[test]
fn preset_timelines_match_pinned_goldens() {
    let table = table();
    let expected: [(&str, u64, u64, u64); 6] = GOLDENS;
    let mut observed = Vec::new();
    for preset in EVENT_HORIZON_V2_PRESETS {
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
            EventHorizonV2Config::intense(),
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
    for preset in EVENT_HORIZON_V2_PRESETS {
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
fn the_disk_turns_and_spin_direction_matters() {
    let table = table();
    let colored = |config: EventHorizonV2Config, steps: u64| {
        let mut scene = runtime(config, &table, COLUMNS, ROWS, parameters(60, true));
        advance_to(&mut scene, steps, 60);
        scene
            .render_ascii_frame(
                metadata(&table, steps),
                &budget(),
                &CancellationToken::new(),
            )
            .unwrap()
    };
    let config = EventHorizonV2Config::default_preset();
    let start = colored(config, 0);
    let later = colored(config, 120);
    let changed = start
        .cells()
        .iter()
        .zip(later.cells())
        .filter(|(a, b)| a != b)
        .count();
    assert!(changed > 0, "the disk texture must drift");
    let clockwise = portable(
        3.0,
        6.0,
        -4.0,
        "clockwise",
        0.2,
        6.0,
        20.0,
        5_200.0,
        0.8,
        1.0,
        0.35,
        0.5,
        "high",
    );
    assert_ne!(
        frame_hash(&colored(clockwise, 120)),
        frame_hash(&later),
        "spin direction changes beaming and drift"
    );
}

#[test]
fn still_preset_and_reduced_motion_do_not_evolve() {
    let table = table();
    for config in [
        EventHorizonV2Config::still(),
        EventHorizonV2Config::reduced_motion(),
    ] {
        let mut still = runtime(config, &table, COLUMNS, ROWS, parameters(60, true));
        let initial = still.frame().to_vec();
        for _ in 0..30 {
            let report = still
                .advance(Duration::from_millis(100), &ApprovedSnapshots::empty())
                .unwrap();
            assert_eq!(report.simulation_steps(), 0);
            assert!(!report.output_refreshed());
        }
        assert_eq!(still.frame(), initial);
    }

    let mut reduced = runtime(
        EventHorizonV2Config::intense(),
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
    let frozen_export = export(&table, EventHorizonV2Config::still(), STEPS);
    assert_eq!(
        frozen_export.cells(),
        runtime(
            EventHorizonV2Config::still(),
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
    for preset in EVENT_HORIZON_V2_PRESETS {
        for step in [0, 1, 299, STEPS] {
            let exported = export(&table, preset.config, step);
            assert_eq!(exported.generator_descriptor().id, "builtin.event-horizon");
            assert_eq!(exported.generator_descriptor().version, 3);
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
        EventHorizonV2Config::default_preset(),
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
    let exported = export(&table, EventHorizonV2Config::default_preset(), 10);
    let other_font = FrameMetadata::new(GlyphTableId::new([9; 32]), 0, 1, 0, 16_666);
    assert!(
        exported
            .render_ascii_frame(other_font, &budget(), &cancellation)
            .is_err()
    );
}

#[test]
fn the_shadow_is_solid_and_centered() {
    let table = table();
    let scene = runtime(
        EventHorizonV2Config::still(),
        &table,
        COLUMNS,
        ROWS,
        parameters(60, true),
    );
    let frame = scene.frame();
    let at = |column: u32, row: u32| frame[(row * COLUMNS + column) as usize];
    // The cells just above the frame center sit inside the shadow: blank, while the disk
    // around them is lit.
    let (cx, cy) = (COLUMNS / 2, ROWS / 2);
    for (column, row) in [
        (cx, cy - 1),
        (cx - 1, cy - 2),
        (cx + 1, cy - 2),
        (cx, cy - 3),
    ] {
        assert_eq!(at(column, row), ' ', "{column} {row}");
    }
    let lit = (0..COLUMNS).filter(|&column| at(column, cy) != ' ').count();
    assert!(lit > 0, "the near band crosses the center row");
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
        EventHorizonV2Generator::new(&table, EventHorizonV2Config::default_preset()),
    );
    assert!(result.is_err());
}

#[test]
fn extreme_grids_and_parameters_stay_bounded() {
    let table = table();
    let glyphs = u32::try_from(table.glyphs().len()).unwrap();
    let extremes = [
        portable(
            0.0,
            1.0,
            -20.0,
            "clockwise",
            0.05,
            6.0,
            10.0,
            1_500.0,
            0.0,
            0.1,
            0.0,
            0.0,
            "low",
        ),
        portable(
            10.0,
            30.0,
            20.0,
            "counterclockwise",
            0.4,
            20.0,
            60.0,
            30_000.0,
            1.0,
            4.0,
            1.0,
            1.0,
            "high",
        ),
        EventHorizonV2Config::intense(),
    ];
    for (columns, rows) in [(1, 1), (2, 1), (1, 3), (1_024, 64), (64, 1_024), (256, 256)] {
        for config in extremes {
            let mut scene = runtime(config, &table, columns, rows, parameters(120, true));
            let estimate = scene.resource_estimate();
            assert!(estimate.total_bytes() <= MAX_RUNTIME_RESOURCE_BYTES);
            assert!(estimate.work_units() <= MAX_SIMULATION_WORK_UNITS);
            let cells = u64::from(columns) * u64::from(rows);
            let records = cells * EVENT_HORIZON_V2_CELL_RECORD_BYTES + EVENT_HORIZON_V2_LUT_BYTES;
            assert!(estimate.generator_scratch_bytes() >= records);
            assert!(estimate.generator_scratch_bytes() < records + 16_384);
            // Supersampling stays inside the preparation cap at every grid size.
            let samples = u64::from(scene_samples(&scene));
            assert!(samples >= 1);
            assert!(cells * samples * samples <= EVENT_HORIZON_V2_MAX_PREPARE_SAMPLES.max(cells));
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
        EventHorizonV2Config::intense(),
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

fn scene_samples(scene: &SceneRuntime<EventHorizonV2Generator<'_>>) -> u32 {
    scene.samples_per_axis()
}

#[test]
fn quality_tiers_trade_samples_for_work() {
    let cells = 200 * 60;
    assert_eq!(
        EventHorizonV2Generator::effective_samples_per_axis(EventHorizonQuality::Low, cells),
        1
    );
    assert_eq!(
        EventHorizonV2Generator::effective_samples_per_axis(EventHorizonQuality::Standard, cells),
        2
    );
    assert_eq!(
        EventHorizonV2Generator::effective_samples_per_axis(EventHorizonQuality::High, cells),
        3
    );
    // At the cell ceiling the preparation cap lowers High to fit.
    assert_eq!(
        EventHorizonV2Generator::effective_samples_per_axis(EventHorizonQuality::High, 65_536),
        1
    );
    assert!(
        EventHorizonQuality::Low.work_units_per_cell()
            < EventHorizonQuality::Standard.work_units_per_cell()
    );
    assert!(
        EventHorizonQuality::Standard.work_units_per_cell()
            < EventHorizonQuality::High.work_units_per_cell()
    );
}

#[test]
fn peak_state_is_the_declared_reservation_at_the_cell_ceiling() {
    let table = table();
    let budget = SceneResourceBudget::default();
    let scene = SceneRuntime::try_new(
        parameters(60, true),
        SceneDimensions::new(256, 256).unwrap(),
        EventHorizonV2Generator::new(&table, EventHorizonV2Config::intense()),
        &budget,
    )
    .unwrap();
    let estimate = scene.resource_estimate();
    assert_eq!(budget.reserved_bytes(), estimate.total_bytes());
    assert_eq!(estimate.character_bytes(), 65_536 * 4);
    assert!(
        estimate.generator_scratch_bytes()
            >= 65_536 * EVENT_HORIZON_V2_CELL_RECORD_BYTES + EVENT_HORIZON_V2_LUT_BYTES
    );
    assert!(estimate.total_bytes() <= MAX_RUNTIME_RESOURCE_BYTES);
    assert_eq!(scene.frame_storage_capacity(), 65_536);
    assert_eq!(EVENT_HORIZON_V2_LUT_BYTES, 116_480);
    drop(scene);
    assert_eq!(budget.reserved_bytes(), 0);
}

#[test]
#[ignore = "performance benchmark; run explicitly on an isolated measurement host"]
fn benchmark_preparation_and_frames_at_200_by_60() {
    let table = table();
    println!("preset,prepare_ms,frame_p50_us,frame_p99_us");
    for preset in EVENT_HORIZON_V2_PRESETS {
        let started = Instant::now();
        let mut scene = runtime(preset.config, &table, 200, 60, parameters(60, true));
        let prepare = started.elapsed();
        let mut samples = Vec::with_capacity(600);
        for frame in 0..600 {
            let started = Instant::now();
            scene
                .advance(elapsed_for_frame(frame, 60), &ApprovedSnapshots::empty())
                .unwrap();
            let step = scene.simulation_step_count();
            scene
                .render_ascii_frame(metadata(&table, step), &budget(), &CancellationToken::new())
                .unwrap();
            samples.push(started.elapsed().as_nanos());
        }
        samples.sort_unstable();
        let pick = |q: usize| samples[(samples.len() - 1) * q / 100] / 1_000;
        println!(
            "{},{:.2},{},{}",
            preset.name,
            prepare.as_secs_f64() * 1_000.0,
            pick(50),
            pick(99)
        );
    }
}

const GOLDENS: [(&str, u64, u64, u64); 6] = [
    (
        "default",
        0xc4c2_8fd4_afab_936c,
        0xf9a5_c1e5_f647_71ca,
        0x7cae_ce1c_c9bf_f1a7,
    ),
    (
        "calm",
        0x9713_993d_f1f6_7d15,
        0x57b2_6ff4_d172_1cb6,
        0xeea1_4d09_15d0_da07,
    ),
    (
        "intense",
        0xe9f5_fa5d_a64a_a28c,
        0xd307_f26d_7f4d_cbbd,
        0xef4d_0367_e171_28d0,
    ),
    (
        "still",
        0x4957_1965_ad3b_85ae,
        0x4957_1965_ad3b_85ae,
        0x0124_c4dd_76ee_119c,
    ),
    (
        "low-power",
        0x8e93_ca51_c63b_1b5f,
        0xa391_c427_87bf_b8e4,
        0x45cd_7d23_afae_9bd1,
    ),
    (
        "reduced-motion",
        0xfaf7_4add_f63b_da1d,
        0xfaf7_4add_f63b_da1d,
        0x2590_335c_139b_924f,
    ),
];
