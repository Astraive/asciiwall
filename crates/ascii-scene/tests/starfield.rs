#[allow(dead_code)]
mod synthetic_font {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../ascii-convert/tests/support/synthetic_font.rs"
    ));
}

use std::time::Duration;

use ascii_convert::{GlyphConfig, GlyphRepertoire, build_glyph_table};
use ascii_core::{
    AsciiCell, Budget, BudgetKind, CancellationToken, Error, FrameMetadata, GlyphTableId,
    MalformedReason, validate_frame,
};
use ascii_scene::{
    ExportContext, ExportSignalTrack, MAX_APPROVED_BUTTON_EVENTS, RecordedEvent, RecordedEventKind,
    STARFIELD_DESCRIPTOR, STARFIELD_PRESETS, SceneDimensions, SceneParameters, SceneResourceBudget,
    SceneRuntime, StarfieldConfig, StarfieldGenerator,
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
    count_cap: u32,
    config: StarfieldConfig,
    glyphs: &'a ascii_convert::GlyphTable,
) -> SceneRuntime<StarfieldGenerator<'a>> {
    let parameters = SceneParameters::new(seed, 1.0, count_cap, 60, true).unwrap();
    SceneRuntime::try_new(
        parameters,
        SceneDimensions::new(80, 40).unwrap(),
        StarfieldGenerator::new("starfield", config, glyphs),
        &SceneResourceBudget::default(),
    )
    .unwrap()
}

fn hash(frame: &[char]) -> u64 {
    frame.iter().fold(0xcbf2_9ce4_8422_2325, |hash, cell| {
        (hash ^ u64::from(*cell as u32)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

fn execute_starfield_export<'a>(
    events: &'a [RecordedEvent],
    glyphs: &'a ascii_convert::GlyphTable,
    parameters: SceneParameters,
    dimensions: SceneDimensions,
    step_index: u64,
    budget: &SceneResourceBudget,
) -> ascii_scene::ExportedFrame<'a, StarfieldGenerator<'a>> {
    ExportContext::new(
        parameters,
        1_735_689_600_000,
        [0xA5; 32],
        *glyphs.fingerprint(),
        ExportSignalTrack::Recorded(events),
    )
    .unwrap()
    .execute_frame_with(
        dimensions,
        step_index,
        budget,
        StarfieldGenerator::new("starfield", StarfieldConfig::warp(), glyphs),
    )
    .unwrap()
}

#[test]
fn bounds_presets_and_requested_effective_counts_are_explicit() {
    assert!(StarfieldConfig::new(0, 1.0, 20.0, 0).is_err());
    assert!(StarfieldConfig::new(20_001, 1.0, 20.0, 0).is_err());
    assert!(StarfieldConfig::new(1, f32::NAN, 20.0, 0).is_err());
    assert!(StarfieldConfig::new(1, 1.0, 0.09, 0).is_err());
    assert!(StarfieldConfig::new(1, f32::INFINITY, 20.0, 0).is_err());
    assert!(StarfieldConfig::new(1, 10.01, 20.0, 0).is_err());
    assert!(StarfieldConfig::new(1, 1.0, f32::NAN, 0).is_err());
    assert!(StarfieldConfig::new(1, 1.0, 100.01, 0).is_err());
    for color in ["#bad", "#+1234567", "#1234567g", "12345678"] {
        assert_eq!(
            StarfieldConfig::from_hex_rgba(10, 1.0, 20.0, color),
            Err(Error::Malformed(MalformedReason::InvalidConfiguration))
        );
    }
    assert_eq!(
        StarfieldConfig::ambient(),
        StarfieldConfig::from_hex_rgba(500, 0.5, 20.0, "#d8e8ffff").unwrap()
    );
    assert_eq!(
        StarfieldConfig::warp(),
        StarfieldConfig::from_hex_rgba(2_000, 3.0, 50.0, "#ffffffff").unwrap()
    );
    assert_eq!(StarfieldConfig::still().speed_q16(), 0);
    assert_eq!(STARFIELD_DESCRIPTOR.id, "builtin.starfield");
    assert_eq!(STARFIELD_DESCRIPTOR.parameters.len(), 4);
    assert_eq!(STARFIELD_PRESETS.len(), 3);
    assert!(
        STARFIELD_PRESETS
            .iter()
            .all(|preset| preset.cost_is_estimate)
    );

    let glyphs = table();
    let config = StarfieldConfig::new(20_000, 1.0, 20.0, 0xffff_ffff).unwrap();
    let scene = runtime(7, 2_000, config, &glyphs);
    assert_eq!(scene.node_id(), "starfield");
    assert_eq!(scene.requested_count(), 20_000);
    assert_eq!(scene.effective_count(), 2_000);
}

#[test]
fn button_event_scan_work_is_admitted_for_each_catch_up_step() {
    let glyphs = table();
    let scene = runtime(0x154, 2_000, StarfieldConfig::ambient(), &glyphs);
    let particle_and_grid_work = 80_u64 * 40 + 2_000 * 5;
    let button_scan_work = (MAX_APPROVED_BUTTON_EVENTS as u64) * 4;
    assert_eq!(
        scene.resource_estimate().work_units(),
        particle_and_grid_work + button_scan_work
    );
}

#[test]
fn seeded_timeline_reproduces_depth_projection_and_cell_occupancy() {
    let glyphs = table();
    let config = StarfieldConfig::ambient();
    let mut first = runtime(0x154, 2_000, config, &glyphs);
    let mut second = runtime(0x154, 2_000, config, &glyphs);
    for _ in 0..600 {
        first
            .advance(Duration::from_nanos(16_666_667), &Default::default())
            .unwrap();
        second
            .advance(Duration::from_nanos(16_666_667), &Default::default())
            .unwrap();
    }
    assert_eq!(first.frame(), second.frame());
    assert_eq!(hash(first.frame()), hash(second.frame()));
    assert_eq!(first.simulation_step_count(), 600);
    assert_eq!(
        first.simulation_step_count(),
        second.simulation_step_count()
    );
    let fingerprint = glyphs
        .fingerprint()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    assert_eq!(
        fingerprint,
        "6c6abc84e1246419c3545d76b44487fd28b23cb4e4c6e61406af16e7a87b42f4"
    );
    assert_eq!(hash(first.frame()), 0x0f70_90f8_c4d3_4773);
}

#[test]
fn offline_export_pins_starfield_identity_timeline_and_cells() {
    let glyphs = table();
    let dimensions = SceneDimensions::new(80, 40).unwrap();
    // Match ambient's 500 particles: export preflight is 461,500 units
    // (300,000 particle-steps + 153,600 button-scan + 7,900 render/pass).
    let parameters = SceneParameters::new(0x154, 1.0, 500, 60, true).unwrap();
    let context = ExportContext::new(
        parameters,
        1_735_689_600_000,
        [0xA5; 32],
        *glyphs.fingerprint(),
        ExportSignalTrack::IdleFallback,
    )
    .unwrap();
    let exported = context
        .execute_frame_with(
            dimensions,
            600,
            &SceneResourceBudget::default(),
            StarfieldGenerator::new("starfield", StarfieldConfig::ambient(), &glyphs),
        )
        .unwrap();

    assert_eq!(exported.parameters().seed(), 0x154);
    assert_eq!(exported.seed_le_bytes(), 0x154_u32.to_le_bytes());
    assert_eq!(
        exported.selected_start_timestamp_unix_ms(),
        1_735_689_600_000
    );
    assert_eq!(exported.settings_fingerprint(), [0xA5; 32]);
    assert_eq!(exported.font_identity(), *glyphs.fingerprint());
    assert_eq!(exported.step_index(), 600);
    assert_eq!(hash(exported.cells()), 0x0f70_90f8_c4d3_4773);
}

#[test]
fn full_warp_export_reuses_one_bounded_runtime_and_matches_live_output() {
    let glyphs = table();
    let config = StarfieldConfig::warp();
    let mut live = runtime(0x154, 2_000, config, &glyphs);
    let dimensions = live.dimensions();
    let state_bytes = live.resource_estimate().total_bytes();
    let budget = SceneResourceBudget::new(state_bytes);
    let context = ExportContext::new(
        live.parameters(),
        1_735_689_600_000,
        [0xa5; 32],
        *glyphs.fingerprint(),
        ExportSignalTrack::IdleFallback,
    )
    .unwrap();
    let export = |step| {
        context.execute_frame_with(
            dimensions,
            step,
            &budget,
            StarfieldGenerator::new("starfield", config, &glyphs),
        )
    };
    let work_limit = Error::BudgetExceeded(BudgetKind::WorkUnits);
    assert!(matches!(export(600), Err(error) if error == work_limit));
    assert_eq!(budget.reserved_bytes(), 0);

    let mut frame = export(0).unwrap();
    // 2,256 work units per step plus a 5,200-unit grid/particle refresh: 441 steps
    // would use 1,000,096 units, while 440 are under the 1,000,000-unit cap.
    assert_eq!(frame.advance_to_step(441), Err(work_limit));
    assert_eq!(frame.step_index(), 0);
    assert_eq!(frame.cells(), live.frame());

    for step in [440, 600] {
        for _ in frame.step_index()..step {
            live.advance(Duration::from_nanos(16_666_667), &Default::default())
                .unwrap();
        }
        frame.advance_to_step(step).unwrap();
        assert_eq!(frame.step_index(), step);
        assert_eq!(frame.cells(), live.frame());
        assert_eq!(budget.reserved_bytes(), state_bytes);
    }
    assert_eq!(
        frame.advance_to_step(599),
        Err(Error::Malformed(MalformedReason::InvalidConfiguration))
    );
    frame.advance_to_step(600).unwrap();
    assert_eq!(frame.step_index(), 600);
    assert_eq!(frame.cells(), live.frame());

    let metadata = FrameMetadata::new(
        GlyphTableId::new(*glyphs.fingerprint()),
        600,
        1,
        10_000_000,
        16_667,
    );
    let output_budget = Budget::new(1_000_000, 0, 1_000_000);
    let token = CancellationToken::new();
    assert_eq!(
        frame
            .render_ascii_frame(metadata, &output_budget, &token)
            .unwrap(),
        live.render_ascii_frame(metadata, &output_budget, &token)
            .unwrap()
    );
    drop(frame);
    assert_eq!(budget.reserved_bytes(), 0);
}

#[test]
fn live_and_offline_frames_deliver_exact_srgba8_and_glyphs() {
    let glyphs = table();
    let config = StarfieldConfig::from_hex_rgba(500, 0.5, 20.0, "#12A4E3B7").unwrap();
    let mut scene = runtime(0x154, 500, config, &glyphs);
    for _ in 0..600 {
        scene
            .advance(Duration::from_nanos(16_666_667), &Default::default())
            .unwrap();
    }

    let dimensions = scene.dimensions();
    let table_id = GlyphTableId::new(*glyphs.fingerprint());
    let metadata = FrameMetadata::new(table_id, 600, 42, 10_000_000, 16_667);
    let budget = Budget::new(1_000_000, 0, 1_000_000);
    let token = CancellationToken::new();
    let frame = scene.render_ascii_frame(metadata, &budget, &token).unwrap();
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
    assert_eq!(scene.simulation_step_count(), 600);
    assert_eq!(hash(scene.frame()), 0x0f70_90f8_c4d3_4773);

    let mut painted = 0;
    for (cell, &character) in frame.cells().iter().zip(scene.frame()) {
        assert_eq!(cell.bg_srgba8(), [0; 4]);
        if cell.fg_srgba8() == [0; 4] {
            assert_eq!(character, ' ');
        } else {
            assert_eq!(cell.fg_srgba8(), [0x12, 0xa4, 0xe3, 0xb7]);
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
        StarfieldGenerator::new("starfield", config, &glyphs),
    )
    .unwrap();
    assert_eq!(
        exported
            .render_ascii_frame(metadata, &budget, &token)
            .unwrap(),
        frame
    );
}

#[test]
fn colored_output_enforces_font_binding_budgets_and_cancellation() {
    let glyphs = table();
    let config = StarfieldConfig::ambient();
    let scene = runtime(0x154, 12, config, &glyphs);
    let dimensions = scene.dimensions();
    let table_id = GlyphTableId::new(*glyphs.fingerprint());
    let metadata = FrameMetadata::new(table_id, 0, 1, 0, 16_667);
    let other_id = GlyphTableId::new([0; 32]);
    let wrong_metadata = FrameMetadata::new(other_id, 0, 1, 0, 16_667);
    let mismatch = Error::Malformed(MalformedReason::GlyphTableMismatch);
    let cells = dimensions.grid_size().cell_count();
    let frame_bytes = cells * core::mem::size_of::<AsciiCell>() as u64;
    let work = 2 * cells + 12;
    let budget = Budget::new(frame_bytes, 0, work);
    let token = CancellationToken::new();
    assert_eq!(
        scene.render_ascii_frame(wrong_metadata, &budget, &token),
        Err(mismatch)
    );
    assert_eq!(
        scene.render_ascii_frame(metadata, &Budget::new(frame_bytes - 1, 0, work), &token),
        Err(Error::BudgetExceeded(BudgetKind::FrameBytes))
    );
    assert_eq!(
        scene.render_ascii_frame(metadata, &Budget::new(frame_bytes, 0, work - 1), &token),
        Err(Error::BudgetExceeded(BudgetKind::WorkUnits))
    );
    scene.render_ascii_frame(metadata, &budget, &token).unwrap();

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
        StarfieldGenerator::new("starfield", config, &glyphs),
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

    let empty = runtime(0x154, 0, config, &glyphs);
    assert_eq!(empty.effective_count(), 0);
    let empty_frame = empty.render_ascii_frame(metadata, &budget, &token).unwrap();
    assert!(
        empty_frame
            .cells()
            .iter()
            .all(|&cell| cell == AsciiCell::new(0, [0; 4], [0; 4]))
    );

    token.cancel();
    assert_eq!(
        scene.render_ascii_frame(metadata, &budget, &token),
        Err(Error::Cancelled)
    );
}

#[test]
fn deterministic_export_replays_starfield_pointer_and_button_events() {
    let glyphs = table();
    let dimensions = SceneDimensions::new(80, 40).unwrap();
    let parameters = SceneParameters::new(0x154, 1.0, 128, 60, true).unwrap();
    let budget = SceneResourceBudget::default();

    let pointer_track = [RecordedEvent::new(
        0,
        RecordedEventKind::PointerPosition(ascii_scene::NormalizedPoint::new(0, 0)),
    )];
    let mut button_track = Vec::with_capacity(121);
    button_track.push(pointer_track[0]);
    for step in 1..=120 {
        button_track.push(RecordedEvent::new(
            step,
            RecordedEventKind::PointerButton {
                button: 0,
                pressed: true,
            },
        ));
    }
    let center_track = [RecordedEvent::new(
        0,
        RecordedEventKind::PointerPosition(ascii_scene::NormalizedPoint::new(
            u16::MAX / 2,
            u16::MAX / 2,
        )),
    )];

    let pointer_frame = execute_starfield_export(
        &pointer_track,
        &glyphs,
        parameters,
        dimensions,
        600,
        &budget,
    );
    let button_frame =
        execute_starfield_export(&button_track, &glyphs, parameters, dimensions, 600, &budget);
    let mut continued_button_frame =
        execute_starfield_export(&button_track, &glyphs, parameters, dimensions, 60, &budget);
    assert_eq!(
        continued_button_frame.advance_to_step(6_000),
        Err(Error::BudgetExceeded(BudgetKind::WorkUnits))
    );
    assert_eq!(continued_button_frame.step_index(), 60);
    for step in [61, 120, 600] {
        continued_button_frame.advance_to_step(step).unwrap();
    }
    let center_frame =
        execute_starfield_export(&center_track, &glyphs, parameters, dimensions, 600, &budget);
    assert_eq!(button_frame.cells(), continued_button_frame.cells());
    assert_ne!(button_frame.cells(), pointer_frame.cells());
    assert_ne!(pointer_frame.cells(), center_frame.cells());
    let metadata = FrameMetadata::new(
        GlyphTableId::new(*glyphs.fingerprint()),
        600,
        1,
        10_000_000,
        16_667,
    );
    let output_budget = Budget::new(1_000_000, 0, 1_000_000);
    let token = CancellationToken::new();
    let colored = |frame: &ascii_scene::ExportedFrame<'_, StarfieldGenerator<'_>>| {
        frame
            .render_ascii_frame(metadata, &output_budget, &token)
            .unwrap()
    };
    assert_eq!(colored(&button_frame), colored(&continued_button_frame));
    assert_ne!(colored(&button_frame), colored(&pointer_frame));
    let mut over_limit_track = Vec::with_capacity(MAX_APPROVED_BUTTON_EVENTS + 2);
    over_limit_track.extend_from_slice(&pointer_track);
    for _ in 0..=MAX_APPROVED_BUTTON_EVENTS {
        over_limit_track.push(RecordedEvent::new(
            0,
            RecordedEventKind::PointerButton {
                button: 0,
                pressed: true,
            },
        ));
    }
    let over_limit_frame = execute_starfield_export(
        &over_limit_track,
        &glyphs,
        parameters,
        dimensions,
        600,
        &budget,
    );
    assert_eq!(over_limit_frame.cells(), pointer_frame.cells());
    assert_eq!(button_frame.step_index(), 600);
}

#[test]
fn dynamic_export_can_continue_from_step_zero() {
    let glyphs = table();
    let dimensions = SceneDimensions::new(80, 40).unwrap();
    let parameters = SceneParameters::new(0x154, 1.0, 128, 60, true).unwrap();
    let budget = SceneResourceBudget::default();
    let events = [RecordedEvent::new(
        0,
        RecordedEventKind::PointerPosition(ascii_scene::NormalizedPoint::new(0, 0)),
    )];
    let expected = execute_starfield_export(&events, &glyphs, parameters, dimensions, 600, &budget);
    let mut continued =
        execute_starfield_export(&events, &glyphs, parameters, dimensions, 0, &budget);
    continued.advance_to_step(600).unwrap();
    assert_eq!(continued.cells(), expected.cells());
    assert_eq!(continued.step_index(), 600);
}

#[test]
fn still_and_reduced_motion_do_not_evolve_after_initial_render() {
    let glyphs = table();
    for (config, background_motion) in [
        (StarfieldConfig::still(), true),
        (StarfieldConfig::ambient(), false),
    ] {
        let parameters = SceneParameters::new(9, 1.0, 500, 60, background_motion).unwrap();
        let mut scene = SceneRuntime::try_new(
            parameters,
            SceneDimensions::new(80, 40).unwrap(),
            StarfieldGenerator::new("starfield", config, &glyphs),
            &SceneResourceBudget::default(),
        )
        .unwrap();
        let initial_hash = hash(scene.frame());
        for _ in 0..600 {
            let report = scene
                .advance(Duration::from_secs(1), &Default::default())
                .unwrap();
            assert!(!report.output_refreshed());
        }
        assert_eq!(hash(scene.frame()), initial_hash);
        assert_eq!(scene.simulation_step_count(), 0);

        let mut exported = ExportContext::new(
            parameters,
            0,
            [0; 32],
            *glyphs.fingerprint(),
            ExportSignalTrack::IdleFallback,
        )
        .unwrap()
        .execute_frame_with(
            scene.dimensions(),
            0,
            &SceneResourceBudget::default(),
            StarfieldGenerator::new("starfield", config, &glyphs),
        )
        .unwrap();
        exported.advance_to_step(u64::MAX).unwrap();
        assert_eq!(exported.step_index(), u64::MAX);
        assert_eq!(exported.cells(), scene.frame());
    }
}

#[test]
fn near_plane_particles_recycle_without_zero_division() {
    let glyphs = table();
    let config = StarfieldConfig::new(128, 10.0, 0.1, 0xffff_ffff).unwrap();
    let mut scene = runtime(0x154, 128, config, &glyphs);
    for _ in 0..600 {
        scene
            .advance(Duration::from_nanos(16_666_667), &Default::default())
            .unwrap();
    }
    assert_eq!(scene.simulation_step_count(), 600);
    assert_eq!(
        scene.frame().len(),
        SceneDimensions::new(80, 40).unwrap().cell_count()
    );
}

#[test]
fn benchmark_27_cases_for_sixty_second_timelines() {
    use std::time::Instant;

    fn percentile(values: &mut [u128], percent: usize) -> u128 {
        values.sort_unstable();
        values[(values.len() - 1) * percent / 100]
    }

    let glyphs = table();
    let presets = [
        ("ambient", StarfieldConfig::ambient()),
        ("warp", StarfieldConfig::warp()),
        ("still", StarfieldConfig::still()),
    ];
    for (preset, config) in presets {
        for columns in [160, 240, 320] {
            for fps in [20_u64, 30, 60] {
                let dimensions = SceneDimensions::new(columns, 120).unwrap();
                let parameters = SceneParameters::new(0x154, 1.0, 2_000, 60, true).unwrap();
                let budget = SceneResourceBudget::default();
                let mut scene = SceneRuntime::try_new(
                    parameters,
                    dimensions,
                    StarfieldGenerator::new("starfield-bench", config, &glyphs),
                    &budget,
                )
                .unwrap();
                let calls = fps * 60;
                let capacity = scene.frame_storage_capacity();
                let mut peak_bytes = budget.reserved_bytes();
                let mut elapsed_ns = 0;
                let mut samples = Vec::with_capacity(calls as usize);
                for call in 1..=calls {
                    let target_ns = (call * 1_000_000_000).div_ceil(fps);
                    let elapsed = Duration::from_nanos(target_ns - elapsed_ns);
                    elapsed_ns = target_ns;
                    let start = Instant::now();
                    scene.advance(elapsed, &Default::default()).unwrap();
                    samples.push(start.elapsed().as_nanos());
                    peak_bytes = peak_bytes.max(budget.reserved_bytes());
                }
                assert_eq!(elapsed_ns, 60_000_000_000);
                assert_eq!(
                    scene.simulation_step_count(),
                    if config.speed_q16() == 0 { 0 } else { 3_600 }
                );
                assert_eq!(scene.effective_count(), config.effective_count(2_000));
                assert_eq!(scene.frame_storage_capacity(), capacity);
                assert_eq!(peak_bytes, scene.resource_estimate().total_bytes());
                assert!(peak_bytes <= STARFIELD_DESCRIPTOR.limits.max_runtime_resource_bytes);
                let p50 = percentile(&mut samples, 50);
                let p95 = percentile(&mut samples, 95);
                let p99 = percentile(&mut samples, 99);
                println!(
                    "SCN003_BENCH preset={preset} columns={columns} fps={fps} simulation_ns_p50={p50} simulation_ns_p95={p95} simulation_ns_p99={p99} peak_logical_state_bytes={peak_bytes}"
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

fn hosted_starfield<'a>(
    dimensions: SceneDimensions,
    glyphs: &'a ascii_convert::GlyphTable,
) -> SceneRuntime<StarfieldGenerator<'a>> {
    SceneRuntime::try_new(
        SceneParameters::new(0x154, 1.0, 2_000, 60, true).unwrap(),
        dimensions,
        StarfieldGenerator::new("starfield", StarfieldConfig::ambient(), glyphs),
        &SceneResourceBudget::default(),
    )
    .unwrap()
}

fn pointer_snapshots(x: f64, y: f64) -> ascii_scene::ApprovedSnapshots<'static> {
    ascii_scene::ApprovedSnapshots::filter(
        ascii_scene::SnapshotCapabilities::new(true, false, false, false),
        ascii_scene::SnapshotCandidates::new(
            Some(ascii_scene::NormalizedPoint::new(
                (x * 65_535.0) as u16,
                (y * 65_535.0) as u16,
            )),
            None,
            None,
            None,
        ),
    )
}

fn advance_steps(
    scene: &mut SceneRuntime<StarfieldGenerator<'_>>,
    steps: u32,
    snapshots: &ascii_scene::ApprovedSnapshots<'_>,
) {
    for _ in 0..steps {
        scene
            .advance(Duration::from_nanos(16_666_667), snapshots)
            .unwrap();
    }
}

/// Mean painted position in physical pixels.
fn painted_centroid(frame: &[char], dimensions: SceneDimensions) -> (f64, f64, usize) {
    let (cell_w, cell_h) = cell_pitch(dimensions);
    let columns = dimensions.columns() as usize;
    let (mut x, mut y, mut count) = (0.0, 0.0, 0);
    for (index, &cell) in frame.iter().enumerate() {
        if cell != ' ' {
            x += ((index % columns) as f64 + 0.5) * cell_w;
            y += ((index / columns) as f64 + 0.5) * cell_h;
            count += 1;
        }
    }
    (x / count.max(1) as f64, y / count.max(1) as f64, count)
}

#[test]
fn hosted_starfield_fills_every_quadrant_on_any_viewport_and_replays_without_pointer() {
    let glyphs = table();
    let mut random = Lcg(0x0005_7a12);
    let empty = ascii_scene::ApprovedSnapshots::empty();
    for _ in 0..24 {
        let dimensions = random_hosted_dimensions(&mut random, 12_000);
        let mut scene = hosted_starfield(dimensions, &glyphs);
        let mut replay = hosted_starfield(dimensions, &glyphs);
        advance_steps(&mut scene, 120, &empty);
        advance_steps(&mut replay, 60, &empty);
        advance_steps(&mut replay, 60, &ascii_scene::ApprovedSnapshots::default());
        assert_eq!(
            scene.frame(),
            replay.frame(),
            "no pointer: identical frames"
        );
        let columns = dimensions.columns() as usize;
        let rows = dimensions.rows() as usize;
        let mut quadrants = [0_usize; 4];
        for (index, &cell) in scene.frame().iter().enumerate() {
            if cell != ' ' {
                let right = usize::from(index % columns >= columns / 2);
                let lower = usize::from(index / columns >= rows / 2);
                quadrants[lower * 2 + right] += 1;
            }
        }
        assert!(
            quadrants.iter().all(|&count| count > 0),
            "{columns}x{rows}: {quadrants:?}"
        );
    }
}

#[test]
fn pointer_parallax_pulls_the_field_toward_the_cursor() {
    let glyphs = table();
    let mut random = Lcg(0x9a2a_11a7);
    for _ in 0..8 {
        let dimensions = random_hosted_dimensions(&mut random, 12_000);
        let mut still = hosted_starfield(dimensions, &glyphs);
        let mut reacting = hosted_starfield(dimensions, &glyphs);
        advance_steps(&mut still, 240, &ascii_scene::ApprovedSnapshots::empty());
        advance_steps(&mut reacting, 240, &pointer_snapshots(0.1, 0.1));
        let (base_x, base_y, _) = painted_centroid(still.frame(), dimensions);
        let (x, y, painted) = painted_centroid(reacting.frame(), dimensions);
        assert!(painted > 0);
        assert!(
            x < base_x && y < base_y,
            "({x}, {y}) vs ({base_x}, {base_y})"
        );
    }
}
