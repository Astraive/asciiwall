#[path = "support/generated_viewports.rs"]
mod viewports;

use std::time::{Duration, Instant};

#[allow(dead_code)]
mod synthetic_font {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../ascii-convert/tests/support/synthetic_font.rs"
    ));
}
use ascii_convert::{GlyphConfig, GlyphRepertoire, build_glyph_table};
use ascii_core::{
    AsciiCell, Budget, BudgetKind, CancellationToken, Error, FrameMetadata, GlyphTableId,
    MalformedReason, validate_frame,
};
use ascii_scene::{
    ApprovedSnapshots, ExportContext, ExportSignalTrack, NOISE_ALGORITHM, NOISE_FIELD_DESCRIPTOR,
    NOISE_FIELD_PRESETS, NoiseFieldConfig, NoiseFieldGenerator, NormalizedPoint, SceneDimensions,
    SceneParameters, SceneResourceBudget, SceneRuntime, SnapshotCandidates, SnapshotCapabilities,
    TerrainControls,
};
fn fixture() -> ascii_convert::GlyphTable {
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
fn hash(cells: &[char]) -> u64 {
    cells.iter().fold(0xcbf2_9ce4_8422_2325, |h, c| {
        (h ^ u64::from(*c as u32)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

fn config_hash(config: NoiseFieldConfig) -> u64 {
    [config.scale_q16(), config.speed_q16(), config.color_rgba()]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .fold(0xcbf2_9ce4_8422_2325, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
        })
}

fn benchmark_settings_hash(
    preset: &ascii_scene::NoiseFieldPresetDescriptor,
    seed: u32,
    columns: u32,
    rows: u32,
    fps: u32,
) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in preset
        .name
        .bytes()
        .chain([u8::from(preset.terrain.is_some())])
        .chain(preset.config.scale_q16().to_le_bytes())
        .chain(preset.config.speed_q16().to_le_bytes())
        .chain(preset.config.color_rgba().to_le_bytes())
        .chain(preset.terrain.map_or([0; 9], |terrain| {
            let mut values = [0; 9];
            values[0..4].copy_from_slice(&terrain.contour_spacing_q16().to_le_bytes());
            values[4..8].copy_from_slice(&terrain.seed().to_le_bytes());
            values[8] = u8::from(terrain.parallax());
            values
        }))
        .chain(seed.to_le_bytes())
        .chain(columns.to_le_bytes())
        .chain(rows.to_le_bytes())
        .chain(fps.to_le_bytes())
        .chain(60_u16.to_le_bytes())
        .chain([u8::from(preset.config.speed_q16() == 0)])
    {
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn fixture_hash(glyphs: &ascii_convert::GlyphTable) -> String {
    use std::fmt::Write as _;
    let mut hash = String::with_capacity(glyphs.fingerprint().len() * 2);
    for byte in glyphs.fingerprint() {
        write!(&mut hash, "{byte:02x}").unwrap();
    }
    hash
}
fn render(
    seed: u32,
    config: NoiseFieldConfig,
    terrain: Option<TerrainControls>,
    dimensions: SceneDimensions,
) -> Vec<char> {
    let table = fixture();
    let params = SceneParameters::new(seed, 1.0, 0, 60, true).unwrap();
    let mut generator = NoiseFieldGenerator::new(&table, config);
    if let Some(t) = terrain {
        generator = generator.with_terrain_controls(t);
    }
    let mut runtime = SceneRuntime::try_new(
        params,
        dimensions,
        generator,
        &SceneResourceBudget::default(),
    )
    .unwrap();
    let snapshots = ApprovedSnapshots::empty();
    for _ in 0..600 {
        runtime
            .advance(std::time::Duration::from_nanos(16_666_667), &snapshots)
            .unwrap();
    }
    runtime.frame().to_vec()
}
// Independent, deliberately direct implementation of the v3 field specification.
// Seed derivation and glyph ordering are SCN-001/FNT inputs, not noise internals.
fn reference_preset_cells(config: NoiseFieldConfig, terrain: Option<TerrainControls>) -> Vec<char> {
    fn lattice(seed: u64, x: u16, y: u16) -> i64 {
        let mut value = seed
            ^ u64::from(x).wrapping_mul(0x9e37_79b9_7f4a_7c15)
            ^ u64::from(y).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((value ^ (value >> 31)) >> 48) as i64
    }
    fn weight(fraction: u16) -> i64 {
        let f = i64::from(fraction);
        let square = f * f / 65_535;
        square * (3 * 65_535 - 2 * f) / 65_535
    }
    fn interpolate(left: i64, right: i64, fraction: u16) -> i64 {
        left + (right - left) * weight(fraction) / 65_535
    }
    // Exact boundary vectors, independently derived from the integer formulas.
    assert_eq!(lattice(0, 0, 0), 0);
    assert_eq!(weight(0), 0);
    assert_eq!(weight(32_768), 32_767);
    assert_eq!(weight(u16::MAX), 65_535);
    assert_eq!(interpolate(100, 500, 0), 100);
    assert_eq!(interpolate(100, 500, u16::MAX), 500);
    assert_eq!(interpolate(0, 65_535, 32_768), 32_767);
    assert_eq!(u16::MAX.wrapping_add(1), 0);

    let node = "builtin.noise-field.default";
    let seed = match terrain {
        Some(controls) => {
            ascii_scene::derive_effect_seed(1, node, "terrain").unwrap()
                ^ u64::from(controls.seed())
        }
        None => ascii_scene::derive_node_seed(1, node).unwrap(),
    };
    let table = fixture();
    assert_eq!(
        fixture_hash(&table),
        "6c6abc84e1246419c3545d76b44487fd28b23cb4e4c6e61406af16e7a87b42f4"
    );
    let glyphs = [' ', 'A', 'B'];
    assert_eq!(
        table
            .glyphs()
            .iter()
            .map(|glyph| glyph.character())
            .collect::<Vec<_>>(),
        glyphs
    );
    let phase = 600_u64 * u64::from(config.speed_q16()) / 60;
    let mut cells = Vec::with_capacity(32 * 16);
    for row in 0_u64..16 {
        for column in 0_u64..32 {
            let x = (column * (1_u64 << 32) / u64::from(config.scale_q16())) as u32;
            let y = ((row * (1_u64 << 32) / u64::from(config.scale_q16())) as u32)
                .wrapping_add(phase as u32);
            let x0 = (x >> 16) as u16;
            let y0 = (y >> 16) as u16;
            let top = interpolate(
                lattice(seed, x0, y0),
                lattice(seed, x0.wrapping_add(1), y0),
                x as u16,
            );
            let bottom = interpolate(
                lattice(seed, x0, y0.wrapping_add(1)),
                lattice(seed, x0.wrapping_add(1), y0.wrapping_add(1)),
                x as u16,
            );
            let value = interpolate(top, bottom, y as u16) as u32;
            let index = match terrain {
                Some(controls)
                    if value % controls.contour_spacing_q16()
                        < controls.contour_spacing_q16().min(1_311) =>
                {
                    0
                }
                _ => value as usize * (glyphs.len() - 1) / 65_535,
            };
            cells.push(glyphs[index]);
        }
    }
    cells
}
#[test]
fn seeded_presets_repeat_and_parameters_stay_exact_v1() {
    assert!(NOISE_ALGORITHM.contains("v3"));
    assert_eq!(
        NOISE_FIELD_DESCRIPTOR
            .parameters
            .iter()
            .map(|p| p.name)
            .collect::<Vec<_>>(),
        ["scale", "speed", "color"]
    );
    assert_eq!(
        NOISE_FIELD_PRESETS
            .iter()
            .map(|p| p.name)
            .collect::<Vec<_>>(),
        ["cloud", "fine-noise", "terrain"]
    );
    let expected = [
        ("cloud", 0x9589_0574_32bb_37a3, 0x477a_e982_19d0_5b11),
        ("fine-noise", 0xaa69_94c4_fd36_aeed, 0x7117_d740_79ad_893f),
        ("terrain", 0xcc60_df6d_b371_e31f, 0x126c_de4d_082a_4bc5),
    ];
    for (preset, (expected_name, expected_config, expected_cells)) in
        NOISE_FIELD_PRESETS.iter().zip(expected)
    {
        assert_eq!(preset.name, expected_name, "preset order/name changed");
        let terrain = if preset.name == "terrain" {
            preset.terrain
        } else {
            None
        };
        let cells = render(
            1,
            preset.config,
            terrain,
            SceneDimensions::new(32, 16).unwrap(),
        );
        assert_eq!(
            config_hash(preset.config),
            expected_config,
            "noise preset={} configuration golden changed",
            preset.name
        );
        let reference = reference_preset_cells(preset.config, terrain);
        assert_eq!(
            hash(&reference),
            expected_cells,
            "reference {}",
            preset.name
        );
        assert_eq!(
            cells, reference,
            "noise preset={} differs from reference",
            preset.name
        );
        assert_eq!(
            hash(&cells),
            expected_cells,
            "noise preset={} cell golden changed",
            preset.name
        );
        assert_eq!(
            cells,
            render(
                1,
                preset.config,
                terrain,
                SceneDimensions::new(32, 16).unwrap()
            ),
            "noise preset={} output must be reproducible",
            preset.name
        );
    }
    assert_ne!(
        render(
            1,
            NoiseFieldConfig::cloud(),
            None,
            SceneDimensions::new(32, 16).unwrap()
        ),
        render(
            2,
            NoiseFieldConfig::cloud(),
            None,
            SceneDimensions::new(32, 16).unwrap()
        )
    );
}

#[test]
fn export_identifies_noise_implementation_separately_from_schema_and_settings() {
    let table = fixture();
    let parameters = SceneParameters::new(1, 1.0, 0, 60, true).unwrap();
    let context = ExportContext::new(
        parameters,
        0,
        [7; 32],
        [8; 32],
        ExportSignalTrack::IdleFallback,
    )
    .unwrap();
    let dimensions = SceneDimensions::new(32, 16).unwrap();
    let budget = SceneResourceBudget::default();
    let noise = context
        .execute_frame_with(
            dimensions,
            600,
            &budget,
            NoiseFieldGenerator::new(&table, NoiseFieldConfig::cloud()),
        )
        .unwrap();
    let descriptor = noise.generator_descriptor();
    assert_eq!(
        (descriptor.id, descriptor.version),
        ("builtin.noise-field", 3)
    );
    assert_eq!(descriptor.parameter_schema_version, 1);
    assert_eq!(noise.settings_fingerprint(), [7; 32]);
    assert_eq!(hash(noise.cells()), 0x477a_e982_19d0_5b11);
    assert_ne!(hash(noise.cells()), 0x5c0c_1617_6fa6_0b0d);

    let particle = context.execute_frame(dimensions, 0, &budget).unwrap();
    assert_ne!(particle.generator_descriptor().id, descriptor.id);
    assert_eq!(
        particle.settings_fingerprint(),
        noise.settings_fingerprint()
    );
}
#[test]
fn colored_snapshots_match_exact_export_for_static_and_animated_noise() {
    let glyphs = fixture();
    let dimensions = SceneDimensions::new(32, 16).unwrap();
    let parameters = SceneParameters::new(1, 1.0, 0, 60, true).unwrap();
    let table_id = GlyphTableId::new(*glyphs.fingerprint());
    let budget = Budget::new(1_000_000, 0, 1_000_000);
    let token = CancellationToken::new();

    for speed in [0.0, 0.2] {
        for color in [0x12a4_e3ff, 0x12a4_e3b7, 0x12a4_e300] {
            let config = NoiseFieldConfig::new(2.0, speed, color).unwrap();
            let mut live = SceneRuntime::try_new(
                parameters,
                dimensions,
                NoiseFieldGenerator::new(&glyphs, config),
                &SceneResourceBudget::default(),
            )
            .unwrap();
            let initial = live.frame().to_vec();
            for _ in 0..600 {
                live.advance(
                    Duration::from_nanos(16_666_667),
                    &ApprovedSnapshots::empty(),
                )
                .unwrap();
            }
            if speed == 0.0 {
                assert_eq!(live.frame(), initial);
            } else {
                assert_ne!(live.frame(), initial);
            }

            let metadata = FrameMetadata::new(table_id, 600, 42, 10_000_000, 16_667);
            let frame = live.render_ascii_frame(metadata, &budget, &token).unwrap();
            validate_frame(
                &frame,
                table_id,
                glyphs.glyphs().len() as u32,
                &budget,
                &token,
            )
            .unwrap();
            assert_eq!(frame.size(), dimensions.grid_size());
            assert_eq!(frame.metadata(), metadata);
            assert_eq!(frame.cells().len(), live.frame().len());
            for (cell, &character) in frame.cells().iter().zip(live.frame()) {
                assert_eq!(cell.fg_srgba8(), color.to_be_bytes());
                assert_eq!(cell.bg_srgba8(), [0; 4]);
                let expected_index = glyphs
                    .glyphs()
                    .iter()
                    .position(|glyph| glyph.character() == character)
                    .unwrap();
                assert_eq!(cell.glyph() as usize, expected_index);
            }

            let exported = ExportContext::new(
                parameters,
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
                NoiseFieldGenerator::new(&glyphs, config),
            )
            .unwrap();
            assert_eq!(exported.cells(), live.frame());
            assert_eq!(
                exported
                    .render_ascii_frame(metadata, &budget, &token)
                    .unwrap(),
                frame
            );
        }
    }
}

#[test]
fn colored_snapshots_enforce_font_identity_budgets_and_cancellation() {
    let glyphs = fixture();
    let dimensions = SceneDimensions::new(32, 16).unwrap();
    let parameters = SceneParameters::new(1, 1.0, 0, 60, true).unwrap();
    let config = NoiseFieldConfig::cloud();
    let live = SceneRuntime::try_new(
        parameters,
        dimensions,
        NoiseFieldGenerator::new(&glyphs, config),
        &SceneResourceBudget::default(),
    )
    .unwrap();
    let table_id = GlyphTableId::new(*glyphs.fingerprint());
    let other_id = GlyphTableId::new([0; 32]);
    let metadata = FrameMetadata::new(table_id, 0, 1, 0, 16_667);
    let wrong_metadata = FrameMetadata::new(other_id, 0, 1, 0, 16_667);
    let mismatch = Error::Malformed(MalformedReason::GlyphTableMismatch);
    let cells = dimensions.grid_size().cell_count();
    let bytes = cells * core::mem::size_of::<AsciiCell>() as u64;
    let work = 2 * cells;
    let budget = Budget::new(bytes, 0, work);
    let token = CancellationToken::new();
    let exported = ExportContext::new(
        parameters,
        0,
        [0; 32],
        *glyphs.fingerprint(),
        ExportSignalTrack::IdleFallback,
    )
    .unwrap()
    .execute_frame_with(
        dimensions,
        0,
        &SceneResourceBudget::default(),
        NoiseFieldGenerator::new(&glyphs, config),
    )
    .unwrap();
    let wrong_export = ExportContext::new(
        parameters,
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
        NoiseFieldGenerator::new(&glyphs, config),
    )
    .unwrap();

    assert_eq!(
        live.render_ascii_frame(wrong_metadata, &budget, &token),
        Err(mismatch)
    );
    assert_eq!(
        exported.render_ascii_frame(wrong_metadata, &budget, &token),
        Err(mismatch)
    );
    assert_eq!(
        wrong_export.render_ascii_frame(metadata, &budget, &token),
        Err(mismatch)
    );
    assert_eq!(
        wrong_export.render_ascii_frame(wrong_metadata, &budget, &token),
        Err(mismatch)
    );
    for result in [
        live.render_ascii_frame(metadata, &Budget::new(bytes - 1, 0, 1_000_000), &token),
        exported.render_ascii_frame(metadata, &Budget::new(bytes - 1, 0, 1_000_000), &token),
    ] {
        assert_eq!(result, Err(Error::BudgetExceeded(BudgetKind::FrameBytes)));
    }
    for result in [
        live.render_ascii_frame(metadata, &Budget::new(bytes, 0, work - 1), &token),
        exported.render_ascii_frame(metadata, &Budget::new(bytes, 0, work - 1), &token),
    ] {
        assert_eq!(result, Err(Error::BudgetExceeded(BudgetKind::WorkUnits)));
    }
    live.render_ascii_frame(metadata, &budget, &token).unwrap();
    exported
        .render_ascii_frame(metadata, &budget, &token)
        .unwrap();
    token.cancel();
    assert_eq!(
        live.render_ascii_frame(metadata, &budget, &token),
        Err(Error::Cancelled)
    );
    assert_eq!(
        exported.render_ascii_frame(metadata, &budget, &token),
        Err(Error::Cancelled)
    );
}

#[test]
fn configuration_and_internal_terrain_bounds_are_checked() {
    for scale in [0.009, 101.0, f32::NAN] {
        assert!(NoiseFieldConfig::new(scale, 0.0, 0).is_err());
    }
    assert!(NoiseFieldConfig::new(0.01, 0.0, u32::MAX).is_ok());
    assert!(NoiseFieldConfig::new(100.0, 10.0, 0).is_ok());
    assert!(TerrainControls::new(0.0, 1, false).is_err());
    assert!(TerrainControls::new(0.0001, 1, false).is_err());
    assert!(TerrainControls::new(0.01, 1, false).is_ok());
    for spacing in [1.0001, f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.1] {
        assert!(
            TerrainControls::new(spacing, 1, false).is_err(),
            "{spacing}"
        );
    }
    assert!(TerrainControls::new(1.0, u32::MAX, true).is_ok());

    assert!(NoiseFieldConfig::from_hex_rgba(2.0, 0.2, "#ccccffff").is_ok());
    assert!(NoiseFieldConfig::from_hex_rgba(2.0, 0.2, "ccccffff").is_err());
    assert!(NoiseFieldConfig::from_hex_rgba(2.0, 0.2, "#+1234567").is_err());
    assert!(NoiseFieldConfig::from_hex_rgba(2.0, 0.2, "#ccccfffé").is_err());
    assert_eq!(
        NoiseFieldConfig::from_hex_rgba(2.0, 0.2, "#AaBbCcDd")
            .unwrap()
            .color_rgba(),
        0xaabb_ccdd
    );
}
fn assert_frozen(parameters: SceneParameters) {
    let table = fixture();
    let dimensions = SceneDimensions::new(8, 4).unwrap();
    let generator = NoiseFieldGenerator::new(&table, NoiseFieldConfig::cloud());
    let mut runtime = SceneRuntime::try_new(
        parameters,
        dimensions,
        generator,
        &SceneResourceBudget::default(),
    )
    .unwrap();
    let initial = runtime.frame().to_vec();
    let report = runtime
        .advance(
            std::time::Duration::from_secs(1),
            &ApprovedSnapshots::empty(),
        )
        .unwrap();
    assert_eq!(report.simulation_steps(), 0);
    assert!(!report.output_refreshed());
    assert_eq!(runtime.frame(), initial);
    assert_eq!(runtime.simulation_step_count(), 0);
}

#[test]
fn zero_time_scale_and_disabled_background_motion_are_static() {
    assert_frozen(SceneParameters::new(1, 0.0, 0, 60, true).unwrap());
    assert_frozen(SceneParameters::new(1, 1.0, 0, 60, false).unwrap());
}

#[test]
fn spatial_scale_and_integer_time_offsets_change_the_field() {
    let table = fixture();
    let dimensions = SceneDimensions::new(32, 16).unwrap();
    let parameters = SceneParameters::new(1, 1.0, 0, 60, true).unwrap();
    let make_runtime = |config| {
        SceneRuntime::try_new(
            parameters,
            dimensions,
            NoiseFieldGenerator::new(&table, config),
            &SceneResourceBudget::default(),
        )
        .unwrap()
    };
    let mut runtime = make_runtime(NoiseFieldConfig::new(2.0, 1.0, 0).unwrap());
    let other_scale = make_runtime(NoiseFieldConfig::new(20.0, 1.0, 0).unwrap());
    let initial = runtime.frame().to_vec();
    assert_ne!(initial, other_scale.frame());
    for _ in 0..60 {
        runtime
            .advance(
                Duration::from_nanos(16_666_667),
                &ApprovedSnapshots::empty(),
            )
            .unwrap();
    }
    assert_eq!(runtime.simulation_step_count(), 60);
    assert_ne!(initial, runtime.frame());
}

#[test]
fn terrain_parallax_uses_only_approved_normalized_pointer() {
    use ascii_scene::SignalKind;

    assert_eq!(
        NOISE_FIELD_DESCRIPTOR.supported_signals,
        &[SignalKind::PointerPosition]
    );
    let table = fixture();
    let parameters = SceneParameters::new(1, 1.0, 0, 60, true).unwrap();
    let dimensions = SceneDimensions::new(80, 40).unwrap();
    let controls = TerrainControls::new(0.1, 1, true).unwrap();
    let mut runtime = SceneRuntime::try_new(
        parameters,
        dimensions,
        NoiseFieldGenerator::new(&table, NoiseFieldConfig::terrain())
            .with_terrain_controls(controls),
        &SceneResourceBudget::default(),
    )
    .unwrap();
    let initial = runtime.frame().to_vec();
    let candidates = SnapshotCandidates::new(
        Some(NormalizedPoint::new(u16::MAX, u16::MAX)),
        None,
        None,
        None,
    );
    let denied = ApprovedSnapshots::filter(
        SnapshotCapabilities::new(false, false, false, false),
        candidates,
    );
    let denied_report = runtime
        .advance(std::time::Duration::from_millis(17), &denied)
        .unwrap();
    assert!(denied_report.output_refreshed());
    assert_eq!(runtime.frame(), initial);

    let approved = ApprovedSnapshots::filter(
        SnapshotCapabilities::new(true, false, false, false),
        candidates,
    );
    let approved_report = runtime
        .advance(std::time::Duration::from_millis(17), &approved)
        .unwrap();
    assert!(approved_report.output_refreshed());
}
#[test]
fn tiny_large_scale_zero_speed_and_resize_remain_bounded() {
    let small = render(
        1,
        NoiseFieldConfig::new(0.01, 0.0, 0).unwrap(),
        None,
        SceneDimensions::new(1, 1).unwrap(),
    );
    assert_eq!(small.len(), 1);
    let large = render(
        1,
        NoiseFieldConfig::new(100.0, 0.0, 0).unwrap(),
        None,
        SceneDimensions::new(128, 64).unwrap(),
    );
    assert_eq!(large.len(), 8192);
    assert_eq!(
        large,
        render(
            1,
            NoiseFieldConfig::new(100.0, 0.0, 0).unwrap(),
            None,
            SceneDimensions::new(128, 64).unwrap()
        )
    );
}

#[test]
#[ignore = "opt-in simulation benchmark; run with --ignored --nocapture"]
fn benchmark_noise_field_27_sixty_second_timelines() {
    let glyphs = fixture();
    let glyph_fingerprint = fixture_hash(&glyphs);
    let limits = NOISE_FIELD_DESCRIPTOR.limits;
    eprintln!(
        "environment,os={},arch={},algorithm={NOISE_ALGORITHM},debug_assertions={},seed=1,simulation_hz=60,simulated_seconds=60",
        std::env::consts::OS,
        std::env::consts::ARCH,
        cfg!(debug_assertions),
    );
    eprintln!(
        "limits,max_columns={},max_rows={},max_cells={},max_runtime_resource_bytes={},max_work_units_per_advance={},max_catch_up_steps={}",
        limits.max_columns,
        limits.max_rows,
        limits.max_cells,
        limits.max_runtime_resource_bytes,
        limits.max_work_units_per_advance,
        limits.max_catch_up_steps,
    );
    eprintln!(
        "preset,columns,rows,fps,fixture_hash,settings_hash,sim_p50_ns,sim_p95_ns,sim_p99_ns,requested_state_bytes,sim_steps"
    );

    for preset in NOISE_FIELD_PRESETS {
        for columns in [160_u32, 240, 320] {
            for fps in [20_u32, 30, 60] {
                let rows = columns * 9 / 16;
                let dimensions = SceneDimensions::new(columns, rows).unwrap();
                assert!(columns <= limits.max_columns);
                assert!(rows <= limits.max_rows);
                assert!(dimensions.cell_count() <= limits.max_cells as usize);

                let is_static = preset.config.speed_q16() == 0
                    && !preset.terrain.is_some_and(TerrainControls::parallax);
                let parameters =
                    SceneParameters::new(1, if is_static { 0.0 } else { 1.0 }, 0, 60, !is_static)
                        .unwrap();
                let mut generator = NoiseFieldGenerator::new(&glyphs, preset.config);
                if let Some(terrain) = preset.terrain {
                    generator = generator.with_terrain_controls(terrain);
                }
                let mut runtime = SceneRuntime::try_new(
                    parameters,
                    dimensions,
                    generator,
                    &SceneResourceBudget::default(),
                )
                .unwrap();
                let estimate = runtime.resource_estimate();
                let peak_state_bytes = estimate.total_bytes();
                assert!(peak_state_bytes <= limits.max_runtime_resource_bytes);
                assert!(estimate.work_units() <= limits.max_work_units_per_advance);
                assert_eq!(runtime.frame().len(), dimensions.cell_count());

                let expected_steps = if is_static { 0 } else { 60 * 60 };
                let frame_count = fps * 60;
                let elapsed_ns = 60_000_000_000_u64;
                let base_ns = elapsed_ns / u64::from(frame_count);
                let extra_ns = elapsed_ns % u64::from(frame_count);
                let mut timings = Vec::with_capacity(frame_count as usize);
                let snapshots = ApprovedSnapshots::empty();
                for frame in 0..frame_count {
                    let elapsed =
                        Duration::from_nanos(base_ns + u64::from(u64::from(frame) < extra_ns));
                    let start = Instant::now();
                    let report = runtime.advance(elapsed, &snapshots).unwrap();
                    timings.push(start.elapsed().as_nanos());
                    assert!(report.simulation_steps() <= limits.max_catch_up_steps);
                }
                assert_eq!(runtime.simulation_step_count(), expected_steps);
                for (frame, timing) in timings.iter().enumerate() {
                    eprintln!(
                        "timing_sample,{},{columns},{rows},{fps},{frame},{timing}",
                        preset.name,
                    );
                }

                timings.sort_unstable();
                let percentile = |p: usize| timings[(timings.len() - 1) * p / 100];
                eprintln!(
                    "{},{columns},{rows},{fps},{glyph_fingerprint},{:016x},{},{},{},{peak_state_bytes},{expected_steps}",
                    preset.name,
                    benchmark_settings_hash(preset, 1, columns, rows, fps),
                    percentile(50),
                    percentile(95),
                    percentile(99),
                );
            }
        }
    }
}

#[cfg(windows)]
#[repr(C)]
struct ProcessMemoryCounters {
    cb: u32,
    page_fault_count: u32,
    peak_working_set_size: usize,
    working_set_size: usize,
    quota_peak_paged_pool_usage: usize,
    quota_paged_pool_usage: usize,
    quota_peak_nonpaged_pool_usage: usize,
    quota_nonpaged_pool_usage: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> *mut core::ffi::c_void;
}

#[cfg(windows)]
#[link(name = "psapi")]
unsafe extern "system" {
    fn GetProcessMemoryInfo(
        process: *mut core::ffi::c_void,
        counters: *mut ProcessMemoryCounters,
        size: u32,
    ) -> i32;
}

#[cfg(windows)]
fn process_working_set_bytes() -> usize {
    let mut counters = ProcessMemoryCounters {
        cb: std::mem::size_of::<ProcessMemoryCounters>() as u32,
        page_fault_count: 0,
        peak_working_set_size: 0,
        working_set_size: 0,
        quota_peak_paged_pool_usage: 0,
        quota_paged_pool_usage: 0,
        quota_peak_nonpaged_pool_usage: 0,
        quota_nonpaged_pool_usage: 0,
        pagefile_usage: 0,
        peak_pagefile_usage: 0,
    };
    // The benchmark is Windows-only; the OS call is deliberately made between timed advances.
    let counters_size = counters.cb;
    let success =
        unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters_size) };
    assert_ne!(success, 0, "GetProcessMemoryInfo failed");
    counters.working_set_size
}

#[cfg(windows)]
#[test]
#[ignore = "opt-in Windows process working-set benchmark; run with --ignored --nocapture"]
fn benchmark_noise_field_process_working_set_27_sixty_second_timelines() {
    const SAMPLE_EVERY_SIMULATED_SECONDS: u32 = 1;

    let baseline_bytes = process_working_set_bytes();
    eprintln!(
        "process-wide working-set baseline before benchmark allocations: {baseline_bytes} bytes"
    );
    eprintln!(
        "preset,columns,rows,fps,baseline_process_working_set_bytes,peak_sampled_process_working_set_bytes,sample_cadence_simulated_seconds,sim_steps"
    );

    let glyphs = fixture();
    let limits = NOISE_FIELD_DESCRIPTOR.limits;
    eprintln!(
        "environment,os={},arch={},algorithm={NOISE_ALGORITHM},debug_assertions={},seed=1,simulation_hz=60,simulated_seconds=60",
        std::env::consts::OS,
        std::env::consts::ARCH,
        cfg!(debug_assertions),
    );
    for preset in NOISE_FIELD_PRESETS {
        for columns in [160_u32, 240, 320] {
            for fps in [20_u32, 30, 60] {
                let rows = columns * 9 / 16;
                let dimensions = SceneDimensions::new(columns, rows).unwrap();
                assert!(columns <= limits.max_columns);
                assert!(rows <= limits.max_rows);
                assert!(dimensions.cell_count() <= limits.max_cells as usize);

                let is_static = preset.config.speed_q16() == 0
                    && !preset.terrain.is_some_and(TerrainControls::parallax);
                let parameters =
                    SceneParameters::new(1, if is_static { 0.0 } else { 1.0 }, 0, 60, !is_static)
                        .unwrap();
                let mut generator = NoiseFieldGenerator::new(&glyphs, preset.config);
                if let Some(terrain) = preset.terrain {
                    generator = generator.with_terrain_controls(terrain);
                }
                let mut runtime = SceneRuntime::try_new(
                    parameters,
                    dimensions,
                    generator,
                    &SceneResourceBudget::default(),
                )
                .unwrap();
                let estimate = runtime.resource_estimate();
                assert!(estimate.total_bytes() <= limits.max_runtime_resource_bytes);
                assert!(estimate.work_units() <= limits.max_work_units_per_advance);
                assert_eq!(runtime.frame().len(), dimensions.cell_count());

                let frame_count = fps * 60;
                let elapsed_ns = 60_000_000_000_u64;
                let base_ns = elapsed_ns / u64::from(frame_count);
                let extra_ns = elapsed_ns % u64::from(frame_count);
                let snapshots = ApprovedSnapshots::empty();
                let mut peak_sampled_bytes = process_working_set_bytes();
                let mut samples = Vec::with_capacity(61);
                samples.push(peak_sampled_bytes);
                for frame in 0..frame_count {
                    let elapsed =
                        Duration::from_nanos(base_ns + u64::from(u64::from(frame) < extra_ns));
                    let report = runtime.advance(elapsed, &snapshots).unwrap();

                    assert!(report.simulation_steps() <= limits.max_catch_up_steps);

                    if (frame + 1) % (fps * SAMPLE_EVERY_SIMULATED_SECONDS) == 0 {
                        samples.push(process_working_set_bytes());
                        peak_sampled_bytes = peak_sampled_bytes.max(*samples.last().unwrap());
                    }
                }
                let expected_steps = if is_static { 0 } else { 60 * 60 };
                assert_eq!(runtime.simulation_step_count(), expected_steps);
                for (second, sample) in samples.iter().enumerate() {
                    eprintln!(
                        "working_set_sample,{},{columns},{rows},{fps},{second},{sample}",
                        preset.name,
                    );
                }
                eprintln!(
                    "{},{columns},{rows},{fps},{baseline_bytes},{peak_sampled_bytes},{SAMPLE_EVERY_SIMULATED_SECONDS},{expected_steps}",
                    preset.name,
                );
            }
        }
    }
}

fn hosted_noise(
    glyphs: &ascii_convert::GlyphTable,
    dimensions: SceneDimensions,
    snapshots: ApprovedSnapshots<'_>,
    frames: u32,
) -> Vec<char> {
    let parameters = SceneParameters::new(7, 1.0, 0, 60, true).unwrap();
    let mut runtime = SceneRuntime::try_new(
        parameters,
        dimensions,
        NoiseFieldGenerator::new(glyphs, NoiseFieldConfig::cloud()),
        &SceneResourceBudget::default(),
    )
    .unwrap();
    for _ in 0..frames {
        runtime
            .advance(Duration::from_nanos(16_666_667), &snapshots)
            .unwrap();
    }
    runtime.frame().to_vec()
}

#[test]
fn hosted_noise_samples_square_physical_pixels_on_generated_viewports() {
    // MON-004: hosted grids sample the lattice in rem on both axes. Doubling the columns over
    // the same output halves the column pitch, and each shared pixel edge keeps its glyph.
    let glyphs = viewports::fine_table();
    let denied = ApprovedSnapshots::filter(
        SnapshotCapabilities::new(false, false, false, false),
        SnapshotCandidates::new(Some(NormalizedPoint::new(1_000, 60_000)), None, None, None),
    );
    for output in viewports::generated(24, 0x0004_0003, 8_192, 512) {
        let (columns, rows) = (output.columns, output.rows);
        let base = hosted_noise(&glyphs, output.dimensions(), ApprovedSnapshots::empty(), 3);
        let wide = hosted_noise(
            &glyphs,
            output.grid(columns * 2, rows),
            ApprovedSnapshots::empty(),
            3,
        );
        for row in 0..rows as usize {
            for column in 0..columns as usize {
                assert_eq!(
                    wide[row * 2 * columns as usize + 2 * column],
                    base[row * columns as usize + column],
                    "{output:?}"
                );
            }
        }
        // Denied pointer input is never read: the field stays bit-identical.
        assert_eq!(hosted_noise(&glyphs, output.dimensions(), denied, 3), base);
    }
}

#[test]
fn pointer_lens_is_round_in_physical_pixels_on_generated_viewports() {
    let glyphs = viewports::fine_table();
    for output in viewports::generated(16, 0x0004_0004, 16_384, 1_024) {
        let point = NormalizedPoint::new(30_000, 36_000);
        let approved = ApprovedSnapshots::filter(
            SnapshotCapabilities::new(true, false, false, false),
            SnapshotCandidates::new(Some(point), None, None, None),
        );
        let idle = hosted_noise(&glyphs, output.dimensions(), ApprovedSnapshots::empty(), 2);
        let lensed = hosted_noise(&glyphs, output.dimensions(), approved, 2);
        let (cell_w, cell_h) = output.cell_px();
        let centre = (
            (f64::from(point.x_q16()) + 0.5) / 65_536.0 * f64::from(output.width),
            (f64::from(point.y_q16()) + 0.5) / 65_536.0 * f64::from(output.height),
        );
        let radius = 0.10 * output.vmin();
        let slack = (cell_w * cell_w + cell_h * cell_h).sqrt();
        let (mut reach_x, mut reach_y) = (0.0_f64, 0.0_f64);
        for (index, (a, b)) in idle.iter().zip(&lensed).enumerate() {
            if a == b {
                continue;
            }
            let column = (index % output.columns as usize) as f64;
            let row = (index / output.columns as usize) as f64;
            let (dx, dy) = (column * cell_w - centre.0, row * cell_h - centre.1);
            assert!(
                (dx * dx + dy * dy).sqrt() <= radius + slack,
                "a lens change at ({dx:.0}, {dy:.0}) px lies outside the round 10vmin lens on {output:?}"
            );
            reach_x = reach_x.max(dx.abs());
            reach_y = reach_y.max(dy.abs());
        }
        // The lens reaches well out along both axes: a circle, not a squashed ellipse.
        assert!(
            reach_x >= 0.5 * radius && reach_y >= 0.5 * radius,
            "{reach_x} {reach_y} on {output:?}"
        );
    }
}
