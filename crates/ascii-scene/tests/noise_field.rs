use std::time::{Duration, Instant};

#[allow(dead_code)]
mod synthetic_font {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../ascii-convert/tests/support/synthetic_font.rs"
    ));
}
use ascii_convert::{GlyphConfig, GlyphRepertoire, build_glyph_table};
use ascii_core::{Budget, CancellationToken};
use ascii_scene::{
    ApprovedSnapshots, NOISE_ALGORITHM, NOISE_FIELD_DESCRIPTOR, NOISE_FIELD_PRESETS,
    NoiseFieldConfig, NoiseFieldGenerator, NormalizedPoint, SceneDimensions, SceneParameters,
    SceneResourceBudget, SceneRuntime, SnapshotCandidates, SnapshotCapabilities, TerrainControls,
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
#[test]
fn seeded_presets_repeat_and_parameters_stay_exact_v1() {
    assert!(NOISE_ALGORITHM.contains("v2"));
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
        ("cloud", 0x9589_0574_32bb_37a3),
        ("fine-noise", 0xaa69_94c4_fd36_aeed),
        ("terrain", 0xcc60_df6d_b371_e31f),
    ];
    for (preset, (expected_name, expected_config)) in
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
        println!(
            "v2 noise preset={} cell hash={:016x}",
            preset.name,
            hash(&cells)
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
fn configuration_and_internal_terrain_bounds_are_checked() {
    for scale in [0.009, 101.0, f32::NAN] {
        assert!(NoiseFieldConfig::new(scale, 0.0, 0).is_err());
    }
    assert!(NoiseFieldConfig::new(0.01, 0.0, u32::MAX).is_ok());
    assert!(NoiseFieldConfig::new(100.0, 10.0, 0).is_ok());
    assert!(TerrainControls::new(0.0, 1, false).is_err());
    assert!(TerrainControls::new(0.0001, 1, false).is_err());
    assert!(TerrainControls::new(0.01, 1, false).is_ok());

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
            .advance(Duration::from_nanos(16_666_667), &ApprovedSnapshots::empty())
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
        "preset,columns,rows,fps,fixture_hash,settings_hash,sim_p50_ns,sim_p95_ns,sim_p99_ns,peak_requested_state_bytes,sim_steps"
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
                for frame in 0..frame_count {
                    let elapsed =
                        Duration::from_nanos(base_ns + u64::from(u64::from(frame) < extra_ns));
                    let report = runtime.advance(elapsed, &snapshots).unwrap();

                    assert!(report.simulation_steps() <= limits.max_catch_up_steps);

                    if (frame + 1) % (fps * SAMPLE_EVERY_SIMULATED_SECONDS) == 0 {
                        peak_sampled_bytes = peak_sampled_bytes.max(process_working_set_bytes());
                    }
                }
                let expected_steps = if is_static { 0 } else { 60 * 60 };
                assert_eq!(runtime.simulation_step_count(), expected_steps);
                eprintln!(
                    "{},{columns},{rows},{fps},{baseline_bytes},{peak_sampled_bytes},{SAMPLE_EVERY_SIMULATED_SECONDS},{expected_steps}",
                    preset.name,
                );
            }
        }
    }
}
