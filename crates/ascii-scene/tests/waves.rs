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
    AsciiCell, Budget, BudgetKind, CancellationToken, Error, FrameMetadata, GlyphTableId,
    MalformedReason, validate_frame,
};
use ascii_scene::{
    ApprovedSnapshots, ExportContext, ExportSignalTrack, NormalizedButtonEvent, NormalizedPoint,
    ParameterDefault, ParameterKind, RecordedEvent, RecordedEventKind, SceneDimensions,
    SceneParameters, SceneResourceBudget, SceneRuntime, SnapshotCandidates, SnapshotCapabilities,
    WAVE_FIELD_DESCRIPTOR, WAVE_FIELD_PRESETS, WaveFieldConfig, WaveFieldGenerator,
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
    config: WaveFieldConfig,
    glyphs: &'a ascii_convert::GlyphTable,
    columns: u32,
    rows: u32,
    simulation_hz: u16,
) -> SceneRuntime<WaveFieldGenerator<'a>> {
    let dimensions = SceneDimensions::new(columns, rows).unwrap();
    let parameters = SceneParameters::new(0x0155, 1.0, 2_000, simulation_hz, true).unwrap();
    SceneRuntime::try_new(
        parameters,
        dimensions,
        WaveFieldGenerator::new(glyphs, config),
        &SceneResourceBudget::default(),
    )
    .unwrap()
}

fn hash(frame: &[char]) -> u64 {
    frame.iter().fold(0xcbf2_9ce4_8422_2325, |hash, character| {
        (hash ^ u64::from(*character as u32)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}
fn config_hash(config: WaveFieldConfig) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for value in [
        config.amplitude_q16(),
        config.frequency_q16(),
        config.speed_q16(),
        config.color_rgba(),
    ] {
        for byte in value.to_le_bytes() {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    hash
}

fn elapsed_for_frame(frame: u32, frames_per_second: u32) -> Duration {
    let fps = u64::from(frames_per_second);
    let base = 1_000_000_000 / fps;
    let extra_nanos = 1_000_000_000 % fps;
    let extra_frame = u64::from(frame % frames_per_second) < extra_nanos;
    Duration::from_nanos(base + if extra_frame { 1 } else { 0 })
}

fn advance_for(runtime: &mut SceneRuntime<WaveFieldGenerator<'_>>, frames_per_second: u32) {
    let snapshots = ApprovedSnapshots::empty();
    for frame in 0..frames_per_second * 60 {
        runtime
            .advance(elapsed_for_frame(frame, frames_per_second), &snapshots)
            .unwrap();
    }
}

#[test]
fn preset_bounds_and_exact_values_are_explicit() {
    let glyphs = table();
    assert_eq!(
        glyphs.fingerprint(),
        &[
            0x6c, 0x6a, 0xbc, 0x84, 0xe1, 0x24, 0x64, 0x19, 0xc3, 0x54, 0x5d, 0x76, 0xb4, 0x44,
            0x87, 0xfd, 0x28, 0xb2, 0x3c, 0xb4, 0xe4, 0xc6, 0xe6, 0x14, 0x06, 0xaf, 0x16, 0xe7,
            0xa8, 0x7b, 0x42, 0xf4
        ]
    );
    assert_eq!(WAVE_FIELD_DESCRIPTOR.id, "builtin.wave-field");
    assert!(WAVE_FIELD_DESCRIPTOR.supported_signals.is_empty());
    assert!(WAVE_FIELD_DESCRIPTOR.presets.is_empty());
    assert_eq!(WAVE_FIELD_DESCRIPTOR.parameters.len(), 4);
    assert_eq!(WAVE_FIELD_PRESETS.len(), 3);
    let calm = WAVE_FIELD_PRESETS[0];
    assert_eq!(calm.name, "calm");
    assert_eq!(calm.config.amplitude(), 0.5);
    assert_eq!(calm.config.frequency(), 2.0);
    assert_eq!(calm.config.speed(), 0.5);
    assert_eq!(calm.config.color_rgba(), 0x66cc_ffff);
    assert_eq!(config_hash(calm.config), 0x4edd_48d9_b0f9_6007);
    let contour = WAVE_FIELD_PRESETS[1];
    assert_eq!(contour.name, "contour");
    assert_eq!(contour.config.amplitude(), 2.0);
    assert_eq!(contour.config.frequency(), 5.0);
    assert_eq!(contour.config.speed(), 1.0);
    assert_eq!(contour.config.color_rgba(), 0xffff_ffff);
    let still = WAVE_FIELD_PRESETS[2];
    assert_eq!(still.name, "still");
    assert_eq!(still.config.speed(), 0.0);
    assert!(WaveFieldConfig::new(10.0, 20.0, 10.0, 0).is_ok());
    assert!(WaveFieldConfig::new(-0.01, 2.0, 0.5, 0).is_err());
    assert!(WaveFieldConfig::new(0.5, 20.01, 0.5, 0).is_err());
    assert!(WaveFieldConfig::new(0.5, 2.0, f32::INFINITY, 0).is_err());
    assert!(WaveFieldConfig::from_hex_rgba(1.0, 2.0, 1.0, "66ccffff").is_err());
    assert!(WaveFieldConfig::from_hex_rgba(1.0, 2.0, 1.0, "#+1234567").is_err());
    assert!(WaveFieldConfig::from_hex_rgba(1.0, 2.0, 1.0, "#-1234567").is_err());
    assert_eq!(
        WaveFieldConfig::from_hex_rgba(1.0, 2.0, 1.0, "#66ccffff")
            .unwrap()
            .color_rgba(),
        0x66cc_ffff
    );
}

#[test]
fn simulation_hash_matches_at_20_30_and_60_presentations() {
    let glyphs = table();
    let mut hashes = [0; 3];
    for (index, fps) in [20, 30, 60].into_iter().enumerate() {
        let mut runtime = runtime(WaveFieldConfig::calm(), &glyphs, 80, 40, 60);
        advance_for(&mut runtime, fps);
        hashes[index] = hash(runtime.frame());
        assert_eq!(runtime.simulation_step_count(), 3_600);
    }
    assert_eq!(hashes[0], hashes[1]);
    assert_eq!(hashes[1], hashes[2]);
}

#[test]
fn measured_coverage_wave_has_independent_golden_frames() {
    let glyphs = table();
    let config = WaveFieldConfig::new(10.0, 1.0, 0.25, 0xffff_ffff).unwrap();
    let mut wave = runtime(config, &glyphs, 8, 1, 60);
    assert_eq!(wave.frame(), &['A', 'A', 'A', 'A', 'A', 'A', ' ', 'A']);
    assert_eq!(hash(wave.frame()), 0x2a1e_c40c_eb6b_f270);
    for frame in 0..20 {
        wave.advance(elapsed_for_frame(frame, 20), &ApprovedSnapshots::empty())
            .unwrap();
    }
    assert_eq!(wave.simulation_step_count(), 60);
    assert_eq!(wave.frame(), &['A', 'A', 'A', 'A', ' ', 'A', 'A', 'A']);
    assert_eq!(hash(wave.frame()), 0x6523_9f07_fd7a_1254);
}

#[test]
fn zero_amplitude_uses_nearest_measured_coverage() {
    let font = synthetic_font::synthetic_font(false);
    let repertoire = GlyphRepertoire::new(" A").unwrap();
    let geometry = GlyphConfig::new(8.0, 8, 12, 9).unwrap();
    let glyphs = build_glyph_table(
        &font,
        &repertoire,
        &geometry,
        &Budget::new(1_000_000, 1_000_000, 1_000_000),
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(glyphs.glyphs()[0].character(), ' ');
    assert_eq!(glyphs.glyphs()[1].character(), 'A');
    let config = WaveFieldConfig::new(0.0, 20.0, 10.0, 0).unwrap();
    let mut wave = runtime(config, &glyphs, 8, 4, 60);
    let middle =
        glyphs.glyphs()[ascii_convert::match_coverage(&glyphs, 0.5).unwrap() as usize].character();
    assert!(wave.frame().iter().all(|cell| *cell == middle));
    let report = wave
        .advance(Duration::from_secs(1), &ApprovedSnapshots::empty())
        .unwrap();
    assert_eq!(wave.simulation_step_count(), 0);
    assert!(!report.output_refreshed());
    assert!(wave.frame().iter().all(|cell| *cell == middle));
}

#[test]
fn full_amplitude_reaches_both_extrema_at_equal_simulation_times() {
    let glyphs = table();
    let config = WaveFieldConfig::new(10.0, 0.0, 0.25, 0xffff_ffff).unwrap();
    let matched = |coverage| {
        glyphs.glyphs()[ascii_convert::match_coverage(&glyphs, coverage).unwrap() as usize]
            .character()
    };
    for fps in [20, 30, 60] {
        let mut wave = runtime(config, &glyphs, 8, 4, 60);
        assert!(wave.frame().iter().all(|cell| *cell == matched(0.5)));
        for frame in 0..fps * 3 {
            wave.advance(elapsed_for_frame(frame, fps), &ApprovedSnapshots::empty())
                .unwrap();
            if frame + 1 == fps {
                assert_eq!(wave.simulation_step_count(), 60);
                assert!(wave.frame().iter().all(|cell| *cell == matched(1.0)));
            }
        }
        assert_eq!(wave.simulation_step_count(), 180);
        assert!(wave.frame().iter().all(|cell| *cell == matched(0.0)));
    }
}

#[test]
fn wave_samples_use_the_shared_coverage_matcher() {
    let glyphs = table();
    let config = WaveFieldConfig::new(10.0, 1.0, 0.0, 0).unwrap();
    let wave = runtime(config, &glyphs, 8, 1, 60);
    let peak = 32_767_i64;
    let eighth = 16 * 12_288 * peak / (5 * 65_536 - 4 * 12_288);
    let samples = [0, eighth, peak, eighth, 0, -eighth, -peak, -eighth];
    for (cell, sample) in wave.frame().iter().zip(samples) {
        let coverage = (peak + sample) as f64 / (2 * peak) as f64;
        let index = ascii_convert::match_coverage(&glyphs, coverage).unwrap() as usize;
        assert_eq!(*cell, glyphs.glyphs()[index].character());
    }
}

#[test]
fn zero_frequency_and_amplitude_remain_finite_and_bounded() {
    let glyphs = table();
    for config in [
        WaveFieldConfig::new(0.0, 0.0, 0.0, 0).unwrap(),
        WaveFieldConfig::new(10.0, 0.0, 10.0, 0xffff_ffff).unwrap(),
        WaveFieldConfig::new(0.0, 20.0, 10.0, 0).unwrap(),
        WaveFieldConfig::new(10.0, 20.0, 0.0, 0).unwrap(),
    ] {
        let mut runtime = runtime(config, &glyphs, 160, 90, 60);
        let initial = hash(runtime.frame());
        let snapshots = ApprovedSnapshots::empty();
        for _ in 0..600 {
            runtime
                .advance(Duration::from_millis(10), &snapshots)
                .unwrap();
            assert!(
                runtime
                    .frame()
                    .iter()
                    .all(|cell| glyphs.glyphs().iter().any(|g| g.character() == *cell))
            );
        }
        if config.amplitude_q16() == 0 {
            assert!(
                runtime
                    .frame()
                    .iter()
                    .all(|cell| *cell == runtime.frame()[0])
            );
        }
        if config.frequency_q16() == 0 {
            assert!(
                runtime
                    .frame()
                    .iter()
                    .all(|cell| *cell == runtime.frame()[0])
            );
        } else if config.speed_q16() == 0 {
            assert_eq!(hash(runtime.frame()), initial);
        }
    }
}

#[test]
fn deterministic_seed_and_unsupported_inputs_do_not_create_ripples() {
    let glyphs = table();
    let mut first = runtime(WaveFieldConfig::contour(), &glyphs, 64, 36, 60);
    let mut second = runtime(WaveFieldConfig::contour(), &glyphs, 64, 36, 60);
    let pointer = NormalizedPoint::new(32_768, 32_768);
    let snapshots = ApprovedSnapshots::filter(
        SnapshotCapabilities::new(true, false, false, false),
        SnapshotCandidates::new(Some(pointer), None, None, None),
    );
    for _ in 0..300 {
        first
            .advance(Duration::from_millis(16), &snapshots)
            .unwrap();
        second
            .advance(Duration::from_millis(16), &ApprovedSnapshots::empty())
            .unwrap();
    }
    assert_eq!(hash(first.frame()), hash(second.frame()));
}

#[test]
fn approved_button_batches_do_not_become_wave_impulses() {
    let glyphs = table();
    let mut observed = runtime(WaveFieldConfig::contour(), &glyphs, 32, 16, 60);
    let mut idle = runtime(WaveFieldConfig::contour(), &glyphs, 32, 16, 60);
    let events = [
        NormalizedButtonEvent::new(1, true),
        NormalizedButtonEvent::new(1, false),
    ];
    let snapshots = ApprovedSnapshots::filter(
        SnapshotCapabilities::new(true, true, false, false),
        SnapshotCandidates::new(
            Some(NormalizedPoint::new(32_768, 32_768)),
            Some(&events),
            None,
            None,
        ),
    );
    assert_eq!(snapshots.pointer_buttons(), Some(events.as_slice()));
    for frame in 0..60 {
        let elapsed = elapsed_for_frame(frame, 60);
        observed.advance(elapsed, &snapshots).unwrap();
        idle.advance(elapsed, &ApprovedSnapshots::empty()).unwrap();
        assert_eq!(observed.frame(), idle.frame());
        assert_eq!(
            observed.simulation_step_count(),
            idle.simulation_step_count()
        );
    }
    assert_eq!(observed.simulation_step_count(), 60);
}

#[test]
fn still_and_reduced_motion_do_not_evolve() {
    let glyphs = table();
    let mut still = runtime(WaveFieldConfig::still(), &glyphs, 80, 40, 60);
    let before = hash(still.frame());
    still
        .advance(Duration::from_secs(60), &ApprovedSnapshots::empty())
        .unwrap();
    assert_eq!(hash(still.frame()), before);
    let mut zero_amplitude = runtime(
        WaveFieldConfig::new(0.0, 20.0, 10.0, 0).unwrap(),
        &glyphs,
        80,
        40,
        60,
    );
    let before = hash(zero_amplitude.frame());
    let report = zero_amplitude
        .advance(Duration::from_secs(60), &ApprovedSnapshots::empty())
        .unwrap();
    assert_eq!(hash(zero_amplitude.frame()), before);
    assert_eq!(zero_amplitude.simulation_step_count(), 0);
    assert!(!report.output_refreshed());
    let dimensions = SceneDimensions::new(80, 40).unwrap();
    let parameters = SceneParameters::new(0x0155, 1.0, 2_000, 60, false).unwrap();
    let mut reduced = SceneRuntime::try_new(
        parameters,
        dimensions,
        WaveFieldGenerator::new(&glyphs, WaveFieldConfig::calm()),
        &SceneResourceBudget::default(),
    )
    .unwrap();
    let before = hash(reduced.frame());
    reduced
        .advance(Duration::from_secs(60), &ApprovedSnapshots::empty())
        .unwrap();
    assert_eq!(hash(reduced.frame()), before);
    assert_eq!(reduced.simulation_step_count(), 0);
}

#[test]
fn wave_export_validates_tracks_and_identifies_descriptor_and_schema() {
    let glyphs = table();
    let dimensions = SceneDimensions::new(32, 16).unwrap();
    let parameters = SceneParameters::new(0x0155, 1.0, 0, 60, true).unwrap();
    let budget = SceneResourceBudget::default();
    let descriptor = &WAVE_FIELD_DESCRIPTOR;
    assert_eq!(
        (
            descriptor.id,
            descriptor.version,
            descriptor.parameter_schema_version
        ),
        ("builtin.wave-field", 2, 1)
    );
    assert!(descriptor.deterministic_export);
    assert!(descriptor.supported_signals.is_empty());
    let schema: Vec<_> = descriptor
        .parameters
        .iter()
        .map(|p| (p.name, p.kind, p.minimum, p.maximum, p.default))
        .collect();
    assert_eq!(
        schema,
        vec![
            (
                "amplitude",
                ParameterKind::FiniteFloat,
                Some(0.0),
                Some(10.0),
                ParameterDefault::Float(0.5)
            ),
            (
                "frequency",
                ParameterKind::FiniteFloat,
                Some(0.0),
                Some(20.0),
                ParameterDefault::Float(2.0)
            ),
            (
                "speed",
                ParameterKind::FiniteFloat,
                Some(0.0),
                Some(10.0),
                ParameterDefault::Float(0.5)
            ),
            (
                "color",
                ParameterKind::ColorRgba,
                None,
                None,
                ParameterDefault::ColorRgba(0x66cc_ffff)
            ),
        ]
    );

    for track in [
        ExportSignalTrack::IdleFallback,
        ExportSignalTrack::Recorded(&[]),
    ] {
        let export =
            ExportContext::new(parameters, 123, [7; 32], *glyphs.fingerprint(), track).unwrap();
        let frame = export
            .execute_frame_with(
                dimensions,
                60,
                &budget,
                WaveFieldGenerator::new(&glyphs, WaveFieldConfig::calm()),
            )
            .unwrap();
        assert_eq!(frame.generator_descriptor().id, descriptor.id);
        assert_eq!(frame.generator_descriptor().version, descriptor.version);
        assert_eq!(frame.generator_descriptor().parameter_schema_version, 1);
        assert_eq!(frame.settings_fingerprint(), [7; 32]);
        assert_eq!(frame.font_identity(), *glyphs.fingerprint());
        assert_eq!(frame.selected_start_timestamp_unix_ms(), 123);
    }
    for kind in [
        RecordedEventKind::PointerPosition(NormalizedPoint::new(1, 2)),
        RecordedEventKind::PointerButton {
            button: 1,
            pressed: true,
        },
        RecordedEventKind::PointerButton {
            button: 1,
            pressed: false,
        },
    ] {
        // Events beyond the requested frame must not evade track validation.
        for step in [0, 61] {
            let events = [RecordedEvent::new(step, kind)];
            let export = ExportContext::new(
                parameters,
                0,
                [0; 32],
                *glyphs.fingerprint(),
                ExportSignalTrack::Recorded(&events),
            )
            .unwrap();
            let before = budget.reserved_bytes();
            assert!(matches!(
                export.execute_frame_with(
                    dimensions,
                    60,
                    &budget,
                    WaveFieldGenerator::new(&glyphs, WaveFieldConfig::calm()),
                ),
                Err(Error::Malformed(MalformedReason::InvalidConfiguration))
            ));
            assert_eq!(budget.reserved_bytes(), before);
        }
    }
}

#[test]
fn colored_wave_frames_match_character_output_and_offline_replay() {
    let glyphs = table();
    let dimensions = SceneDimensions::new(32, 16).unwrap();
    let table_id = GlyphTableId::new(*glyphs.fingerprint());
    let budget = Budget::new(1_000_000, 0, 1_000_000);
    let token = CancellationToken::new();
    for (speed, background_motion) in [(0.0, true), (0.25, false), (0.25, true)] {
        let parameters = SceneParameters::new(0x0155, 1.0, 0, 60, background_motion).unwrap();
        for color in [0x12a4_e3ff, 0x12a4_e3b7, 0x12a4_e300] {
            let config = WaveFieldConfig::new(10.0, 1.0, speed, color).unwrap();
            let mut live = SceneRuntime::try_new(
                parameters,
                dimensions,
                WaveFieldGenerator::new(&glyphs, config),
                &SceneResourceBudget::default(),
            )
            .unwrap();
            let initial = live.frame().to_vec();
            for _ in 0..60 {
                live.advance(
                    Duration::from_nanos(16_666_667),
                    &ApprovedSnapshots::empty(),
                )
                .unwrap();
            }
            if speed == 0.0 || !background_motion {
                assert_eq!(live.frame(), initial);
            } else {
                assert_ne!(live.frame(), initial);
            }
            let metadata = FrameMetadata::new(table_id, 60, 42, 1_000_000, 16_667);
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
                let index = glyphs
                    .glyphs()
                    .iter()
                    .position(|glyph| glyph.character() == character)
                    .unwrap();
                assert_eq!(cell.glyph() as usize, index);
            }
            let export = ExportContext::new(
                parameters,
                123,
                [7; 32],
                *glyphs.fingerprint(),
                ExportSignalTrack::IdleFallback,
            )
            .unwrap();
            let offline = export
                .execute_frame_with(
                    dimensions,
                    60,
                    &SceneResourceBudget::default(),
                    WaveFieldGenerator::new(&glyphs, config),
                )
                .unwrap();
            assert_eq!(offline.cells(), live.frame());
            assert_eq!(
                offline
                    .render_ascii_frame(metadata, &budget, &token)
                    .unwrap(),
                frame
            );
            let repeated = export
                .execute_frame_with(
                    dimensions,
                    60,
                    &SceneResourceBudget::default(),
                    WaveFieldGenerator::new(&glyphs, config),
                )
                .unwrap();
            assert_eq!(
                repeated
                    .render_ascii_frame(metadata, &budget, &token)
                    .unwrap(),
                frame
            );
        }
    }
    let config = WaveFieldConfig::new(0.0, 1.0, 0.0, 0x12a4_e3b7).unwrap();
    let live = runtime(config, &glyphs, 8, 4, 60);
    let metadata = FrameMetadata::new(table_id, 0, 0, 0, 16_667);
    let frame = live.render_ascii_frame(metadata, &budget, &token).unwrap();
    let expected = ascii_convert::match_coverage(&glyphs, 0.5).unwrap();
    assert!(frame.cells().iter().all(|cell| cell.glyph() == expected));
}

#[test]
fn colored_wave_frames_enforce_identity_limits_and_cancellation() {
    let glyphs = table();
    let dimensions = SceneDimensions::new(32, 16).unwrap();
    let parameters = SceneParameters::new(1, 1.0, 0, 60, true).unwrap();
    let config = WaveFieldConfig::calm();
    let live = SceneRuntime::try_new(
        parameters,
        dimensions,
        WaveFieldGenerator::new(&glyphs, config),
        &SceneResourceBudget::default(),
    )
    .unwrap();
    let table_id = GlyphTableId::new(*glyphs.fingerprint());
    let other_id = GlyphTableId::new([0; 32]);
    let metadata = FrameMetadata::new(table_id, 0, 1, 0, 16_667);
    let wrong_metadata = FrameMetadata::new(other_id, 0, 1, 0, 16_667);
    let cells = dimensions.grid_size().cell_count();
    let bytes = cells * core::mem::size_of::<AsciiCell>() as u64;
    let work = cells * (glyphs.glyphs().len() as u64 + 2);
    let budget = Budget::new(bytes, 0, work);
    let token = CancellationToken::new();
    let export = |identity| {
        ExportContext::new(
            parameters,
            0,
            [0; 32],
            identity,
            ExportSignalTrack::IdleFallback,
        )
        .unwrap()
        .execute_frame_with(
            dimensions,
            0,
            &SceneResourceBudget::default(),
            WaveFieldGenerator::new(&glyphs, config),
        )
        .unwrap()
    };
    let offline = export(*glyphs.fingerprint());
    let wrong_export = export(*other_id.as_bytes());
    let mismatch = Error::Malformed(MalformedReason::GlyphTableMismatch);
    assert_eq!(
        live.render_ascii_frame(wrong_metadata, &budget, &token),
        Err(mismatch)
    );
    assert_eq!(
        offline.render_ascii_frame(wrong_metadata, &budget, &token),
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
        live.render_ascii_frame(metadata, &Budget::new(bytes - 1, 0, work), &token),
        offline.render_ascii_frame(metadata, &Budget::new(bytes - 1, 0, work), &token),
    ] {
        assert_eq!(result, Err(Error::BudgetExceeded(BudgetKind::FrameBytes)));
    }
    for result in [
        live.render_ascii_frame(metadata, &Budget::new(bytes, 0, work - 1), &token),
        offline.render_ascii_frame(metadata, &Budget::new(bytes, 0, work - 1), &token),
    ] {
        assert_eq!(result, Err(Error::BudgetExceeded(BudgetKind::WorkUnits)));
    }
    live.render_ascii_frame(metadata, &budget, &token).unwrap();
    offline
        .render_ascii_frame(metadata, &budget, &token)
        .unwrap();
    token.cancel();
    assert_eq!(
        live.render_ascii_frame(metadata, &budget, &token),
        Err(Error::Cancelled)
    );
    assert_eq!(
        offline.render_ascii_frame(metadata, &budget, &token),
        Err(Error::Cancelled)
    );
}

#[test]
#[ignore = "performance benchmark; run explicitly on an isolated measurement host"]
fn benchmark_27_sixty_second_timelines() {
    let glyphs = table();
    let cases = [
        ("calm", WaveFieldConfig::calm()),
        ("contour", WaveFieldConfig::contour()),
        ("still", WaveFieldConfig::still()),
    ];
    for (name, config) in cases {
        for columns in [160, 240, 320] {
            for fps in [20, 30, 60] {
                let rows = columns * 9 / 16;
                let mut runtime = runtime(config, &glyphs, columns, rows, 60);
                let snapshots = ApprovedSnapshots::empty();
                let mut timings = Vec::with_capacity((fps * 60) as usize);
                for frame in 0..fps * 60 {
                    let elapsed = elapsed_for_frame(frame, fps);
                    let start = Instant::now();
                    runtime.advance(elapsed, &snapshots).unwrap();
                    timings.push(start.elapsed().as_nanos());
                }
                timings.sort_unstable();
                let percentile = |p: usize| timings[(timings.len() - 1) * p / 100];
                eprintln!(
                    "wave-bench preset={name} columns={columns} fps={fps} p50_ns={} p95_ns={} p99_ns={} logical_state_bytes={}",
                    percentile(50),
                    percentile(95),
                    percentile(99),
                    runtime.resource_estimate().total_bytes(),
                );
            }
        }
    }
}

#[test]
fn config_and_grid_reject_before_runtime_reservation() {
    let glyphs = table();
    let budget = SceneResourceBudget::new(0);
    assert!(SceneDimensions::new(0, 10).is_err());
    assert!(SceneDimensions::new(1_025, 10).is_err());
    let parameters = SceneParameters::DEFAULT;
    assert!(WaveFieldConfig::new(f32::NAN, 2.0, 0.5, 0).is_err());
    assert_eq!(budget.reserved_bytes(), 0);
    assert!(
        SceneRuntime::try_new(
            parameters,
            SceneDimensions::new(10, 10).unwrap(),
            WaveFieldGenerator::new(&glyphs, WaveFieldConfig::calm()),
            &budget,
        )
        .is_err()
    );
    assert_eq!(budget.reserved_bytes(), 0);
}
