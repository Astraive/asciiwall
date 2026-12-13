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
    Budget, BudgetKind, CancellationToken, Error, FrameMetadata, GlyphTableId, MalformedReason,
    validate_frame,
};
use ascii_scene::{
    ApprovedSnapshots, ExportContext, ExportSignalTrack, NormalizedPoint, ParameterDefault,
    ParameterKind, RecordedEvent, RecordedEventKind, SOLID_DESCRIPTOR, SOLID_PRESETS,
    SceneDimensions, SceneParameters, SceneResourceBudget, SceneRuntime, SolidConfig,
    SolidGenerator,
};

fn table_for(repertoire: &str) -> GlyphTable {
    let font = synthetic_font::synthetic_font(false);
    let repertoire = GlyphRepertoire::new(repertoire).unwrap();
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

fn table() -> GlyphTable {
    table_for("BA ")
}

fn runtime<'a>(
    config: SolidConfig,
    glyphs: &'a GlyphTable,
    columns: u32,
    rows: u32,
    background_motion: bool,
) -> SceneRuntime<SolidGenerator<'a>> {
    let dimensions = SceneDimensions::new(columns, rows).unwrap();
    let parameters = SceneParameters::new(0x0155, 1.0, 2_000, 60, background_motion).unwrap();
    SceneRuntime::try_new(
        parameters,
        dimensions,
        SolidGenerator::new(glyphs, config),
        &SceneResourceBudget::default(),
    )
    .unwrap()
}

fn blank_index(glyphs: &GlyphTable) -> u32 {
    glyphs
        .glyphs()
        .iter()
        .position(|glyph| glyph.character() == ' ')
        .unwrap() as u32
}

fn elapsed_for_frame(frame: u32, frames_per_second: u32) -> Duration {
    let fps = u64::from(frames_per_second);
    let base = 1_000_000_000 / fps;
    let extra_frame = u64::from(frame % frames_per_second) < 1_000_000_000 % fps;
    Duration::from_nanos(base + u64::from(extra_frame))
}

#[test]
fn presets_descriptor_and_color_parsing_are_exact() {
    assert_eq!(SOLID_DESCRIPTOR.id, "builtin.solid");
    assert_eq!(SOLID_DESCRIPTOR.version, 1);
    assert!(SOLID_DESCRIPTOR.supported_signals.is_empty());
    const { assert!(SOLID_DESCRIPTOR.deterministic_export) };
    assert_eq!(SOLID_DESCRIPTOR.limits.max_particles, 0);
    let schema: Vec<_> = SOLID_DESCRIPTOR
        .parameters
        .iter()
        .map(|p| (p.name, p.kind, p.minimum, p.maximum, p.default))
        .collect();
    assert_eq!(
        schema,
        vec![(
            "color",
            ParameterKind::ColorRgba,
            None,
            None,
            ParameterDefault::ColorRgba(0x0000_00ff)
        )]
    );
    let presets: Vec<_> = SOLID_PRESETS
        .iter()
        .map(|p| (p.name, p.config.color_rgba()))
        .collect();
    assert_eq!(
        presets,
        vec![
            ("opaque-black", 0x0000_00ff),
            ("opaque-neutral", 0x2020_20ff),
            ("transparent", 0x0000_0000),
        ]
    );
    assert!(SOLID_PRESETS.iter().all(|p| p.cost_is_estimate));
    assert_eq!(
        SolidConfig::from_hex_rgba("#202020ff").unwrap(),
        SolidConfig::opaque_neutral()
    );
    assert_eq!(
        SolidConfig::from_hex_rgba("#00000000").unwrap(),
        SolidConfig::transparent()
    );
    for bad in [
        "",
        "#",
        "202020ff",
        "#202020f",
        "#202020fff",
        "#20202g00",
        "#+0202020",
        "#-0202020",
        " #202020ff",
        "#202020ff ",
        "#２０２０２０ff",
    ] {
        assert_eq!(
            SolidConfig::from_hex_rgba(bad),
            Err(Error::Malformed(MalformedReason::InvalidConfiguration)),
            "{bad:?}"
        );
    }
}

#[test]
fn small_and_wallpaper_frames_contain_exactly_the_declared_cells_and_color() {
    let glyphs = table();
    let table_id = GlyphTableId::new(*glyphs.fingerprint());
    let blank = blank_index(&glyphs);
    let budget = Budget::new(10_000_000, 0, 10_000_000);
    let token = CancellationToken::new();
    for (columns, rows) in [(4, 4), (240, 68), (1, 1), (1_024, 1)] {
        for color in [
            0x0000_00ff_u32,
            0x2020_20ff,
            0x0000_0000,
            0x12a4_e301,
            0x12a4_e37f,
            0x12a4_e3fe,
            0xffff_ffff,
        ] {
            let live = runtime(SolidConfig::new(color), &glyphs, columns, rows, true);
            assert_eq!(live.frame().len(), (columns * rows) as usize);
            assert!(live.frame().iter().all(|cell| *cell == ' '));
            let metadata = FrameMetadata::new(table_id, 1, 2, 3, 16_667);
            let frame = live.render_ascii_frame(metadata, &budget, &token).unwrap();
            validate_frame(
                &frame,
                table_id,
                glyphs.glyphs().len() as u32,
                &budget,
                &token,
            )
            .unwrap();
            assert_eq!(frame.cells().len(), (columns * rows) as usize);
            for cell in frame.cells() {
                assert_eq!(cell.glyph(), blank);
                assert_eq!(cell.fg_srgba8(), color.to_be_bytes());
                assert_eq!(cell.bg_srgba8(), color.to_be_bytes());
            }
        }
    }
}

#[test]
fn blank_glyph_is_the_space_entry_regardless_of_table_order() {
    let glyphs = table_for(" AB");
    assert_eq!(
        glyphs.glyphs()[blank_index(&glyphs) as usize].character(),
        ' '
    );
    let live = runtime(SolidConfig::opaque_neutral(), &glyphs, 3, 2, true);
    let table_id = GlyphTableId::new(*glyphs.fingerprint());
    let frame = live
        .render_ascii_frame(
            FrameMetadata::new(table_id, 0, 0, 0, 16_667),
            &Budget::new(1_000_000, 0, 1_000_000),
            &CancellationToken::new(),
        )
        .unwrap();
    assert!(
        frame
            .cells()
            .iter()
            .all(|cell| cell.glyph() == blank_index(&glyphs))
    );
}

#[test]
fn missing_blank_glyph_is_a_typed_error_before_reservation() {
    let glyphs = table_for("AB");
    assert!(glyphs.glyphs().iter().all(|glyph| glyph.character() != ' '));
    let budget = SceneResourceBudget::default();
    let result = SceneRuntime::try_new(
        SceneParameters::DEFAULT,
        SceneDimensions::new(8, 4).unwrap(),
        SolidGenerator::new(&glyphs, SolidConfig::opaque_black()),
        &budget,
    );
    assert!(matches!(
        result,
        Err(Error::Malformed(MalformedReason::InvalidConfiguration))
    ));
    assert_eq!(budget.reserved_bytes(), 0);
}

#[test]
fn static_idle_has_zero_ticks_and_no_redraws() {
    let glyphs = table();
    for fps in [20, 30, 60] {
        let mut solid = runtime(SolidConfig::opaque_neutral(), &glyphs, 240, 68, true);
        let initial = solid.frame().to_vec();
        let snapshots = ApprovedSnapshots::empty();
        for frame in 0..fps * 60 {
            let report = solid
                .advance(elapsed_for_frame(frame, fps), &snapshots)
                .unwrap();
            assert!(!report.output_refreshed());
        }
        assert_eq!(solid.simulation_step_count(), 0);
        assert_eq!(solid.frame(), initial);
    }
    // Pointer observations never animate a solid.
    let mut solid = runtime(SolidConfig::transparent(), &glyphs, 16, 8, true);
    let snapshots = ApprovedSnapshots::filter(
        ascii_scene::SnapshotCapabilities::new(true, false, false, false),
        ascii_scene::SnapshotCandidates::new(Some(NormalizedPoint::new(1, 2)), None, None, None),
    );
    solid.advance(Duration::from_secs(60), &snapshots).unwrap();
    assert_eq!(solid.simulation_step_count(), 0);
}

#[test]
fn reduced_motion_and_motion_enabled_agree_and_are_deterministic() {
    let glyphs = table();
    let mut moving = runtime(SolidConfig::opaque_black(), &glyphs, 64, 36, true);
    let mut reduced = runtime(SolidConfig::opaque_black(), &glyphs, 64, 36, false);
    let mut repeat = runtime(SolidConfig::opaque_black(), &glyphs, 64, 36, true);
    for _ in 0..600 {
        for solid in [&mut moving, &mut reduced, &mut repeat] {
            solid
                .advance(Duration::from_millis(16), &ApprovedSnapshots::empty())
                .unwrap();
        }
    }
    assert_eq!(moving.frame(), reduced.frame());
    assert_eq!(moving.frame(), repeat.frame());
    assert_eq!(moving.simulation_step_count(), 0);
    assert_eq!(reduced.simulation_step_count(), 0);
}

#[test]
fn export_matches_live_validates_tracks_and_identifies_descriptor() {
    let glyphs = table();
    let dimensions = SceneDimensions::new(32, 16).unwrap();
    let parameters = SceneParameters::new(0x0155, 1.0, 0, 60, true).unwrap();
    let table_id = GlyphTableId::new(*glyphs.fingerprint());
    let budget = Budget::new(1_000_000, 0, 1_000_000);
    let token = CancellationToken::new();
    let metadata = FrameMetadata::new(table_id, 60, 42, 1_000_000, 16_667);
    for config in SOLID_PRESETS.iter().map(|p| p.config) {
        let live = runtime(config, &glyphs, 32, 16, true);
        let expected = live.render_ascii_frame(metadata, &budget, &token).unwrap();
        for track in [
            ExportSignalTrack::IdleFallback,
            ExportSignalTrack::Recorded(&[]),
        ] {
            let export =
                ExportContext::new(parameters, 123, [7; 32], *glyphs.fingerprint(), track).unwrap();
            let offline = export
                .execute_frame_with(
                    dimensions,
                    600,
                    &SceneResourceBudget::default(),
                    SolidGenerator::new(&glyphs, config),
                )
                .unwrap();
            assert_eq!(offline.generator_descriptor().id, "builtin.solid");
            assert_eq!(offline.generator_descriptor().version, 1);
            assert_eq!(offline.cells(), live.frame());
            assert_eq!(
                offline
                    .render_ascii_frame(metadata, &budget, &token)
                    .unwrap(),
                expected
            );
        }
    }
    let events = [RecordedEvent::new(
        0,
        RecordedEventKind::PointerPosition(NormalizedPoint::new(1, 2)),
    )];
    let export = ExportContext::new(
        parameters,
        0,
        [0; 32],
        *glyphs.fingerprint(),
        ExportSignalTrack::Recorded(&events),
    )
    .unwrap();
    assert!(matches!(
        export.execute_frame_with(
            dimensions,
            60,
            &SceneResourceBudget::default(),
            SolidGenerator::new(&glyphs, SolidConfig::opaque_black()),
        ),
        Err(Error::Malformed(MalformedReason::InvalidConfiguration))
    ));
}

#[test]
fn snapshots_enforce_identity_limits_and_cancellation() {
    let glyphs = table();
    let live = runtime(SolidConfig::opaque_neutral(), &glyphs, 32, 16, true);
    let table_id = GlyphTableId::new(*glyphs.fingerprint());
    let metadata = FrameMetadata::new(table_id, 0, 1, 0, 16_667);
    let wrong = FrameMetadata::new(GlyphTableId::new([0; 32]), 0, 1, 0, 16_667);
    let cells = 32 * 16_u64;
    let bytes = cells * core::mem::size_of::<ascii_core::AsciiCell>() as u64;
    let token = CancellationToken::new();
    assert_eq!(
        live.render_ascii_frame(wrong, &Budget::new(bytes, 0, cells), &token),
        Err(Error::Malformed(MalformedReason::GlyphTableMismatch))
    );
    assert_eq!(
        live.render_ascii_frame(metadata, &Budget::new(bytes - 1, 0, cells), &token),
        Err(Error::BudgetExceeded(BudgetKind::FrameBytes))
    );
    assert_eq!(
        live.render_ascii_frame(metadata, &Budget::new(bytes, 0, cells - 1), &token),
        Err(Error::BudgetExceeded(BudgetKind::WorkUnits))
    );
    live.render_ascii_frame(metadata, &Budget::new(bytes, 0, cells), &token)
        .unwrap();
    token.cancel();
    assert_eq!(
        live.render_ascii_frame(metadata, &Budget::new(bytes, 0, cells), &token),
        Err(Error::Cancelled)
    );
}

#[test]
fn grid_limits_reject_before_runtime_reservation() {
    let glyphs = table();
    assert!(SceneDimensions::new(0, 10).is_err());
    assert!(SceneDimensions::new(1_025, 10).is_err());
    let budget = SceneResourceBudget::new(0);
    assert!(
        SceneRuntime::try_new(
            SceneParameters::DEFAULT,
            SceneDimensions::new(10, 10).unwrap(),
            SolidGenerator::new(&glyphs, SolidConfig::opaque_black()),
            &budget,
        )
        .is_err()
    );
    assert_eq!(budget.reserved_bytes(), 0);
}

#[test]
fn six_hundred_step_timeline_per_preset_keeps_state_within_ceiling() {
    let glyphs = table();
    for preset in SOLID_PRESETS {
        let mut solid = runtime(preset.config, &glyphs, 160, 90, true);
        let ceiling = solid.resource_estimate().total_bytes();
        let initial = solid.frame().to_vec();
        for _ in 0..600 {
            solid
                .advance(
                    Duration::from_nanos(16_666_667),
                    &ApprovedSnapshots::empty(),
                )
                .unwrap();
            assert_eq!(solid.resource_estimate().total_bytes(), ceiling);
        }
        assert_eq!(solid.frame(), initial);
        assert_eq!(solid.simulation_step_count(), 0);
    }
}

#[test]
#[ignore = "performance benchmark; run explicitly on an isolated measurement host"]
fn benchmark_27_sixty_second_timelines() {
    let glyphs = table();
    for preset in SOLID_PRESETS {
        for columns in [160, 240, 320] {
            for fps in [20, 30, 60] {
                let rows = columns * 9 / 16;
                let mut solid = runtime(preset.config, &glyphs, columns, rows, true);
                let snapshots = ApprovedSnapshots::empty();
                let mut timings = Vec::with_capacity((fps * 60) as usize);
                for frame in 0..fps * 60 {
                    let elapsed = elapsed_for_frame(frame, fps);
                    let start = Instant::now();
                    solid.advance(elapsed, &snapshots).unwrap();
                    timings.push(start.elapsed().as_nanos());
                }
                assert_eq!(solid.simulation_step_count(), 0);
                timings.sort_unstable();
                let percentile = |p: usize| timings[(timings.len() - 1) * p / 100];
                eprintln!(
                    "solid-bench preset={} columns={columns} fps={fps} p50_ns={} p95_ns={} p99_ns={} logical_state_bytes={}",
                    preset.name,
                    percentile(50),
                    percentile(95),
                    percentile(99),
                    solid.resource_estimate().total_bytes(),
                );
            }
        }
    }
}
