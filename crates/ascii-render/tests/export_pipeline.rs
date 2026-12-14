//! Behavior-focused text/ANSI export goldens and terminal-safety regressions.
//!
//! Fixture parameters: locally generated TrueType outlines at 8x12 pixels, 8px em, baseline 9;
//! Fixture `FrameMetadata` uses numeric bidi/ESC sentinels that must never enter output.
//! The fixture contains no external assets or I/O.

mod support;

use ascii_convert::{
    ColorFitStrategy, ConversionSettings, DitherMode, EncodedSrgb, ErrorDiffusionKernel,
    GlyphConfig, GlyphRepertoire, GlyphTable, GridSizing, LinearRgb, NormalizedRasterResources,
    OrderedPattern, OutputEncoding, Palette, PaletteDefinition, PaletteDistanceSpace,
    build_glyph_table, convert_density_detailed, decode_srgb, encode_output,
    is_supported_single_cell_scalar,
};
use ascii_core::{
    AlphaMode, AsciiCell, AsciiFrame, Budget, BudgetKind, CancellationToken, ColorDescription,
    Error, FrameMetadata, GlyphFailureReason, GlyphTableId, GridSize, MalformedReason, PixelFormat,
    RasterFrameView, RasterOrientation,
};
use ascii_render::{AnsiColorMode, ExportError, ExportTarget, export};
use support::synthetic_font::synthetic_font;

#[test]
fn fitted_color_conversion_exports_its_resolved_colors_to_ansi() {
    let table = build_table(" █");
    let cancellation = CancellationToken::new();
    let expected_foreground = [218, 177, 84, 255];
    let expected_background = [25, 64, 146, 255];
    let decode_rgb = |[red, green, blue, _]: [u8; 4]| {
        decode_srgb(
            EncodedSrgb::new(
                f64::from(red) / 255.0,
                f64::from(green) / 255.0,
                f64::from(blue) / 255.0,
            )
            .unwrap(),
        )
    };
    let foreground = decode_rgb(expected_foreground);
    let background = decode_rgb(expected_background);
    let palette_colors = [foreground, background];
    let palette = Palette::new(
        PaletteDefinition::Fixed(&palette_colors),
        PaletteDistanceSpace::LinearRgb,
        &FONT_BUDGET,
        &cancellation,
    )
    .unwrap();
    let settings = ConversionSettings::new(
        GridSizing::fixed_pixel_surface(8, 12),
        FrameMetadata::new(GlyphTableId::new(*table.fingerprint()), 1, 1, 0, 0),
        &cancellation,
        LinearRgb::WHITE,
        LinearRgb::BLACK,
    )
    .unwrap()
    .with_color_fit(&palette, ColorFitStrategy::TwoColorLeastSquares);
    let source_mask = table
        .glyphs()
        .iter()
        .find(|glyph| glyph.character() == '█')
        .expect("the synthetic fixture contains the block glyph")
        .mask();
    let mut pixels = vec![0; 8 * 12 * 3];
    let (source_pixels, remainder) = pixels.as_chunks_mut::<3>();
    assert!(remainder.is_empty());
    for (pixel, &coverage) in source_pixels.iter_mut().zip(source_mask) {
        let coverage = f64::from(coverage) / 255.0;
        let source = LinearRgb::new(
            background.red() + (foreground.red() - background.red()) * coverage,
            background.green() + (foreground.green() - background.green()) * coverage,
            background.blue() + (foreground.blue() - background.blue()) * coverage,
        )
        .unwrap();
        pixel.copy_from_slice(&encode_output(source, OutputEncoding::Srgb8).channels());
    }
    let converted = convert_density_detailed(
        RasterFrameView::new(
            8,
            12,
            8 * 3,
            PixelFormat::rgb8(),
            ColorDescription::srgb(AlphaMode::Opaque),
            RasterOrientation::TopDown,
            &pixels,
        ),
        &table,
        &settings,
        &FONT_BUDGET,
        &NormalizedRasterResources::new(FONT_BUDGET.max_raster_bytes()),
    )
    .expect("synthetic raster converts with fitted colors");
    let frame = converted.frame();
    let cell = frame.cells()[0];
    let source_glyph_index = table
        .glyphs()
        .iter()
        .position(|glyph| glyph.character() == '█')
        .expect("the synthetic fixture contains the block glyph");
    assert_eq!(
        cell.glyph(),
        u32::try_from(source_glyph_index).unwrap(),
        "the source mask has zero reconstruction error before sRGB8 quantization"
    );
    assert_eq!(cell.fg_srgba8(), expected_foreground);
    assert_eq!(cell.bg_srgba8(), expected_background);
    let output = export(
        frame,
        &table,
        ExportTarget::Ansi(AnsiColorMode::TrueColor),
        &FONT_BUDGET,
        &cancellation,
    )
    .expect("fitted frame exports to ANSI");
    assert_eq!(
        output.bytes(),
        "\x1b[0m\x1b[38;2;218;177;84;48;2;25;64;146m█\x1b[0m\n".as_bytes()
    );
}

#[test]
fn dithered_density_exports_selected_glyphs_and_colors_to_ansi() {
    let table = build_table(" █");
    let cancellation = CancellationToken::new();
    let pixels = [128; 16 * 12 * 3];
    let settings = ConversionSettings::new(
        GridSizing::fixed_pixel_surface(16, 12),
        FrameMetadata::new(GlyphTableId::new(*table.fingerprint()), 1, 1, 0, 0),
        &cancellation,
        LinearRgb::WHITE,
        LinearRgb::BLACK,
    )
    .unwrap();
    for mode in [
        DitherMode::Ordered {
            pattern: OrderedPattern::Bayer8,
            seed: 23,
        },
        DitherMode::ErrorDiffusion {
            kernel: ErrorDiffusionKernel::FloydSteinberg,
        },
    ] {
        let converted = convert_density_detailed(
            RasterFrameView::new(
                16,
                12,
                16 * 3,
                PixelFormat::rgb8(),
                ColorDescription::srgb(AlphaMode::Opaque),
                RasterOrientation::TopDown,
                &pixels,
            ),
            &table,
            &settings.with_dither(mode),
            &FONT_BUDGET,
            &NormalizedRasterResources::new(FONT_BUDGET.max_raster_bytes()),
        )
        .expect("dithered density conversion succeeds");
        let frame = converted.frame();
        let glyphs: String = frame
            .cells()
            .iter()
            .map(|cell| {
                assert_eq!(cell.fg_srgba8(), [255, 255, 255, 255]);
                assert_eq!(cell.bg_srgba8(), [0, 0, 0, 255]);
                table.glyphs()[cell.glyph() as usize].character()
            })
            .collect();
        let output = export(
            frame,
            &table,
            ExportTarget::Ansi(AnsiColorMode::TrueColor),
            &FONT_BUDGET,
            &cancellation,
        )
        .expect("dithered frame exports to ANSI");
        // The exporter emits one complete color sequence per cell, including repeated colors.
        let mut expected = String::from("\x1b[0m");
        for glyph in glyphs.chars() {
            expected.push_str("\x1b[38;2;255;255;255;48;2;0;0;0m");
            expected.push(glyph);
        }
        expected.push_str("\x1b[0m\n");
        assert_eq!(output.bytes(), expected.as_bytes());
    }
}

const FONT_BUDGET: Budget = Budget::new(1_000_000, 1_000_000, 1_000_000);
const FG: [u8; 4] = [255, 0, 0, 255];
const BG: [u8; 4] = [0, 0, 255, 255];

fn config() -> GlyphConfig {
    GlyphConfig::new(8.0, 8, 12, 9).expect("fixture geometry is valid")
}

fn build_table(charset: &str) -> GlyphTable {
    let repertoire =
        GlyphRepertoire::new(charset).expect("fixture repertoire contains supported scalars");
    let token = CancellationToken::new();
    build_glyph_table(
        &synthetic_font(),
        &repertoire,
        &config(),
        &FONT_BUDGET,
        &token,
    )
    .expect("synthetic repertoire exists in the fixture font")
}

fn grid_frame(table: &GlyphTable, characters: &[char], columns: u32, rows: u32) -> AsciiFrame {
    grid_frame_with_colors(table, characters, columns, rows, FG, BG)
}

fn grid_frame_with_colors(
    table: &GlyphTable,
    characters: &[char],
    columns: u32,
    rows: u32,
    foreground: [u8; 4],
    background: [u8; 4],
) -> AsciiFrame {
    let token = CancellationToken::new();
    let glyph_ids: Vec<u32> = characters
        .iter()
        .map(|character| {
            u32::try_from(
                table
                    .glyphs()
                    .iter()
                    .position(|glyph| glyph.character() == *character)
                    .expect("frame glyph exists in the table"),
            )
            .expect("fixture glyph index fits")
        })
        .collect();
    let cells = glyph_ids
        .into_iter()
        .map(|glyph| AsciiCell::new(glyph, foreground, background))
        .collect();
    let table_id = GlyphTableId::new(*table.fingerprint());
    AsciiFrame::try_new(
        GridSize::new(columns, rows),
        FrameMetadata::new(table_id, 0x202e, 0x1b, 900_000, 33_333),
        cells,
        u32::try_from(table.glyphs().len()).expect("fixture glyph count fits"),
        &FONT_BUDGET,
        &token,
    )
    .expect("fixture frame satisfies shared core contracts")
}

fn valid_fixture() -> (GlyphTable, AsciiFrame) {
    let table = build_table(" █⠁");
    let frame = grid_frame(&table, &[' ', '█', '⠁', '⠁', ' ', '█'], 3, 2);
    (table, frame)
}

#[test]
fn text_ansi_golden() {
    let (table, frame) = valid_fixture();
    let budget = FONT_BUDGET;
    let cancellation = CancellationToken::new();

    let text = export(&frame, &table, ExportTarget::Text, &budget, &cancellation)
        .expect("printable text export succeeds");
    assert_eq!(text.bytes(), " █⠁\n⠁ █\n".as_bytes());
    assert_eq!(text.size(), GridSize::new(3, 2));
    assert_eq!(
        text.loss_notice(),
        "Plain text preserves the printable character grid but loses the source font, colors, and motion; character-cell aspect depends on the viewer's font and layout."
    );
    assert_eq!(text.terminal_appearance_notice(), None);

    let ansi = export(
        &frame,
        &table,
        ExportTarget::Ansi(AnsiColorMode::TrueColor),
        &budget,
        &cancellation,
    )
    .expect("true-color ANSI export succeeds");
    let cell = "\x1b[38;2;255;0;0;48;2;0;0;255m";
    let expected = format!("\x1b[0m{cell} {cell}█{cell}⠁\x1b[0m\n{cell}⠁{cell} {cell}█\x1b[0m\n");
    assert_eq!(ansi.bytes(), expected.as_bytes());
    assert_eq!(ansi.size(), GridSize::new(3, 2));
    assert_eq!(
        ansi.loss_notice(),
        "ANSI true-color output flattens background alpha against black and foreground alpha against the flattened background; it uses direct sRGB color parameters but loses the source font and live effects, and character-cell aspect depends on the terminal font and layout."
    );
    assert_eq!(
        ansi.terminal_appearance_notice(),
        Some(
            "Terminal color management and display settings may change the appearance of direct sRGB parameters."
        )
    );
    for (mode, palette_cell) in [
        (AnsiColorMode::Ansi16, "\x1b[91;104m"),
        (AnsiColorMode::Ansi256, "\x1b[38;5;9;48;5;12m"),
    ] {
        let ansi = export(
            &frame,
            &table,
            ExportTarget::Ansi(mode),
            &budget,
            &cancellation,
        )
        .expect("resolved ANSI palette is supported");
        let expected = format!(
            "\x1b[0m{palette_cell} {palette_cell}█{palette_cell}⠁\x1b[0m\n{palette_cell}⠁{palette_cell} {palette_cell}█\x1b[0m\n"
        );
        assert_eq!(ansi.bytes(), expected.as_bytes());
        let expected_notice = match mode {
            AnsiColorMode::Ansi16 => {
                "The terminal's ANSI 16-color palette and color management determine the appearance of quantized colors."
            }
            AnsiColorMode::Ansi256 => {
                "The terminal's ANSI 256-color palette and color management determine the appearance of quantized colors."
            }
            AnsiColorMode::TrueColor => unreachable!(),
        };
        assert_eq!(ansi.terminal_appearance_notice(), Some(expected_notice));
    }
}

#[test]
fn text_export_uses_the_strict_measured_cell_glyph_table() {
    let repertoire = GlyphRepertoire::new("█").expect("block glyph is in the strict repertoire");
    let cancellation = CancellationToken::new();
    let normal_table = build_glyph_table(
        &synthetic_font(),
        &repertoire,
        &config(),
        &FONT_BUDGET,
        &cancellation,
    )
    .expect("block glyph advance fits the normal 8px cell");
    assert_eq!(normal_table.cell_width(), 8);

    let frame = grid_frame(&normal_table, &['█'], 1, 1);
    let output = export(
        &frame,
        &normal_table,
        ExportTarget::Text,
        &FONT_BUDGET,
        &cancellation,
    )
    .expect("the validated glyph table reaches text export");
    assert_eq!(output.bytes(), "█\n".as_bytes());

    let narrow_config =
        GlyphConfig::new(8.0, 4, 12, 9).expect("fixture geometry is valid for a 4px cell");
    let narrow_error = build_glyph_table(
        &synthetic_font(),
        &repertoire,
        &narrow_config,
        &FONT_BUDGET,
        &cancellation,
    )
    .expect_err("FNT-002 rejects the measured over-advance before table export");
    assert_eq!(
        narrow_error,
        Error::Glyph {
            character: '█',
            reason: GlyphFailureReason::MultiCellMetrics,
        }
    );
}

#[test]
fn ansi_alpha_flattening_and_palette_quantization_are_reported() {
    let table = build_table("█");
    let frame = grid_frame_with_colors(&table, &['█'], 1, 1, [255, 0, 0, 128], [0, 0, 255, 128]);
    let cancellation = CancellationToken::new();

    let true_color = export(
        &frame,
        &table,
        ExportTarget::Ansi(AnsiColorMode::TrueColor),
        &FONT_BUDGET,
        &cancellation,
    )
    .expect("true-color export succeeds");
    assert_eq!(
        true_color.bytes(),
        "\x1b[0m\x1b[38;2;188;0;137;48;2;0;0;188m█\x1b[0m\n".as_bytes()
    );
    assert_eq!(
        true_color.loss_notice(),
        "ANSI true-color output flattens background alpha against black and foreground alpha against the flattened background; it uses direct sRGB color parameters but loses the source font and live effects, and character-cell aspect depends on the terminal font and layout."
    );

    let ansi16 = export(
        &frame,
        &table,
        ExportTarget::Ansi(AnsiColorMode::Ansi16),
        &FONT_BUDGET,
        &cancellation,
    )
    .expect("ANSI16 export succeeds");
    assert_eq!(ansi16.bytes(), "\x1b[0m\x1b[35;44m█\x1b[0m\n".as_bytes());
    assert_eq!(
        ansi16.loss_notice(),
        "ANSI 16-color output flattens background alpha against black and foreground alpha against the flattened background, then quantizes both colors to the conventional 16-color palette; the terminal palette affects color appearance, the source font and live effects are not preserved, and character-cell aspect depends on the terminal font and layout."
    );

    let ansi256 = export(
        &frame,
        &table,
        ExportTarget::Ansi(AnsiColorMode::Ansi256),
        &FONT_BUDGET,
        &cancellation,
    )
    .expect("ANSI256 export succeeds");
    assert_eq!(
        ansi256.bytes(),
        "\x1b[0m\x1b[38;5;126;48;5;19m█\x1b[0m\n".as_bytes()
    );
    assert_eq!(
        ansi256.loss_notice(),
        "ANSI 256-color output flattens background alpha against black and foreground alpha against the flattened background, then quantizes both colors to the xterm 256-color palette; the terminal palette affects color appearance, the source font and live effects are not preserved, and character-cell aspect depends on the terminal font and layout."
    );
}

#[test]
fn ansi_true_color_alpha_composites_in_linear_light() {
    let table = build_table("█");
    let frame = grid_frame_with_colors(&table, &['█'], 1, 1, [255, 0, 0, 128], [0, 0, 255, 128]);
    let cancellation = CancellationToken::new();
    let output = export(
        &frame,
        &table,
        ExportTarget::Ansi(AnsiColorMode::TrueColor),
        &FONT_BUDGET,
        &cancellation,
    )
    .expect("true-color export succeeds");

    assert_eq!(
        output.bytes(),
        "\x1b[0m\x1b[38;2;188;0;137;48;2;0;0;188m█\x1b[0m\n".as_bytes()
    );
}

#[test]
fn ansi256_selects_nearest_grayscale_entry_from_exact_channel_sum() {
    let table = build_table("█");
    let frame = grid_frame_with_colors(&table, &['█'], 1, 1, [0, 0, 40, 255], [0, 0, 0, 255]);
    let cancellation = CancellationToken::new();
    let output = export(
        &frame,
        &table,
        ExportTarget::Ansi(AnsiColorMode::Ansi256),
        &FONT_BUDGET,
        &cancellation,
    )
    .expect("ANSI256 export succeeds");

    assert_eq!(
        output.bytes(),
        "\x1b[0m\x1b[38;5;233;48;5;0m█\x1b[0m\n".as_bytes()
    );
}

#[test]
fn terminal_safety() {
    let (table, frame) = valid_fixture();
    let cancellation = CancellationToken::new();
    for mode in [
        AnsiColorMode::Ansi16,
        AnsiColorMode::Ansi256,
        AnsiColorMode::TrueColor,
    ] {
        let output = export(
            &frame,
            &table,
            ExportTarget::Ansi(mode),
            &FONT_BUDGET,
            &cancellation,
        )
        .expect("resolved ANSI palette is supported");
        assert_only_glyphs_and_approved_sgr(output.bytes(), mode);
    }

    let text = export(
        &frame,
        &table,
        ExportTarget::Text,
        &FONT_BUDGET,
        &cancellation,
    )
    .expect("plain text export succeeds");
    assert_only_glyphs_and_newlines(text.bytes());

    for character in [' ', '~', '█', '⠁'] {
        assert!(is_supported_single_cell_scalar(character));
    }
    for character in [
        '\x1b', '\0', '\n', '\u{7f}', '\u{85}', '\u{202e}', '\u{2066}', '\u{200b}', '\u{fe0f}',
        '\u{200d}', '\u{301}', '界', '😀',
    ] {
        let mut encoded = [0; 4];
        assert!(
            GlyphRepertoire::new(character.encode_utf8(&mut encoded)).is_err(),
            "unsafe repertoire scalar accepted: {character:?}"
        );
        assert!(
            !is_supported_single_cell_scalar(character),
            "unsafe scalar accepted: {character:?}"
        );
    }
}

#[test]
fn ansi_palette_work_budget_covers_both_color_encoding_passes() {
    let table = build_table("█");
    let frame = grid_frame(&table, &['█'], 1, 1);
    let cancellation = CancellationToken::new();
    let glyph_work = u64::try_from(table.glyphs().len()).expect("fixture glyph count fits");

    for (mode, work_per_cell) in [(AnsiColorMode::Ansi16, 67), (AnsiColorMode::Ansi256, 75)] {
        let minimum_work = glyph_work + work_per_cell;
        let one_unit_short = Budget::new(1_000_000, 1_000_000, minimum_work - 1);
        assert_eq!(
            export(
                &frame,
                &table,
                ExportTarget::Ansi(mode),
                &one_unit_short,
                &cancellation,
            ),
            Err(ExportError::Core(Error::BudgetExceeded(
                BudgetKind::WorkUnits
            )))
        );

        let exact_work = Budget::new(1_000_000, 1_000_000, minimum_work);
        assert!(
            export(
                &frame,
                &table,
                ExportTarget::Ansi(mode),
                &exact_work,
                &cancellation,
            )
            .is_ok()
        );
    }
}

#[test]
fn invalid_frame_binding_and_glyph_indices_are_rejected_before_export() {
    let (table, frame) = valid_fixture();
    let token = CancellationToken::new();
    let invalid_cells = vec![AsciiCell::new(99, FG, BG)];
    assert_eq!(
        AsciiFrame::try_new(
            GridSize::new(1, 1),
            FrameMetadata::new(GlyphTableId::new(*table.fingerprint()), 1, 2, 0, 1),
            invalid_cells,
            u32::try_from(table.glyphs().len()).expect("fixture glyph count fits"),
            &FONT_BUDGET,
            &token,
        ),
        Err(Error::Malformed(MalformedReason::GlyphIndexOutOfRange))
    );

    let mismatch_budget = FONT_BUDGET;
    let mismatch = export(
        &frame,
        &build_table("█"),
        ExportTarget::Text,
        &mismatch_budget,
        &token,
    );
    assert!(matches!(
        mismatch,
        Err(ExportError::Core(Error::Malformed(
            MalformedReason::GlyphTableMismatch
        )))
    ));
}

#[test]
fn budget_and_cancellation_fail_without_publishing_partial_bytes() {
    let (table, frame) = valid_fixture();
    let token = CancellationToken::new();
    let constrained_bytes = Budget::new(100, 1_000_000, 1_000_000);
    assert_eq!(
        export(
            &frame,
            &table,
            ExportTarget::Ansi(AnsiColorMode::TrueColor),
            &constrained_bytes,
            &token,
        ),
        Err(ExportError::Core(Error::BudgetExceeded(
            BudgetKind::FrameBytes
        )))
    );

    let constrained_work = Budget::new(1_000_000, 1_000_000, 6);
    assert_eq!(
        export(
            &frame,
            &table,
            ExportTarget::Text,
            &constrained_work,
            &token,
        ),
        Err(ExportError::Core(Error::BudgetExceeded(
            BudgetKind::WorkUnits
        )))
    );

    token.cancel();
    assert_eq!(
        export(&frame, &table, ExportTarget::Text, &FONT_BUDGET, &token,),
        Err(ExportError::Core(Error::Cancelled))
    );
}

fn assert_only_glyphs_and_newlines(bytes: &[u8]) {
    let text = core::str::from_utf8(bytes).expect("export is UTF-8");
    for character in text.chars() {
        assert!(character == '\n' || is_fixture_glyph(character));
        if character != '\n' {
            assert!(!character.is_control());
        }
    }
    assert!(text.ends_with('\n'));
}

fn assert_only_glyphs_and_approved_sgr(bytes: &[u8], mode: AnsiColorMode) {
    let mut cursor = 0usize;
    let mut reset_count = 0usize;
    while cursor < bytes.len() {
        if bytes[cursor] == 0x1b {
            assert_eq!(
                bytes.get(cursor + 1),
                Some(&b'['),
                "only CSI SGR is allowed"
            );
            let start = cursor + 2;
            let end = bytes[start..]
                .iter()
                .position(|byte| *byte == b'm')
                .map(|relative| start + relative)
                .expect("SGR has a terminator");
            let parameters = parse_sgr_parameters(&bytes[start..end]);
            if parameters == [0] {
                reset_count += 1;
            } else {
                assert!(approved_color_parameters(&parameters, mode));
            }
            cursor = end + 1;
        } else {
            let suffix = core::str::from_utf8(&bytes[cursor..]).expect("glyph stream is UTF-8");
            let character = suffix
                .chars()
                .next()
                .expect("nonempty suffix has a character");
            assert!(character == '\n' || is_fixture_glyph(character));
            if character != '\n' {
                assert!(!character.is_control());
            }
            cursor += character.len_utf8();
        }
    }
    assert_eq!(
        reset_count, 3,
        "the stream starts clean and each row resets terminal attributes"
    );
}

fn parse_sgr_parameters(parameters: &[u8]) -> Vec<u16> {
    assert!(!parameters.is_empty());
    assert!(
        parameters
            .iter()
            .all(|byte| byte.is_ascii_digit() || *byte == b';')
    );
    parameters
        .split(|byte| *byte == b';')
        .map(|digits| {
            core::str::from_utf8(digits)
                .expect("SGR parameter is ASCII")
                .parse()
                .expect("SGR parameter is numeric")
        })
        .collect()
}

fn approved_color_parameters(parameters: &[u16], mode: AnsiColorMode) -> bool {
    match mode {
        AnsiColorMode::Ansi16 => {
            parameters.len() == 2
                && matches!(parameters[0], 30..=37 | 90..=97)
                && matches!(parameters[1], 40..=47 | 100..=107)
        }
        AnsiColorMode::Ansi256 => {
            parameters.len() == 6
                && parameters[0..2] == [38, 5]
                && parameters[3..5] == [48, 5]
                && parameters[2] <= 255
                && parameters[5] <= 255
        }
        AnsiColorMode::TrueColor => {
            parameters.len() == 10
                && parameters[0..2] == [38, 2]
                && parameters[5..7] == [48, 2]
                && parameters[2..5].iter().all(|value| *value <= 255)
                && parameters[7..10].iter().all(|value| *value <= 255)
        }
    }
}

fn is_fixture_glyph(character: char) -> bool {
    matches!(character, ' ' | '█' | '⠁')
}

// ---- PNG still export (VID-011) -------------------------------------------------------------
// Fixture: the 8x12 synthetic font above rendered by `Renderer::write_png_with_receipt` on a real
// wgpu adapter (override with ASCIIWALL_WGPU_BACKEND). An unavailable adapter fails the test.

// Concurrent Vulkan device creation/teardown in one process crashed (STATUS_ACCESS_VIOLATION), so
// tests that own a GPU device hold this lock for their whole body.
static GPU_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn native_device() -> (
    std::sync::Arc<wgpu::Device>,
    std::sync::Arc<wgpu::Queue>,
    wgpu::AdapterInfo,
) {
    let backends = match std::env::var("ASCIIWALL_WGPU_BACKEND").as_deref() {
        Ok("vulkan") => wgpu::Backends::VULKAN,
        Ok("dx12") => wgpu::Backends::DX12,
        Ok("metal") => wgpu::Backends::METAL,
        Ok("gl") => wgpu::Backends::GL,
        Ok(other) => panic!("unsupported ASCIIWALL_WGPU_BACKEND: {other}"),
        Err(_) => wgpu::Backends::all(),
    };
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends,
        ..Default::default()
    });
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
            .expect("PNG export evidence requires an adapter; unavailable is not a pass");
    let info = adapter.get_info();
    println!(
        "adapter={info:?}; os={} arch={}",
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    let (device, queue) = pollster::block_on(adapter.request_device(
        &wgpu::DeviceDescriptor {
            label: Some("png export evidence"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::downlevel_defaults(),
        },
        None,
    ))
    .expect("PNG export evidence requires a compatible device");
    (
        std::sync::Arc::new(device),
        std::sync::Arc::new(queue),
        info,
    )
}

fn png_renderer(
    table: &std::sync::Arc<GlyphTable>,
    token: &std::sync::Arc<CancellationToken>,
    status: ascii_render::DeviceStatus,
) -> (ascii_render::Renderer, wgpu::AdapterInfo) {
    let (device, queue, info) = native_device();
    let renderer = ascii_render::Renderer::new(
        device,
        queue,
        table.clone(),
        FONT_BUDGET,
        token.clone(),
        status,
    );
    (renderer, info)
}

fn lin(x: f32) -> f32 {
    if x <= 0.04045 {
        x / 12.92
    } else {
        ((x + 0.055) / 1.055).powf(2.4)
    }
}

fn enc(x: f32) -> f32 {
    if x <= 0.0031308 {
        x * 12.92
    } else {
        1.055 * x.powf(1.0 / 2.4) - 0.055
    }
}

fn unorm8(x: f32) -> u8 {
    (x.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Mirrors the two-pass sRGB-target blend (background pass stored premultiplied, then glyph).
fn reference_pixel(cell: AsciiCell, coverage: f32) -> [u8; 4] {
    let (fg, bg) = (cell.fg_srgba8(), cell.bg_srgba8());
    let fa = f32::from(fg[3]) / 255.0 * coverage;
    let ba = f32::from(bg[3]) / 255.0;
    let mut out = [0; 4];
    for c in 0..3 {
        let stored = unorm8(enc(lin(f32::from(bg[c]) / 255.0) * ba));
        let background = lin(f32::from(stored) / 255.0);
        let foreground = lin(f32::from(fg[c]) / 255.0) * fa;
        out[c] = unorm8(enc(foreground + background * (1.0 - fa)));
    }
    out[3] = unorm8(fa + ba * (1.0 - fa));
    out
}

fn png_fixture() -> (std::sync::Arc<GlyphTable>, AsciiFrame) {
    let table = std::sync::Arc::new(build_table(" █⠁"));
    let token = CancellationToken::new();
    let colors: [([u8; 4], [u8; 4]); 4] = [
        ([255, 0, 0, 255], [0, 0, 255, 255]),
        ([0, 200, 40, 255], [250, 250, 20, 255]),
        // Half-transparent foregrounds blend over the opaque cell background in the PNG bytes.
        ([255, 255, 255, 128], [0, 0, 0, 255]),
        ([10, 20, 30, 128], [200, 100, 50, 255]),
    ];
    let characters = ['█', '⠁', '█', '⠁'];
    let cells = colors
        .iter()
        .zip(characters)
        .map(|(&(fg, bg), character)| {
            let glyph = table
                .glyphs()
                .iter()
                .position(|glyph| glyph.character() == character)
                .expect("glyph exists");
            AsciiCell::new(u32::try_from(glyph).unwrap(), fg, bg)
        })
        .collect();
    let frame = AsciiFrame::try_new(
        GridSize::new(2, 2),
        FrameMetadata::new(GlyphTableId::new(*table.fingerprint()), 1, 1, 0, 0),
        cells,
        u32::try_from(table.glyphs().len()).unwrap(),
        &FONT_BUDGET,
        &token,
    )
    .expect("fixture frame is valid");
    (table, frame)
}

#[test]
fn png_golden() {
    let _gpu = GPU_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (table, frame) = png_fixture();
    let token = std::sync::Arc::new(CancellationToken::new());
    let (mut renderer, info) = png_renderer(&table, &token, ascii_render::DeviceStatus::new());
    let mut encoded = Vec::new();
    let receipt = renderer
        .write_png_with_receipt(&frame, &info, &mut encoded)
        .expect("validated PNG export succeeds");

    // Receipt records geometry, font identity, renderer/backend, explicit color target.
    assert_eq!((receipt.width, receipt.height), (16, 24));
    assert_eq!((receipt.columns, receipt.rows), (2, 2));
    assert_eq!((receipt.cell_width, receipt.cell_height), (8, 12));
    assert_eq!(receipt.font_fingerprint, *table.fingerprint());
    assert_eq!(receipt.backend, format!("{:?}", info.backend));
    assert!(receipt.renderer.contains(ascii_render::SHADER_REVISION));
    assert_eq!(
        receipt.color_target,
        ascii_render::PngColorTarget::Srgb8Rgba
    );
    assert_eq!(receipt.encoded_bytes, encoded.len() as u64);
    assert!(receipt.fidelity_note.contains("editability"));
    assert!(receipt.fidelity_note.contains("motion"));
    assert_eq!(receipt.fidelity_note, ascii_render::PNG_FIDELITY_NOTE);

    // The decoded stream is exactly 16x24 RGBA8 with no padded-readback bytes: a padded row
    // pitch (256-byte aligned) would add trailing bytes that decoding would reject or misplace.
    let mut reader = png::Decoder::new(std::io::Cursor::new(encoded))
        .read_info()
        .expect("PNG header decodes");
    assert_eq!(
        reader.info().srgb,
        Some(png::SrgbRenderingIntent::Perceptual)
    );
    let mut pixels = vec![0; 16 * 24 * 4];
    let png_info = reader.next_frame(&mut pixels).expect("PNG pixels decode");
    reader.finish().expect("PNG stream is complete");
    assert_eq!((png_info.width, png_info.height), (16, 24));
    assert_eq!(png_info.line_size, 16 * 4);
    assert_eq!(png_info.buffer_size(), pixels.len());
    assert_eq!(png_info.color_type, png::ColorType::Rgba);
    assert_eq!(png_info.bit_depth, png::BitDepth::Eight);

    let (mut max_delta, mut blended_seen) = (0u8, false);
    for y in 0..24usize {
        for x in 0..16usize {
            let cell = frame.cells()[(y / 12) * 2 + x / 8];
            let coverage = table.glyphs()[cell.glyph() as usize].mask()[(y % 12) * 8 + x % 8];
            let expected = reference_pixel(cell, f32::from(coverage) / 255.0);
            let actual = &pixels[(y * 16 + x) * 4..(y * 16 + x) * 4 + 4];
            assert_eq!(actual[3], 255, "cell backgrounds are opaque in PNG bytes");
            blended_seen |= cell.fg_srgba8()[3] < 255 && coverage == 255;
            for channel in 0..4 {
                max_delta = max_delta.max(actual[channel].abs_diff(expected[channel]));
            }
        }
    }
    println!("png_golden max_channel_delta={max_delta}");
    assert!(
        max_delta <= 4,
        "tolerant raster golden exceeded: {max_delta}"
    );
    assert!(
        blended_seen,
        "fixture must exercise foreground transparency"
    );
}

#[test]
fn png_failures() {
    let _gpu = GPU_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (table, frame) = png_fixture();
    let token = std::sync::Arc::new(CancellationToken::new());
    let (mut renderer, info) = png_renderer(&table, &token, ascii_render::DeviceStatus::new());

    // Zero-sized grids never reach the exporter.
    assert!(
        AsciiFrame::try_new(
            GridSize::new(0, 0),
            FrameMetadata::new(GlyphTableId::new(*table.fingerprint()), 1, 1, 0, 0),
            Vec::new(),
            3,
            &FONT_BUDGET,
            &CancellationToken::new(),
        )
        .is_err()
    );

    // Huge output: exceeds the 2D texture limit, fails before any allocation or commit.
    let huge_columns = 100_000;
    let huge = AsciiFrame::try_new(
        GridSize::new(huge_columns, 1),
        frame.metadata(),
        vec![frame.cells()[0]; huge_columns as usize],
        3,
        &Budget::new(1 << 40, 1 << 40, 1 << 40),
        &CancellationToken::new(),
    );
    if let Ok(huge) = huge {
        let mut sink = Vec::new();
        let result = renderer.write_png_with_receipt(&huge, &info, &mut sink);
        assert!(result.is_err(), "oversized export must be rejected");
        assert!(sink.is_empty(), "no partial bytes on rejected size");
    }

    // Over-budget export fails before allocation and writes nothing.
    let tiny_token = std::sync::Arc::new(CancellationToken::new());
    let (device, queue, _) = native_device();
    let mut tiny = ascii_render::Renderer::new(
        device,
        queue,
        table.clone(),
        Budget::new(64, 64, 64),
        tiny_token,
        ascii_render::DeviceStatus::new(),
    );
    let mut sink = Vec::new();
    assert!(
        tiny.write_png_with_receipt(&frame, &info, &mut sink)
            .is_err()
    );
    assert!(sink.is_empty());

    // Missing/different font: a frame converted for another glyph table is a typed mismatch,
    // never a silent rematch or replacement.
    let other_table = std::sync::Arc::new(build_table(" █"));
    assert_ne!(other_table.fingerprint(), table.fingerprint());
    let mut sink = Vec::new();
    let mut other_renderer =
        png_renderer(&other_table, &token, ascii_render::DeviceStatus::new()).0;
    let mismatch = other_renderer.write_png_with_receipt(&frame, &info, &mut sink);
    assert!(mismatch.is_err(), "frame for another font must not render");
    assert!(sink.is_empty());

    // A non-opaque background is a typed error, not a silently flattened PNG.
    let mut translucent = frame.cells().to_vec();
    translucent[0] = AsciiCell::new(translucent[0].glyph(), [255; 4], [0, 0, 0, 128]);
    let translucent = AsciiFrame::try_new(
        frame.size(),
        frame.metadata(),
        translucent,
        3,
        &FONT_BUDGET,
        &CancellationToken::new(),
    )
    .expect("translucent fixture frame is valid");
    let mut sink = Vec::new();
    assert!(matches!(
        renderer.write_png_with_receipt(&translucent, &info, &mut sink),
        Err(ascii_render::PngExportError::NonOpaqueBackground)
    ));
    assert!(sink.is_empty());

    // Lost device surfaces as a typed outcome and commits nothing.
    let status = ascii_render::DeviceStatus::new();
    let (mut lost, _) = png_renderer(&table, &token, status.clone());
    status.mark_lost();
    let mut sink = Vec::new();
    assert!(matches!(
        lost.write_png_with_receipt(&frame, &info, &mut sink),
        Err(ascii_render::PngExportError::DeviceLost)
    ));
    assert!(sink.is_empty());

    // Cancellation (as VID-014 will observe it) commits nothing.
    token.cancel();
    let mut sink = Vec::new();
    assert!(matches!(
        renderer.write_png_with_receipt(&frame, &info, &mut sink),
        Err(ascii_render::PngExportError::Render(_))
    ));
    assert!(sink.is_empty());
}

// --- VID-012: deterministic bake jobs on a synthetic rational timeline -------------------------
//
// Fixture: 80x40 starfield (warp preset), seed 0x154, 60 Hz simulation, synthetic 8x12 font. No
// external assets or I/O. The artificial encode delays use `thread::sleep` only inside the test
// encoder to prove the baked output does not depend on wall-clock or encoder speed.

mod bake {
    use super::build_table;
    use ascii_core::{CancellationToken, Error, MalformedReason};
    use ascii_runtime::bake::{
        BAKE_ALGORITHM_VERSION, BakeEncoder, BakeEvaluator, BakeFrame, BakeLimitation,
        BakeParameters, BakeReceipt, BakeSpec, BakeSpecError, BakeTime, ColorTarget,
        EventTrackManifest, EventTrackPermission, InteractionPolicy, MAX_EVENT_TRACK_EVENTS,
        RendererBackend, run_bake,
    };
    use ascii_runtime::clock::Rational;
    use ascii_scene::{
        ExportContext, ExportSignalTrack, ExportedFrame, NormalizedPoint, RecordedEvent,
        RecordedEventKind, SceneDimensions, SceneParameters, SceneResourceBudget, StarfieldConfig,
        StarfieldGenerator,
    };
    use std::time::Duration;

    const SEED: u32 = 0x154;
    const HZ: u16 = 60;

    fn parameters(
        fps: (u32, u32),
        end: BakeTime,
        interaction: InteractionPolicy,
    ) -> BakeParameters {
        BakeParameters {
            input_digest: [0x11; 32],
            output_pixels: (640, 480),
            grid: (80, 40),
            font_identity: [0x22; 32],
            algorithm_version: BAKE_ALGORITHM_VERSION,
            seed: SEED,
            start: BakeTime::new(0, 1).unwrap(),
            end,
            fps: Rational::new(fps.0, fps.1).unwrap(),
            simulation_hz: HZ,
            renderer: RendererBackend::Cpu,
            color_target: ColorTarget::PlainText,
            effect_settings_digest: [0x33; 32],
            interaction,
        }
    }

    fn scene_parameters() -> SceneParameters {
        SceneParameters::new(SEED, 1.0, 500, HZ, true).unwrap()
    }

    fn pointer_events(last_step: u64) -> Vec<RecordedEvent> {
        (1..=last_step)
            .map(|step| {
                let x = u16::try_from((step * 997) % 65_535).unwrap();
                let y = u16::try_from((step * 4_099) % 65_535).unwrap();
                RecordedEvent::new(
                    step,
                    RecordedEventKind::PointerPosition(NormalizedPoint::new(x, y)),
                )
            })
            .collect()
    }

    fn frame_for<'a>(
        glyphs: &'a ascii_convert::GlyphTable,
        events: &'a [RecordedEvent],
        step: u64,
    ) -> ExportedFrame<'a, StarfieldGenerator<'a>> {
        ExportContext::new(
            scene_parameters(),
            1_735_689_600_000,
            [0x33; 32],
            *glyphs.fingerprint(),
            ExportSignalTrack::Recorded(events),
        )
        .unwrap()
        .execute_frame_with(
            SceneDimensions::new(80, 40).unwrap(),
            step,
            &SceneResourceBudget::default(),
            StarfieldGenerator::new("starfield", StarfieldConfig::warp(), glyphs),
        )
        .unwrap()
    }

    struct StarfieldBake<'a> {
        frame: ExportedFrame<'a, StarfieldGenerator<'a>>,
        advanced: Vec<u64>,
    }

    impl BakeEvaluator for StarfieldBake<'_> {
        type Output = Vec<char>;

        fn advance_step(&mut self, step_index: u64) -> Result<(), Error> {
            self.advanced.push(step_index);
            self.frame.advance_to_step(step_index)
        }

        fn render_frame(&mut self, frame: &BakeFrame) -> Result<Vec<char>, Error> {
            assert_eq!(self.frame.step_index(), frame.step_index);
            Ok(self.frame.cells().to_vec())
        }
    }

    type BakedFrame = (u64, u64, (u128, u128), Vec<char>);

    #[derive(Default)]
    struct Collect {
        delay: Option<Duration>,
        frames: Vec<BakedFrame>,
    }

    impl BakeEncoder<Vec<char>> for Collect {
        fn encode(&mut self, frame: &BakeFrame, output: Vec<char>) -> Result<(), Error> {
            if let Some(delay) = self.delay {
                // Alternate fast and slow encodes: a deterministic bake must not notice.
                if frame.index.is_multiple_of(2) {
                    std::thread::sleep(delay);
                }
            }
            self.frames
                .push((frame.index, frame.step_index, frame.timestamp, output));
            Ok(())
        }
    }

    fn bake_once(
        spec: &BakeSpec,
        events: &[RecordedEvent],
        delay: Option<Duration>,
    ) -> (BakeReceipt, Collect, Vec<u64>) {
        let table = build_table(" █⠁");
        let mut evaluator = StarfieldBake {
            frame: frame_for(&table, events, 0),
            advanced: Vec::new(),
        };
        let mut encoder = Collect {
            delay,
            ..Collect::default()
        };
        let receipt = run_bake(
            spec,
            &mut evaluator,
            &mut encoder,
            &CancellationToken::new(),
        )
        .expect("bake runs");
        (receipt, encoder, evaluator.advanced)
    }

    fn reference(spec: &BakeSpec, events: &[RecordedEvent]) -> Vec<Vec<char>> {
        let table = build_table(" █⠁");
        (0..spec.frame_count())
            .map(|index| {
                frame_for(&table, events, spec.step_for_frame(index))
                    .cells()
                    .to_vec()
            })
            .collect()
    }

    fn manifest(events: &[RecordedEvent]) -> EventTrackManifest {
        let steps: Vec<u64> = events.iter().map(|event| event.step_index()).collect();
        EventTrackManifest::new([0x44; 32], &steps, EventTrackPermission::Granted).unwrap()
    }

    #[test]
    fn deterministic_bake_is_independent_of_encode_speed() {
        // 30000/1001 fps over [1/2 s, 2 s): a non-integer rational timeline.
        let events = pointer_events(80);
        let mut p = parameters(
            (30_000, 1_001),
            BakeTime::new(2, 1).unwrap(),
            InteractionPolicy::EventTrack(manifest(&events)),
        );
        p.start = BakeTime::new(1, 2).unwrap();
        let spec = BakeSpec::new(p).unwrap();
        assert!(spec.frame_count() > 40);

        let (fast_receipt, fast, fast_steps) = bake_once(&spec, &events, None);
        let (slow_receipt, slow, slow_steps) =
            bake_once(&spec, &events, Some(Duration::from_millis(3)));
        assert_eq!(fast.frames, slow.frames);
        assert_eq!(fast_receipt, slow_receipt);
        assert_eq!(fast_steps, slow_steps);

        let expected = reference(&spec, &events);
        let actual: Vec<_> = fast.frames.iter().map(|f| f.3.clone()).collect();
        assert_eq!(actual, expected);

        // Timestamps are exact reduced rationals: frame 1 is 1/2 + 1001/30000 = 16001/30000.
        assert_eq!(fast.frames[0].2, (1, 2));
        assert_eq!(fast.frames[1].2, (16_001, 30_000));
        // Re-running reproduces the bytes exactly.
        let (_, again, _) = bake_once(&spec, &events, None);
        assert_eq!(again.frames, fast.frames);
    }

    #[test]
    fn simulation_steps_are_never_skipped_and_events_apply() {
        // 7 fps against 60 Hz simulation: 8 or 9 steps between frames; the encoder is slow.
        let events = pointer_events(100);
        let spec = BakeSpec::new(parameters(
            (7, 1),
            BakeTime::new(2, 1).unwrap(),
            InteractionPolicy::EventTrack(manifest(&events)),
        ))
        .unwrap();
        let (receipt, baked, advanced) = bake_once(&spec, &events, Some(Duration::from_millis(2)));
        let final_step = spec.final_step();
        assert!(final_step >= 100);
        let contiguous: Vec<u64> = (1..=final_step).collect();
        assert_eq!(advanced, contiguous, "every intermediate step ran in order");
        assert_eq!(receipt.steps_evaluated, final_step);
        assert_eq!(receipt.frames_encoded, spec.frame_count());
        assert_eq!(receipt.frames_encoded as usize, baked.frames.len());

        let expected = reference(&spec, &events);
        let actual: Vec<_> = baked.frames.iter().map(|f| f.3.clone()).collect();
        assert_eq!(actual, expected);

        // The permitted events changed the scene versus an idle bake of the same range.
        let idle_spec = BakeSpec::new(parameters(
            (7, 1),
            BakeTime::new(2, 1).unwrap(),
            InteractionPolicy::None,
        ))
        .unwrap();
        let (_, idle, _) = bake_once(&idle_spec, &[], None);
        assert_ne!(
            idle.frames.last().unwrap().3,
            baked.frames.last().unwrap().3
        );
        assert!(baked.frames.windows(2).any(|pair| pair[0].3 != pair[1].3));
    }

    #[test]
    fn cancellation_stops_the_job_without_a_receipt() {
        let spec = BakeSpec::new(parameters(
            (30, 1),
            BakeTime::new(1, 1).unwrap(),
            InteractionPolicy::None,
        ))
        .unwrap();
        let table = build_table(" █⠁");
        let mut evaluator = StarfieldBake {
            frame: frame_for(&table, &[], 0),
            advanced: Vec::new(),
        };
        let token = CancellationToken::new();
        token.cancel();
        let result = run_bake(&spec, &mut evaluator, &mut Collect::default(), &token);
        assert_eq!(result, Err(Error::Cancelled));
        assert!(evaluator.advanced.is_empty());
    }

    struct MustNotRun;
    impl BakeEvaluator for MustNotRun {
        type Output = ();
        fn advance_step(&mut self, _: u64) -> Result<(), Error> {
            panic!("job executed")
        }
        fn render_frame(&mut self, _: &BakeFrame) -> Result<(), Error> {
            panic!("job executed")
        }
    }

    #[test]
    fn interaction_policy_defaults_to_none_and_rejects_bad_tracks_before_execution() {
        let end = BakeTime::new(1, 1).unwrap();
        let none = BakeSpec::new(parameters((30, 1), end, InteractionPolicy::None)).unwrap();
        assert_eq!(none.interaction(), InteractionPolicy::None);
        // Idle bake: the encoder-visible output equals an unmodified, event-free reference.
        let (_, idle, _) = bake_once(&none, &[], None);
        let actual: Vec<_> = idle.frames.iter().map(|f| f.3.clone()).collect();
        assert_eq!(actual, reference(&none, &[]));

        // Unauthorized track.
        let steps = [1_u64, 2, 3];
        assert_eq!(
            EventTrackManifest::new([0; 32], &steps, EventTrackPermission::NotGranted),
            Err(BakeSpecError::EventTrackNotPermitted)
        );
        assert_eq!(
            Error::from(BakeSpecError::EventTrackNotPermitted),
            Error::PermissionDenied
        );
        // Oversized track.
        let oversized = vec![0_u64; MAX_EVENT_TRACK_EVENTS as usize + 1];
        assert_eq!(
            EventTrackManifest::new([0; 32], &oversized, EventTrackPermission::Granted),
            Err(BakeSpecError::EventTrackTooLarge)
        );
        // Unordered track.
        assert_eq!(
            EventTrackManifest::new([0; 32], &[5, 4], EventTrackPermission::Granted),
            Err(BakeSpecError::EventTrackUnordered)
        );
        // An event after the last baked step would be skipped, so the spec is rejected.
        let late =
            EventTrackManifest::new([0; 32], &[10_000], EventTrackPermission::Granted).unwrap();
        assert_eq!(
            BakeSpec::new(parameters(
                (30, 1),
                end,
                InteractionPolicy::EventTrack(late)
            )),
            Err(BakeSpecError::EventAfterEnd)
        );
        // Rejection happens at spec construction, so no evaluator method can have been reached.
        let _unused = MustNotRun;
        // A synthetic demonstration is an explicit, recorded choice, not a live capture.
        let demo = BakeSpec::new(parameters(
            (30, 1),
            end,
            InteractionPolicy::SyntheticDemonstration {
                demonstration_id: 1,
            },
        ))
        .unwrap();
        assert_eq!(
            demo.interaction(),
            InteractionPolicy::SyntheticDemonstration {
                demonstration_id: 1
            }
        );
    }

    #[test]
    fn spec_validation_rejects_unordered_unrepresentable_and_invalid_inputs() {
        let one = BakeTime::new(1, 1).unwrap();
        let none = InteractionPolicy::None;
        assert_eq!(BakeTime::new(1, 0), Err(BakeSpecError::UnorderedRange));
        // end == start and end < start.
        for end in [BakeTime::new(0, 1).unwrap(), BakeTime::new(0, 7).unwrap()] {
            let mut p = parameters((30, 1), end, none);
            p.start = BakeTime::new(0, 1).unwrap();
            assert_eq!(BakeSpec::new(p), Err(BakeSpecError::UnorderedRange));
        }
        // Frame count beyond the job bound.
        assert_eq!(
            BakeSpec::new(parameters(
                (240, 1),
                BakeTime::new(u64::MAX, 1).unwrap(),
                none
            )),
            Err(BakeSpecError::UnrepresentableTimeline)
        );
        let mut p = parameters((30, 1), one, none);
        p.simulation_hz = 0;
        assert_eq!(BakeSpec::new(p), Err(BakeSpecError::InvalidSimulationRate));
        let mut p = parameters((30, 1), one, none);
        p.algorithm_version = BAKE_ALGORITHM_VERSION + 1;
        assert_eq!(
            BakeSpec::new(p),
            Err(BakeSpecError::UnsupportedAlgorithmVersion)
        );
        let mut p = parameters((30, 1), one, none);
        p.output_pixels = (0, 480);
        assert_eq!(
            BakeSpec::new(p),
            Err(BakeSpecError::ZeroOrOversizedResolution)
        );
        let mut p = parameters((30, 1), one, none);
        p.grid = (80, 100_000);
        assert_eq!(BakeSpec::new(p), Err(BakeSpecError::ZeroOrOversizedGrid));
        assert_eq!(
            Error::from(BakeSpecError::UnorderedRange),
            Error::Malformed(MalformedReason::InvalidConfiguration)
        );
    }

    #[test]
    fn receipt_records_spec_identity_and_baked_limitations() {
        let spec = BakeSpec::new(parameters(
            (30, 1),
            BakeTime::new(1, 1).unwrap(),
            InteractionPolicy::None,
        ))
        .unwrap();
        let (receipt, _, _) = bake_once(&spec, &[], None);
        assert_eq!(receipt.spec.font_identity(), [0x22; 32]);
        assert_eq!(receipt.spec.input_digest(), [0x11; 32]);
        assert_eq!(receipt.spec.seed(), SEED);
        assert_eq!(receipt.spec.algorithm_version(), BAKE_ALGORITHM_VERSION);
        for limitation in [
            BakeLimitation::FontAndDensityBaked,
            BakeLimitation::SourceDetailNotRecoverable,
            BakeLimitation::NotEditable,
            BakeLimitation::LiveInteractionNotRetained,
        ] {
            assert!(receipt.limitations().contains(&limitation));
        }
    }
}

// ---- Video export pipeline (VID-013). The encoder, target and source are in-memory doubles:
// ---- no real encoder is linked in this build, so these tests exercise the pipeline contract only.

mod video_support {
    use std::collections::VecDeque;
    use std::io;

    use ascii_media::{
        EncodeFrame, EncodeTimeBase, EncodedPacket, EncoderFailure, FrameEncoder, ReceiveOutcome,
        SendOutcome, VideoContainer, VideoEncodeMode, VideoEncoderCapabilities,
        VideoEncoderCombination, VideoExportAudio, VideoPixelFormat, VideoStreamCodec,
    };
    use ascii_render::{
        VideoExportBudget, VideoExportRequest, VideoFrameSource, VideoProbe, VideoTarget,
    };

    pub const COMBOS: [VideoEncoderCombination; 1] = [VideoEncoderCombination {
        container: VideoContainer::Ivf,
        codec: VideoStreamCodec::Vp9,
        pixel_format: VideoPixelFormat::Yuv420P8,
        max_profile: 0,
        alpha: false,
        lossless: false,
        audio: &[],
    }];

    pub fn caps() -> VideoEncoderCapabilities<'static> {
        VideoEncoderCapabilities {
            combinations: &COMBOS,
        }
    }

    pub fn mode() -> VideoEncodeMode {
        VideoEncodeMode {
            container: VideoContainer::Ivf,
            codec: VideoStreamCodec::Vp9,
            pixel_format: VideoPixelFormat::Yuv420P8,
            profile: 0,
            alpha: false,
            lossless: false,
            audio: VideoExportAudio::Off,
        }
    }

    pub fn request(width: u32, height: u32) -> VideoExportRequest {
        VideoExportRequest {
            mode: mode(),
            width,
            height,
            fps_numerator: 30_000,
            fps_denominator: 1001,
            build_settings: "test-double encoder, no real codec".to_owned(),
            font_density_note: "synthetic 8x12 font, density 1".to_owned(),
            budget: VideoExportBudget {
                max_in_flight_frames: 4,
                max_packet_bytes: 1 << 20,
            },
        }
    }

    pub struct Source {
        pub frames: u64,
    }

    impl VideoFrameSource for Source {
        fn frame_count(&self) -> u64 {
            self.frames
        }
        fn render_rgba(&mut self, index: u64, out: &mut [u8]) -> Result<(), String> {
            for (offset, byte) in out.iter_mut().enumerate() {
                *byte = (index as usize * 7 + offset) as u8;
            }
            Ok(())
        }
    }

    /// Delays output by `delay` frames, accepts at most `capacity` unreceived frames, and
    /// only releases the delayed tail after `finish_input`.
    pub struct Encoder {
        pub delay: usize,
        pub capacity: usize,
        pub fail_after: Option<u64>,
        pub drop_pts: Option<u64>,
        pub finished: bool,
        pub queue: VecDeque<EncodeFrame>,
        pub max_queue: usize,
    }

    impl Encoder {
        pub fn new(delay: usize, capacity: usize) -> Self {
            Self {
                delay,
                capacity,
                fail_after: None,
                drop_pts: None,
                finished: false,
                queue: VecDeque::new(),
                max_queue: 0,
            }
        }
    }

    impl FrameEncoder for Encoder {
        fn time_base(&self) -> EncodeTimeBase {
            EncodeTimeBase {
                numerator: 1001,
                denominator: 30_000,
            }
        }
        fn send_frame(&mut self, frame: EncodeFrame) -> Result<SendOutcome, EncoderFailure> {
            if self.fail_after.is_some_and(|limit| frame.pts >= limit) {
                return Err(EncoderFailure("injected encoder error".to_owned()));
            }
            if self.queue.len() >= self.capacity {
                return Ok(SendOutcome::Full(frame));
            }
            self.queue.push_back(frame);
            self.max_queue = self.max_queue.max(self.queue.len());
            Ok(SendOutcome::Accepted)
        }
        fn finish_input(&mut self) -> Result<(), EncoderFailure> {
            self.finished = true;
            Ok(())
        }
        fn receive_packet(&mut self) -> Result<ReceiveOutcome, EncoderFailure> {
            if !self.finished && self.queue.len() <= self.delay {
                return Ok(ReceiveOutcome::NeedInput);
            }
            match self.queue.pop_front() {
                Some(frame) if Some(frame.pts) == self.drop_pts => self.receive_packet(),
                Some(frame) => Ok(ReceiveOutcome::Packet(EncodedPacket {
                    pts: frame.pts,
                    duration: frame.duration,
                    data: vec![0xAB; 16],
                    reconstruction_sha256: None,
                })),
                None if self.finished => Ok(ReceiveOutcome::Finished),
                None => Ok(ReceiveOutcome::NeedInput),
            }
        }
    }

    #[derive(Default)]
    pub struct Target {
        pub packets: Vec<EncodedPacket>,
        pub width: u32,
        pub height: u32,
        pub fail_write_at: Option<usize>,
        pub fail_finalize: bool,
        pub aborted: bool,
        pub finalized: bool,
        pub reopen_override: Option<VideoProbe>,
    }

    impl VideoTarget for Target {
        fn write_packet(&mut self, packet: &EncodedPacket) -> io::Result<()> {
            if self.fail_write_at == Some(self.packets.len()) {
                return Err(io::Error::other("disk full"));
            }
            self.packets.push(packet.clone());
            Ok(())
        }
        fn finalize(&mut self) -> io::Result<()> {
            if self.fail_finalize {
                return Err(io::Error::other("disk full"));
            }
            self.finalized = true;
            Ok(())
        }
        fn reopen(&mut self) -> Result<VideoProbe, String> {
            if let Some(probe) = self.reopen_override.clone() {
                return Ok(probe);
            }
            let mut pts: Vec<u64> = self.packets.iter().map(|packet| packet.pts).collect();
            pts.sort_unstable();
            Ok(VideoProbe {
                width: self.width,
                height: self.height,
                time_base: EncodeTimeBase {
                    numerator: 1001,
                    denominator: 30_000,
                },
                frame_count: pts.len() as u64,
                last_pts: pts.last().copied().unwrap_or(0),
                decoded_sample_pts: pts.iter().take(3).copied().collect(),
                decoded_sample_rgb_sha256: Vec::new(),
            })
        }
        fn abort(&mut self) {
            self.aborted = true;
            self.packets.clear();
        }
    }
}

use ascii_media::{
    VideoContainer, VideoEncodeCapabilityError, VideoEncoderCapabilities, VideoExportAudio,
    VideoPixelFormat, VideoStreamCodec, video_encoder_capabilities,
};
use ascii_render::{ByteLedger, VIDEO_EXPORT_NOTICE, VideoExportError, export_video};
use std::sync::atomic::{AtomicBool, Ordering};

fn run_video(
    request: &ascii_render::VideoExportRequest,
    encoder: video_support::Encoder,
    target: &mut video_support::Target,
    frames: u64,
    ledger: &ByteLedger,
    cancel: &AtomicBool,
) -> Result<ascii_render::VideoExportReceipt, VideoExportError> {
    target.width = request.width;
    target.height = request.height;
    export_video(
        request,
        &video_support::caps(),
        |_, _, _| Ok(encoder),
        &mut video_support::Source { frames },
        target,
        ledger,
        cancel,
    )
}

#[test]
fn video_timing_delayed_output_drains_at_eof_with_bounded_queue() {
    let request = video_support::request(16, 8);
    let ledger = ByteLedger::new(1 << 20);
    let mut target = video_support::Target::default();
    let receipt = run_video(
        &request,
        video_support::Encoder::new(3, 4),
        &mut target,
        40,
        &ledger,
        &AtomicBool::new(false),
    )
    .expect("export succeeds");
    assert_eq!(receipt.frames, 40);
    assert_eq!((receipt.width, receipt.height), (16, 8));
    assert_eq!(receipt.time_base.numerator, 1001);
    assert_eq!(receipt.time_base.denominator, 30_000);
    assert_eq!(receipt.notice, VIDEO_EXPORT_NOTICE);
    assert!(receipt.audio_behavior.contains("visual-only"));
    assert!(receipt.font_density_note.contains("density"));
    assert!(target.finalized && !target.aborted);
    let mut pts: Vec<u64> = target.packets.iter().map(|packet| packet.pts).collect();
    pts.sort_unstable();
    assert_eq!(pts, (0..40).collect::<Vec<_>>(), "no delayed frame omitted");
    // 16x8 RGBA readback is 512 bytes; in-flight frames are 192 bytes each plus a 16-byte packet;
    // the per-frame reconstruction digest table is 32 bytes per frame.
    assert!(receipt.peak_reserved_bytes <= 512 + 5 * 192 + 16 + 40 * 32);
    assert_eq!(ledger.reserved(), 0);
}

#[test]
fn video_timing_frame_budget_exceeded_by_encoder_delay_is_denied() {
    let mut request = video_support::request(16, 8);
    request.budget.max_in_flight_frames = 2;
    let ledger = ByteLedger::new(1 << 20);
    let mut target = video_support::Target::default();
    let error = run_video(
        &request,
        video_support::Encoder::new(5, 8),
        &mut target,
        20,
        &ledger,
        &AtomicBool::new(false),
    )
    .unwrap_err();
    assert!(matches!(error, VideoExportError::InFlightLimit(2)));
    assert!(target.aborted);
    assert_eq!(ledger.reserved(), 0);
}

#[test]
fn video_timing_reopen_mismatch_is_rejected() {
    let request = video_support::request(16, 8);
    let ledger = ByteLedger::new(1 << 20);
    let mut target = video_support::Target {
        reopen_override: Some(ascii_render::VideoProbe {
            width: 16,
            height: 8,
            time_base: ascii_media::EncodeTimeBase {
                numerator: 1,
                denominator: 30,
            },
            frame_count: 5,
            last_pts: 4,
            decoded_sample_pts: vec![0],
            decoded_sample_rgb_sha256: Vec::new(),
        }),
        ..Default::default()
    };
    let error = run_video(
        &request,
        video_support::Encoder::new(0, 2),
        &mut target,
        5,
        &ledger,
        &AtomicBool::new(false),
    )
    .unwrap_err();
    assert!(matches!(error, VideoExportError::Validation(_)));
    assert!(target.aborted);
}

#[test]
fn codec_errors_shipped_build_offers_only_animated_image_encoders() {
    let capabilities = video_encoder_capabilities();
    assert_eq!(
        capabilities.doctor_lines(),
        vec![
            "encode: gif gif-lzw rgb8 profile<=0 alpha=false lossless=false".to_owned(),
            "encode: apng png-deflate rgb8 profile<=0 alpha=false lossless=true".to_owned(),
        ]
    );
    let request = video_support::request(16, 8);
    let ledger = ByteLedger::new(1 << 20);
    let mut target = video_support::Target::default();
    let mut opened = false;
    let error = export_video(
        &request,
        &capabilities,
        |_, _, _| {
            opened = true;
            Ok(video_support::Encoder::new(0, 1))
        },
        &mut video_support::Source { frames: 2 },
        &mut target,
        &ledger,
        &AtomicBool::new(false),
    )
    .unwrap_err();
    // The request asks for IVF/VP9 4:2:0, which no shipped encoder writes.
    assert!(matches!(
        error,
        VideoExportError::Capability(VideoEncodeCapabilityError::ContainerUnsupported(
            VideoContainer::Ivf
        ))
    ));
    assert!(!opened && !target.finalized && target.packets.is_empty());
}

#[test]
fn codec_errors_invalid_combinations_report_distinct_capability_errors() {
    let capabilities = video_support::caps();
    let base = video_support::mode();
    let check = |mode: ascii_media::VideoEncodeMode| capabilities.check(&mode);
    assert_eq!(check(base), Ok(()));
    assert_eq!(
        check(ascii_media::VideoEncodeMode {
            container: VideoContainer::Mp4,
            ..base
        }),
        Err(VideoEncodeCapabilityError::ContainerUnsupported(
            VideoContainer::Mp4
        ))
    );
    for codec in [VideoStreamCodec::H264, VideoStreamCodec::Av1] {
        assert_eq!(
            check(ascii_media::VideoEncodeMode { codec, ..base }),
            Err(VideoEncodeCapabilityError::CodecUnsupported {
                container: VideoContainer::Ivf,
                codec
            })
        );
    }
    assert_eq!(
        check(ascii_media::VideoEncodeMode {
            pixel_format: VideoPixelFormat::Yuv444,
            ..base
        }),
        Err(VideoEncodeCapabilityError::PixelFormatUnsupported(
            VideoPixelFormat::Yuv444
        ))
    );
    assert_eq!(
        check(ascii_media::VideoEncodeMode { profile: 2, ..base }),
        Err(VideoEncodeCapabilityError::ProfileUnsupported(2))
    );
    assert_eq!(
        check(ascii_media::VideoEncodeMode {
            alpha: true,
            ..base
        }),
        Err(VideoEncodeCapabilityError::AlphaUnsupported)
    );
    assert_eq!(
        check(ascii_media::VideoEncodeMode {
            lossless: true,
            ..base
        }),
        Err(VideoEncodeCapabilityError::LosslessUnsupported)
    );
    for audio in [
        VideoExportAudio::Retain,
        VideoExportAudio::Reencode,
        VideoExportAudio::Drop,
    ] {
        assert_eq!(
            check(ascii_media::VideoEncodeMode { audio, ..base }),
            Err(VideoEncodeCapabilityError::AudioModeUnsupported(audio))
        );
    }
    // Only listed combinations are advertised.
    assert_eq!(
        capabilities.doctor_lines(),
        vec!["encode: ivf vp9 yuv420p profile<=0 alpha=false lossless=false".to_owned()]
    );
    let empty = VideoEncoderCapabilities { combinations: &[] };
    assert_eq!(
        empty.check(&base),
        Err(VideoEncodeCapabilityError::NoEncoderAvailable)
    );
}

#[test]
fn codec_errors_invalid_pixel_format_and_geometry_are_distinct() {
    let ledger = ByteLedger::new(1 << 20);
    let mut target = video_support::Target::default();
    let mut request = video_support::request(16, 8);
    request.mode.pixel_format = VideoPixelFormat::Other;
    let error = run_video(
        &request,
        video_support::Encoder::new(0, 1),
        &mut target,
        2,
        &ledger,
        &AtomicBool::new(false),
    )
    .unwrap_err();
    assert!(matches!(error, VideoExportError::InvalidPixelFormat(_)));
    let odd = video_support::request(15, 8);
    let error = run_video(
        &odd,
        video_support::Encoder::new(0, 1),
        &mut target,
        2,
        &ledger,
        &AtomicBool::new(false),
    )
    .unwrap_err();
    assert!(matches!(error, VideoExportError::InvalidPixelFormat(_)));
    assert!(target.packets.is_empty() && !target.finalized);
}

#[test]
fn video_failures_encoder_error_budget_cancel_and_disk_full_leave_no_success() {
    let request = video_support::request(16, 8);
    let never = AtomicBool::new(false);

    // Encoder error mid-stream.
    let ledger = ByteLedger::new(1 << 20);
    let mut target = video_support::Target::default();
    let mut encoder = video_support::Encoder::new(1, 2);
    encoder.fail_after = Some(3);
    let error = run_video(&request, encoder, &mut target, 10, &ledger, &never).unwrap_err();
    assert!(matches!(error, VideoExportError::Encoder(_)));
    assert!(target.aborted && !target.finalized);
    assert_eq!(ledger.reserved(), 0);

    // Encoder omits a delayed frame at drain.
    let ledger = ByteLedger::new(1 << 20);
    let mut target = video_support::Target::default();
    let mut encoder = video_support::Encoder::new(2, 4);
    encoder.drop_pts = Some(4);
    let error = run_video(&request, encoder, &mut target, 10, &ledger, &never).unwrap_err();
    assert!(matches!(error, VideoExportError::Encoder(_)));
    assert!(target.aborted && !target.finalized);
    assert_eq!(ledger.reserved(), 0);

    // Denied budget (cannot even reserve the readback buffer).
    let ledger = ByteLedger::new(100);
    let mut target = video_support::Target::default();
    let error = run_video(
        &request,
        video_support::Encoder::new(0, 1),
        &mut target,
        2,
        &ledger,
        &never,
    )
    .unwrap_err();
    assert!(matches!(error, VideoExportError::BudgetDenied { .. }));
    assert_eq!(ledger.reserved(), 0);

    // Disk full while writing, and while finalizing.
    let ledger = ByteLedger::new(1 << 20);
    let mut target = video_support::Target {
        fail_write_at: Some(2),
        ..Default::default()
    };
    let error = run_video(
        &request,
        video_support::Encoder::new(1, 2),
        &mut target,
        10,
        &ledger,
        &never,
    )
    .unwrap_err();
    assert!(matches!(error, VideoExportError::Target(_)));
    assert!(target.aborted && target.packets.is_empty());
    assert_eq!(ledger.reserved(), 0);
    let mut target = video_support::Target {
        fail_finalize: true,
        ..Default::default()
    };
    let error = run_video(
        &request,
        video_support::Encoder::new(1, 2),
        &mut target,
        4,
        &ledger,
        &never,
    )
    .unwrap_err();
    assert!(matches!(error, VideoExportError::Target(_)));
    assert!(target.aborted && !target.finalized);
    assert_eq!(ledger.reserved(), 0);

    // Cancellation before any frame, and while draining.
    let canceled = AtomicBool::new(true);
    let mut target = video_support::Target::default();
    let error = run_video(
        &request,
        video_support::Encoder::new(2, 4),
        &mut target,
        10,
        &ledger,
        &canceled,
    )
    .unwrap_err();
    assert!(matches!(error, VideoExportError::Canceled));
    assert!(target.aborted && !target.finalized);
    assert_eq!(ledger.reserved(), 0);
    canceled.store(false, Ordering::Relaxed);
}

#[test]
fn video_failures_cancel_during_eof_drain_aborts() {
    // Cancel is observed by the source on its last frame, so the failure lands in the drain.
    struct CancelingSource<'a>(&'a AtomicBool);
    impl ascii_render::VideoFrameSource for CancelingSource<'_> {
        fn frame_count(&self) -> u64 {
            6
        }
        fn render_rgba(&mut self, index: u64, _out: &mut [u8]) -> Result<(), String> {
            if index == 5 {
                self.0.store(true, Ordering::Relaxed);
            }
            Ok(())
        }
    }
    let cancel = AtomicBool::new(false);
    let ledger = ByteLedger::new(1 << 20);
    let mut target = video_support::Target::default();
    let request = video_support::request(16, 8);
    let error = export_video(
        &request,
        &video_support::caps(),
        |_, _, _| Ok(video_support::Encoder::new(3, 4)),
        &mut CancelingSource(&cancel),
        &mut target,
        &ledger,
        &cancel,
    )
    .unwrap_err();
    assert!(matches!(error, VideoExportError::Canceled));
    assert!(target.aborted && !target.finalized);
    assert_eq!(ledger.reserved(), 0);
}

// ---------------------------------------------------------------------------------------------
// VID-014: transactional commit, failure injection and receipts.
// ---------------------------------------------------------------------------------------------

use ascii_render::commit::{
    ExportRequest, FailureOutcome as Outcome, FailureReason as Reason, LocalCommitter, TargetKind,
};
use std::io;
use std::path::Path;

mod transaction {
    use std::cell::Cell;
    use std::fs::{self, File};
    use std::io::{self, Read};
    use std::path::Path;

    use ascii_core::CancellationToken;
    use ascii_render::commit::{
        CommitError, Committer, ExportAdmission, ExportProducer, ExportRequest, ExportSink,
        ProduceError, ProducedMetadata, TargetKind, ValidationReport, export,
    };

    pub const EXISTING: &[u8] = b"existing destination bytes";

    pub struct Scripted<'a> {
        pub kind: TargetKind,
        pub body: &'static [u8],
        pub produce_error: Cell<Option<io::ErrorKind>>,
        pub cancel_during_produce: Option<&'a CancellationToken>,
        pub invalid: bool,
        pub produced: Cell<u32>,
    }

    impl<'a> Scripted<'a> {
        pub fn ok() -> Self {
            Self {
                kind: TargetKind::Text,
                body: b"complete\n",
                produce_error: Cell::new(None),
                cancel_during_produce: None,
                invalid: false,
                produced: Cell::new(0),
            }
        }
    }

    impl ExportProducer for Scripted<'_> {
        fn target(&self) -> TargetKind {
            self.kind
        }

        fn produce(
            &self,
            out: &mut dyn ExportSink,
            cancel: &CancellationToken,
        ) -> Result<ProducedMetadata, ProduceError> {
            self.produced.set(self.produced.get() + 1);
            out.write_all(&self.body[..4]).map_err(ProduceError::Io)?;
            if let Some(kind) = self.produce_error.take() {
                return Err(ProduceError::Io(io::Error::new(kind, "injected")));
            }
            if let Some(token) = self.cancel_during_produce {
                token.cancel();
                return if cancel.is_cancelled() {
                    Err(ProduceError::Cancelled)
                } else {
                    Ok(ProducedMetadata::default())
                };
            }
            out.write_all(&self.body[4..]).map_err(ProduceError::Io)?;
            Ok(ProducedMetadata::default())
        }

        fn validate(
            &self,
            file: &mut File,
            _metadata: &ProducedMetadata,
            _cancel: &CancellationToken,
        ) -> Result<ValidationReport, String> {
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes).map_err(|e| e.to_string())?;
            if self.invalid || bytes != self.body {
                return Err("scripted reader rejected the output".to_owned());
            }
            Ok(ValidationReport {
                reader: "scripted",
                detail: "ok".to_owned(),
            })
        }
    }

    /// Stages and validates through the real committer path, then fails like a refused rename.
    pub struct RenameFails;

    impl Committer for RenameFails {
        fn commit(
            &self,
            destination: &Path,
            _overwrite: bool,
            _cancel: &CancellationToken,
            write: &mut dyn FnMut(&mut File) -> io::Result<()>,
        ) -> Result<(), CommitError> {
            let parent = destination.parent().unwrap();
            let mut staging = tempfile::Builder::new()
                .prefix(".asciiwall-export-")
                .tempfile_in(parent)
                .map_err(CommitError::Io)?;
            write(staging.as_file_mut()).map_err(CommitError::Io)?;
            Err(CommitError::Io(io::Error::other("forced rename failure")))
        }

        fn guarantee(&self) -> &'static str {
            "test double"
        }
    }

    pub fn run(
        producer: &dyn ExportProducer,
        committer: &dyn Committer,
        destination: &Path,
        overwrite: bool,
        admission: &ExportAdmission,
        cancel: &CancellationToken,
    ) -> Result<ascii_render::commit::ExportReceipt, ascii_render::commit::ExportFailure> {
        export(
            &ExportRequest {
                destination: destination.to_owned(),
                overwrite,
                producer,
                committer,
                admission,
                max_output_bytes: 1 << 20,
            },
            cancel,
        )
    }

    pub fn directory_names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    pub fn setup() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let destination = dir.path().join("out.txt");
        fs::write(&destination, EXISTING).unwrap();
        (dir, destination)
    }

    pub fn assert_preserved(dir: &Path, destination: &Path) {
        assert_eq!(fs::read(destination).unwrap(), EXISTING);
        assert_eq!(
            directory_names(dir),
            ["out.txt"],
            "owned staging must be cleaned"
        );
    }

    pub fn failure_kind(
        result: Result<ascii_render::commit::ExportReceipt, ascii_render::commit::ExportFailure>,
    ) -> ascii_render::commit::ExportFailure {
        let failure = result.expect_err("export must fail");
        assert!(!failure.committed);
        failure
    }
}

#[test]
fn atomic_output_cancel_preserves_existing_bytes_and_cleans_staging() {
    use transaction::*;
    let (dir, destination) = setup();
    let cancel = CancellationToken::new();
    let producer = Scripted {
        cancel_during_produce: Some(&cancel),
        ..Scripted::ok()
    };
    let failure = failure_kind(run(
        &producer,
        &ascii_render::commit::LocalCommitter,
        &destination,
        true,
        &ascii_render::commit::ExportAdmission::new(1),
        &cancel,
    ));
    assert_eq!(failure.outcome, Outcome::Canceled);
    assert!(matches!(failure.reason, Reason::Cancelled));
    assert!(failure.existing_output_preserved);
    assert_preserved(dir.path(), &destination);
}

#[test]
fn atomic_output_disk_full_preserves_existing_bytes() {
    use transaction::*;
    let (dir, destination) = setup();
    let producer = Scripted::ok();
    producer.produce_error.set(Some(io::ErrorKind::StorageFull));
    let failure = failure_kind(run(
        &producer,
        &ascii_render::commit::LocalCommitter,
        &destination,
        true,
        &ascii_render::commit::ExportAdmission::new(1),
        &CancellationToken::new(),
    ));
    assert_eq!(failure.outcome, Outcome::Failed);
    assert!(
        matches!(&failure.reason, Reason::Io(error) if error.kind() == io::ErrorKind::StorageFull)
    );
    assert_preserved(dir.path(), &destination);
}

#[test]
fn atomic_output_invalid_completed_output_is_not_committed() {
    use transaction::*;
    let (dir, destination) = setup();
    let producer = Scripted {
        invalid: true,
        ..Scripted::ok()
    };
    let failure = failure_kind(run(
        &producer,
        &ascii_render::commit::LocalCommitter,
        &destination,
        true,
        &ascii_render::commit::ExportAdmission::new(1),
        &CancellationToken::new(),
    ));
    assert!(matches!(failure.reason, Reason::Validation(_)));
    assert_preserved(dir.path(), &destination);
}

#[test]
fn atomic_output_forced_rename_failure_preserves_existing_bytes() {
    use transaction::*;
    let (dir, destination) = setup();
    let failure = failure_kind(run(
        &Scripted::ok(),
        &RenameFails,
        &destination,
        true,
        &ascii_render::commit::ExportAdmission::new(1),
        &CancellationToken::new(),
    ));
    assert!(matches!(&failure.reason, Reason::Io(error) if error.to_string().contains("rename")));
    assert_preserved(dir.path(), &destination);
}

#[test]
fn atomic_output_overwrite_requires_explicit_intent() {
    use transaction::*;
    let (dir, destination) = setup();
    let admission = ascii_render::commit::ExportAdmission::new(1);
    let producer = Scripted::ok();
    let failure = failure_kind(run(
        &producer,
        &ascii_render::commit::LocalCommitter,
        &destination,
        false,
        &admission,
        &CancellationToken::new(),
    ));
    assert!(matches!(failure.reason, Reason::DestinationExists));
    assert_eq!(producer.produced.get(), 0, "refused before any work");
    assert_preserved(dir.path(), &destination);

    let receipt = run(
        &producer,
        &ascii_render::commit::LocalCommitter,
        &destination,
        true,
        &admission,
        &CancellationToken::new(),
    )
    .expect("explicit overwrite commits");
    assert!(receipt.replaced_existing);
    assert_eq!(std::fs::read(&destination).unwrap(), b"complete\n");
    assert_eq!(receipt.output_bytes, 9);
    assert_eq!(directory_names(dir.path()), ["out.txt"]);
}

#[test]
fn atomic_output_no_clobber_commit_race_fails_closed() {
    use transaction::*;
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("out.txt");
    // The destination appears after the early existence check, before the commit.
    struct Racing<'a>(&'a Path);
    impl ascii_render::commit::Committer for Racing<'_> {
        fn commit(
            &self,
            destination: &Path,
            overwrite: bool,
            cancel: &CancellationToken,
            write: &mut dyn FnMut(&mut std::fs::File) -> io::Result<()>,
        ) -> Result<(), ascii_render::commit::CommitError> {
            let mut racer_write = |file: &mut std::fs::File| {
                write(file)?;
                std::fs::write(self.0, EXISTING)
            };
            LocalCommitter.commit(destination, overwrite, cancel, &mut racer_write)
        }
        fn guarantee(&self) -> &'static str {
            "race"
        }
    }
    let failure = failure_kind(run(
        &Scripted::ok(),
        &Racing(&destination),
        &destination,
        false,
        &ascii_render::commit::ExportAdmission::new(1),
        &CancellationToken::new(),
    ));
    assert!(matches!(failure.reason, Reason::DestinationExists));
    assert_eq!(std::fs::read(&destination).unwrap(), EXISTING);
    assert_eq!(directory_names(dir.path()), ["out.txt"]);
}

#[test]
fn atomic_output_unsupported_target_and_busy_admission_commit_nothing() {
    use transaction::*;
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("out.svg");
    let svg = Scripted {
        kind: TargetKind::Svg,
        ..Scripted::ok()
    };
    let admission = ascii_render::commit::ExportAdmission::new(1);
    let failure = failure_kind(run(
        &svg,
        &LocalCommitter,
        &destination,
        false,
        &admission,
        &CancellationToken::new(),
    ));
    assert!(matches!(
        failure.reason,
        Reason::UnsupportedTarget(TargetKind::Svg)
    ));
    assert_eq!(svg.produced.get(), 0);

    let held = admission.try_admit().expect("one slot");
    let producer = Scripted::ok();
    let failure = failure_kind(run(
        &producer,
        &LocalCommitter,
        &destination,
        false,
        &admission,
        &CancellationToken::new(),
    ));
    assert!(matches!(failure.reason, Reason::Busy));
    assert_eq!(producer.produced.get(), 0);
    drop(held);
    assert_eq!(admission.active(), 0);
    assert!(directory_names(dir.path()).is_empty());
}

#[test]
fn atomic_output_oversized_artifact_is_not_committed() {
    use transaction::*;
    let dir = tempfile::tempdir().unwrap();
    let destination = dir.path().join("out.txt");
    let failure = failure_kind(ascii_render::commit::export(
        &ExportRequest {
            destination: destination.clone(),
            overwrite: false,
            producer: &Scripted::ok(),
            committer: &LocalCommitter,
            admission: &ascii_render::commit::ExportAdmission::new(1),
            max_output_bytes: 6,
        },
        &CancellationToken::new(),
    ));
    assert!(matches!(failure.reason, Reason::OutputTooLarge(6)));
    assert!(directory_names(dir.path()).is_empty());
}

fn text_receipt_for(
    target: ExportTarget,
    dir: &std::path::Path,
    name: &str,
) -> ascii_render::commit::ExportReceipt {
    use ascii_render::commit::{ExportAdmission, ExportRequest, LocalCommitter};
    let (table, frame) = valid_fixture();
    let producer = ascii_render::TextExportProducer::new(&frame, &table, target, &FONT_BUDGET);
    ascii_render::commit::export(
        &ExportRequest {
            destination: dir.join(name),
            overwrite: false,
            producer: &producer,
            committer: &LocalCommitter,
            admission: &ExportAdmission::new(1),
            max_output_bytes: 1 << 20,
        },
        &CancellationToken::new(),
    )
    .expect("export commits")
}

#[test]
fn cli_receipts_text_and_ansi_targets_validate_and_record_identity() {
    use ascii_render::commit::TargetKind;
    let dir = tempfile::tempdir().unwrap();
    let (table, frame) = valid_fixture();
    for (target, kind, name) in [
        (ExportTarget::Text, TargetKind::Text, "a.txt"),
        (
            ExportTarget::Ansi(AnsiColorMode::Ansi16),
            TargetKind::Ansi,
            "b.ansi",
        ),
        (
            ExportTarget::Ansi(AnsiColorMode::Ansi256),
            TargetKind::Ansi,
            "c.ansi",
        ),
        (
            ExportTarget::Ansi(AnsiColorMode::TrueColor),
            TargetKind::Ansi,
            "d.ansi",
        ),
    ] {
        let receipt = text_receipt_for(target, dir.path(), name);
        let expected = export(
            &frame,
            &table,
            target,
            &FONT_BUDGET,
            &CancellationToken::new(),
        )
        .unwrap();
        // Fresh validation: the committed file equals an independent serialization.
        assert_eq!(
            std::fs::read(dir.path().join(name)).unwrap(),
            expected.bytes()
        );
        assert_eq!(receipt.target, kind);
        assert_eq!(receipt.output_bytes, expected.bytes().len() as u64);
        assert_eq!(receipt.grid, Some((3, 2)));
        assert_eq!(receipt.font_fingerprint, Some(*table.fingerprint()));
        assert_ne!(receipt.source_digest, [0; 32]);
        assert_eq!(receipt.validation.reader, "utf-8 grid reader");
        assert!(!receipt.limitations.is_empty());
        assert!(!receipt.replaced_existing);
        assert!(!receipt.backend.is_empty() && !receipt.algorithm.is_empty());
    }
    // Different modes of the same frame have distinct source/spec digests.
    let a = text_receipt_for(ExportTarget::Text, dir.path(), "e.txt");
    let b = text_receipt_for(
        ExportTarget::Ansi(AnsiColorMode::Ansi16),
        dir.path(),
        "f.ansi",
    );
    assert_ne!(a.source_digest, b.source_digest);
}

#[test]
fn cli_receipts_png_target_decodes_and_records_backend() {
    use ascii_render::commit::{ExportAdmission, ExportRequest, LocalCommitter};
    let _gpu = GPU_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (table, frame) = png_fixture();
    let token = std::sync::Arc::new(CancellationToken::new());
    let (mut renderer, info) = png_renderer(&table, &token, ascii_render::DeviceStatus::new());
    let dir = tempfile::tempdir().unwrap();
    let producer = ascii_render::PngExportProducer::new(&mut renderer, &frame, &info, 1 << 24);
    let receipt = ascii_render::commit::export(
        &ExportRequest {
            destination: dir.path().join("out.png"),
            overwrite: false,
            producer: &producer,
            committer: &LocalCommitter,
            admission: &ExportAdmission::new(1),
            max_output_bytes: 1 << 24,
        },
        &CancellationToken::new(),
    )
    .expect("png export commits");
    let bytes = std::fs::read(dir.path().join("out.png")).unwrap();
    assert_eq!(receipt.output_bytes, bytes.len() as u64);
    assert_eq!(receipt.validation.reader, "png decoder");
    assert_eq!(receipt.grid, Some((2, 2)));
    assert!(receipt.backend.contains(&format!("{:?}", info.backend)));
    let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    let reader = decoder.read_info().unwrap();
    assert_eq!(reader.info().width, 2 * table.cell_width());
}
