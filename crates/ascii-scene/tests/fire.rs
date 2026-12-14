//! SCN-008 bounded first-party fire simulation.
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

use ascii_convert::{GlyphConfig, GlyphRepertoire, build_glyph_table};
use ascii_core::{
    Budget, BudgetKind, CancellationToken, FrameMetadata, GlyphTableId, MalformedReason,
};
use ascii_scene::{
    ApprovedSnapshots, Error, ExportContext, ExportSignalTrack, FIRE_DESCRIPTOR,
    FIRE_FUEL_ZERO_DECAY, FIRE_HEAT_MAX, FIRE_PRESETS, FIRE_STILL_SETTLE_STEPS, FIRE_VISIBLE_HEAT,
    FireConfig, FireGenerator, NormalizedPoint, ParameterKind, PresetMotion, RandomStream,
    RecordedEvent, RecordedEventKind, SceneDimensions, SceneParameters, SceneResourceBudget,
    SceneRuntime,
};

const SEED: u32 = 0x0158;
const NODE: &str = "fire";

fn table() -> ascii_convert::GlyphTable {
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

fn params(seed: u32, motion: bool) -> SceneParameters {
    SceneParameters::new(seed, 1.0, 0, 60, motion).unwrap()
}

fn runtime<'a>(
    seed: u32,
    motion: bool,
    dims: SceneDimensions,
    config: FireConfig,
    glyphs: &'a ascii_convert::GlyphTable,
) -> SceneRuntime<FireGenerator<'a>> {
    SceneRuntime::try_new(
        params(seed, motion),
        dims,
        FireGenerator::new(glyphs, config).with_node_id(NODE),
        &SceneResourceBudget::default(),
    )
    .unwrap()
}

fn step(scene: &mut SceneRuntime<FireGenerator<'_>>, steps: u32) {
    let snapshots = ApprovedSnapshots::empty();
    for _ in 0..steps {
        scene
            .advance(Duration::from_nanos(16_666_667), &snapshots)
            .unwrap();
    }
}

fn hash_u16(values: &[u16]) -> u64 {
    values.iter().fold(0xcbf2_9ce4_8422_2325, |hash, value| {
        (hash ^ u64::from(*value)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

fn hash_chars(frame: &[char]) -> u64 {
    frame.iter().fold(0xcbf2_9ce4_8422_2325, |hash, cell| {
        (hash ^ u64::from(*cell as u32)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// No cell can ever exceed the heat injected at the source row: `fuel * FIRE_HEAT_MAX`.
fn heat_ceiling(config: FireConfig) -> u16 {
    ((u64::from(config.fuel_q16()) * u64::from(FIRE_HEAT_MAX)) >> 16) as u16
}

/// Independent double-buffered model of the documented rule (not the generator's in-place loop).
#[allow(clippy::needless_range_loop)]
fn reference_heat(cols: usize, rows: usize, config: FireConfig, seed: u32, steps: u64) -> Vec<u16> {
    let max = u32::from(FIRE_HEAT_MAX);
    let target = ((u64::from(config.fuel_q16()) * u64::from(max)) >> 16) as u32;
    let cooling = ((u64::from(config.cooling_q16()) * 4_096) >> 16) as u32;
    let extra = if config.fuel_q16() == 0 {
        u32::from(FIRE_FUEL_ZERO_DECAY)
    } else {
        0
    };
    let loss = cooling + extra;
    let mut base = RandomStream::for_effect(seed, NODE, "fire-turbulence").unwrap();
    let mut streams: Vec<RandomStream> = (0..rows)
        .map(|_| RandomStream::new(base.next_u64()))
        .collect();
    let mut ignition = RandomStream::for_effect(seed, NODE, "fire-ignition").unwrap();
    let mut grid = vec![vec![0_u32; cols]; rows];
    let (total_steps, start_still) = if config.is_still() {
        (FIRE_STILL_SETTLE_STEPS, true)
    } else {
        (steps, false)
    };
    if start_still {
        for (y, row) in grid.iter_mut().enumerate() {
            let depth = (rows - 1 - y) as u32;
            row.fill(target.saturating_sub(depth * cooling));
        }
    }
    for _ in 0..total_steps {
        let old = grid.clone();
        for y in 0..rows - 1 {
            for x in 0..cols {
                let bits = streams[y].next_u64();
                let mut offset = 0_i64;
                if ((bits & 0xffff) as u32) < config.turbulence_q16() {
                    offset = ((((bits >> 32) & 0xffff) * 3) >> 16) as i64 - 1;
                }
                if (((bits >> 16) & 0xffff) as u32) < config.gust_q16().unsigned_abs() {
                    offset += i64::from(config.gust_q16().signum());
                }
                let source = (x as i64 - offset.clamp(-1, 1)).clamp(0, cols as i64 - 1) as usize;
                let below = &old[y + 1];
                let far = &old[(y + 2).min(rows - 1)];
                let sum = below[source.saturating_sub(1)]
                    + below[source]
                    + below[(source + 1).min(cols - 1)]
                    + far[source];
                grid[y][x] = (sum / 4).saturating_sub(loss);
            }
        }
        for x in 0..cols {
            let bits = ignition.next_u64();
            grid[rows - 1][x] = if config.fuel_q16() == 0 {
                old[rows - 1][x].saturating_sub(u32::from(FIRE_FUEL_ZERO_DECAY))
            } else {
                ((u64::from(target) * u64::from(32_768 + (((bits >> 48) as u32) >> 1))) >> 16)
                    as u32
            };
        }
    }
    grid.into_iter().flatten().map(|v| v as u16).collect()
}

fn boundary_configs() -> Vec<(&'static str, FireConfig)> {
    let mut cases: Vec<_> = FIRE_PRESETS.iter().map(|p| (p.name, p.config)).collect();
    for (name, args) in [
        ("cool0", [0.0, 0.3, 0.5, 0.0]),
        ("cool1", [1.0, 0.3, 0.5, 0.0]),
        ("turb0", [0.2, 0.0, 0.5, 0.0]),
        ("turb1", [0.2, 1.0, 0.5, 0.0]),
        ("fuel0", [0.2, 0.3, 0.0, 0.0]),
        ("fuel1", [0.0, 0.3, 1.0, 0.0]),
        ("gust+", [0.2, 0.3, 0.5, 1.0]),
        ("gust-", [0.2, 0.3, 0.5, -1.0]),
        ("max", [0.0, 1.0, 1.0, 1.0]),
    ] {
        cases.push((
            name,
            FireConfig::new(args[0], args[1], args[2], args[3]).unwrap(),
        ));
    }
    cases
}

#[test]
fn descriptor_presets_and_parameters_are_documented_and_pinned() {
    assert_eq!(FIRE_DESCRIPTOR.id, "builtin.fire");
    assert_eq!(FIRE_DESCRIPTOR.version, 1);
    assert!(FIRE_DESCRIPTOR.supported_signals.is_empty());
    let exports = FIRE_DESCRIPTOR.deterministic_export;
    assert!(exports);
    let names: Vec<_> = FIRE_DESCRIPTOR.parameters.iter().map(|p| p.name).collect();
    assert_eq!(names, ["cooling", "turbulence", "fuel", "gust"]);
    for parameter in FIRE_DESCRIPTOR.parameters {
        assert_eq!(parameter.kind, ParameterKind::FiniteFloat);
        assert!(parameter.minimum.is_some() && parameter.maximum.is_some());
        assert!(parameter.description.contains("Reset restores"));
        assert!(!parameter.group.is_empty());
    }
    assert_eq!(FIRE_DESCRIPTOR.parameters[3].minimum, Some(-1.0));
    assert_eq!(FIRE_DESCRIPTOR.presets.len(), 3);
    assert_eq!(FIRE_PRESETS.len(), 3);
    assert!(FIRE_PRESETS.iter().all(|p| p.cost_is_estimate));
    let q = |c: FireConfig| {
        (
            c.cooling_q16(),
            c.turbulence_q16(),
            c.fuel_q16(),
            c.gust_q16(),
        )
    };
    assert_eq!(FIRE_PRESETS[0].name, "embers");
    assert_eq!(
        q(FIRE_PRESETS[0].config),
        q(FireConfig::new(0.4, 0.1, 0.2, 0.0).unwrap())
    );
    assert_eq!(FIRE_PRESETS[1].name, "hearth");
    assert_eq!(
        q(FIRE_PRESETS[1].config),
        q(FireConfig::new(0.2, 0.3, 0.5, 0.0).unwrap())
    );
    assert_eq!(FIRE_PRESETS[2].name, "still");
    assert_eq!(FIRE_PRESETS[2].motion, PresetMotion::Static);
    assert!(FIRE_PRESETS[2].config.is_still());
    assert_eq!(FIRE_PRESETS[2].config.gust_q16(), 0);
    // Defaults documented as cooling .2, turbulence .3, fuel .5, gust 0.
    assert_eq!(
        q(FireConfig::hearth()),
        q(FireConfig::new(0.2, 0.3, 0.5, 0.0).unwrap())
    );
}

#[test]
fn malformed_nonfinite_and_out_of_range_configuration_fails_before_allocation() {
    for args in [
        [f32::NAN, 0.3, 0.5, 0.0],
        [0.2, f32::INFINITY, 0.5, 0.0],
        [0.2, 0.3, f32::NEG_INFINITY, 0.0],
        [0.2, 0.3, 0.5, f32::NAN],
        [-0.01, 0.3, 0.5, 0.0],
        [1.01, 0.3, 0.5, 0.0],
        [0.2, -0.01, 0.5, 0.0],
        [0.2, 1.01, 0.5, 0.0],
        [0.2, 0.3, -0.01, 0.0],
        [0.2, 0.3, 1.01, 0.0],
        [0.2, 0.3, 0.5, -1.01],
        [0.2, 0.3, 0.5, 1.01],
    ] {
        assert_eq!(
            FireConfig::new(args[0], args[1], args[2], args[3]),
            Err(Error::Malformed(MalformedReason::InvalidConfiguration)),
            "{args:?}"
        );
    }
    // A bad node id fails in preparation and releases the aggregate reservation.
    let glyphs = table();
    let budget = SceneResourceBudget::default();
    let dims = SceneDimensions::new(8, 8).unwrap();
    let result = SceneRuntime::try_new(
        params(SEED, true),
        dims,
        FireGenerator::new(&glyphs, FireConfig::hearth()).with_node_id(""),
        &budget,
    );
    assert!(matches!(
        result,
        Err(Error::Malformed(MalformedReason::InvalidConfiguration))
    ));
    assert_eq!(budget.reserved_bytes(), 0);
    // An exhausted aggregate budget rejects before any frame or state buffer is created.
    let tiny = SceneResourceBudget::new(16);
    let result = SceneRuntime::try_new(
        params(SEED, true),
        dims,
        FireGenerator::new(&glyphs, FireConfig::hearth()),
        &tiny,
    );
    assert!(matches!(result, Err(Error::BudgetExceeded(_))));
    assert_eq!(tiny.reserved_bytes(), 0);
}

#[test]
fn every_preset_and_boundary_replays_600_steps_in_range_and_matches_the_reference() {
    let glyphs = table();
    let (cols, rows) = (32_usize, 48_usize);
    let dims = SceneDimensions::new(cols as u32, rows as u32).unwrap();
    let mut pinned = Vec::new();
    for (name, config) in boundary_configs() {
        let mut scene = runtime(SEED, true, dims, config, &glyphs);
        let expected_steps: u64 = if config.is_still() { 0 } else { 600 };
        if !config.is_still() {
            for _ in 0..600 {
                step(&mut scene, 1);
                assert!(
                    scene.heat().iter().all(|h| *h <= heat_ceiling(config)),
                    "{name}"
                );
            }
        }
        assert_eq!(scene.simulation_step_count(), expected_steps, "{name}");
        let reference = reference_heat(cols, rows, config, SEED, 600);
        assert_eq!(scene.heat(), reference, "{name}");
        // Equal seed/settings/time/input reproduces the character grid.
        let mut again = runtime(SEED, true, dims, config, &glyphs);
        if !config.is_still() {
            step(&mut again, 600);
        }
        assert_eq!(again.frame(), scene.frame(), "{name}");
        assert_eq!(scene.frame().len(), cols * rows);
        pinned.push((name, hash_u16(scene.heat()), hash_chars(scene.frame())));
    }
    // Bounded-state reproducibility pins derived from the independent reference model.
    let lookup = |name: &str| pinned.iter().find(|(n, ..)| *n == name).copied().unwrap();
    eprintln!("{pinned:#x?}");
    assert_eq!(lookup("embers").1, HASHES[0]);
    assert_eq!(lookup("hearth").1, HASHES[1]);
    assert_eq!(lookup("still").1, HASHES[2]);
    assert_eq!(lookup("embers").2, HASHES[3]);
    assert_eq!(lookup("hearth").2, HASHES[4]);
    assert_eq!(lookup("still").2, HASHES[5]);
}

// Heat hashes then character-grid hashes for embers, hearth, still at 32x48, seed 0x0158.
const HASHES: [u64; 6] = [
    0x3ee6_79f1_02a9_36d1,
    0x2f09_858e_6cde_371d,
    0x55fd_76d3_1415_a5f6,
    0x9917_1dbb_46d9_e53f,
    0x7518_73b0_fbb6_036f,
    0xa125_3147_cb27_cec5,
];

#[test]
fn fuel_zero_state_is_quiet_and_other_seeds_and_nodes_diverge() {
    let glyphs = table();
    let dims = SceneDimensions::new(24, 12).unwrap();
    let config = FireConfig::new(0.0, 1.0, 0.0, 1.0).unwrap();
    let mut scene = runtime(SEED, true, dims, config, &glyphs);
    step(&mut scene, 600);
    assert!(scene.heat().iter().all(|h| *h == 0));
    assert!(scene.frame().iter().all(|c| *c == ' '));
    // Different seed or node id changes a lit field; the same inputs do not.
    let a = runtime(1, true, dims, FireConfig::hearth(), &glyphs);
    let mut a = a;
    let mut b = runtime(2, true, dims, FireConfig::hearth(), &glyphs);
    step(&mut a, 100);
    step(&mut b, 100);
    assert_ne!(a.heat(), b.heat());
    let mut c = SceneRuntime::try_new(
        params(1, true),
        dims,
        FireGenerator::new(&glyphs, FireConfig::hearth()).with_node_id("other"),
        &SceneResourceBudget::default(),
    )
    .unwrap();
    step(&mut c, 100);
    assert_ne!(a.heat(), c.heat());
}

#[test]
fn gust_changes_the_field_and_zero_gust_is_the_no_wind_fallback() {
    let glyphs = table();
    let dims = SceneDimensions::new(32, 16).unwrap();
    let field = |gust: f32| {
        let config = FireConfig::new(0.2, 0.3, 0.5, gust).unwrap();
        let mut scene = runtime(SEED, true, dims, config, &glyphs);
        step(&mut scene, 200);
        scene.heat().to_vec()
    };
    let (zero, right, left) = (field(0.0), field(1.0), field(-1.0));
    assert_eq!(zero, field(0.0));
    assert_ne!(zero, right);
    assert_ne!(zero, left);
    assert_ne!(left, right);
    assert_eq!(zero, {
        let mut scene = runtime(SEED, true, dims, FireConfig::hearth(), &glyphs);
        step(&mut scene, 200);
        scene.heat().to_vec()
    });
}

#[test]
fn sixty_second_runs_never_exceed_declared_state_or_heat_limits() {
    let glyphs = table();
    let dims = SceneDimensions::new(80, 24).unwrap();
    let snapshots = ApprovedSnapshots::empty();
    for (name, config) in boundary_configs() {
        for fps in [20_u64, 60] {
            let mut scene = runtime(SEED, true, dims, config, &glyphs);
            let estimate = scene.resource_estimate();
            assert!(estimate.total_bytes() <= 1_048_576);
            assert!(estimate.work_units() <= 1_000_000);
            let declared_state = estimate.generator_scratch_bytes();
            assert_eq!(declared_state, 80 * 24 * 2 + 24 * 8 + 8);
            let before_capacity = scene.frame_storage_capacity();
            for _ in 0..fps * 60 {
                let report = scene
                    .advance(Duration::from_nanos(1_000_000_000 / fps), &snapshots)
                    .unwrap();
                assert!(report.simulation_steps() <= 8);
                assert!(scene.state_bytes() <= declared_state, "{name}");
                assert!(scene.heat().iter().all(|h| *h <= heat_ceiling(config)));
            }
            assert_eq!(scene.frame_storage_capacity(), before_capacity);
            assert_eq!(scene.frame().len(), dims.cell_count());
        }
    }
}

#[test]
fn resize_creates_a_fresh_bounded_state_and_clamps_long_gaps() {
    let glyphs = table();
    let snapshots = ApprovedSnapshots::empty();
    let small = SceneDimensions::new(16, 8).unwrap();
    let large = SceneDimensions::new(64, 32).unwrap();
    let mut scene = runtime(SEED, true, small, FireConfig::hearth(), &glyphs);
    // A 60 s resume gap performs at most the catch-up step limit.
    let report = scene.advance(Duration::from_secs(60), &snapshots).unwrap();
    assert!(report.elapsed_clamped() && report.simulation_steps() <= 4);
    step(&mut scene, 300);
    drop(scene);
    let resized = runtime(SEED, true, large, FireConfig::hearth(), &glyphs);
    assert_eq!(resized.heat().len(), large.cell_count());
    assert!(resized.heat().iter().all(|h| *h == 0));
    assert_eq!(resized.state_bytes(), 64 * 32 * 2 + 32 * 8 + 8);
}

#[test]
fn reduced_motion_and_still_generate_one_identical_static_frame() {
    let glyphs = table();
    let dims = SceneDimensions::new(32, 16).unwrap();
    let snapshots = ApprovedSnapshots::empty();
    let mut still = runtime(SEED, true, dims, FireConfig::still(), &glyphs);
    let mut reduced = runtime(SEED, false, dims, FireConfig::hearth(), &glyphs);
    assert_eq!(still.heat(), reduced.heat());
    assert_eq!(still.frame(), reduced.frame());
    assert!(still.heat().iter().any(|h| *h >= FIRE_VISIBLE_HEAT));
    let frozen = still.frame().to_vec();
    let frozen_heat = still.heat().to_vec();
    for scene in [&mut still, &mut reduced] {
        for _ in 0..3_600 {
            let report = scene
                .advance(Duration::from_nanos(16_666_667), &snapshots)
                .unwrap();
            assert_eq!(report.simulation_steps(), 0);
            assert!(!report.output_refreshed());
        }
        assert_eq!(scene.simulation_step_count(), 0);
        assert_eq!(scene.frame(), frozen);
        assert_eq!(scene.heat(), frozen_heat);
    }
    // The static variant's settle work is charged before activation.
    assert!(still.resource_estimate().work_units() >= (FIRE_STILL_SETTLE_STEPS + 1) * 512);
}

#[test]
fn export_equals_live_replay_and_rejects_every_signal_feed() {
    let glyphs = table();
    let dims = SceneDimensions::new(32, 16).unwrap();
    let parameters = params(SEED, true);
    let font = *glyphs.fingerprint();
    fn make<'a>(
        glyphs: &'a ascii_convert::GlyphTable,
        dims: SceneDimensions,
        track: ExportSignalTrack<'a>,
        step: u64,
    ) -> Result<ascii_scene::ExportedFrame<'a, FireGenerator<'a>>, Error> {
        ExportContext::new(
            params(SEED, true),
            1_735_689_600_000,
            [7; 32],
            *glyphs.fingerprint(),
            track,
        )
        .unwrap()
        .execute_frame_with(
            dims,
            step,
            &SceneResourceBudget::default(),
            FireGenerator::new(glyphs, FireConfig::hearth()).with_node_id(NODE),
        )
    }
    let exported = make(&glyphs, dims, ExportSignalTrack::IdleFallback, 600).unwrap();
    let mut live = runtime(SEED, true, dims, FireConfig::hearth(), &glyphs);
    step(&mut live, 600);
    assert_eq!(exported.cells(), live.frame());
    assert_eq!(exported.generator_descriptor().id, "builtin.fire");
    assert_eq!(exported.step_index(), 600);
    // Gust cannot request an observation feed: any recorded signal is unsupported.
    let events = [RecordedEvent::new(
        1,
        RecordedEventKind::PointerPosition(NormalizedPoint::new(1, 1)),
    )];
    assert!(matches!(
        make(&glyphs, dims, ExportSignalTrack::Recorded(&events), 10),
        Err(Error::Malformed(MalformedReason::InvalidConfiguration))
    ));
    assert!(make(&glyphs, dims, ExportSignalTrack::Recorded(&[]), 10).is_ok());
    // Static export takes the still frame at any step without simulation.
    let still_a = ExportContext::new(
        params(SEED, false),
        0,
        [0; 32],
        font,
        ExportSignalTrack::IdleFallback,
    )
    .unwrap();
    let still_b = still_a
        .execute_frame_with(
            dims,
            0,
            &SceneResourceBudget::default(),
            FireGenerator::new(&glyphs, FireConfig::hearth()).with_node_id(NODE),
        )
        .unwrap();
    let still_c = still_a
        .execute_frame_with(
            dims,
            9_999,
            &SceneResourceBudget::default(),
            FireGenerator::new(&glyphs, FireConfig::hearth()).with_node_id(NODE),
        )
        .unwrap();
    assert_eq!(still_b.cells(), still_c.cells());
    // Over the engine's work ceiling the export fails with a typed error, not an allocation.
    let big = SceneDimensions::new(320, 48).unwrap();
    let rejected = ExportContext::new(
        parameters,
        0,
        [0; 32],
        font,
        ExportSignalTrack::IdleFallback,
    )
    .unwrap()
    .execute_frame_with(
        big,
        600,
        &SceneResourceBudget::default(),
        FireGenerator::new(&glyphs, FireConfig::hearth()),
    );
    assert!(matches!(
        rejected,
        Err(Error::BudgetExceeded(BudgetKind::WorkUnits))
    ));
}

#[test]
fn colored_snapshot_checks_font_binding_budget_cancellation_and_color() {
    let glyphs = table();
    let dims = SceneDimensions::new(32, 16).unwrap();
    let mut scene = runtime(SEED, true, dims, FireConfig::hearth(), &glyphs);
    step(&mut scene, 120);
    let budget = Budget::new(1_000_000, 0, 1_000_000);
    let token = CancellationToken::new();
    let id = GlyphTableId::new(*glyphs.fingerprint());
    let metadata = FrameMetadata::new(id, 0, 1, 0, 16_667);
    let frame = scene.render_ascii_frame(metadata, &budget, &token).unwrap();
    assert_eq!(frame.cells().len(), dims.cell_count());
    let heat = scene.heat();
    let mut hottest_fg = [0_u8; 4];
    for (cell, h) in frame.cells().iter().zip(heat) {
        assert_eq!(cell.bg_srgba8(), [0; 4]);
        if *h < FIRE_VISIBLE_HEAT {
            assert_eq!(cell.fg_srgba8(), [0; 4]);
        } else {
            assert_eq!(cell.fg_srgba8()[3], 255);
        }
        if *h == *heat.iter().max().unwrap() {
            hottest_fg = cell.fg_srgba8();
        }
    }
    assert_ne!(hottest_fg, [0; 4]);
    let wrong = FrameMetadata::new(GlyphTableId::new([0; 32]), 0, 1, 0, 1);
    assert_eq!(
        scene.render_ascii_frame(wrong, &budget, &token),
        Err(Error::Malformed(MalformedReason::GlyphTableMismatch))
    );
    assert_eq!(
        scene.render_ascii_frame(metadata, &Budget::new(1, 0, 1_000_000), &token),
        Err(Error::BudgetExceeded(BudgetKind::FrameBytes))
    );
    assert_eq!(
        scene.render_ascii_frame(metadata, &Budget::new(1_000_000, 0, 8), &token),
        Err(Error::BudgetExceeded(BudgetKind::WorkUnits))
    );
    token.cancel();
    assert_eq!(
        scene.render_ascii_frame(metadata, &budget, &token),
        Err(Error::Cancelled)
    );
}

#[test]
fn fire_is_not_a_portable_scene_kind_in_any_scene_version() {
    for version in ["1.0", "1.1"] {
        let scene = format!(
            r#"{{"scene_version":"{version}","seed":1,"nodes":[{{"id":"f","kind":"fire","params":{{"cooling":0.2,"turbulence":0.3,"fuel":0.5}}}}],"edges":[],"output":"f","controls":[]}}"#
        );
        let error = ascii_package::validate_scene(scene.as_bytes()).unwrap_err();
        assert_eq!(
            error.kind,
            ascii_package::ErrorKind::Structural,
            "{version}"
        );
    }
    assert!(ascii_package::parameter_schema("fire").is_none());
    assert!(
        ascii_package::SCENE_NODE_DESCRIPTORS
            .iter()
            .chain(ascii_package::SCENE_EXTENSION_DESCRIPTORS.iter())
            .all(|d| d.kind != "fire")
    );
}

#[test]
#[ignore = "opt-in 27-case performance measurement"]
fn benchmark_nine_dimension_rate_cases_for_each_preset() {
    let glyphs = table();
    let snapshots = ApprovedSnapshots::empty();
    eprintln!(
        "preset,columns,fps,sim_p50_ns,sim_p95_ns,sim_p99_ns,peak_state_bytes,declared_state_bytes,work_units,sim_steps,heat_hash"
    );
    for columns in [160_u32, 240, 320] {
        for fps in [20_u32, 30, 60] {
            let frames = fps * 60;
            let base_ns = 60_000_000_000_u64 / u64::from(frames);
            for preset in FIRE_PRESETS {
                let dims = SceneDimensions::new(columns, 48).unwrap();
                let mut scene = runtime(SEED, true, dims, preset.config, &glyphs);
                let estimate = scene.resource_estimate();
                assert!(estimate.total_bytes() <= 1_048_576);
                assert!(estimate.work_units() <= 1_000_000);
                let mut samples = Vec::with_capacity(frames as usize);
                let mut peak = scene.state_bytes();
                for _ in 0..frames {
                    let started = Instant::now();
                    let report = scene
                        .advance(Duration::from_nanos(base_ns), &snapshots)
                        .unwrap();
                    samples.push(started.elapsed().as_nanos());
                    assert!(report.simulation_steps() <= 8);
                    peak = peak.max(scene.state_bytes());
                    assert!(
                        scene
                            .heat()
                            .iter()
                            .all(|h| *h <= heat_ceiling(preset.config))
                    );
                }
                assert!(peak <= estimate.generator_scratch_bytes());
                samples.sort_unstable();
                let pct = |p: usize| samples[(samples.len() - 1) * p / 100];
                eprintln!(
                    "{},{columns},{fps},{},{},{},{peak},{},{},{},{:016x}",
                    preset.name,
                    pct(50),
                    pct(95),
                    pct(99),
                    estimate.generator_scratch_bytes(),
                    estimate.work_units(),
                    scene.simulation_step_count(),
                    hash_u16(scene.heat())
                );
            }
        }
    }
}

/// Mean flame height in physical pixels over `samples` steps after a warm-up: the highest row,
/// counted from the bottom, where at least a quarter of the cells hold visible heat.
fn flame_height_px(glyphs: &ascii_convert::GlyphTable, dims: SceneDimensions, cell_h: f64) -> f64 {
    let mut scene = runtime(SEED, true, dims, FireConfig::hearth(), glyphs);
    let (columns, rows) = (dims.columns() as usize, dims.rows() as usize);
    step(&mut scene, 120);
    let mut total = 0.0;
    let samples = 60;
    for _ in 0..samples {
        step(&mut scene, 1);
        let heat = scene.heat();
        let lit = (0..rows)
            .rev()
            .take_while(|row| {
                let hot = heat[row * columns..(row + 1) * columns]
                    .iter()
                    .filter(|h| **h >= FIRE_VISIBLE_HEAT)
                    .count();
                hot * 4 >= columns
            })
            .count();
        total += lit as f64 * cell_h;
    }
    total / f64::from(samples)
}

#[test]
fn hosted_flame_height_is_physical_on_generated_viewports() {
    // MON-004: hosted fire scales its per-row loss by the measured cell height and its lateral
    // reach by the cell aspect, so a flame keeps its physical height (in vmin) whether the
    // host lays 1x or 2x as many rows over the same output.
    let glyphs = table();
    for output in viewports::generated(12, 0x0004_0005, 6_000, 256) {
        let (columns, rows) = (output.columns, output.rows);
        let (_, cell_h) = output.cell_px();
        let coarse = flame_height_px(&glyphs, output.dimensions(), cell_h);
        let fine = flame_height_px(&glyphs, output.grid(columns, rows * 2), cell_h / 2.0);
        let vmin = output.vmin();
        assert!(coarse > 0.0, "{output:?}");
        assert!(
            (fine - coarse).abs() <= 0.10 * coarse + cell_h,
            "flame {:.1} vs {:.1} vmin on {output:?}",
            coarse / vmin * 100.0,
            fine / vmin * 100.0
        );
    }
}

#[test]
fn unhosted_fire_keeps_the_native_kernel() {
    // Without a viewport the legacy integer kernel runs unchanged (the pinned hashes above
    // cover it); a viewport whose cells are exactly the reference 1:2 at 40 rows per vmin
    // reproduces it bit for bit.
    let glyphs = table();
    let native = SceneDimensions::new(80, 40).unwrap();
    let hosted = native
        .with_viewport(ascii_scene::SceneViewport::new(640, 640).unwrap())
        .unwrap();
    let mut a = runtime(SEED, true, native, FireConfig::hearth(), &glyphs);
    let mut b = runtime(SEED, true, hosted, FireConfig::hearth(), &glyphs);
    step(&mut a, 90);
    step(&mut b, 90);
    assert_eq!(a.heat(), b.heat());
}
