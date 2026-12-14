#[allow(dead_code)]
mod clock_font {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../ascii-convert/tests/support/synthetic_font.rs"
    ));

    /// Source-built font mapping the clock alphabet onto the fixture's rectangle glyphs.
    pub fn clock_font() -> Vec<u8> {
        let glyphs = vec![
            rectangle(600, 800),
            Vec::new(),
            rectangle(500, 700),
            rectangle(350, 700),
        ];
        let mut mappings: Vec<(u16, u16)> = vec![(0x20, 1), (0x2d, 2), (0x2e, 3)];
        mappings.extend((0x30u16..=0x39).map(|code| (code, 2 + code % 2)));
        mappings.extend(
            [
                0x3a_u16, 0x3f, 0x41, 0x43, 0x49, 0x4c, 0x4d, 0x50, 0x53, 0x57, 0x61, 0x6d, 0x6e,
                0x70, 0x76,
            ]
            .map(|code| (code, 2 + code % 2)),
        );
        let segments = mappings.len() + 1;
        let segments_x2 = u16::try_from(segments * 2).unwrap();
        let search_power = 1u16 << segments.ilog2();
        let search_range = search_power * 2;
        let mut subtable = Vec::new();
        push_u16(&mut subtable, 4);
        push_u16(&mut subtable, 0);
        push_u16(&mut subtable, 0);
        push_u16(&mut subtable, segments_x2);
        push_u16(&mut subtable, search_range);
        push_u16(&mut subtable, u16::try_from(search_power.ilog2()).unwrap());
        push_u16(&mut subtable, segments_x2 - search_range);
        for &(code, _) in &mappings {
            push_u16(&mut subtable, code);
        }
        push_u16(&mut subtable, 0xffff);
        push_u16(&mut subtable, 0);
        for &(code, _) in &mappings {
            push_u16(&mut subtable, code);
        }
        push_u16(&mut subtable, 0xffff);
        for &(code, glyph) in &mappings {
            push_u16(&mut subtable, glyph.wrapping_sub(code));
        }
        push_u16(&mut subtable, 1);
        for _ in 0..segments {
            push_u16(&mut subtable, 0);
        }
        let length = u16::try_from(subtable.len()).unwrap();
        subtable[2..4].copy_from_slice(&length.to_be_bytes());
        let mut cmap = Vec::new();
        push_u16(&mut cmap, 0);
        push_u16(&mut cmap, 1);
        push_u16(&mut cmap, 3);
        push_u16(&mut cmap, 1);
        push_u32(&mut cmap, 12);
        cmap.extend_from_slice(&subtable);
        font_with_glyphs_and_cmap(glyphs, cmap)
    }
}

#[path = "support/generated_viewports.rs"]
mod viewports;

use std::time::{Duration, Instant};

use ascii_convert::{GlyphConfig, GlyphRepertoire, GlyphTable, build_glyph_table};
use ascii_core::{
    Budget, BudgetKind, CancellationToken, Error, FrameMetadata, GlyphTableId, MalformedReason,
    validate_frame,
};
use ascii_scene::{
    ApprovedSnapshots, CLOCK_TYPOGRAPHY_DESCRIPTOR, CLOCK_TYPOGRAPHY_MAX_SCALE,
    CLOCK_TYPOGRAPHY_MAX_TEXT_SCALARS, CLOCK_TYPOGRAPHY_MAX_TIMESTAMP_MS, CLOCK_TYPOGRAPHY_PRESETS,
    ClockAlignment, ClockFormat, ClockLocale, ClockTypographyConfig, ClockTypographyGenerator,
    ExportContext, ExportSignalTrack, ParameterKind, PresetMotion, SceneDimensions,
    SceneParameters, SceneResourceBudget, SceneRuntime,
};

const REPERTOIRE: &str = " -.0123456789:?ACIMPSWamnpv";
/// 2024-02-29T13:07:30.000Z
const T0: i64 = 1_709_212_050_000;

fn table_for(repertoire: &str) -> GlyphTable {
    let font = clock_font::clock_font();
    build_glyph_table(
        &font,
        &GlyphRepertoire::new(repertoire).unwrap(),
        &GlyphConfig::new(8.0, 8, 12, 9).unwrap(),
        &Budget::new(1_000_000, 1_000_000, 1_000_000),
        &CancellationToken::new(),
    )
    .unwrap()
}

fn params(hz: u16, motion: bool) -> SceneParameters {
    SceneParameters::new(7, 1.0, 0, hz, motion).unwrap()
}

fn runtime<'a>(
    config: ClockTypographyConfig,
    glyphs: &'a GlyphTable,
    columns: u32,
    rows: u32,
    hz: u16,
    motion: bool,
) -> SceneRuntime<ClockTypographyGenerator<'a>> {
    SceneRuntime::try_new(
        params(hz, motion),
        SceneDimensions::new(columns, rows).unwrap(),
        ClockTypographyGenerator::new(glyphs, config),
        &SceneResourceBudget::default(),
    )
    .unwrap()
}

fn config(format: ClockFormat, alignment: ClockAlignment) -> ClockTypographyConfig {
    ClockTypographyConfig::new(
        format,
        "",
        alignment,
        ClockLocale::EnUs,
        1,
        T0,
        0,
        0xffff_ffff,
    )
    .unwrap()
}

fn rows_of(frame: &[char], columns: usize) -> Vec<String> {
    frame
        .chunks(columns)
        .map(|row| row.iter().collect::<String>())
        .collect()
}

fn fnv(frame: &[char]) -> u64 {
    frame
        .iter()
        .fold(0xcbf2_9ce4_8422_2325, |hash, &character| {
            (hash ^ u64::from(u32::from(character))).wrapping_mul(0x0000_0100_0000_01b3)
        })
}

fn elapsed_for_frame(frame: u32, frames_per_second: u32) -> Duration {
    let fps = u64::from(frames_per_second);
    let base = 1_000_000_000 / fps;
    Duration::from_nanos(
        base + u64::from(u64::from(frame % frames_per_second) < 1_000_000_000 % fps),
    )
}

fn invalid() -> Error {
    Error::Malformed(MalformedReason::InvalidConfiguration)
}

#[test]
fn descriptor_presets_and_parsers_are_documented_and_bounded() {
    assert_eq!(CLOCK_TYPOGRAPHY_DESCRIPTOR.id, "builtin.clock-typography");
    assert!(CLOCK_TYPOGRAPHY_DESCRIPTOR.supported_signals.is_empty());
    assert_eq!(CLOCK_TYPOGRAPHY_DESCRIPTOR.limits.max_particles, 0);
    const { assert!(CLOCK_TYPOGRAPHY_DESCRIPTOR.deterministic_export) };
    assert!(
        CLOCK_TYPOGRAPHY_DESCRIPTOR
            .parameters
            .iter()
            .all(|p| !p.description.is_empty() && !p.group.is_empty())
    );
    assert!(
        CLOCK_TYPOGRAPHY_DESCRIPTOR
            .parameters
            .iter()
            .any(|p| p.kind == ParameterKind::ColorRgba)
    );
    let names: Vec<_> = CLOCK_TYPOGRAPHY_PRESETS.iter().map(|p| p.name).collect();
    assert_eq!(
        names,
        [
            "clock-24-hour-center",
            "date-left",
            "static-text-center",
            "reduced-motion"
        ]
    );
    for preset in CLOCK_TYPOGRAPHY_PRESETS {
        assert!(preset.cost_is_estimate);
        let config = ClockTypographyConfig::from_preset(preset.name).unwrap();
        assert_eq!(
            preset.motion == PresetMotion::Static,
            config.is_frozen() || config.format() == ClockFormat::StaticText
        );
    }
    assert!(ClockTypographyConfig::from_preset("nope").is_none());
    assert_eq!(
        ClockTypographyConfig::clock_24_hour().alignment(),
        ClockAlignment::Center
    );
    assert_eq!(
        ClockTypographyConfig::date_left().format(),
        ClockFormat::IsoDate
    );
    for (pattern, format) in [
        ("text", ClockFormat::StaticText),
        ("HH:mm", ClockFormat::Hours24Minutes),
        ("HH:mm:ss", ClockFormat::Hours24MinutesSeconds),
        ("hh:mm a", ClockFormat::Hours12Minutes),
        ("yyyy-MM-dd", ClockFormat::IsoDate),
        ("dd.MM.yyyy", ClockFormat::DayMonthYear),
    ] {
        assert_eq!(ClockFormat::parse(pattern), Ok(format));
    }
    for bad in [
        "",
        "HH",
        "hh:mm:ss a",
        "yyyy/MM/dd",
        "%H:%M",
        "HH:mm ",
        "H:mm",
        "\u{ff28}\u{ff28}:mm",
    ] {
        assert_eq!(ClockFormat::parse(bad), Err(invalid()), "{bad:?}");
    }
    assert_eq!(ClockLocale::parse("de-DE"), Ok(ClockLocale::DeDe));
    for bad in ["", "en", "fr-FR", "en-us", "tr-TR\u{0}"] {
        assert_eq!(ClockLocale::parse(bad), Err(invalid()), "{bad:?}");
    }
}

#[test]
fn malformed_configuration_fails_before_any_allocation() {
    let new = |text: &str, scale, start, offset| {
        ClockTypographyConfig::new(
            ClockFormat::StaticText,
            text,
            ClockAlignment::Left,
            ClockLocale::EnUs,
            scale,
            start,
            offset,
            0,
        )
    };
    assert!(new(&"a".repeat(CLOCK_TYPOGRAPHY_MAX_TEXT_SCALARS), 1, 0, 0).is_ok());
    // Boundary is measured in Unicode scalars, not bytes.
    assert!(new(&"\u{e9}".repeat(CLOCK_TYPOGRAPHY_MAX_TEXT_SCALARS), 1, 0, 0).is_ok());
    assert_eq!(
        new(&"a".repeat(CLOCK_TYPOGRAPHY_MAX_TEXT_SCALARS + 1), 1, 0, 0),
        Err(invalid())
    );
    for control in ["a\nb", "\t", "\u{0}", "\u{7f}", "\u{85}"] {
        assert_eq!(new(control, 1, 0, 0), Err(invalid()), "{control:?}");
    }
    assert_eq!(new("", 0, 0, 0), Err(invalid()));
    assert_eq!(new("", 5, 0, 0), Err(invalid()));
    assert_eq!(new("", 1, -1, 0), Err(invalid()));
    assert_eq!(
        new("", 1, CLOCK_TYPOGRAPHY_MAX_TIMESTAMP_MS + 1, 0),
        Err(invalid())
    );
    assert_eq!(new("", 1, i64::MAX, 0), Err(invalid()));
    assert_eq!(new("", 1, 0, -721), Err(invalid()));
    assert_eq!(new("", 1, 0, 841), Err(invalid()));
    assert!(new("", 4, CLOCK_TYPOGRAPHY_MAX_TIMESTAMP_MS, 840).is_ok());
    assert_eq!(
        ClockTypographyConfig::clock_24_hour().with_time(i64::MIN, 0),
        Err(invalid())
    );
    let budget = SceneResourceBudget::default();
    let glyphs = table_for(REPERTOIRE);
    // A table with no space glyph is rejected at preparation, before the reservation is kept.
    let no_blank = table_for("0123");
    let result = SceneRuntime::try_new(
        params(60, true),
        SceneDimensions::new(8, 4).unwrap(),
        ClockTypographyGenerator::new(&no_blank, ClockTypographyConfig::clock_24_hour()),
        &budget,
    );
    assert!(matches!(result, Err(Error::Malformed(_))));
    assert_eq!(budget.reserved_bytes(), 0);
    let tiny_budget = SceneResourceBudget::new(0);
    assert!(
        SceneRuntime::try_new(
            params(60, true),
            SceneDimensions::new(8, 4).unwrap(),
            ClockTypographyGenerator::new(&glyphs, ClockTypographyConfig::clock_24_hour()),
            &tiny_budget,
        )
        .is_err()
    );
    assert_eq!(tiny_budget.reserved_bytes(), 0);
}

#[test]
fn formats_render_exact_text_at_the_chosen_timestamp() {
    let glyphs = table_for(REPERTOIRE);
    let cases = [
        (ClockFormat::Hours24Minutes, 0, "13:07"),
        (ClockFormat::Hours24MinutesSeconds, 0, "13:07:30"),
        (ClockFormat::Hours12Minutes, 0, "01:07 PM"),
        (ClockFormat::IsoDate, 0, "2024-02-29"),
        (ClockFormat::DayMonthYear, 0, "29.02.2024"),
        // Fixed offsets move the civil time, including across the date line.
        (ClockFormat::Hours24Minutes, 600, "23:07"),
        (ClockFormat::IsoDate, 600, "2024-02-29"),
        (ClockFormat::IsoDate, 660, "2024-03-01"),
        (ClockFormat::Hours24Minutes, -840 + 120, "01:07"),
    ];
    for (format, offset, expected) in cases {
        let cfg = config(format, ClockAlignment::Left)
            .with_time(T0, offset)
            .unwrap();
        let live = runtime(cfg, &glyphs, 24, 1, 60, true);
        let row = rows_of(live.frame(), 24).remove(0);
        assert_eq!(row.trim_end(), expected, "{format:?} {offset}");
    }
    // 12-hour boundaries and locale day-period markers.
    for (start, locale, expected) in [
        (0_i64, ClockLocale::EnUs, "12:00 AM"),
        (12 * 3_600_000, ClockLocale::EnUs, "12:00 PM"),
        (12 * 3_600_000, ClockLocale::EnGb, "12:00 pm"),
        (13 * 3_600_000, ClockLocale::DeDe, "01:00 nm"),
        (3_600_000, ClockLocale::DeDe, "01:00 vm"),
    ] {
        let cfg = ClockTypographyConfig::new(
            ClockFormat::Hours12Minutes,
            "",
            ClockAlignment::Left,
            locale,
            1,
            start,
            0,
            0,
        )
        .unwrap();
        let live = runtime(cfg, &glyphs, 12, 1, 60, true);
        assert_eq!(rows_of(live.frame(), 12)[0].trim_end(), expected);
    }
    // The leap day rolls into March after the timestamp's local midnight.
    let cfg = config(ClockFormat::IsoDate, ClockAlignment::Left)
        .with_time(1_709_251_199_000, 0)
        .unwrap();
    let mut live = runtime(cfg, &glyphs, 12, 1, 60, true);
    assert_eq!(rows_of(live.frame(), 12)[0].trim_end(), "2024-02-29");
    for _ in 0..180 {
        live.advance(Duration::from_millis(17), &ApprovedSnapshots::empty())
            .unwrap();
    }
    assert_eq!(rows_of(live.frame(), 12)[0].trim_end(), "2024-03-01");
}

#[test]
fn alignment_scale_and_clipping_are_deterministic() {
    let glyphs = table_for(REPERTOIRE);
    for (alignment, expected_start) in [
        (ClockAlignment::Left, 0),
        (ClockAlignment::Center, 7),
        (ClockAlignment::Right, 15),
    ] {
        let live = runtime(
            config(ClockFormat::Hours24Minutes, alignment),
            &glyphs,
            20,
            3,
            60,
            true,
        );
        let rows = rows_of(live.frame(), 20);
        assert_eq!(rows[0].trim(), "");
        assert_eq!(rows[2].trim(), "");
        assert_eq!(rows[1].find("13:07"), Some(expected_start), "{alignment:?}");
    }
    // Aspect-aware scale 2: each glyph is two columns by one row; scale 4 is four by two.
    let two = ClockTypographyConfig::new(
        ClockFormat::Hours24Minutes,
        "",
        ClockAlignment::Left,
        ClockLocale::EnUs,
        2,
        T0,
        0,
        0,
    )
    .unwrap();
    let live = runtime(two, &glyphs, 12, 1, 60, true);
    assert_eq!(rows_of(live.frame(), 12)[0].trim_end(), "1133::0077");
    let four = ClockTypographyConfig::new(
        ClockFormat::Hours24Minutes,
        "",
        ClockAlignment::Left,
        ClockLocale::EnUs,
        4,
        T0,
        0,
        0,
    )
    .unwrap();
    let live = runtime(four, &glyphs, 20, 4, 60, true);
    let rows = rows_of(live.frame(), 20);
    assert_eq!(rows[0].trim(), "");
    assert_eq!(rows[1], "11113333::::00007777".to_owned());
    assert_eq!(rows[1], rows[2]);
    // Overflow clips: left keeps the start, right keeps the end, center clips both sides.
    for (alignment, expected) in [
        (ClockAlignment::Left, "13:0"),
        (ClockAlignment::Right, "3:07"),
        (ClockAlignment::Center, "3:07"),
    ] {
        let live = runtime(
            config(ClockFormat::Hours24Minutes, alignment),
            &glyphs,
            4,
            1,
            60,
            true,
        );
        assert_eq!(
            live.frame().iter().collect::<String>(),
            expected,
            "{alignment:?}"
        );
    }
    // A 1x1 grid is a valid bounded result.
    let live = runtime(
        config(ClockFormat::Hours24Minutes, ClockAlignment::Center),
        &glyphs,
        1,
        1,
        60,
        true,
    );
    assert_eq!(live.frame().len(), 1);
}

#[test]
fn unsupported_symbols_use_a_reported_fallback_never_a_hidden_substitution() {
    let glyphs = table_for(REPERTOIRE);
    let text = "AB\u{4e2d}C";
    assert_eq!(
        ClockTypographyGenerator::count_unsupported(&glyphs, text),
        2
    );
    assert_eq!(
        ClockTypographyGenerator::count_unsupported(&glyphs, "ACI"),
        0
    );
    let cfg = ClockTypographyConfig::new(
        ClockFormat::StaticText,
        text,
        ClockAlignment::Left,
        ClockLocale::EnUs,
        1,
        0,
        0,
        0xffff_ffff,
    )
    .unwrap();
    let live = runtime(cfg.clone(), &glyphs, 6, 1, 60, true);
    // '?' is in the table, so it is the fallback; U+FFFD is absent.
    assert_eq!(live.frame().iter().collect::<String>().trim_end(), "A??C");
    let no_question = table_for(" AC");
    let live = runtime(cfg, &no_question, 6, 1, 60, true);
    assert_eq!(live.frame().iter().collect::<String>().trim_end(), "A  C");
    // A clock whose digits are missing from the table degrades to the fallback, deterministically.
    let sparse = table_for(" :?");
    let live = runtime(
        config(ClockFormat::Hours24Minutes, ClockAlignment::Left),
        &sparse,
        6,
        1,
        60,
        true,
    );
    assert_eq!(live.frame().iter().collect::<String>().trim_end(), "??:??");
}

#[test]
fn static_text_has_no_timer_and_clock_invalidates_only_on_unit_change() {
    let glyphs = table_for(REPERTOIRE);
    for fps in [20_u32, 30, 60] {
        let hz = fps as u16;
        for (format, expected_refreshes) in [
            (ClockFormat::Hours24Minutes, 1_usize),
            (ClockFormat::Hours24MinutesSeconds, 60),
            (ClockFormat::IsoDate, 0),
        ] {
            let mut live = runtime(
                config(format, ClockAlignment::Center),
                &glyphs,
                40,
                3,
                hz,
                true,
            );
            let mut refreshes = 0;
            let mut last = live.frame().to_vec();
            for frame in 0..fps * 60 {
                let report = live
                    .advance(elapsed_for_frame(frame, fps), &ApprovedSnapshots::empty())
                    .unwrap();
                if report.output_refreshed() {
                    refreshes += 1;
                    assert_ne!(live.frame(), last, "refresh without a visible change");
                    last = live.frame().to_vec();
                } else {
                    assert_eq!(live.frame(), last);
                }
            }
            assert_eq!(refreshes, expected_refreshes, "{format:?} at {fps} FPS");
        }
        let mut text = runtime(
            ClockTypographyConfig::static_text(),
            &glyphs,
            40,
            3,
            hz,
            true,
        );
        let initial = text.frame().to_vec();
        for frame in 0..fps * 60 {
            let report = text
                .advance(elapsed_for_frame(frame, fps), &ApprovedSnapshots::empty())
                .unwrap();
            assert!(!report.output_refreshed());
            assert_eq!(report.simulation_steps(), 0);
        }
        assert_eq!(text.simulation_step_count(), 0);
        assert_eq!(text.frame(), initial);
    }
}

#[test]
fn reduced_motion_and_frozen_preset_never_evolve() {
    let glyphs = table_for(REPERTOIRE);
    let mut reduced = runtime(
        config(ClockFormat::Hours24MinutesSeconds, ClockAlignment::Center),
        &glyphs,
        40,
        3,
        60,
        false,
    );
    let mut frozen = runtime(
        ClockTypographyConfig::reduced_motion()
            .with_time(T0, 0)
            .unwrap(),
        &glyphs,
        40,
        3,
        60,
        true,
    );
    let (a, b) = (reduced.frame().to_vec(), frozen.frame().to_vec());
    for _ in 0..3_600 {
        for live in [&mut reduced, &mut frozen] {
            let report = live
                .advance(Duration::from_millis(16), &ApprovedSnapshots::empty())
                .unwrap();
            assert!(!report.output_refreshed());
        }
    }
    assert_eq!(
        (
            reduced.simulation_step_count(),
            frozen.simulation_step_count()
        ),
        (0, 0)
    );
    assert_eq!(
        (reduced.frame(), frozen.frame()),
        (a.as_slice(), b.as_slice())
    );
}

#[test]
fn export_reproduces_exact_cells_independent_of_wall_clock_and_locale() {
    let glyphs = table_for(REPERTOIRE);
    let dimensions = SceneDimensions::new(40, 3).unwrap();
    let identity = *glyphs.fingerprint();
    let table_id = GlyphTableId::new(identity);
    let budget = Budget::new(1_000_000, 0, 1_000_000);
    let token = CancellationToken::new();
    let metadata = FrameMetadata::new(table_id, 60, 42, 1_000_000, 16_667);
    for hz in [20_u16, 30, 60] {
        for steps in [0_u64, 1, 599, 600, 1_800] {
            let make = || {
                runtime(
                    config(ClockFormat::Hours24MinutesSeconds, ClockAlignment::Center),
                    &glyphs,
                    40,
                    3,
                    hz,
                    true,
                )
            };
            let mut live = make();
            if steps > 0 {
                // Exact fixed-step playback: `steps` steps of 1/hz seconds each.
                let step = Duration::from_nanos(1_000_000_000_u64.div_ceil(u64::from(hz)));
                while live.simulation_step_count() < steps {
                    live.advance(step, &ApprovedSnapshots::empty()).unwrap();
                }
            }
            let export = ExportContext::new(
                params(hz, true),
                T0,
                [3; 32],
                identity,
                ExportSignalTrack::IdleFallback,
            )
            .unwrap();
            let offline = export
                .execute_frame_with(
                    dimensions,
                    steps,
                    &SceneResourceBudget::default(),
                    ClockTypographyGenerator::new(
                        &glyphs,
                        config(ClockFormat::Hours24MinutesSeconds, ClockAlignment::Center),
                    ),
                )
                .unwrap();
            assert_eq!(offline.selected_start_timestamp_unix_ms(), T0);
            assert_eq!(
                offline.generator_descriptor().id,
                "builtin.clock-typography"
            );
            let again = ExportContext::new(
                params(hz, true),
                T0,
                [3; 32],
                identity,
                ExportSignalTrack::Recorded(&[]),
            )
            .unwrap()
            .execute_frame_with(
                dimensions,
                steps,
                &SceneResourceBudget::default(),
                ClockTypographyGenerator::new(
                    &glyphs,
                    config(ClockFormat::Hours24MinutesSeconds, ClockAlignment::Center),
                ),
            )
            .unwrap();
            assert_eq!(offline.cells(), again.cells());
            let expected_seconds = (30_000 + steps * 1_000 / u64::from(hz)) / 1_000 % 60;
            let row = rows_of(offline.cells(), 40).remove(1);
            assert_eq!(
                &row.trim()[6..],
                format!("{expected_seconds:02}"),
                "hz {hz} steps {steps}"
            );
            if steps == 0 || live.simulation_step_count() == steps {
                assert_eq!(offline.cells(), live.frame(), "hz {hz} steps {steps}");
            }
            assert_eq!(
                offline
                    .render_ascii_frame(metadata, &budget, &token)
                    .unwrap()
                    .cells()
                    .len(),
                120
            );
        }
    }
    // The selected-font identity must match the snapshot metadata.
    let export = ExportContext::new(
        params(60, true),
        T0,
        [3; 32],
        [9; 32],
        ExportSignalTrack::IdleFallback,
    )
    .unwrap();
    let offline = export
        .execute_frame_with(
            dimensions,
            0,
            &SceneResourceBudget::default(),
            ClockTypographyGenerator::new(&glyphs, ClockTypographyConfig::clock_24_hour()),
        )
        .unwrap();
    assert_eq!(
        offline.render_ascii_frame(metadata, &budget, &token),
        Err(Error::Malformed(MalformedReason::GlyphTableMismatch))
    );
}

#[test]
fn timestamp_range_overflow_clamps_and_dst_is_a_host_supplied_offset() {
    let glyphs = table_for(REPERTOIRE);
    let cfg = config(ClockFormat::IsoDate, ClockAlignment::Left)
        .with_time(CLOCK_TYPOGRAPHY_MAX_TIMESTAMP_MS, 840)
        .unwrap();
    let mut live = runtime(cfg, &glyphs, 12, 1, 60, true);
    for _ in 0..600 {
        live.advance(Duration::from_millis(100), &ApprovedSnapshots::empty())
            .unwrap();
    }
    // Saturated at the last representable instant instead of overflowing past year 9999.
    assert_eq!(rows_of(live.frame(), 12)[0].trim_end(), "9999-12-31");
    // The same UTC instant with two offsets (a DST change) yields two deterministic displays.
    let instant = 1_710_054_000_000_i64; // 2024-03-10T07:00:00Z
    for (offset, expected) in [(-420, "00:00"), (-360, "01:00")] {
        let cfg = config(ClockFormat::Hours24Minutes, ClockAlignment::Left)
            .with_time(instant, offset)
            .unwrap();
        let live = runtime(cfg, &glyphs, 6, 1, 60, true);
        assert_eq!(rows_of(live.frame(), 6)[0].trim_end(), expected);
    }
}

#[test]
fn six_hundred_step_timeline_per_preset_is_pinned_and_within_the_state_ceiling() {
    let glyphs = table_for(REPERTOIRE);
    let mut hashes = Vec::new();
    for preset in CLOCK_TYPOGRAPHY_PRESETS {
        let cfg = ClockTypographyConfig::from_preset(preset.name)
            .unwrap()
            .with_time(T0, 0)
            .unwrap();
        let mut live = runtime(cfg, &glyphs, 160, 90, 60, true);
        let ceiling = live.resource_estimate().total_bytes();
        let initial_capacity = live.frame_storage_capacity();
        for _ in 0..600 {
            live.advance(
                Duration::from_nanos(16_666_667),
                &ApprovedSnapshots::empty(),
            )
            .unwrap();
            assert_eq!(live.resource_estimate().total_bytes(), ceiling);
            assert_eq!(live.frame_storage_capacity(), initial_capacity);
        }
        hashes.push((preset.name, fnv(live.frame())));
    }
    let repeat: Vec<_> = CLOCK_TYPOGRAPHY_PRESETS
        .iter()
        .map(|preset| {
            let cfg = ClockTypographyConfig::from_preset(preset.name)
                .unwrap()
                .with_time(T0, 0)
                .unwrap();
            let mut live = runtime(cfg, &glyphs, 160, 90, 60, true);
            for _ in 0..600 {
                live.advance(
                    Duration::from_nanos(16_666_667),
                    &ApprovedSnapshots::empty(),
                )
                .unwrap();
            }
            (preset.name, fnv(live.frame()))
        })
        .collect();
    assert_eq!(hashes, repeat);
    assert_eq!(
        hashes,
        vec![
            ("clock-24-hour-center", 10_530_647_996_077_528_138),
            ("date-left", 15_387_661_111_870_119_052),
            ("static-text-center", 17_618_913_132_242_760_236),
            ("reduced-motion", 10_530_647_996_077_528_138),
        ]
    );
}

#[test]
fn snapshots_use_table_glyphs_and_enforce_identity_limits_and_cancellation() {
    let glyphs = table_for(REPERTOIRE);
    let live = runtime(
        config(ClockFormat::Hours24Minutes, ClockAlignment::Center),
        &glyphs,
        20,
        3,
        60,
        true,
    );
    let table_id = GlyphTableId::new(*glyphs.fingerprint());
    let metadata = FrameMetadata::new(table_id, 0, 1, 0, 16_667);
    let budget = Budget::new(10_000_000, 0, 10_000_000);
    let token = CancellationToken::new();
    let frame = live.render_ascii_frame(metadata, &budget, &token).unwrap();
    validate_frame(
        &frame,
        table_id,
        glyphs.glyphs().len() as u32,
        &budget,
        &token,
    )
    .unwrap();
    for (cell, expected) in frame.cells().iter().zip(live.frame()) {
        assert_eq!(
            glyphs.glyphs()[cell.glyph() as usize].character(),
            *expected
        );
        assert_eq!(cell.fg_srgba8(), 0xffff_ffff_u32.to_be_bytes());
        assert_eq!(cell.bg_srgba8(), [0; 4]);
    }
    let wrong = FrameMetadata::new(GlyphTableId::new([0; 32]), 0, 1, 0, 16_667);
    assert_eq!(
        live.render_ascii_frame(wrong, &budget, &token),
        Err(Error::Malformed(MalformedReason::GlyphTableMismatch))
    );
    let cells = 60_u64;
    let bytes = cells * core::mem::size_of::<ascii_core::AsciiCell>() as u64;
    assert_eq!(
        live.render_ascii_frame(metadata, &Budget::new(bytes - 1, 0, 1_000), &token),
        Err(Error::BudgetExceeded(BudgetKind::FrameBytes))
    );
    assert_eq!(
        live.render_ascii_frame(metadata, &Budget::new(bytes, 0, cells), &token),
        Err(Error::BudgetExceeded(BudgetKind::WorkUnits))
    );
    token.cancel();
    assert_eq!(
        live.render_ascii_frame(metadata, &budget, &token),
        Err(Error::Cancelled)
    );
}

#[test]
fn portable_v1_scenes_reject_text_and_clock_kinds() {
    for kind in [
        "clock-typography",
        "clock",
        "text",
        "builtin.clock-typography",
    ] {
        let scene = format!(
            r##"{{"scene_version":"1.0","seed":1,"nodes":[{{"id":"n","kind":"{kind}","params":{{"format":"HH:mm"}}}}],"edges":[],"output":"n","controls":[]}}"##
        );
        assert!(
            ascii_package::validate_scene(scene.as_bytes()).is_err(),
            "{kind}"
        );
    }
}

#[test]
#[ignore = "performance benchmark; run explicitly on an isolated measurement host"]
fn benchmark_sixty_second_timelines() {
    let glyphs = table_for(REPERTOIRE);
    for preset in CLOCK_TYPOGRAPHY_PRESETS {
        for columns in [160_u32, 240, 320] {
            for fps in [20_u32, 30, 60] {
                let rows = columns * 9 / 16;
                let cfg = ClockTypographyConfig::from_preset(preset.name)
                    .unwrap()
                    .with_time(T0, 0)
                    .unwrap();
                let mut live = runtime(cfg, &glyphs, columns, rows, fps as u16, true);
                let ceiling = live.resource_estimate().total_bytes();
                let mut timings = Vec::with_capacity((fps * 60) as usize);
                for frame in 0..fps * 60 {
                    let elapsed = elapsed_for_frame(frame, fps);
                    let start = Instant::now();
                    live.advance(elapsed, &ApprovedSnapshots::empty()).unwrap();
                    timings.push(start.elapsed().as_nanos());
                    assert_eq!(live.resource_estimate().total_bytes(), ceiling);
                }
                timings.sort_unstable();
                let percentile = |p: usize| timings[(timings.len() - 1) * p / 100];
                eprintln!(
                    "clock-bench preset={} columns={columns} fps={fps} p50_ns={} p95_ns={} p99_ns={} logical_state_bytes={ceiling}",
                    preset.name,
                    percentile(50),
                    percentile(95),
                    percentile(99),
                );
            }
        }
    }
}

fn ink_box(frame: &[char], columns: usize) -> Option<(usize, usize, usize, usize)> {
    let mut bounds: Option<(usize, usize, usize, usize)> = None;
    for (index, character) in frame.iter().enumerate() {
        if *character != ' ' {
            let (x, y) = (index % columns, index / columns);
            bounds = Some(bounds.map_or((x, y, x, y), |b| {
                (b.0.min(x), b.1.min(y), b.2.max(x), b.3.max(y))
            }));
        }
    }
    bounds
}

#[test]
fn hosted_glyph_blocks_are_physically_square_on_generated_viewports() {
    // MON-004: with a viewport each glyph block is `scale` columns by ceil(scale * aspect) rows
    // of the measured cell, so it is square in physical pixels to within one cell row. Without
    // a viewport the legacy half-height rule still applies.
    let glyphs = table_for(REPERTOIRE);
    let scale = CLOCK_TYPOGRAPHY_MAX_SCALE;
    let config = ClockTypographyConfig::new(
        ClockFormat::Hours24Minutes,
        "",
        ClockAlignment::Center,
        ClockLocale::EnUs,
        scale,
        T0,
        0,
        0xffff_ffff,
    )
    .unwrap();
    for output in viewports::generated(32, 0x0004_0007, 65_536, 1_024) {
        let dimensions = output.dimensions();
        let scene = SceneRuntime::try_new(
            params(60, false),
            dimensions,
            ClockTypographyGenerator::new(&glyphs, config.clone()),
            &SceneResourceBudget::default(),
        )
        .unwrap();
        let (cell_w, cell_h) = output.cell_px();
        let (x0, y0, x1, y1) = ink_box(scene.frame(), output.columns as usize).unwrap();
        let block_width = f64::from(scale) * cell_w;
        let block_height = (y1 - y0 + 1) as f64 * cell_h;
        assert!(
            block_height >= block_width - 1e-6 && block_height <= block_width + cell_h + 1e-6,
            "block {block_width:.1}x{block_height:.1} px on {output:?}"
        );
        // Centred on the output in both axes to within one block.
        let centre_x = (x0 + x1 + 1) as f64 / 2.0 * cell_w;
        let centre_y = (y0 + y1 + 1) as f64 / 2.0 * cell_h;
        assert!(
            (centre_x - f64::from(output.width) / 2.0).abs() <= block_width,
            "{output:?}"
        );
        assert!(
            (centre_y - f64::from(output.height) / 2.0).abs() <= cell_h,
            "{output:?}"
        );
    }
    // Unhosted: the legacy (scale + 1) / 2 rows.
    let scene = SceneRuntime::try_new(
        params(60, false),
        SceneDimensions::new(80, 24).unwrap(),
        ClockTypographyGenerator::new(&glyphs, config),
        &SceneResourceBudget::default(),
    )
    .unwrap();
    let (_, y0, _, y1) = ink_box(scene.frame(), 80).unwrap();
    assert_eq!(y1 - y0 + 1, usize::from(scale.div_ceil(2)));
}
