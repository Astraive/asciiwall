#[allow(dead_code)]
mod synthetic_font {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../ascii-convert/tests/support/synthetic_font.rs"
    ));
}

use std::time::{Duration, Instant};

use ascii_convert::{GlyphConfig, GlyphRepertoire, build_glyph_table};
use ascii_core::{
    Budget, BudgetKind, CancellationToken, FrameMetadata, GlyphTableId, MalformedReason,
};
use ascii_scene::{
    Error, ExportContext, ExportSignalTrack, MATRIX_RAIN_DESCRIPTOR, MATRIX_RAIN_PRESETS,
    MatrixRainConfig, MatrixRainGenerator, NormalizedPoint, RecordedEvent, RecordedEventKind,
    SceneDimensions, SceneParameters, SceneResourceBudget, SceneRuntime,
};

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

fn runtime<'a>(
    seed: u32,
    dimensions: SceneDimensions,
    config: MatrixRainConfig,
    table: &'a ascii_convert::GlyphTable,
) -> SceneRuntime<MatrixRainGenerator<'a>> {
    let parameters = SceneParameters::new(seed, 1.0, 0, 60, true).unwrap();
    SceneRuntime::try_new(
        parameters,
        dimensions,
        MatrixRainGenerator::new("matrix", config, table),
        &SceneResourceBudget::default(),
    )
    .unwrap()
}

fn frame_hash(frame: &[char]) -> u64 {
    frame.iter().fold(0xcbf2_9ce4_8422_2325, |hash, cell| {
        (hash ^ u64::from(*cell as u32)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

// Independent specification: compute each step's displacement from absolute rational time,
// not the generator's carried remainder. The shared SCN-001 PRNG is an input contract.
fn reference_frame(columns: u32, rows: u32, config: MatrixRainConfig, steps: u64) -> Vec<char> {
    let mut seed = ascii_scene::RandomStream::for_node(0x0153, "matrix").unwrap();
    let mut cells = vec![' '; (columns * rows) as usize];
    for column in 0..columns {
        let mut random = ascii_scene::RandomStream::new(seed.next_u64());
        let active = random.below(65_536).unwrap() < config.density_q16();
        let mut head = -i64::from(random.below(rows + 1).unwrap()) * 65_536;
        let mut glyph_offset = random.below(3).unwrap();
        if !active {
            continue;
        }
        for step in 1..=steps {
            let distance = |n: u64| n * u64::from(config.speed_q16()) / 60;
            head += (distance(step) - distance(step - 1)) as i64;
            if head > i64::from(rows + u32::from(config.trail_cells())) * 65_536 {
                head = -i64::from(random.below(rows + 1).unwrap()) * 65_536;
                glyph_offset = random.below(3).unwrap();
            }
        }
        let head_row = head.div_euclid(65_536);
        for row in 0..rows {
            let relative = head_row - i64::from(row);
            if relative >= 0 && relative < i64::from(config.trail_cells()) {
                cells[(row * columns + column) as usize] =
                    [' ', 'A', 'B'][((glyph_offset + row) % 3) as usize];
            }
        }
    }
    cells
}

fn percentile(samples: &mut [u128], percentile: usize) -> u128 {
    samples.sort_unstable();
    samples[(samples.len() - 1) * percentile / 100]
}

#[test]
fn exact_parameters_presets_and_rejection_bounds_are_pinned() {
    let ambient = MatrixRainConfig::from_hex_rgba(0.2, 0.5, 20, "#00ff66ff").unwrap();
    assert_eq!(ambient, MatrixRainConfig::ambient());
    assert_eq!(MatrixRainConfig::dense().density_q16(), 52_429);
    assert_eq!(MatrixRainConfig::dense().speed_q16(), 131_072);
    assert_eq!(MatrixRainConfig::static_motion().speed_q16(), 0);
    assert_eq!(MATRIX_RAIN_DESCRIPTOR.id, "builtin.matrix-rain");
    assert_eq!(MATRIX_RAIN_DESCRIPTOR.version, 2);
    assert_eq!(MATRIX_RAIN_DESCRIPTOR.parameter_schema_version, 1);
    assert_eq!(MATRIX_RAIN_DESCRIPTOR.parameters.len(), 4);
    assert!(MATRIX_RAIN_DESCRIPTOR.presets.is_empty());
    assert_eq!(MATRIX_RAIN_PRESETS.len(), 3);
    let ambient_preset = MATRIX_RAIN_PRESETS[0];
    let dense_preset = MATRIX_RAIN_PRESETS[1];
    let static_preset = MATRIX_RAIN_PRESETS[2];
    assert!(
        MATRIX_RAIN_PRESETS
            .iter()
            .all(|preset| preset.cost_is_estimate)
    );
    assert_eq!(ambient_preset.name, "ambient");
    assert_eq!(ambient_preset.config, ambient);
    assert_eq!(
        (
            dense_preset.config.density_q16(),
            dense_preset.config.speed_q16(),
            dense_preset.config.trail_cells(),
            dense_preset.config.color_rgba(),
        ),
        (52_429, 131_072, 60, 0x00ff_66ff)
    );
    assert_eq!(static_preset.name, "static");
    assert_eq!(static_preset.motion, ascii_scene::PresetMotion::Static);
    assert_eq!(
        (
            static_preset.config.speed_q16(),
            static_preset.config.trail_cells(),
            static_preset.config.color_rgba(),
        ),
        (0, 20, 0x00ff_66ff)
    );

    for invalid in [
        MatrixRainConfig::new(f32::NAN, 1.0, 20, 0),
        MatrixRainConfig::new(0.2, f32::INFINITY, 20, 0),
        MatrixRainConfig::new(-0.01, 1.0, 20, 0),
        MatrixRainConfig::new(1.01, 1.0, 20, 0),
        MatrixRainConfig::new(0.2, -0.01, 20, 0),
        MatrixRainConfig::new(0.2, 10.01, 20, 0),
        MatrixRainConfig::new(0.2, 1.0, 0, 0),
        MatrixRainConfig::new(0.2, 1.0, 201, 0),
        MatrixRainConfig::from_hex_rgba(0.2, 1.0, 20, "#00ff66"),
        MatrixRainConfig::from_hex_rgba(0.2, 1.0, 20, "#00ff66gg"),
        MatrixRainConfig::from_hex_rgba(0.2, 1.0, 20, "#+00ff66f"),
    ] {
        assert!(matches!(
            invalid,
            Err(ascii_scene::Error::Malformed(
                MalformedReason::InvalidConfiguration
            ))
        ));
    }
}

#[test]
fn fixed_seed_and_timeline_reproduce_matrix_cells_and_stay_in_grid() {
    let glyphs = table();
    let dimensions = SceneDimensions::new(32, 16).unwrap();
    let config = MatrixRainConfig::ambient();
    let mut first = runtime(0x153, dimensions, config, &glyphs);
    let mut second = runtime(0x153, dimensions, config, &glyphs);
    let snapshots = ascii_scene::ApprovedSnapshots::empty();

    for _ in 0..600 {
        first
            .advance(Duration::from_nanos(16_666_667), &snapshots)
            .unwrap();
        second
            .advance(Duration::from_nanos(16_666_667), &snapshots)
            .unwrap();
    }

    assert_eq!(first.frame().len(), dimensions.cell_count());
    assert_eq!(first.frame(), second.frame());
    assert_eq!(frame_hash(first.frame()), frame_hash(second.frame()));
    assert_eq!(first.simulation_step_count(), 600);
    assert_eq!(
        *glyphs.fingerprint(),
        [
            0x6c, 0x6a, 0xbc, 0x84, 0xe1, 0x24, 0x64, 0x19, 0xc3, 0x54, 0x5d, 0x76, 0xb4, 0x44,
            0x87, 0xfd, 0x28, 0xb2, 0x3c, 0xb4, 0xe4, 0xc6, 0xe6, 0x14, 0x06, 0xaf, 0x16, 0xe7,
            0xa8, 0x7b, 0x42, 0xf4,
        ]
    );
    assert_eq!(
        glyphs
            .glyphs()
            .iter()
            .map(|glyph| glyph.character())
            .collect::<Vec<_>>(),
        [' ', 'A', 'B']
    );
    assert_eq!(first.frame(), reference_frame(32, 16, config, 600));
    assert_eq!(frame_hash(first.frame()), 0xb332_3a37_2f4a_bb0f);
    eprintln!(
        "matrix-fixture seed=0x0153 steps=600 font_fingerprint={:02x?} cell_fnv1a={:016x}",
        glyphs.fingerprint(),
        frame_hash(first.frame())
    );

    let edge_dimensions = SceneDimensions::new(1, 1).unwrap();
    let edge_config = MatrixRainConfig::new(1.0, 10.0, 200, 0).unwrap();
    let mut bounded = runtime(1, edge_dimensions, edge_config, &glyphs);
    let mut bounded_replay = runtime(1, edge_dimensions, edge_config, &glyphs);
    for _ in 0..600 {
        bounded
            .advance(Duration::from_nanos(16_666_667), &snapshots)
            .unwrap();
        bounded_replay
            .advance(Duration::from_nanos(16_666_667), &snapshots)
            .unwrap();
        assert_eq!(bounded.frame(), bounded_replay.frame());
        assert_eq!(bounded.frame().len(), edge_dimensions.cell_count());
    }
}

#[test]
fn trail_endpoints_clip_each_column_without_reordering_glyphs() {
    let glyphs = table();
    let glyph_count = glyphs.glyphs().len() as u32;
    let dimensions = SceneDimensions::new(32, 16).unwrap();
    let metadata = FrameMetadata::new(GlyphTableId::new(*glyphs.fingerprint()), 0, 1, 0, 16_667);
    let budget = Budget::new(1_000_000, 0, 1_000_000);
    let token = CancellationToken::new();
    let snapshots = ascii_scene::ApprovedSnapshots::empty();

    for trail_cells in [1, 200] {
        let config = MatrixRainConfig::new(1.0, 10.0, trail_cells, 0x00ff_66ff).unwrap();
        let mut scene = runtime(0x0153, dimensions, config, &glyphs);
        let mut previous_offsets = [None; 32];
        let mut reached = [false; 32];
        let mut longest = 0;
        for _ in 0..600 {
            scene
                .advance(Duration::from_nanos(16_666_667), &snapshots)
                .unwrap();
            let frame = scene.render_ascii_frame(metadata, &budget, &token).unwrap();
            for (column, last_offset) in previous_offsets.iter_mut().enumerate() {
                let mut offset = None;
                let mut last_row = None;
                let mut length = 0;
                for (row, cell) in frame.cells().iter().skip(column).step_by(32).enumerate() {
                    if cell.fg_srgba8()[3] == 0 {
                        continue;
                    }
                    let glyph_offset =
                        (cell.glyph() + glyph_count - row as u32 % glyph_count) % glyph_count;
                    assert_eq!(*offset.get_or_insert(glyph_offset), glyph_offset);
                    if let Some(previous_row) = last_row {
                        assert_eq!(row, previous_row + 1);
                    }
                    last_row = Some(row);
                    length += 1;
                }
                if let (Some(previous), Some(current)) = (*last_offset, offset) {
                    assert_eq!(
                        previous, current,
                        "column {column} changed before recycling"
                    );
                }
                *last_offset = offset;
                reached[column] |= offset.is_some();
                longest = longest.max(length);
            }
        }
        assert!(reached.into_iter().all(|visible| visible));
        assert_eq!(longest, u32::from(trail_cells).min(dimensions.rows()));
    }
}

#[test]
fn each_preset_replays_a_bounded_600_step_timeline_without_feed() {
    let glyphs = table();
    let dimensions = SceneDimensions::new(32, 16).unwrap();
    let snapshots = ascii_scene::ApprovedSnapshots::empty();

    let expected_hashes = [
        0xb332_3a37_2f4a_bb0f,
        0x49ce_4399_aa85_be89,
        0x6d18_0171_bde3_4b25,
    ];
    for (preset, expected_hash) in MATRIX_RAIN_PRESETS.iter().zip(expected_hashes) {
        let mut first = runtime(0x0153, dimensions, preset.config, &glyphs);
        let mut second = runtime(0x0153, dimensions, preset.config, &glyphs);
        let estimate = first.resource_estimate();
        assert!(estimate.total_bytes() <= 1_048_576);
        assert!(estimate.work_units() <= 1_000_000);

        for _ in 0..600 {
            first
                .advance(Duration::from_nanos(16_666_667), &snapshots)
                .unwrap();
            second
                .advance(Duration::from_nanos(16_666_667), &snapshots)
                .unwrap();
            assert_eq!(first.frame(), second.frame(), "preset {}", preset.name);
            assert_eq!(first.frame().len(), dimensions.cell_count());
        }

        let reference = reference_frame(32, 16, preset.config, 600);
        assert_eq!(first.frame(), reference, "preset {}", preset.name);
        assert_eq!(
            frame_hash(&reference),
            expected_hash,
            "reference {}",
            preset.name
        );
        assert_eq!(
            frame_hash(first.frame()),
            expected_hash,
            "preset {}",
            preset.name
        );
        if preset.motion == ascii_scene::PresetMotion::Static {
            assert_eq!(first.simulation_step_count(), 0);
        } else {
            assert_eq!(first.simulation_step_count(), 600);
        }
    }
}

#[test]
fn export_replays_matrix_rain_with_pinned_identity_seed_settings_and_inputs() {
    let glyphs = table();
    let dimensions = SceneDimensions::new(32, 16).unwrap();
    let parameters = SceneParameters::new(0x0153, 1.0, 0, 60, true).unwrap();
    let settings_fingerprint = [0xa5; 32];
    let font_identity = *glyphs.fingerprint();
    let make_export = || {
        ExportContext::new(
            parameters,
            1_735_689_600_000,
            settings_fingerprint,
            font_identity,
            ExportSignalTrack::IdleFallback,
        )
        .unwrap()
        .execute_frame_with(
            dimensions,
            600,
            &SceneResourceBudget::default(),
            MatrixRainGenerator::new("matrix", MatrixRainConfig::ambient(), &glyphs),
        )
        .unwrap()
    };

    let first = make_export();
    let second = make_export();
    assert_eq!(first.cells(), second.cells());
    assert_eq!(
        first.cells(),
        reference_frame(32, 16, MatrixRainConfig::ambient(), 600)
    );
    assert_eq!(frame_hash(first.cells()), 0xb332_3a37_2f4a_bb0f);
    assert_eq!(first.parameters(), parameters);
    assert_eq!(first.seed_le_bytes(), 0x0153_u32.to_le_bytes());
    assert_eq!(first.selected_start_timestamp_unix_ms(), 1_735_689_600_000);
    assert_eq!(first.settings_fingerprint(), settings_fingerprint);
    assert_eq!(first.font_identity(), font_identity);
    assert_eq!(first.generator_descriptor().id, "builtin.matrix-rain");
    assert_eq!(first.generator_descriptor().version, 2);
    assert_eq!(first.generator_descriptor().parameter_schema_version, 1);
    assert_eq!(first.step_index(), 600);
    assert!(matches!(
        first.signal_track(),
        ExportSignalTrack::IdleFallback
    ));
}

#[test]
fn offline_replay_and_live_time_scale_agree_at_the_same_fixed_step() {
    let glyphs = table();
    let dimensions = SceneDimensions::new(320, 48).unwrap();
    let snapshots = ascii_scene::ApprovedSnapshots::empty();
    let budget = SceneResourceBudget::default();

    for preset in MATRIX_RAIN_PRESETS {
        let generator = || MatrixRainGenerator::new("matrix", preset.config, &glyphs);
        let parameters = SceneParameters::new(0x0153, 2.0, 2_000, 60, true).unwrap();
        let mut normal = runtime(0x0153, dimensions, preset.config, &glyphs);
        let mut fast = SceneRuntime::try_new(parameters, dimensions, generator(), &budget).unwrap();
        for _ in 0..300 {
            let elapsed = Duration::from_nanos(16_666_667);
            normal.advance(elapsed, &snapshots).unwrap();
            normal.advance(elapsed, &snapshots).unwrap();
            fast.advance(elapsed, &snapshots).unwrap();
        }
        assert_eq!(normal.simulation_step_count(), fast.simulation_step_count());
        assert_eq!(normal.frame(), fast.frame(), "preset {}", preset.name);

        let export = ExportContext::new(
            parameters,
            0,
            [0; 32],
            *glyphs.fingerprint(),
            ExportSignalTrack::IdleFallback,
        )
        .unwrap();
        let offline = export
            .execute_frame_with(dimensions, 600, &budget, generator())
            .unwrap();
        assert_eq!(offline.cells(), normal.frame(), "preset {}", preset.name);

        if preset.config.speed_q16() != 0 {
            let before = budget.reserved_bytes();
            assert!(matches!(
                export.execute_frame_with(dimensions, 3_600, &budget, generator()),
                Err(Error::BudgetExceeded(BudgetKind::WorkUnits))
            ));
            assert_eq!(budget.reserved_bytes(), before);
        }
    }
}

#[test]
fn low_speed_accumulates_at_120hz_and_scaled_live_matches_export() {
    let glyphs = table();
    let dimensions = SceneDimensions::new(1, 1).unwrap();
    let config = MatrixRainConfig::new(1.0, 0.001, 1, 0x1234_5680).unwrap();
    assert_eq!(config.speed_q16(), 66);
    let parameters = SceneParameters::new(0x153, 2.0, 0, 120, true).unwrap();
    let budget = SceneResourceBudget::default();
    let mut live = SceneRuntime::try_new(
        parameters,
        dimensions,
        MatrixRainGenerator::new("matrix", config, &glyphs),
        &budget,
    )
    .unwrap();
    let metadata = FrameMetadata::new(GlyphTableId::new(*glyphs.fingerprint()), 0, 1, 0, 16_667);
    let output_budget = Budget::new(1_000_000, 0, 1_000_000);
    let token = CancellationToken::new();
    let initial = live
        .render_ascii_frame(metadata, &output_budget, &token)
        .unwrap();
    for _ in 0..30_000 {
        live.advance(Duration::from_nanos(16_666_667), &Default::default())
            .unwrap();
    }
    assert_eq!(live.simulation_step_count(), 120_000);
    let final_frame = live
        .render_ascii_frame(metadata, &output_budget, &token)
        .unwrap();
    // 120,000 steps at 66 Q16 units/second move 66,000 Q16 units: just over one cell.
    assert_ne!(initial.cells(), final_frame.cells());
    let offline = ExportContext::new(
        parameters,
        0,
        [0; 32],
        *glyphs.fingerprint(),
        ExportSignalTrack::IdleFallback,
    )
    .unwrap()
    .execute_frame_with(
        dimensions,
        120_000,
        &budget,
        MatrixRainGenerator::new("matrix", config, &glyphs),
    )
    .unwrap();
    assert_eq!(offline.generator_descriptor().version, 2);
    assert_eq!(
        offline
            .render_ascii_frame(metadata, &output_budget, &token)
            .unwrap(),
        final_frame
    );
}

#[test]
fn density_zero_and_static_speed_have_no_stream_or_evolution() {
    let glyphs = table();
    let dimensions = SceneDimensions::new(16, 8).unwrap();
    let snapshots = ascii_scene::ApprovedSnapshots::empty();
    let mut empty = runtime(
        99,
        dimensions,
        MatrixRainConfig::new(0.0, 5.0, 20, 0).unwrap(),
        &glyphs,
    );
    assert!(empty.frame().iter().all(|cell| *cell == ' '));
    assert_eq!(empty.resource_estimate().generator_scratch_bytes(), 0);
    let report = empty.advance(Duration::from_secs(60), &snapshots).unwrap();
    assert_eq!(report.simulation_steps(), 0);
    assert!(!report.output_refreshed());
    assert_eq!(empty.simulation_step_count(), 0);

    let mut static_scene = runtime(99, dimensions, MatrixRainConfig::static_motion(), &glyphs);
    let initial = static_scene.frame().to_vec();
    let report = static_scene
        .advance(Duration::from_secs(60), &snapshots)
        .unwrap();
    assert_eq!(report.simulation_steps(), 0);
    assert!(!report.output_refreshed());
    assert_eq!(static_scene.simulation_step_count(), 0);
    assert_eq!(static_scene.frame(), initial);
}

#[test]
fn static_and_reduced_motion_keep_the_colored_output_frozen() {
    let glyphs = table();
    let dimensions = SceneDimensions::new(32, 16).unwrap();
    let metadata = FrameMetadata::new(GlyphTableId::new(*glyphs.fingerprint()), 0, 1, 0, 16_667);
    let budget = Budget::new(1_000_000, 0, 1_000_000);
    let token = CancellationToken::new();
    let snapshots = ascii_scene::ApprovedSnapshots::empty();
    for (config, background_motion) in [
        (MatrixRainConfig::static_motion(), true),
        (MatrixRainConfig::ambient(), false),
    ] {
        let parameters = SceneParameters::new(0x0153, 1.0, 0, 60, background_motion).unwrap();
        let generator = || MatrixRainGenerator::new("matrix", config, &glyphs);
        let resources = SceneResourceBudget::default();
        let mut scene =
            SceneRuntime::try_new(parameters, dimensions, generator(), &resources).unwrap();
        let initial = scene.render_ascii_frame(metadata, &budget, &token).unwrap();
        for _ in 0..600 {
            let report = scene
                .advance(Duration::from_nanos(16_666_667), &snapshots)
                .unwrap();
            assert_eq!(report.simulation_steps(), 0);
            assert!(!report.output_refreshed());
        }
        assert_eq!(
            scene.render_ascii_frame(metadata, &budget, &token).unwrap(),
            initial
        );
        let offline = ExportContext::new(
            parameters,
            0,
            [0; 32],
            *glyphs.fingerprint(),
            ExportSignalTrack::IdleFallback,
        )
        .unwrap()
        .execute_frame_with(dimensions, 600, &resources, generator())
        .unwrap();
        assert_eq!(
            offline
                .render_ascii_frame(metadata, &budget, &token)
                .unwrap(),
            initial
        );
    }
}

#[test]
fn runtime_and_offline_export_deliver_exact_color_and_glyphs_to_the_frame_consumer() {
    let glyphs = table();
    let dimensions = SceneDimensions::new(32, 16).unwrap();
    let config = MatrixRainConfig::from_hex_rgba(0.2, 0.5, 20, "#129A3580").unwrap();
    let mut scene = runtime(0x0153, dimensions, config, &glyphs);
    let snapshots = ascii_scene::ApprovedSnapshots::empty();
    for _ in 0..600 {
        scene
            .advance(Duration::from_nanos(16_666_667), &snapshots)
            .unwrap();
    }

    let table_id = GlyphTableId::new(*glyphs.fingerprint());
    let metadata = FrameMetadata::new(table_id, 600, 42, 10_000_000, 16_667);
    let budget = Budget::new(1_000_000, 0, 1_000_000);
    let token = CancellationToken::new();
    let frame = scene.render_ascii_frame(metadata, &budget, &token).unwrap();
    assert_eq!(frame.size(), dimensions.grid_size());
    assert_eq!(frame.metadata(), metadata);
    assert_eq!(scene.simulation_step_count(), 600);
    assert_eq!(frame_hash(scene.frame()), 0xb332_3a37_2f4a_bb0f);

    let mut painted = 0;
    for (cell, &character) in frame.cells().iter().zip(scene.frame()) {
        assert_eq!(cell.bg_srgba8(), [0; 4]);
        if cell.fg_srgba8() == [0; 4] {
            assert_eq!(character, ' ');
        } else {
            assert_eq!(cell.fg_srgba8(), [0x12, 0x9a, 0x35, 0x80]);
            assert_eq!(
                glyphs.glyphs()[cell.glyph() as usize].character(),
                character
            );
            painted += 1;
        }
    }
    assert!((1..dimensions.cell_count()).contains(&painted));

    let exported = ExportContext::new(
        scene.parameters(),
        1_735_689_600_000,
        [0xa5; 32],
        *glyphs.fingerprint(),
        ExportSignalTrack::IdleFallback,
    )
    .unwrap()
    .execute_frame_with(
        dimensions,
        600,
        &SceneResourceBudget::default(),
        MatrixRainGenerator::new("matrix", config, &glyphs),
    )
    .unwrap();
    assert_eq!(exported.cells(), scene.frame());
    assert_eq!(
        exported
            .render_ascii_frame(metadata, &budget, &token)
            .unwrap(),
        frame
    );
}

#[test]
fn colored_snapshot_checks_font_binding_budget_and_cancellation() {
    let glyphs = table();
    let dimensions = SceneDimensions::new(2, 2).unwrap();
    let config = MatrixRainConfig::ambient();
    let scene = runtime(0x0153, dimensions, config, &glyphs);
    let budget = Budget::new(1_000_000, 0, 1_000_000);
    let token = CancellationToken::new();
    let table_id = GlyphTableId::new(*glyphs.fingerprint());
    let metadata = FrameMetadata::new(table_id, 0, 1, 0, 16_667);
    let other_id = GlyphTableId::new([0; 32]);
    let wrong_metadata = FrameMetadata::new(other_id, 0, 1, 0, 16_667);
    let mismatch = Error::Malformed(MalformedReason::GlyphTableMismatch);

    assert_eq!(
        scene.render_ascii_frame(wrong_metadata, &budget, &token),
        Err(mismatch)
    );
    assert_eq!(
        scene.render_ascii_frame(metadata, &Budget::new(1, 0, 1_000_000), &token),
        Err(Error::BudgetExceeded(BudgetKind::FrameBytes))
    );
    assert_eq!(
        scene.render_ascii_frame(metadata, &Budget::new(1_000_000, 0, 8), &token),
        Err(Error::BudgetExceeded(BudgetKind::WorkUnits))
    );

    let exported = ExportContext::new(
        scene.parameters(),
        0,
        [0; 32],
        *other_id.as_bytes(),
        ExportSignalTrack::IdleFallback,
    )
    .unwrap()
    .execute_frame_with(
        dimensions,
        0,
        &SceneResourceBudget::default(),
        MatrixRainGenerator::new("matrix", config, &glyphs),
    )
    .unwrap();
    assert_eq!(
        exported.render_ascii_frame(metadata, &budget, &token),
        Err(mismatch)
    );
    assert_eq!(
        exported.render_ascii_frame(wrong_metadata, &budget, &token),
        Err(mismatch)
    );

    token.cancel();
    assert_eq!(
        scene.render_ascii_frame(metadata, &budget, &token),
        Err(Error::Cancelled)
    );
}

#[test]
fn matrix_export_replays_pointer_parting_but_rejects_button_tracks() {
    // MON-004: the rain parts around a consented pointer, so pointer-position tracks are a
    // supported signal; pointer buttons still have no reaction operator.
    let glyphs = table();
    let dimensions = SceneDimensions::new(2, 2).unwrap();
    let parameters = SceneParameters::new(0x0153, 1.0, 0, 60, true).unwrap();
    let export = |kind| {
        let events = [RecordedEvent::new(1, kind)];
        ExportContext::new(
            parameters,
            0,
            [0; 32],
            *glyphs.fingerprint(),
            ExportSignalTrack::Recorded(&events),
        )
        .unwrap()
        .execute_frame_with(
            dimensions,
            1,
            &SceneResourceBudget::default(),
            MatrixRainGenerator::new("matrix", MatrixRainConfig::ambient(), &glyphs),
        )
        .map(|frame| frame.cells().to_vec())
    };
    assert!(
        export(RecordedEventKind::PointerPosition(NormalizedPoint::new(
            32_768, 32_768
        )))
        .is_ok()
    );
    assert!(matches!(
        export(RecordedEventKind::PointerButton {
            button: 1,
            pressed: true,
        }),
        Err(Error::Malformed(MalformedReason::InvalidConfiguration))
    ));
}

#[test]
#[ignore = "opt-in 27-case performance measurement"]
fn benchmark_nine_dimension_rate_cases_for_each_preset() {
    let glyphs = table();
    let snapshots = ascii_scene::ApprovedSnapshots::empty();
    // Expected v2 hashes derived from the independent absolute-time reference.
    let cases = [
        (
            160,
            [
                0x2bf5_ac7d_271f_c735,
                0x38f3_c28a_a199_9bd8,
                0x8e2e_4391_81b3_7b25,
            ],
        ),
        (
            240,
            [
                0xd0d3_9500_8526_51ca,
                0x0065_d61b_9eb1_3bdb,
                0x09af_572b_2457_f63a,
            ],
        ),
        (
            320,
            [
                0x062d_11a0_4e8e_7534,
                0xcc0f_295e_9216_4ff9,
                0x67ed_6832_8cbb_8e3a,
            ],
        ),
    ];
    eprintln!(
        "preset,columns,fps,sim_p50_ns,sim_p95_ns,sim_p99_ns,declared_state_bytes,work_units,sim_steps"
    );

    for (columns, hashes) in cases {
        for fps in [20_u32, 30, 60] {
            let frames = fps * 60;
            let total_ns = 60_000_000_000_u64;
            let base_ns = total_ns / u64::from(frames);
            let extra_ns = total_ns % u64::from(frames);
            for (preset, expected_hash) in MATRIX_RAIN_PRESETS.iter().zip(hashes) {
                let dimensions = SceneDimensions::new(columns, 48).unwrap();
                let mut scene = runtime(0x153, dimensions, preset.config, &glyphs);
                let estimate = scene.resource_estimate();
                let declared_state_bytes = estimate.total_bytes();
                let work_units = estimate.work_units();
                assert!(declared_state_bytes <= 1_048_576);
                assert!(work_units <= 1_000_000);
                assert!(scene.frame().len() <= dimensions.cell_count());
                let mut samples = Vec::new();
                samples.try_reserve_exact(frames as usize).unwrap();
                for frame_index in 0..frames {
                    let elapsed_ns = base_ns + u64::from(u64::from(frame_index) < extra_ns);
                    let started = Instant::now();
                    let report = scene
                        .advance(Duration::from_nanos(elapsed_ns), &snapshots)
                        .unwrap();
                    samples.push(started.elapsed().as_nanos());
                    assert!(report.simulation_steps() <= 8);
                    assert!(scene.frame().len() <= dimensions.cell_count());
                }
                let sim_steps = scene.simulation_step_count();
                let preset_name = preset.name;
                let expected_steps = if preset.config.speed_q16() == 0 {
                    0
                } else {
                    3_600
                };
                assert_eq!(
                    sim_steps, expected_steps,
                    "{preset_name} at {columns}/{fps}"
                );
                let reference = reference_frame(columns, 48, preset.config, expected_steps);
                assert_eq!(scene.frame(), reference, "{preset_name} at {columns}/{fps}");
                assert_eq!(frame_hash(&reference), expected_hash);
                assert_eq!(
                    frame_hash(scene.frame()),
                    expected_hash,
                    "{preset_name} at {columns}/{fps}"
                );
                let p50 = percentile(&mut samples, 50);
                let p95 = percentile(&mut samples, 95);
                let p99 = percentile(&mut samples, 99);
                eprintln!(
                    "{preset_name},{columns},{fps},{p50},{p95},{p99},{declared_state_bytes},{work_units},{sim_steps}"
                );
            }
        }
    }
}

/// Deterministic generator for responsive property tests (MON-004); no external crates.
struct Lcg(u64);

impl Lcg {
    fn unit(&mut self) -> f64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 11) as f64 / (1_u64 << 53) as f64
    }
}

/// A random hosted grid: viewports from 640x480-class to 7680x4320-class, aspects 9:21 to 32:9,
/// DPI 100-300%, with an 8x16 logical cell scaled uniformly until at most `max_cells` cells.
fn random_hosted_dimensions(random: &mut Lcg, max_cells: u32) -> ascii_scene::SceneDimensions {
    let aspect = ((9.0_f64 / 21.0).ln()
        + random.unit() * ((32.0_f64 / 9.0).ln() - (9.0_f64 / 21.0).ln()))
    .exp();
    let long = 640.0 + random.unit() * (7_680.0 - 640.0);
    let (width, height) = if aspect >= 1.0 {
        (long, (long / aspect).max(240.0))
    } else {
        ((long * aspect).max(240.0), long)
    };
    let scale = 100 + (random.unit() * 200.0) as u16;
    let mut cell = (
        8.0 * f64::from(scale) / 100.0,
        16.0 * f64::from(scale) / 100.0,
    );
    let grid = |cell: (f64, f64)| {
        (
            ((width / cell.0) as u32).clamp(1, 1_024),
            ((height / cell.1) as u32).clamp(1, 1_024),
        )
    };
    while grid(cell).0 * grid(cell).1 > max_cells {
        cell = (cell.0 * 1.1, cell.1 * 1.1);
    }
    let (columns, rows) = grid(cell);
    let viewport = ascii_scene::SceneViewport::new(width as u32, height as u32)
        .unwrap()
        .with_scale_percent(scale)
        .unwrap();
    ascii_scene::SceneDimensions::new(columns, rows)
        .unwrap()
        .with_viewport(viewport)
        .unwrap()
}

/// Physical cell pitch `(width, height)` of a hosted grid.
fn cell_pitch(dimensions: ascii_scene::SceneDimensions) -> (f64, f64) {
    let viewport = dimensions.viewport().unwrap();
    (
        f64::from(viewport.width_px()) / f64::from(dimensions.columns()),
        f64::from(viewport.height_px()) / f64::from(dimensions.rows()),
    )
}

fn pointer_snapshots(point: NormalizedPoint) -> ascii_scene::ApprovedSnapshots<'static> {
    ascii_scene::ApprovedSnapshots::filter(
        ascii_scene::SnapshotCapabilities::new(true, false, false, false),
        ascii_scene::SnapshotCandidates::new(Some(point), None, None, None),
    )
}

fn advance_steps(
    scene: &mut SceneRuntime<MatrixRainGenerator<'_>>,
    steps: u32,
    snapshots: &ascii_scene::ApprovedSnapshots<'_>,
) {
    for _ in 0..steps {
        scene
            .advance(Duration::from_nanos(16_666_667), snapshots)
            .unwrap();
    }
}

#[test]
fn rain_parts_in_a_physical_circle_around_the_pointer_on_any_viewport() {
    let glyphs = table();
    let config = MatrixRainConfig::new(1.0, 10.0, 200, 0x00ff_66ff).unwrap();
    let mut random = Lcg(0x03a7_41c5);
    let empty = ascii_scene::ApprovedSnapshots::empty();
    let mut cleared = 0;
    for case in 0..32 {
        let dimensions = random_hosted_dimensions(&mut random, 12_000);
        let viewport = dimensions.viewport().unwrap();
        let (width, height) = (
            f64::from(viewport.width_px()),
            f64::from(viewport.height_px()),
        );
        let point = NormalizedPoint::new(
            (random.unit() * 65_535.0) as u16,
            (random.unit() * 65_535.0) as u16,
        );
        let mut base = runtime(0x0153, dimensions, config, &glyphs);
        let mut parted = runtime(0x0153, dimensions, config, &glyphs);
        advance_steps(&mut base, 60, &empty);
        advance_steps(&mut parted, 60, &pointer_snapshots(point));
        let radius = width.min(height) * 0.06;
        let pointer_x = (f64::from(point.x_q16()) + 0.5) / 65_536.0 * width;
        let pointer_y = (f64::from(point.y_q16()) + 0.5) / 65_536.0 * height;
        let (cell_w, cell_h) = cell_pitch(dimensions);
        let columns = dimensions.columns() as usize;
        for (index, (&before, &after)) in base.frame().iter().zip(parted.frame()).enumerate() {
            let dx = ((index % columns) as f64 + 0.5) * cell_w - pointer_x;
            let dy = ((index / columns) as f64 + 0.5) * cell_h - pointer_y;
            let distance = (dx * dx + dy * dy).sqrt();
            // Exactly the cells whose physical centre lies inside the 6vmin circle change.
            if distance < radius * 0.999 {
                assert_eq!(after, ' ', "case {case}: cell inside the clearing");
                cleared += usize::from(before != ' ');
            } else if distance > radius * 1.001 {
                assert_eq!(after, before, "case {case}: cell outside the clearing");
            }
        }
        // The clearing closes once the pointer leaves; streams never stopped falling.
        advance_steps(&mut base, 30, &empty);
        advance_steps(&mut parted, 30, &empty);
        assert_eq!(base.frame(), parted.frame(), "case {case}: clearing closed");
    }
    assert!(
        cleared > 20,
        "the clearing removed only {cleared} rain cells"
    );
}

#[test]
fn trail_fade_changes_only_colours_and_keeps_the_head_brightest() {
    let glyphs = table();
    let dimensions = SceneDimensions::new(40, 30).unwrap();
    let plain_config = MatrixRainConfig::new(1.0, 10.0, 20, 0x00ff_66ff).unwrap();
    let faded_config = plain_config.with_trail_fade(true);
    assert!(faded_config.trail_fade() && !plain_config.trail_fade());
    let mut plain = runtime(0x0153, dimensions, plain_config, &glyphs);
    let mut faded = runtime(0x0153, dimensions, faded_config, &glyphs);
    let empty = ascii_scene::ApprovedSnapshots::empty();
    advance_steps(&mut plain, 90, &empty);
    advance_steps(&mut faded, 90, &empty);
    assert_eq!(plain.frame(), faded.frame());
    let metadata = FrameMetadata::new(GlyphTableId::new(*glyphs.fingerprint()), 1, 1, 0, 16_667);
    let budget = Budget::new(1_000_000, 0, 1_000_000);
    let token = CancellationToken::new();
    let plain = plain.render_ascii_frame(metadata, &budget, &token).unwrap();
    let faded = faded.render_ascii_frame(metadata, &budget, &token).unwrap();
    let mut differing = 0;
    for (a, b) in plain.cells().iter().zip(faded.cells()) {
        assert_eq!(a.glyph(), b.glyph());
        differing += usize::from(a.fg_srgba8() != b.fg_srgba8());
    }
    assert!(differing > 0);
    let brightest = faded
        .cells()
        .iter()
        .map(|cell| u32::from(cell.fg_srgba8()[0]))
        .max()
        .unwrap();
    assert!(brightest > 0x80, "heads are lifted toward white");
}
