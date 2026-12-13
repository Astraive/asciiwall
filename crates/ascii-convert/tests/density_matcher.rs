#[allow(dead_code)]
mod support;

use sha2::{Digest, Sha256};
use std::sync::LazyLock;

use ascii_convert::{
    ColorNormalizationError, ColorNormalizationWarning, ConversionSettings, CropRect,
    DensityConversionError, DitherMode, ErrorDiffusionKernel, FitMode, FitTransform, GlyphConfig,
    GlyphRepertoire, GlyphTable, GridSizing, LinearRgb, OrderedPattern, PatchDimensions,
    SamplingFilter, SamplingOptions, UnsupportedColorReason, build_glyph_table, convert_density,
    convert_density_detailed, preflight_sampling,
};
use ascii_core::{
    AlphaMode, Budget, BudgetKind, CancellationToken, ColorDescription, Error, FrameMetadata,
    GlyphTableId, GridSize, MalformedReason, PixelChannels, PixelFormat, RasterFrameView,
    RasterOrientation, TransferFunction,
};
use support::synthetic_font::synthetic_font;

const CELL_WIDTH: u32 = 8;
const CELL_HEIGHT: u32 = 12;

fn unlimited_raster_resources() -> &'static ascii_convert::NormalizedRasterResources {
    static RESOURCES: LazyLock<ascii_convert::NormalizedRasterResources> =
        LazyLock::new(|| ascii_convert::NormalizedRasterResources::new(u64::MAX));
    &RESOURCES
}

fn build_table() -> GlyphTable {
    build_glyph_table(
        &synthetic_font(false),
        &GlyphRepertoire::new("BA ").expect("fixture repertoire is supported"),
        &GlyphConfig::new(8.0, CELL_WIDTH, CELL_HEIGHT, 9)
            .expect("fixture glyph geometry is valid"),
        &Budget::new(1_000_000, 2_000_000, 2_000_000),
        &CancellationToken::new(),
    )
    .expect("synthetic font builds a measured table")
}

fn budget() -> Budget {
    Budget::new(8_000_000, 64_000_000, 16_000_000)
}

fn raster(pixels: &[u8], width: u32, height: u32, row_stride: usize) -> RasterFrameView<'_> {
    RasterFrameView::new(
        width,
        height,
        row_stride,
        PixelFormat::gray8(),
        ColorDescription::srgb(AlphaMode::Opaque),
        RasterOrientation::TopDown,
        pixels,
    )
}

fn linear_gray_raster(
    pixels: &[u8],
    width: u32,
    height: u32,
    row_stride: usize,
) -> RasterFrameView<'_> {
    RasterFrameView::new(
        width,
        height,
        row_stride,
        PixelFormat::gray8(),
        ColorDescription::new(
            ascii_core::ColorPrimaries::Srgb,
            TransferFunction::Linear,
            AlphaMode::Opaque,
        ),
        RasterOrientation::TopDown,
        pixels,
    )
}

fn metadata(table: &GlyphTable) -> FrameMetadata {
    FrameMetadata::new(GlyphTableId::new(*table.fingerprint()), 19, 7, -123, 41_000)
}

fn settings<'a>(
    table: &GlyphTable,
    cancellation: &'a CancellationToken,
    sizing: GridSizing,
    foreground: LinearRgb,
    background: LinearRgb,
) -> ConversionSettings<'a> {
    ConversionSettings::new(
        sizing,
        metadata(table),
        cancellation,
        foreground,
        background,
    )
    .expect("fixture conversion settings are valid")
}

fn slot(table: &GlyphTable, character: char) -> u32 {
    u32::try_from(
        table
            .glyphs()
            .iter()
            .position(|glyph| glyph.character() == character)
            .expect("fixture repertoire contains the character"),
    )
    .expect("fixture table position fits u32")
}

#[test]
fn scalar_matcher_agrees_with_linear_raster_conversion() {
    let table = build_table();
    let cancellation = CancellationToken::new();
    let settings = settings(
        &table,
        &cancellation,
        GridSizing::fixed_pixel_surface(8, 12),
        LinearRgb::WHITE,
        LinearRgb::BLACK,
    );
    for value in [0_u8, 32, 64, 128, 192, 255] {
        // Match the source to the 8x12 output cell so contain fitting adds no letterbox.
        let pixels = [value; (CELL_WIDTH * CELL_HEIGHT) as usize];
        let converted = convert_density_detailed(
            linear_gray_raster(&pixels, CELL_WIDTH, CELL_HEIGHT, CELL_WIDTH as usize),
            &table,
            &settings,
            &budget(),
            unlimited_raster_resources(),
        )
        .unwrap();
        let matched = ascii_convert::match_coverage(&table, f64::from(value) / 255.0).unwrap();
        assert_eq!(matched, converted.frame().cells()[0].glyph());

        // A square source is contained in an 8x12 cell, so one third is black letterbox.
        let square = [value];
        let letterboxed = convert_density_detailed(
            linear_gray_raster(&square, 1, 1, 1),
            &table,
            &settings,
            &budget(),
            unlimited_raster_resources(),
        )
        .unwrap();
        let contained_coverage = f64::from(value) * 2.0 / (255.0 * 3.0);
        assert_eq!(
            ascii_convert::match_coverage(&table, contained_coverage).unwrap(),
            letterboxed.frame().cells()[0].glyph(),
            "letterboxed input value {value}"
        );
    }
    for invalid in [f64::NAN, f64::INFINITY, -0.01, 1.01] {
        assert_eq!(
            ascii_convert::match_coverage(&table, invalid),
            Err(Error::Malformed(MalformedReason::InvalidConfiguration))
        );
    }
}

#[test]
fn column_geometry_rounds_half_rows_and_accounts_for_glyph_aspect() {
    let landscape = GridSizing::columns(240)
        .resolve(1920, 1080, 8, 16)
        .expect("landscape geometry is valid");
    assert_eq!(landscape, GridSize::new(240, 68));

    let portrait = GridSizing::columns(240)
        .resolve(1080, 1920, 8, 16)
        .expect("portrait geometry is valid");
    assert_eq!(portrait, GridSize::new(240, 213));

    let one_cell = GridSizing::columns(1)
        .resolve(8, 12, 8, 12)
        .expect("one-cell geometry is valid");
    assert_eq!(one_cell, GridSize::new(1, 1));
    assert_eq!(
        GridSizing::columns(1).resolve(1, 1, 8, 24),
        Err(Error::Malformed(MalformedReason::EmptyDimensions))
    );
}

#[test]
fn fixed_surface_floors_grid_and_reports_right_bottom_leftovers() {
    let sizing = GridSizing::fixed_pixel_surface(19, 29);
    assert_eq!(
        sizing.resolve(1920, 1080, CELL_WIDTH, CELL_HEIGHT),
        Ok(GridSize::new(2, 2))
    );
    assert_eq!(
        sizing.fixed_surface_leftovers(CELL_WIDTH, CELL_HEIGHT),
        Some((3, 5))
    );
    assert_eq!(GridSizing::columns(10).fixed_surface_leftovers(8, 12), None);
}

#[test]
fn custom_crop_column_sizing_uses_selected_source_geometry() {
    let table = build_table();
    let cancellation = CancellationToken::new();
    let source = vec![128; 32 * 12];
    let conversion_settings = settings(
        &table,
        &cancellation,
        GridSizing::columns(4),
        LinearRgb::WHITE,
        LinearRgb::BLACK,
    )
    .with_sampling(SamplingOptions::new(
        FitMode::CustomCrop(CropRect::new(0.25, 0.0, 0.5, 1.0).expect("crop is valid")),
        SamplingFilter::Box,
        None,
    ));
    let raster = RasterFrameView::new(
        32,
        12,
        32,
        PixelFormat::gray8(),
        ColorDescription::new(
            ascii_core::ColorPrimaries::Other(7),
            TransferFunction::Other(9),
            AlphaMode::Opaque,
        ),
        RasterOrientation::TopDown,
        &source,
    );
    let converted = convert_density_detailed(
        raster,
        &table,
        &conversion_settings,
        &budget(),
        unlimited_raster_resources(),
    )
    .expect("custom-crop conversion succeeds with an explicit profile warning");

    assert_eq!(converted.frame().size(), GridSize::new(4, 4));
    assert_eq!(converted.transform().source_rect().width(), 8.0);
    assert_eq!(converted.transform().source_rect().height(), 12.0);
    assert_eq!(converted.transform().display_dimensions(), (32, 48));
    assert_eq!(
        converted.normalization_warning(),
        Some(ColorNormalizationWarning::AssumedSrgbForUnknownProfile)
    );
}

#[test]
fn custom_crop_row_limit_is_checked_after_half_up_rounding() {
    let table = build_table();
    let cancellation = CancellationToken::new();
    let pixels = [128_u8];
    let convert_for_requested_rows = |requested_rows: f64| {
        let crop_width = 2.0 / (3.0 * requested_rows);
        let crop = CropRect::new(0.0, 0.0, crop_width, 1.0).expect("crop is valid");
        let conversion_settings = settings(
            &table,
            &cancellation,
            GridSizing::columns(1),
            LinearRgb::WHITE,
            LinearRgb::BLACK,
        )
        .with_sampling(SamplingOptions::new(
            FitMode::CustomCrop(crop),
            SamplingFilter::Box,
            None,
        ));
        convert_density_detailed(
            raster(&pixels, 1, 1, 1),
            &table,
            &conversion_settings,
            &budget(),
            unlimited_raster_resources(),
        )
    };

    assert!(matches!(
        convert_for_requested_rows(f64::from(u32::MAX) + 0.25),
        Err(DensityConversionError::Core(Error::BudgetExceeded(_)))
    ));
    assert_eq!(
        convert_for_requested_rows(f64::from(u32::MAX) + 0.75),
        Err(DensityConversionError::Core(Error::SizeOverflow))
    );
}

#[test]
fn unsupported_hdr_precedes_minimum_positive_crop_sizing() {
    let table = build_table();
    let cancellation = CancellationToken::new();
    let conversion_settings = settings(
        &table,
        &cancellation,
        GridSizing::columns(1),
        LinearRgb::WHITE,
        LinearRgb::BLACK,
    )
    .with_sampling(SamplingOptions::new(
        FitMode::CustomCrop(
            CropRect::new(0.0, 0.0, f64::MIN_POSITIVE, 1.0).expect("crop is valid"),
        ),
        SamplingFilter::Box,
        None,
    ));
    let pixels = [128_u8];
    let hdr = RasterFrameView::new(
        1,
        1,
        1,
        PixelFormat::gray8(),
        ColorDescription::new(
            ascii_core::ColorPrimaries::Srgb,
            TransferFunction::Pq,
            AlphaMode::Opaque,
        ),
        RasterOrientation::TopDown,
        &pixels,
    );
    let valid_profile = RasterFrameView::new(
        1,
        1,
        1,
        PixelFormat::gray8(),
        ColorDescription::srgb(AlphaMode::Opaque),
        RasterOrientation::TopDown,
        &pixels,
    );

    assert_eq!(
        convert_density_detailed(
            hdr,
            &table,
            &conversion_settings,
            &budget(),
            unlimited_raster_resources(),
        ),
        Err(DensityConversionError::ColorNormalization(
            ColorNormalizationError::UnsupportedColor(UnsupportedColorReason::HdrTransfer(
                TransferFunction::Pq
            ))
        ))
    );
    assert_eq!(
        convert_density_detailed(
            valid_profile,
            &table,
            &conversion_settings,
            &budget(),
            unlimited_raster_resources(),
        ),
        Err(DensityConversionError::Core(Error::SizeOverflow))
    );
}

#[test]
fn custom_crop_preserves_narrow_extent_at_large_source_origin() {
    let transform = FitTransform::new(
        10_000_000,
        1,
        8,
        12,
        FitMode::CustomCrop(CropRect::new(0.5, 0.0, 0.5000001, 1.0).expect("crop is valid")),
    )
    .expect("representable crop edges tolerate rounding at their large origin");

    assert_eq!(transform.source_rect().x(), 5_000_000.0);
    assert!(transform.source_rect().width() > 0.0);
    assert!(transform.map_display_to_source(4.0, 6.0).is_some());
}

#[test]
fn endpoints_and_both_luminance_polarities_match_space_and_ink() {
    let table = build_table();
    let black = [0_u8; 6];
    let white = [u8::MAX; 6];
    let normal = CancellationToken::new();
    let dark_space = convert_density_detailed(
        raster(&black, 2, 3, 2),
        &table,
        &settings(
            &table,
            &normal,
            GridSizing::fixed_pixel_surface(8, 12),
            LinearRgb::WHITE,
            LinearRgb::BLACK,
        ),
        &budget(),
        unlimited_raster_resources(),
    )
    .expect("black sample converts");
    let light_ink = convert_density_detailed(
        raster(&white, 2, 3, 2),
        &table,
        &settings(
            &table,
            &normal,
            GridSizing::fixed_pixel_surface(8, 12),
            LinearRgb::WHITE,
            LinearRgb::BLACK,
        ),
        &budget(),
        unlimited_raster_resources(),
    )
    .expect("white sample converts");
    assert_eq!(dark_space.frame().cells()[0].glyph(), slot(&table, ' '));
    assert_eq!(light_ink.frame().cells()[0].glyph(), slot(&table, 'A'));
    assert_eq!(
        dark_space.frame().cells()[0].fg_srgba8(),
        [255, 255, 255, 255]
    );
    assert_eq!(dark_space.frame().cells()[0].bg_srgba8(), [0, 0, 0, 255]);

    let reversed_black = convert_density_detailed(
        raster(&black, 2, 3, 2),
        &table,
        &settings(
            &table,
            &normal,
            GridSizing::fixed_pixel_surface(8, 12),
            LinearRgb::BLACK,
            LinearRgb::WHITE,
        ),
        &budget(),
        unlimited_raster_resources(),
    )
    .expect("dark-on-light sample converts");
    let reversed_white = convert_density_detailed(
        raster(&white, 2, 3, 2),
        &table,
        &settings(
            &table,
            &normal,
            GridSizing::fixed_pixel_surface(8, 12),
            LinearRgb::BLACK,
            LinearRgb::WHITE,
        ),
        &budget(),
        unlimited_raster_resources(),
    )
    .expect("light background sample converts");
    assert_eq!(reversed_black.frame().cells()[0].glyph(), slot(&table, 'A'));
    assert_eq!(reversed_white.frame().cells()[0].glyph(), slot(&table, ' '));
    assert_eq!(
        reversed_black.frame().cells()[0].fg_srgba8(),
        [0, 0, 0, 255]
    );
    assert_eq!(
        reversed_black.frame().cells()[0].bg_srgba8(),
        [255, 255, 255, 255]
    );
}

#[test]
fn equal_coverage_ties_use_font_index_and_repeat_deterministically() {
    let table = build_table();
    let source = [u8::MAX];
    let cancellation = CancellationToken::new();
    let settings = settings(
        &table,
        &cancellation,
        GridSizing::fixed_pixel_surface(8, 12),
        LinearRgb::WHITE,
        LinearRgb::BLACK,
    );

    let first = convert_density_detailed(
        raster(&source, 1, 1, 1),
        &table,
        &settings,
        &budget(),
        unlimited_raster_resources(),
    )
    .expect("first conversion succeeds");
    let second = convert_density_detailed(
        raster(&source, 1, 1, 1),
        &table,
        &settings,
        &budget(),
        unlimited_raster_resources(),
    )
    .expect("repeat conversion succeeds");

    assert_eq!(
        table.glyphs()[slot(&table, 'A') as usize].mean_coverage(),
        table.glyphs()[slot(&table, 'B') as usize].mean_coverage()
    );
    assert_eq!(first.frame().cells()[0].glyph(), slot(&table, 'A'));
    assert_eq!(first.frame().cells(), second.frame().cells());
}

#[test]
fn box_sampling_converts_subnormal_crop_with_normalized_weights() {
    let table = build_table();
    let cancellation = CancellationToken::new();
    let pixel = [128_u8];
    let crop_edge = f64::from_bits(1);
    let crop = CropRect::new(0.0, 0.0, crop_edge, crop_edge).expect("subnormal crop is valid");
    let conversion_settings = settings(
        &table,
        &cancellation,
        GridSizing::fixed_pixel_surface(8, 12),
        LinearRgb::WHITE,
        LinearRgb::BLACK,
    )
    .with_sampling(SamplingOptions::new(
        FitMode::CustomCrop(crop),
        SamplingFilter::Box,
        Some(PatchDimensions::new(1, 1).expect("one-sample patch is valid")),
    ));

    let converted = convert_density_detailed(
        linear_gray_raster(&pixel, 1, 1, 1),
        &table,
        &conversion_settings,
        &budget(),
        unlimited_raster_resources(),
    )
    .expect("box sampling converts a valid subnormal crop");
    let luminance = converted
        .patches()
        .expect("quality mode retains its sampled luminance")
        .luminance_for_cell(0)
        .expect("one-cell patch exists");

    assert_eq!(converted.frame().size(), GridSize::new(1, 1));
    assert!((f64::from(luminance[0]) - 128.0 / 255.0).abs() < 1.0e-7);
}

#[test]
fn box_quality_patch_subdivision_preserves_narrow_crop_at_large_origin() {
    const SOURCE_WIDTH: u32 = 1_000_000;
    let source_width = usize::try_from(SOURCE_WIDTH).expect("source width fits usize");
    let table = build_table();
    let cancellation = CancellationToken::new();
    let pixels = vec![128_u8; source_width];

    for (left, right) in [
        (0.5, 0.5000000000000001),
        (0.5000000000000001, 0.5000000000000002),
    ] {
        let conversion_settings = settings(
            &table,
            &cancellation,
            GridSizing::fixed_pixel_surface(8, 12),
            LinearRgb::WHITE,
            LinearRgb::BLACK,
        )
        .with_sampling(SamplingOptions::new(
            FitMode::CustomCrop(
                CropRect::new(left, 0.0, right, 1.0).expect("narrow crop is valid"),
            ),
            SamplingFilter::Box,
            Some(PatchDimensions::new(4, 1).expect("four-sample patch is valid")),
        ));

        let converted = convert_density_detailed(
            linear_gray_raster(&pixels, SOURCE_WIDTH, 1, source_width),
            &table,
            &conversion_settings,
            &budget(),
            unlimited_raster_resources(),
        )
        .expect("box quality-patch conversion preserves each subinterval");
        let patch = converted
            .patches()
            .expect("quality mode retains its sampled luminance")
            .luminance_for_cell(0)
            .expect("one-cell patch exists");

        assert_eq!(
            converted.transform().source_rect().x(),
            left * f64::from(SOURCE_WIDTH)
        );
        assert!(converted.transform().source_rect().width() > 0.0);
        assert_eq!(patch.len(), 4);
        assert!(
            patch
                .iter()
                .all(|value| (f64::from(*value) - 128.0 / 255.0).abs() < 1.0e-7)
        );
    }
}

#[test]
fn box_quality_patch_subdivision_preserves_fractional_source_origin() {
    let table = build_table();
    let cancellation = CancellationToken::new();
    let pixels = [128_u8; 8];
    let conversion_settings = settings(
        &table,
        &cancellation,
        GridSizing::fixed_pixel_surface(8, 12),
        LinearRgb::WHITE,
        LinearRgb::BLACK,
    )
    .with_sampling(SamplingOptions::new(
        FitMode::CustomCrop(
            CropRect::new(0.1875, 0.0, 0.18750000000000003, 1.0)
                .expect("narrow fractional-origin crop is valid"),
        ),
        SamplingFilter::Box,
        Some(PatchDimensions::new(4, 1).expect("four-sample patch is valid")),
    ));

    let converted = convert_density_detailed(
        linear_gray_raster(&pixels, 8, 1, pixels.len()),
        &table,
        &conversion_settings,
        &budget(),
        unlimited_raster_resources(),
    )
    .expect("box quality-patch conversion preserves positive subintervals");
    let patch = converted
        .patches()
        .expect("quality mode retains its sampled luminance")
        .luminance_for_cell(0)
        .expect("one-cell patch exists");

    assert_eq!(converted.transform().source_rect().x(), 1.5);
    assert!(converted.transform().source_rect().width() > 0.0);
    assert_eq!(patch.len(), 4);
    assert!(
        patch
            .iter()
            .all(|value| (f64::from(*value) - 128.0 / 255.0).abs() < 1.0e-7)
    );
}

#[test]
fn box_quality_patch_subdivision_integrates_fractional_pixel_edges() {
    let table = build_table();
    let cancellation = CancellationToken::new();
    let pixels = [0_u8, u8::MAX];
    let conversion_settings = settings(
        &table,
        &cancellation,
        GridSizing::fixed_pixel_surface(8, 12),
        LinearRgb::WHITE,
        LinearRgb::BLACK,
    )
    .with_sampling(SamplingOptions::new(
        FitMode::CustomCrop(
            CropRect::new(0.25, 0.0, 0.875, 1.0).expect("fractional crop is valid"),
        ),
        SamplingFilter::Box,
        Some(PatchDimensions::new(4, 1).expect("four-sample patch is valid")),
    ));

    let converted = convert_density_detailed(
        linear_gray_raster(&pixels, 2, 1, pixels.len()),
        &table,
        &conversion_settings,
        &budget(),
        unlimited_raster_resources(),
    )
    .expect("box quality patches integrate across source pixel edges");
    let patch = converted
        .patches()
        .expect("quality mode retains its sampled luminance")
        .luminance_for_cell(0)
        .expect("one-cell patch exists");

    assert_eq!(patch.len(), 4);
    for (actual, expected) in patch.iter().zip([0.0, 0.4, 1.0, 1.0]) {
        assert!((f64::from(*actual) - expected).abs() < 1.0e-7);
    }
}

#[test]
fn box_sampling_integrates_cell_footprint_and_never_reads_stride_padding() {
    let table = build_table();
    let cancellation = CancellationToken::new();
    let sizing = GridSizing::fixed_pixel_surface(8, 12);
    let conversion_settings = settings(
        &table,
        &cancellation,
        sizing,
        LinearRgb::WHITE,
        LinearRgb::BLACK,
    );

    let area_settings = conversion_settings.with_sampling(SamplingOptions::new(
        FitMode::Contain,
        SamplingFilter::Box,
        Some(PatchDimensions::new(1, 1).expect("one-sample patch is valid")),
    ));
    let mixed = [0, 255, 0, 255, 0, 255];
    let mixed_result = convert_density_detailed(
        linear_gray_raster(&mixed, 2, 3, 2),
        &table,
        &area_settings,
        &budget(),
        unlimited_raster_resources(),
    )
    .expect("fractional-area conversion succeeds");
    let patch = mixed_result
        .patches()
        .expect("quality mode retains its patch")
        .luminance_for_cell(0)
        .expect("one-cell patch exists");
    assert!((patch[0] - 0.5).abs() < 1.0e-7);

    let padded_rows = [255, 255, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0];
    let tightly_packed = [255, 255, 255, 255, 255, 255];
    let padded_result = convert_density_detailed(
        raster(&padded_rows, 2, 3, 4),
        &table,
        &conversion_settings,
        &budget(),
        unlimited_raster_resources(),
    )
    .expect("padded rows normalize successfully");
    let packed_result = convert_density_detailed(
        raster(&tightly_packed, 2, 3, 2),
        &table,
        &conversion_settings,
        &budget(),
        unlimited_raster_resources(),
    )
    .expect("packed rows normalize successfully");
    assert_eq!(padded_result.frame().cells(), packed_result.frame().cells());
    assert_eq!(padded_result.frame().cells()[0].glyph(), slot(&table, 'A'));
}

#[test]
fn circle_density_tracks_cell_aspect_end_to_end() {
    let table = build_table();
    let circle = (0_i32..16)
        .flat_map(|y| {
            (0_i32..16).map(move |x| {
                let dx = 2 * x + 1 - 16;
                let dy = 2 * y + 1 - 16;
                if dx * dx + dy * dy <= 14 * 14 {
                    u8::MAX
                } else {
                    0
                }
            })
        })
        .collect::<Vec<_>>();
    let cancellation = CancellationToken::new();
    let conversion_settings = settings(
        &table,
        &cancellation,
        GridSizing::columns(2),
        LinearRgb::WHITE,
        LinearRgb::BLACK,
    );

    let converted = convert_density_detailed(
        linear_gray_raster(&circle, 16, 16, 16),
        &table,
        &conversion_settings,
        &budget(),
        unlimited_raster_resources(),
    )
    .expect("circular raster converts using glyph-cell aspect");

    assert_eq!(converted.frame().size(), GridSize::new(2, 1));
    assert_eq!(
        converted
            .frame()
            .cells()
            .iter()
            .map(|cell| cell.glyph())
            .collect::<Vec<_>>(),
        [slot(&table, 'A'), slot(&table, 'A')]
    );
}

#[test]
fn transparent_edge_pixel_composites_over_configured_nonblack_background() {
    let table = build_table();
    // A half-covered white edge pixel occupies the upper-left corner; transparent pixels expose
    // the configured background rather than black.
    let pixels = [
        255, 255, 255, 128, 0, 0, 0, 0, // top row
        0, 0, 0, 0, 0, 0, 0, 0, // middle row
        0, 0, 0, 0, 0, 0, 0, 0, // bottom row
    ];
    let input = RasterFrameView::new(
        2,
        3,
        8,
        PixelFormat::rgba8(),
        ColorDescription::srgb(AlphaMode::Straight),
        RasterOrientation::TopDown,
        &pixels,
    );
    let background = LinearRgb::new(0.2, 0.2, 0.2).expect("gray background is in range");
    let cancellation = CancellationToken::new();
    let conversion_settings = settings(
        &table,
        &cancellation,
        GridSizing::fixed_pixel_surface(8, 12),
        LinearRgb::WHITE,
        background,
    )
    .with_sampling(SamplingOptions::new(
        FitMode::Contain,
        SamplingFilter::Box,
        Some(PatchDimensions::new(1, 1).expect("one-sample patch is valid")),
    ));

    let converted = convert_density_detailed(
        input,
        &table,
        &conversion_settings,
        &budget(),
        unlimited_raster_resources(),
    )
    .expect("alpha edge converts over configured background");
    let patch = converted
        .patches()
        .expect("quality mode retains its sampled luminance")
        .luminance_for_cell(0)
        .expect("one-cell patch exists");
    let alpha = f64::from(128_u8) / f64::from(u8::MAX);
    let expected = 0.2 + alpha * (1.0 - 0.2) / 6.0;

    assert!((f64::from(patch[0]) - expected).abs() < 1.0e-7);
    assert_eq!(
        converted.frame().cells()[0].bg_srgba8(),
        [124, 124, 124, 255]
    );
}

#[test]
fn nearest_sampling_returns_pixel_at_inverse_mapped_cell_center() {
    let table = build_table();
    let mut pixels = [0_u8; 16];
    // Contain maps this cell center to source edge coordinate (2, 2); floor selects pixel (2, 2).
    pixels[10] = u8::MAX;
    let cancellation = CancellationToken::new();
    let conversion_settings = settings(
        &table,
        &cancellation,
        GridSizing::fixed_pixel_surface(8, 12),
        LinearRgb::WHITE,
        LinearRgb::BLACK,
    )
    .with_sampling(SamplingOptions::new(
        FitMode::Contain,
        SamplingFilter::Nearest,
        Some(PatchDimensions::new(1, 1).expect("one-sample patch is valid")),
    ));

    let converted = convert_density_detailed(
        linear_gray_raster(&pixels, 4, 4, 4),
        &table,
        &conversion_settings,
        &budget(),
        unlimited_raster_resources(),
    )
    .expect("nearest-sampled two-tone raster converts");
    let patch = converted
        .patches()
        .expect("quality mode retains its sampled luminance")
        .luminance_for_cell(0)
        .expect("one-cell patch exists");

    assert_eq!(patch, [1.0]);
}

#[test]
fn source_metadata_is_propagated_exactly_and_mismatched_identity_is_rejected() {
    let table = build_table();
    let cancellation = CancellationToken::new();
    let source = [128];
    let expected_metadata = metadata(&table);
    let frame = convert_density(
        raster(&source, 1, 1, 1),
        &table,
        &settings(
            &table,
            &cancellation,
            GridSizing::fixed_pixel_surface(8, 12),
            LinearRgb::WHITE,
            LinearRgb::BLACK,
        ),
        &budget(),
        unlimited_raster_resources(),
    )
    .expect("matching glyph identity converts");
    assert_eq!(frame.metadata(), expected_metadata);
    assert_eq!(frame.generation(), expected_metadata.generation());
    assert_eq!(frame.frame_id(), expected_metadata.frame_id());
    assert_eq!(frame.pts_us(), expected_metadata.pts_us());
    assert_eq!(frame.duration_us(), expected_metadata.duration_us());

    let wrong_metadata = FrameMetadata::new(GlyphTableId::new([0xA5; 32]), 19, 7, -123, 41_000);
    let mismatched = ConversionSettings::new(
        GridSizing::fixed_pixel_surface(8, 12),
        wrong_metadata,
        &cancellation,
        LinearRgb::WHITE,
        LinearRgb::BLACK,
    )
    .expect("the mismatch is detected against the actual table during conversion");
    assert_eq!(
        convert_density_detailed(
            raster(&source, 1, 1, 1),
            &table,
            &mismatched,
            &budget(),
            unlimited_raster_resources(),
        ),
        Err(DensityConversionError::Core(Error::Malformed(
            MalformedReason::GlyphTableMismatch
        )))
    );
}

#[test]
fn pre_cancelled_no_patch_conversion_precedes_frame_budget() {
    let table = build_table();
    let source = [255];
    let cancellation = CancellationToken::new();
    let conversion_settings = settings(
        &table,
        &cancellation,
        GridSizing::fixed_pixel_surface(8, 12),
        LinearRgb::WHITE,
        LinearRgb::BLACK,
    )
    .with_sampling(SamplingOptions::new(
        FitMode::Contain,
        SamplingFilter::Box,
        None,
    ));
    cancellation.cancel();
    let insufficient_frame_budget = Budget::new(0, 64_000_000, 16_000_000);

    assert_eq!(
        convert_density_detailed(
            raster(&source, 1, 1, 1),
            &table,
            &conversion_settings,
            &insufficient_frame_budget,
            unlimited_raster_resources(),
        ),
        Err(DensityConversionError::Core(Error::Cancelled))
    );
}

#[test]
fn orientation_precedes_unsupported_sample_depth_through_both_apis() {
    let table = build_table();
    let cancellation = CancellationToken::new();
    let conversion_settings = settings(
        &table,
        &cancellation,
        GridSizing::fixed_pixel_surface(8, 12),
        LinearRgb::WHITE,
        LinearRgb::BLACK,
    );
    let channels = [PixelChannels::Gray, PixelChannels::Rgb, PixelChannels::Rgba];

    for channels in channels {
        let bottom_up = RasterFrameView::new(
            1,
            1,
            0,
            PixelFormat::new(channels, 16),
            ColorDescription::srgb(AlphaMode::Opaque),
            RasterOrientation::BottomUp,
            &[],
        );
        assert_eq!(
            convert_density_detailed(
                bottom_up,
                &table,
                &conversion_settings,
                &budget(),
                unlimited_raster_resources(),
            ),
            Err(DensityConversionError::Core(Error::Unsupported(
                ascii_core::UnsupportedReason::Orientation
            )))
        );
        assert_eq!(
            convert_density(
                bottom_up,
                &table,
                &conversion_settings,
                &budget(),
                unlimited_raster_resources(),
            ),
            Err(Error::Unsupported(
                ascii_core::UnsupportedReason::Orientation
            ))
        );

        let top_down = RasterFrameView::new(
            1,
            1,
            0,
            PixelFormat::new(channels, 16),
            ColorDescription::srgb(AlphaMode::Opaque),
            RasterOrientation::TopDown,
            &[],
        );
        assert_eq!(
            convert_density_detailed(
                top_down,
                &table,
                &conversion_settings,
                &budget(),
                unlimited_raster_resources(),
            ),
            Err(DensityConversionError::Core(Error::Unsupported(
                ascii_core::UnsupportedReason::SampleDepth
            )))
        );
        assert_eq!(
            convert_density(
                top_down,
                &table,
                &conversion_settings,
                &budget(),
                unlimited_raster_resources(),
            ),
            Err(Error::Unsupported(
                ascii_core::UnsupportedReason::SampleDepth
            ))
        );
    }
}

#[test]
fn output_budgets_fail_before_publishing_a_frame() {
    let table = build_table();
    let source = [255];

    let cancellation = CancellationToken::new();
    let conversion_settings = settings(
        &table,
        &cancellation,
        GridSizing::fixed_pixel_surface(8, 12),
        LinearRgb::WHITE,
        LinearRgb::BLACK,
    );
    let unsupported_format = RasterFrameView::new(
        1,
        1,
        1,
        PixelFormat::new(PixelChannels::Other(5), 8),
        ColorDescription::srgb(AlphaMode::Opaque),
        RasterOrientation::TopDown,
        &source,
    );
    let no_frame_budget = Budget::new(0, 64_000_000, 16_000_000);
    assert_eq!(
        convert_density_detailed(
            unsupported_format,
            &table,
            &conversion_settings,
            &no_frame_budget,
            unlimited_raster_resources(),
        ),
        Err(DensityConversionError::Core(Error::BudgetExceeded(
            BudgetKind::FrameBytes
        )))
    );

    let insufficient_work = Budget::new(8_000_000, 64_000_000, 3);
    assert_eq!(
        convert_density_detailed(
            raster(&source, 1, 1, 1),
            &table,
            &conversion_settings,
            &insufficient_work,
            unlimited_raster_resources(),
        ),
        Err(DensityConversionError::Core(Error::BudgetExceeded(
            BudgetKind::WorkUnits
        )))
    );
}

#[test]
fn patch_zero_initialization_is_charged_to_the_work_budget() {
    let table = build_table();
    let cancellation = CancellationToken::new();
    let conversion_settings = settings(
        &table,
        &cancellation,
        GridSizing::fixed_pixel_surface(8, 12),
        LinearRgb::WHITE,
        LinearRgb::BLACK,
    )
    .with_sampling(SamplingOptions::new(
        FitMode::Contain,
        SamplingFilter::Nearest,
        Some(PatchDimensions::new(1, 1).expect("one-sample patch is valid")),
    ));
    let budget_excluding_initialization = Budget::new(8_000_000, 64_000_000, 8);

    assert_eq!(
        convert_density_detailed(
            raster(&[128], 1, 1, 1),
            &table,
            &conversion_settings,
            &budget_excluding_initialization,
            unlimited_raster_resources(),
        ),
        Err(DensityConversionError::Core(Error::BudgetExceeded(
            BudgetKind::WorkUnits
        )))
    );
}

#[test]
fn premultiplied_validation_pass_is_charged_to_the_work_budget() {
    let table = build_table();
    let cancellation = CancellationToken::new();
    let conversion_settings = settings(
        &table,
        &cancellation,
        GridSizing::fixed_pixel_surface(8, 12),
        LinearRgb::WHITE,
        LinearRgb::BLACK,
    )
    .with_sampling(SamplingOptions::new(
        FitMode::Contain,
        SamplingFilter::Nearest,
        None,
    ));
    let premultiplied = RasterFrameView::new(
        1,
        1,
        4,
        PixelFormat::rgba8(),
        ColorDescription::srgb(AlphaMode::Premultiplied),
        RasterOrientation::TopDown,
        &[128, 128, 128, 255],
    );
    let opaque = raster(&[128], 1, 1, 1);
    let below_exact_work = Budget::new(8_000_000, 64_000_000, 5);
    let exact_work = Budget::new(8_000_000, 64_000_000, 6);

    assert_eq!(
        convert_density_detailed(
            opaque,
            &table,
            &conversion_settings,
            &below_exact_work,
            unlimited_raster_resources(),
        ),
        Err(DensityConversionError::Core(Error::BudgetExceeded(
            BudgetKind::WorkUnits
        )))
    );
    assert_eq!(
        convert_density_detailed(
            premultiplied,
            &table,
            &conversion_settings,
            &exact_work,
            unlimited_raster_resources(),
        ),
        Err(DensityConversionError::Core(Error::BudgetExceeded(
            BudgetKind::WorkUnits
        )))
    );
    assert!(
        convert_density_detailed(
            opaque,
            &table,
            &conversion_settings,
            &exact_work,
            unlimited_raster_resources(),
        )
        .is_ok()
    );
}

#[test]
fn patch_memory_budget_includes_readable_input_extent_but_not_trailing_padding() {
    let table = build_table();
    let cancellation = CancellationToken::new();
    let conversion_settings = settings(
        &table,
        &cancellation,
        GridSizing::fixed_pixel_surface(8, 12),
        LinearRgb::WHITE,
        LinearRgb::BLACK,
    )
    .with_sampling(SamplingOptions::new(
        FitMode::Contain,
        SamplingFilter::Nearest,
        Some(PatchDimensions::new(1, 1).expect("one-sample patch is valid")),
    ));
    // Two readable rows: 64 bytes per row including inter-row padding, plus 32 trailing bytes.
    let mut pixels = vec![128; 160];
    pixels[64] = 129;
    let padded = raster(&pixels, 1, 2, 64);
    let normalized_and_patch_only = Budget::new(8_000_000, 136, 16_000_000);

    assert_eq!(
        convert_density_detailed(
            padded,
            &table,
            &conversion_settings,
            &normalized_and_patch_only,
            unlimited_raster_resources(),
        ),
        Err(DensityConversionError::Core(Error::BudgetExceeded(
            BudgetKind::RasterBytes
        )))
    );
    let exact_extent = Budget::new(8_000_000, 201, 16_000_000);
    assert!(
        convert_density_detailed(
            padded,
            &table,
            &conversion_settings,
            &exact_extent,
            unlimited_raster_resources(),
        )
        .is_ok()
    );
}

#[test]
fn unsupported_pixel_channels_precede_size_overflow() {
    let table = build_table();
    let cancellation = CancellationToken::new();
    let conversion_settings = settings(
        &table,
        &cancellation,
        GridSizing::fixed_pixel_surface(8, 12),
        LinearRgb::WHITE,
        LinearRgb::BLACK,
    );
    let unsupported_format = RasterFrameView::new(
        u32::MAX,
        1,
        0,
        PixelFormat::new(PixelChannels::Other(5), 16),
        ColorDescription::srgb(AlphaMode::Opaque),
        RasterOrientation::TopDown,
        &[],
    );
    let sufficient_budget = Budget::new(u64::MAX, u64::MAX, u64::MAX);

    assert_eq!(
        convert_density_detailed(
            unsupported_format,
            &table,
            &conversion_settings,
            &sufficient_budget,
            unlimited_raster_resources(),
        ),
        Err(DensityConversionError::Core(Error::Unsupported(
            ascii_core::UnsupportedReason::PixelFormat
        )))
    );
}

#[test]
fn unsupported_sample_depth_precedes_short_stride() {
    let table = build_table();
    let cancellation = CancellationToken::new();
    let conversion_settings = settings(
        &table,
        &cancellation,
        GridSizing::fixed_pixel_surface(8, 12),
        LinearRgb::WHITE,
        LinearRgb::BLACK,
    );

    for channels in [PixelChannels::Gray, PixelChannels::Rgb, PixelChannels::Rgba] {
        let unsupported_depth = RasterFrameView::new(
            1,
            1,
            0,
            PixelFormat::new(channels, 16),
            ColorDescription::srgb(AlphaMode::Opaque),
            RasterOrientation::TopDown,
            &[],
        );
        assert_eq!(
            convert_density_detailed(
                unsupported_depth,
                &table,
                &conversion_settings,
                &budget(),
                unlimited_raster_resources(),
            ),
            Err(DensityConversionError::Core(Error::Unsupported(
                ascii_core::UnsupportedReason::SampleDepth
            )))
        );
    }
}

#[test]
fn unsupported_alpha_and_profiles_precede_sampling_work_and_stride_through_both_apis() {
    let table = build_table();
    let cancellation = CancellationToken::new();
    let conversion_settings = settings(
        &table,
        &cancellation,
        GridSizing::fixed_pixel_surface(8, 12),
        LinearRgb::WHITE,
        LinearRgb::BLACK,
    );
    let unsupported_alpha = RasterFrameView::new(
        1,
        1,
        0,
        PixelFormat::gray8(),
        ColorDescription::srgb(AlphaMode::Straight),
        RasterOrientation::TopDown,
        &[],
    );
    let hdr = RasterFrameView::new(
        1,
        1,
        0,
        PixelFormat::gray8(),
        ColorDescription::new(
            ascii_core::ColorPrimaries::Srgb,
            TransferFunction::Pq,
            AlphaMode::Opaque,
        ),
        RasterOrientation::TopDown,
        &[],
    );
    let wide_gamut = RasterFrameView::new(
        1,
        1,
        0,
        PixelFormat::gray8(),
        ColorDescription::new(
            ascii_core::ColorPrimaries::DisplayP3,
            TransferFunction::Srgb,
            AlphaMode::Opaque,
        ),
        RasterOrientation::TopDown,
        &[],
    );
    let cases = [
        (
            unsupported_alpha,
            DensityConversionError::ColorNormalization(ColorNormalizationError::Raster(
                Error::Unsupported(ascii_core::UnsupportedReason::AlphaMode),
            )),
            Error::Unsupported(ascii_core::UnsupportedReason::AlphaMode),
        ),
        (
            hdr,
            DensityConversionError::ColorNormalization(ColorNormalizationError::UnsupportedColor(
                UnsupportedColorReason::HdrTransfer(TransferFunction::Pq),
            )),
            Error::Unsupported(ascii_core::UnsupportedReason::ColorDescription),
        ),
        (
            wide_gamut,
            DensityConversionError::ColorNormalization(ColorNormalizationError::UnsupportedColor(
                UnsupportedColorReason::WideGamutPrimaries(ascii_core::ColorPrimaries::DisplayP3),
            )),
            Error::Unsupported(ascii_core::UnsupportedReason::ColorDescription),
        ),
    ];
    let insufficient_sampling_budget = Budget::new(12, u64::MAX, 1);

    for (source, detailed_error, core_error) in cases {
        assert_eq!(
            convert_density_detailed(
                source,
                &table,
                &conversion_settings,
                &insufficient_sampling_budget,
                unlimited_raster_resources(),
            ),
            Err(detailed_error)
        );
        let error = convert_density(
            source,
            &table,
            &conversion_settings,
            &insufficient_sampling_budget,
            unlimited_raster_resources(),
        )
        .expect_err("unsupported profile must not produce a frame");
        assert_eq!(error, core_error);
        if core_error == Error::Unsupported(ascii_core::UnsupportedReason::ColorDescription) {
            assert_eq!(
                error.to_string(),
                "unsupported color profile: provide SDR sRGB input; HDR tone mapping and wide-gamut conversion are not supported"
            );
        }
    }
}

#[test]
fn shared_normalizer_failures_keep_their_typed_color_reason() {
    let table = build_table();
    let cancellation = CancellationToken::new();
    let conversion_settings = settings(
        &table,
        &cancellation,
        GridSizing::fixed_pixel_surface(8, 12),
        LinearRgb::WHITE,
        LinearRgb::BLACK,
    );
    let hdr = RasterFrameView::new(
        1,
        1,
        1,
        PixelFormat::gray8(),
        ColorDescription::new(
            ascii_core::ColorPrimaries::Srgb,
            TransferFunction::Pq,
            AlphaMode::Opaque,
        ),
        RasterOrientation::TopDown,
        &[128],
    );

    assert_eq!(
        convert_density_detailed(
            hdr,
            &table,
            &conversion_settings,
            &budget(),
            unlimited_raster_resources(),
        ),
        Err(DensityConversionError::ColorNormalization(
            ColorNormalizationError::UnsupportedColor(UnsupportedColorReason::HdrTransfer(
                TransferFunction::Pq
            ))
        ))
    );
    let hdr_core = RasterFrameView::new(
        1,
        1,
        1,
        PixelFormat::gray8(),
        ColorDescription::new(
            ascii_core::ColorPrimaries::Srgb,
            TransferFunction::Pq,
            AlphaMode::Opaque,
        ),
        RasterOrientation::TopDown,
        &[128],
    );
    assert_eq!(
        convert_density(
            hdr_core,
            &table,
            &conversion_settings,
            &budget(),
            unlimited_raster_resources(),
        ),
        Err(Error::Unsupported(
            ascii_core::UnsupportedReason::ColorDescription
        ))
    );
}

#[test]
fn conversion_preserves_unknown_profile_warning() {
    let table = build_table();
    let cancellation = CancellationToken::new();
    let conversion_settings = settings(
        &table,
        &cancellation,
        GridSizing::fixed_pixel_surface(8, 12),
        LinearRgb::WHITE,
        LinearRgb::BLACK,
    );
    let raster = RasterFrameView::new(
        1,
        1,
        1,
        PixelFormat::gray8(),
        ColorDescription::new(
            ascii_core::ColorPrimaries::Other(7),
            TransferFunction::Other(9),
            AlphaMode::Opaque,
        ),
        RasterOrientation::TopDown,
        &[128],
    );
    let result = convert_density_detailed(
        raster,
        &table,
        &conversion_settings,
        &budget(),
        unlimited_raster_resources(),
    )
    .expect("unknown profile is converted with an explicit warning");

    assert_eq!(
        result.normalization_warning(),
        Some(ColorNormalizationWarning::AssumedSrgbForUnknownProfile)
    );
}

#[test]
fn settings_reject_empty_geometry_and_indistinguishable_luminance() {
    let table = build_table();
    let cancellation = CancellationToken::new();
    assert_eq!(
        ConversionSettings::new(
            GridSizing::columns(0),
            metadata(&table),
            &cancellation,
            LinearRgb::WHITE,
            LinearRgb::BLACK,
        )
        .err(),
        Some(Error::Malformed(MalformedReason::InvalidConfiguration))
    );
    assert_eq!(
        ConversionSettings::new(
            GridSizing::fixed_pixel_surface(8, 12),
            metadata(&table),
            &cancellation,
            LinearRgb::WHITE,
            LinearRgb::WHITE,
        )
        .err(),
        Some(Error::Malformed(MalformedReason::InvalidConfiguration))
    );
    let near_equal = LinearRgb::new(0.5001, 0.5001, 0.5001).expect("normalized linear gray");
    let mid_gray = LinearRgb::new(0.5, 0.5, 0.5).expect("normalized linear gray");
    assert_eq!(
        ConversionSettings::new(
            GridSizing::fixed_pixel_surface(8, 12),
            metadata(&table),
            &cancellation,
            mid_gray,
            near_equal,
        )
        .err(),
        Some(Error::Malformed(MalformedReason::InvalidConfiguration))
    );
    let distinguishable = LinearRgb::new(0.51, 0.51, 0.51).expect("normalized linear gray");
    assert!(
        ConversionSettings::new(
            GridSizing::fixed_pixel_surface(8, 12),
            metadata(&table),
            &cancellation,
            mid_gray,
            distinguishable,
        )
        .is_ok()
    );
}
#[test]
fn sampling_preflight_matches_conversion_and_defers_backing_validation() {
    let table = build_table();
    let cancellation = CancellationToken::new();
    let conversion_settings = settings(
        &table,
        &cancellation,
        GridSizing::columns(1),
        LinearRgb::WHITE,
        LinearRgb::BLACK,
    );
    let budget = budget();
    let preflight = preflight_sampling(raster(&[], 1, 1, 1), &table, &conversion_settings, &budget)
        .expect("metadata and sampling geometry do not require pixel reads");
    assert_eq!(preflight.transform().source_dimensions(), (1, 1));
    assert!(
        convert_density_detailed(
            raster(&[], 1, 1, 1),
            &table,
            &conversion_settings,
            &budget,
            unlimited_raster_resources(),
        )
        .is_err()
    );

    let pixels = [255];
    let preflight = preflight_sampling(
        raster(&pixels, 1, 1, 1),
        &table,
        &conversion_settings,
        &budget,
    )
    .expect("valid raster metadata can be preflighted");
    let conversion = convert_density_detailed(
        raster(&pixels, 1, 1, 1),
        &table,
        &conversion_settings,
        &budget,
        unlimited_raster_resources(),
    )
    .expect("preflighted source converts");
    assert_eq!(preflight.grid_size(), conversion.frame().size());
    assert_eq!(preflight.transform(), conversion.transform());
    assert_eq!(
        preflight.sampling_identity(),
        conversion.sampling_identity()
    );
}
#[test]
fn collapsed_box_patch_sampling_uses_each_orthogonal_footprint() {
    let table = build_table();
    let cancellation = CancellationToken::new();
    let source_extent = 1_024_u32;
    let pixels = (0..source_extent)
        .map(|row| u8::try_from(row % 256).expect("fixture sample fits gray8"))
        .collect::<Vec<_>>();
    let patch = PatchDimensions::new(64, 64).expect("maximum patch size is valid");
    let limits = Budget::new(8_000_000, 64_000_000, 500_000);
    let smallest_positive = f64::from_bits(1);
    let vertical_options = SamplingOptions::new(
        FitMode::CustomCrop(
            CropRect::new(0.0, 0.0, smallest_positive * 2.0, 1.0)
                .expect("subnormal-width crop is valid"),
        ),
        SamplingFilter::Box,
        Some(patch),
    );
    let vertical_settings = settings(
        &table,
        &cancellation,
        GridSizing::fixed_pixel_surface(CELL_WIDTH, CELL_HEIGHT),
        LinearRgb::WHITE,
        LinearRgb::BLACK,
    )
    .with_sampling(vertical_options);
    let vertical = convert_density_detailed(
        linear_gray_raster(&pixels, 1, source_extent, 1),
        &table,
        &vertical_settings,
        &limits,
        unlimited_raster_resources(),
    )
    .expect("collapsed vertical sampling stays within its footprint work bound");
    let vertical_values = vertical
        .patches()
        .and_then(|patches| patches.luminance_for_cell(0))
        .expect("vertical patch is retained");
    for patch_y in 0..64 {
        let first = patch_y * 16;
        let sum = pixels[first..first + 16]
            .iter()
            .copied()
            .map(u32::from)
            .sum::<u32>();
        let expected = f64::from(sum) / (16.0 * 255.0);
        for patch_x in 0..64 {
            let actual = f64::from(vertical_values[patch_y * 64 + patch_x]);
            assert!((actual - expected).abs() <= 1.0e-6);
        }
    }

    let horizontal_options = SamplingOptions::new(
        FitMode::CustomCrop(
            CropRect::new(0.0, 0.0, 1.0, smallest_positive * 2.0)
                .expect("subnormal-height crop is valid"),
        ),
        SamplingFilter::Box,
        Some(patch),
    );
    let horizontal_settings = settings(
        &table,
        &cancellation,
        GridSizing::fixed_pixel_surface(CELL_WIDTH, CELL_HEIGHT),
        LinearRgb::WHITE,
        LinearRgb::BLACK,
    )
    .with_sampling(horizontal_options);
    let horizontal = convert_density_detailed(
        linear_gray_raster(&pixels, source_extent, 1, pixels.len()),
        &table,
        &horizontal_settings,
        &limits,
        unlimited_raster_resources(),
    )
    .expect("collapsed horizontal sampling stays within its footprint work bound");
    let horizontal_values = horizontal
        .patches()
        .and_then(|patches| patches.luminance_for_cell(0))
        .expect("horizontal patch is retained");
    for patch_x in 0..64 {
        let first = patch_x * 16;
        let sum = pixels[first..first + 16]
            .iter()
            .copied()
            .map(u32::from)
            .sum::<u32>();
        let expected = f64::from(sum) / (16.0 * 255.0);
        for patch_y in 0..64 {
            let actual = f64::from(horizontal_values[patch_y * 64 + patch_x]);
            assert!((actual - expected).abs() <= 1.0e-6);
        }
    }
}
#[test]
fn sampling_preflight_identity_changes_with_filter_patch_and_fit() {
    let table = build_table();
    let cancellation = CancellationToken::new();
    let base_settings = settings(
        &table,
        &cancellation,
        GridSizing::fixed_pixel_surface(CELL_WIDTH, CELL_HEIGHT),
        LinearRgb::WHITE,
        LinearRgb::BLACK,
    );
    let budget = budget();
    let pixels = [0; 6];
    let base = preflight_sampling(raster(&pixels, 2, 3, 2), &table, &base_settings, &budget)
        .expect("default sampling preflights");
    let nearest = preflight_sampling(
        raster(&pixels, 2, 3, 2),
        &table,
        &base_settings.with_sampling(SamplingOptions::new(
            FitMode::Contain,
            SamplingFilter::Nearest,
            None,
        )),
        &budget,
    )
    .expect("nearest sampling preflights");
    let patched = preflight_sampling(
        raster(&pixels, 2, 3, 2),
        &table,
        &base_settings.with_sampling(SamplingOptions::new(
            FitMode::Contain,
            SamplingFilter::Box,
            Some(PatchDimensions::new(2, 2).expect("patch dimensions are valid")),
        )),
        &budget,
    )
    .expect("quality patch sampling preflights");
    let covered = preflight_sampling(
        raster(&pixels, 2, 3, 2),
        &table,
        &base_settings.with_sampling(SamplingOptions::new(
            FitMode::Cover,
            SamplingFilter::Box,
            None,
        )),
        &budget,
    )
    .expect("cover sampling preflights");

    assert_ne!(base.sampling_identity(), nearest.sampling_identity());
    assert_ne!(base.sampling_identity(), patched.sampling_identity());
    assert_ne!(base.sampling_identity(), covered.sampling_identity());
}
#[test]
fn box_and_nearest_filters_compare_area_coverage_on_synthetic_patterns() {
    const WIDTH: usize = 4;
    const HEIGHT: usize = 6;
    let patch = PatchDimensions::new(2, 3).expect("patch dimensions are valid");
    let mut thin_line = [0; WIDTH * HEIGHT];
    for row in 0..HEIGHT {
        thin_line[row * WIDTH + 1] = u8::MAX;
    }
    let mut checkerboard = [0; WIDTH * HEIGHT];
    for row in 0..HEIGHT {
        for column in 0..WIDTH {
            checkerboard[row * WIDTH + column] = if (row + column).is_multiple_of(2) {
                u8::MAX
            } else {
                0
            };
        }
    }
    let mut text_like = [0; WIDTH * HEIGHT];
    for (row, mask) in [0b0110_u8, 0b1001, 0b1111, 0b1001, 0b1001, 0b1001]
        .into_iter()
        .enumerate()
    {
        for column in 0..WIDTH {
            if mask & (1_u8 << (WIDTH - 1 - column)) != 0 {
                text_like[row * WIDTH + column] = u8::MAX;
            }
        }
    }
    let mut photo_like = [0; WIDTH * HEIGHT];
    for row in 0..HEIGHT {
        for column in 0..WIDTH {
            let texture = ((column * 5 + row * 3) % 5) as i32 - 2;
            let value = (18 + 23 * column as i32 + 31 * row as i32 + 4 * texture).clamp(0, 255);
            photo_like[row * WIDTH + column] =
                u8::try_from(value).expect("fixture sample fits gray8");
        }
    }
    let fixtures = [
        ("thin-line", thin_line, true),
        ("checkerboard", checkerboard, true),
        ("text-like", text_like, false),
        ("photo-like", photo_like, false),
    ];
    let table = build_table();
    let cancellation = CancellationToken::new();
    let base_settings = settings(
        &table,
        &cancellation,
        GridSizing::fixed_pixel_surface(CELL_WIDTH, CELL_HEIGHT),
        LinearRgb::WHITE,
        LinearRgb::BLACK,
    );
    let limits = budget();

    for (name, pixels, expects_aliasing) in fixtures {
        let convert = |filter| {
            let conversion_settings = base_settings.with_sampling(SamplingOptions::new(
                FitMode::Contain,
                filter,
                Some(patch),
            ));
            convert_density_detailed(
                linear_gray_raster(&pixels, WIDTH as u32, HEIGHT as u32, WIDTH),
                &table,
                &conversion_settings,
                &limits,
                unlimited_raster_resources(),
            )
            .expect("synthetic filter-comparison fixture converts")
        };
        let box_result = convert(SamplingFilter::Box);
        let nearest_result = convert(SamplingFilter::Nearest);
        assert_eq!(box_result.frame().size(), GridSize::new(1, 1));
        assert_eq!(box_result.transform(), nearest_result.transform());
        let box_values = box_result
            .patches()
            .and_then(|patches| patches.luminance_for_cell(0))
            .expect("Box conversion retains one quality patch");
        let nearest_values = nearest_result
            .patches()
            .and_then(|patches| patches.luminance_for_cell(0))
            .expect("Nearest conversion retains one quality patch");
        let mut largest_difference = 0.0_f32;
        for patch_y in 0..3 {
            for patch_x in 0..2 {
                let index = patch_y * 2 + patch_x;
                let source_x = patch_x * 2;
                let source_y = patch_y * 2;
                let area_sum = u16::from(pixels[source_y * WIDTH + source_x])
                    + u16::from(pixels[source_y * WIDTH + source_x + 1])
                    + u16::from(pixels[(source_y + 1) * WIDTH + source_x])
                    + u16::from(pixels[(source_y + 1) * WIDTH + source_x + 1]);
                let area_reference = f32::from(area_sum) / (4.0 * 255.0);
                assert!(
                    (box_values[index] - area_reference).abs() <= 1.0e-6,
                    "{name} patch ({patch_x}, {patch_y}) box={}",
                    box_values[index]
                );
                let nearest_reference =
                    f32::from(pixels[(source_y + 1) * WIDTH + source_x + 1]) / 255.0;
                assert!(
                    (nearest_values[index] - nearest_reference).abs() <= 1.0e-6,
                    "{name} patch ({patch_x}, {patch_y}) nearest={}",
                    nearest_values[index]
                );
                largest_difference =
                    largest_difference.max((box_values[index] - nearest_values[index]).abs());
            }
        }
        if expects_aliasing {
            assert!(
                largest_difference >= 0.49,
                "{name} did not expose box/nearest aliasing"
            );
        }
    }
}

#[test]
fn diffusion_charges_row_scratch_and_work_to_whole_conversion_budget() {
    let table = build_table();
    let cancellation = CancellationToken::new();
    let settings = settings(
        &table,
        &cancellation,
        GridSizing::fixed_pixel_surface(8, 12),
        LinearRgb::WHITE,
        LinearRgb::BLACK,
    )
    .with_sampling(SamplingOptions::new(
        FitMode::Contain,
        SamplingFilter::Nearest,
        None,
    ));
    let diffusion = settings.with_dither(DitherMode::ErrorDiffusion {
        kernel: ErrorDiffusionKernel::FloydSteinberg,
    });
    let convert = |settings: &ConversionSettings<'_>, budget: &Budget| {
        convert_density_detailed(
            raster(&[128], 1, 1, 1),
            &table,
            settings,
            budget,
            unlimited_raster_resources(),
        )
    };
    // One source byte and one normalized pixel, plus two padded rows of three f64s.
    let base_bytes = 1 + std::mem::size_of::<ascii_convert::LinearPremultipliedRgba>() as u64;
    let diffusion_bytes = base_bytes + 2 * 3 * std::mem::size_of::<f64>() as u64;
    assert!(convert(&settings, &Budget::new(8_000_000, base_bytes, 16_000_000)).is_ok());
    assert_eq!(
        convert(
            &diffusion,
            &Budget::new(8_000_000, diffusion_bytes - 1, 16_000_000)
        ),
        Err(DensityConversionError::Core(Error::BudgetExceeded(
            BudgetKind::RasterBytes
        )))
    );
    assert!(
        convert(
            &diffusion,
            &Budget::new(8_000_000, diffusion_bytes, 16_000_000)
        )
        .is_ok()
    );
    // Baseline six work units plus five cell operations, three clears and six initializations.
    assert_eq!(
        convert(&diffusion, &Budget::new(8_000_000, diffusion_bytes, 19)),
        Err(DensityConversionError::Core(Error::BudgetExceeded(
            BudgetKind::WorkUnits
        )))
    );
    assert!(convert(&diffusion, &Budget::new(8_000_000, diffusion_bytes, 20)).is_ok());
}

#[test]
fn ordered_dither_uses_distinct_uneven_coverage_levels() {
    let make_table = |repertoire: &str, narrow_b| {
        build_glyph_table(
            &synthetic_font(narrow_b),
            &GlyphRepertoire::new(repertoire).unwrap(),
            &GlyphConfig::new(8.0, CELL_WIDTH, CELL_HEIGHT, 9).unwrap(),
            &budget(),
            &CancellationToken::new(),
        )
        .unwrap()
    };
    let unique = make_table(" A", false);
    let duplicated = make_table(" AB", false);
    let uneven = make_table(" AB", true);
    let equal_only = make_table("AB", false);
    let cancellation = CancellationToken::new();
    let mode = DitherMode::Ordered {
        pattern: OrderedPattern::Bayer8,
        seed: 23,
    };
    let convert = |table: &GlyphTable, sample: u8| {
        let pixels = vec![sample; 64 * 96];
        let settings = settings(
            table,
            &cancellation,
            GridSizing::fixed_pixel_surface(64, 96),
            LinearRgb::WHITE,
            LinearRgb::BLACK,
        )
        .with_dither(mode);
        let frame = convert_density_detailed(
            linear_gray_raster(&pixels, 64, 96, 64),
            table,
            &settings,
            &budget(),
            unlimited_raster_resources(),
        )
        .expect("ordered conversion succeeds");
        frame
            .frame()
            .cells()
            .iter()
            .map(|cell| table.glyphs()[cell.glyph() as usize].mean_coverage())
            .collect::<Vec<_>>()
    };
    // Independent recursive Bayer construction: each low-order coordinate bit chooses a
    // quadrant of [[0, 3], [2, 1]], contributing the next high-order rank digit. Seed 23
    // has the fixed SplitMix64 phase (6, 2); pinning it catches phase and matrix drift.
    let spatial_oracle = |low: f32, high: f32, target: f64| {
        let (low64, high64) = (f64::from(low), f64::from(high));
        (0..8)
            .flat_map(|row| {
                (0..8).map(move |column| {
                    let x = (column + 6) & 7;
                    let y = (row + 2) & 7;
                    let mut rank = 0;
                    for bit in 0..3 {
                        let quadrant = match ((x >> bit) & 1, (y >> bit) & 1) {
                            (0, 0) => 0,
                            (1, 0) => 3,
                            (0, 1) => 2,
                            _ => 1,
                        };
                        rank = 4 * rank + quadrant;
                    }
                    if target - low64 > (f64::from(rank) + 0.5) / 64.0 * (high64 - low64) {
                        high
                    } else {
                        low
                    }
                })
            })
            .collect::<Vec<_>>()
    };
    let mut levels: Vec<f32> = uneven.glyphs().iter().map(|g| g.mean_coverage()).collect();
    levels.sort_by(f32::total_cmp);
    levels.dedup();
    assert_eq!(
        levels.len(),
        3,
        "fixture has three distinct coverage levels"
    );
    for pair in levels.windows(2) {
        let low = f64::from(pair[0]);
        let high = f64::from(pair[1]);
        let sample = (((low + high) * 0.5 * 255.0).round()) as u8;
        let target = f64::from(f32::from(sample) / 255.0);
        assert!(
            low < target && target < high,
            "fixture must straddle the gap"
        );
        let expected_high = (0..64)
            .filter(|rank| target - low > (f64::from(*rank) + 0.5) / 64.0 * (high - low))
            .count();
        assert!(expected_high > 0 && expected_high < 64);
        let result = convert(&uneven, sample);
        assert_eq!(
            result,
            spatial_oracle(pair[0], pair[1], target),
            "Bayer phase and spatial ranks"
        );
        assert_eq!(
            result
                .iter()
                .filter(|&&coverage| coverage == pair[1])
                .count(),
            expected_high
        );
        assert!(
            result
                .iter()
                .all(|&coverage| coverage == pair[0] || coverage == pair[1])
        );
        assert_eq!(result, convert(&uneven, sample));
    }
    let high = f64::from(
        unique
            .glyphs()
            .iter()
            .map(|g| g.mean_coverage())
            .fold(0.0_f32, f32::max),
    );
    let sample = (high * 0.5 * 255.0).round() as u8;
    let unique_result = convert(&unique, sample);
    let target = f64::from(f32::from(sample) / 255.0);
    assert_eq!(unique_result, spatial_oracle(0.0, high as f32, target));
    assert_eq!(
        unique_result,
        convert(&duplicated, sample),
        "duplicates must not alter phase or coverage"
    );
    assert!(unique_result.contains(&0.0));
    assert!(unique_result.iter().any(|&coverage| coverage > 0.0));
    let equal_result = convert(&equal_only, sample);
    assert!(
        equal_result
            .iter()
            .all(|coverage| *coverage == equal_result[0])
    );

    let mut previous = Sha256::new();
    previous.update(b"ascii-convert-dither-v1\0");
    previous.update([1, 0]);
    previous.update(23_u64.to_le_bytes());
    assert_ne!(
        mode.cache_identity().as_bytes(),
        &<[u8; 32]>::from(previous.finalize())
    );
}

#[test]
fn dither_modes_have_stable_cache_identity_and_deterministic_frames() {
    let table = build_table();
    let cancellation = CancellationToken::new();
    let pixels = vec![128; 32 * 36];
    let make = |mode| {
        let configured = settings(
            &table,
            &cancellation,
            GridSizing::fixed_pixel_surface(32, 36),
            LinearRgb::WHITE,
            LinearRgb::BLACK,
        )
        .with_dither(mode);
        convert_density_detailed(
            linear_gray_raster(&pixels, 32, 36, 32),
            &table,
            &configured,
            &budget(),
            unlimited_raster_resources(),
        )
        .expect("synthetic dither conversion succeeds")
    };
    let ordered = DitherMode::Ordered {
        pattern: OrderedPattern::Bayer8,
        seed: 17,
    };
    let first = make(ordered);
    let repeated = make(ordered);
    let other_seed = make(DitherMode::Ordered {
        pattern: OrderedPattern::Bayer8,
        seed: 18,
    });
    let diffusion = make(DitherMode::ErrorDiffusion {
        kernel: ErrorDiffusionKernel::FloydSteinberg,
    });
    let off = make(DitherMode::Off);

    assert_eq!(ordered.cache_identity(), first.dither_cache_identity());
    assert_eq!(
        DitherMode::Off.cache_identity(),
        off.dither_cache_identity()
    );
    assert_eq!(
        DitherMode::ErrorDiffusion {
            kernel: ErrorDiffusionKernel::FloydSteinberg,
        }
        .cache_identity(),
        diffusion.dither_cache_identity()
    );
    assert_ne!(DitherMode::Off.cache_identity(), ordered.cache_identity());

    assert_eq!(first.frame(), repeated.frame());
    assert_ne!(
        first.dither_cache_identity(),
        other_seed.dither_cache_identity()
    );
    assert_ne!(
        first.dither_cache_identity(),
        diffusion.dither_cache_identity()
    );
    assert_eq!(
        first.dither_cache_identity(),
        repeated.dither_cache_identity()
    );
    assert_eq!(first.frame().size(), GridSize::new(4, 3));
}

#[test]
fn dither_glyphs_are_invariant_under_contrast_reversal() {
    let table = build_table();
    let cancellation = CancellationToken::new();
    let cell_values: [u8; 12] = [
        0, 0, 255, 0, //
        255, 255, 0, 255, //
        0, 255, 255, 0,
    ];
    let mut pixels = vec![0; 32 * 36];
    let mut complemented = vec![0; 32 * 36];
    for row in 0..3 {
        for column in 0..4 {
            let value = cell_values[row * 4 + column];
            for y in row * 12..(row + 1) * 12 {
                for x in column * 8..(column + 1) * 8 {
                    pixels[y * 32 + x] = value;
                    complemented[y * 32 + x] = 255 - value;
                }
            }
        }
    }
    let modes = [
        DitherMode::Off,
        DitherMode::Ordered {
            pattern: OrderedPattern::Bayer8,
            seed: 17,
        },
        DitherMode::ErrorDiffusion {
            kernel: ErrorDiffusionKernel::FloydSteinberg,
        },
    ];

    for mode in modes {
        let convert = |pixels: &[u8], foreground, background| {
            let configured = settings(
                &table,
                &cancellation,
                GridSizing::fixed_pixel_surface(32, 36),
                foreground,
                background,
            )
            .with_dither(mode);
            convert_density_detailed(
                linear_gray_raster(pixels, 32, 36, 32),
                &table,
                &configured,
                &budget(),
                unlimited_raster_resources(),
            )
            .expect("contrast-reversed endpoints convert with dither")
        };
        let white_on_black = convert(&pixels, LinearRgb::WHITE, LinearRgb::BLACK);
        let black_on_white = convert(&complemented, LinearRgb::BLACK, LinearRgb::WHITE);
        let expected_glyphs = white_on_black
            .frame()
            .cells()
            .iter()
            .map(|cell| cell.glyph())
            .collect::<Vec<_>>();
        let actual_glyphs = black_on_white
            .frame()
            .cells()
            .iter()
            .map(|cell| cell.glyph())
            .collect::<Vec<_>>();

        assert_eq!(actual_glyphs, expected_glyphs, "mode: {mode:?}");
        assert_eq!(actual_glyphs.len(), 12);
    }
}

#[test]
fn dither_cancellation_fails_without_publishing_a_frame() {
    let table = build_table();
    let pixels = [128; CELL_WIDTH as usize * CELL_HEIGHT as usize];
    let cancellation = CancellationToken::new();
    cancellation.cancel();
    let configured = settings(
        &table,
        &cancellation,
        GridSizing::fixed_pixel_surface(CELL_WIDTH, CELL_HEIGHT),
        LinearRgb::WHITE,
        LinearRgb::BLACK,
    )
    .with_dither(DitherMode::ErrorDiffusion {
        kernel: ErrorDiffusionKernel::FloydSteinberg,
    });
    assert!(matches!(
        convert_density_detailed(
            linear_gray_raster(&pixels, CELL_WIDTH, CELL_HEIGHT, CELL_WIDTH as usize),
            &table,
            &configured,
            &budget(),
            unlimited_raster_resources(),
        ),
        Err(DensityConversionError::Core(Error::Cancelled))
    ));
}

#[test]
fn synthetic_motion_and_scene_change_metrics_match_retained_evidence() {
    #[derive(Debug, PartialEq)]
    struct Metrics {
        mode: DitherMode,
        gradient_tone_mae: f64,
        moving_changed_glyphs: u32,
        moving_flicker_fraction: f64,
        gradient_changed_glyphs_vs_off: u32,
        scene_cut_tone_mae: f64,
        scene_changed_glyphs_vs_off: u32,
        scene_transition_changed_glyphs: u32,
        scene_cut_carryover_frames: u32,
    }

    let table = build_table();
    let cancellation = CancellationToken::new();
    let make_image = |shift: usize, scene_change: bool| {
        let mut image = vec![0; 32 * 36];
        for y in 0..36 {
            for x in 0..32 {
                image[y * 32 + x] = if scene_change {
                    if (x / 8 + y / 12).is_multiple_of(2) {
                        96_u8
                    } else {
                        160_u8
                    }
                } else {
                    u8::try_from((x + shift).min(31) * 255 / 31)
                        .expect("linear gradient sample fits u8")
                };
            }
        }
        image
    };
    let frame = |pixels: &[u8], mode| {
        let configured = settings(
            &table,
            &cancellation,
            GridSizing::fixed_pixel_surface(32, 36),
            LinearRgb::WHITE,
            LinearRgb::BLACK,
        )
        .with_dither(mode);
        convert_density_detailed(
            linear_gray_raster(pixels, 32, 36, 32),
            &table,
            &configured,
            &budget(),
            unlimited_raster_resources(),
        )
        .expect("synthetic frame converts")
    };
    let first_gradient = make_image(0, false);
    let moving_gradient = make_image(1, false);
    let changed_scene = make_image(0, true);
    let modes = [
        DitherMode::Off,
        DitherMode::Ordered {
            pattern: OrderedPattern::Bayer8,
            seed: 23,
        },
        DitherMode::ErrorDiffusion {
            kernel: ErrorDiffusionKernel::FloydSteinberg,
        },
    ];
    let cell_width = usize::try_from(CELL_WIDTH).expect("cell width fits");
    let cell_height = usize::try_from(CELL_HEIGHT).expect("cell height fits");
    let tone_mae = |converted: &ascii_convert::DensityConversion, pixels: &[u8]| {
        converted
            .frame()
            .cells()
            .iter()
            .enumerate()
            .map(|(index, cell)| {
                let row = index / 4;
                let column = index % 4;
                let mut target = 0.0;
                for y in row * cell_height..(row + 1) * cell_height {
                    for x in column * cell_width..(column + 1) * cell_width {
                        target += f64::from(pixels[y * 32 + x]) / 255.0;
                    }
                }
                target /= f64::from(CELL_WIDTH * CELL_HEIGHT);
                let glyph_index = usize::try_from(cell.glyph()).expect("fixture glyph index fits");
                let selected = f64::from(table.glyphs()[glyph_index].mean_coverage());
                (target - selected).abs()
            })
            .sum::<f64>()
            / 12.0
    };
    let changed_glyphs = |left: &ascii_convert::DensityConversion,
                          right: &ascii_convert::DensityConversion| {
        u32::try_from(
            left.frame()
                .cells()
                .iter()
                .zip(right.frame().cells())
                .filter(|(left, right)| left.glyph() != right.glyph())
                .count(),
        )
        .expect("synthetic grid changed-cell count fits u32")
    };
    let mut fixture_hash = Sha256::new();
    fixture_hash.update(b"CNV-006-fixture-v1\0");
    fixture_hash.update(32_u32.to_le_bytes());
    fixture_hash.update(36_u32.to_le_bytes());
    for image in [&first_gradient, &moving_gradient, &changed_scene] {
        fixture_hash.update(image);
    }
    let fixture_hash = format!("{:x}", fixture_hash.finalize());
    let config_hash = format!(
        "{:x}",
        Sha256::digest(
            b"CNV-006-config-v1;grid=4x3;cell=8x12;filter=box;transfer=linear;alpha=opaque;foreground=white;background=black;ordered=bayer8:seed=23;diffusion=floyd-steinberg:ltr;scene-cut=linear-checker96-160"
        )
    );

    let off_gradient = frame(&first_gradient, DitherMode::Off);
    let off_scene = frame(&changed_scene, DitherMode::Off);
    let mut metrics = Vec::new();
    for mode in modes {
        let first = frame(&first_gradient, mode);
        let moving = frame(&moving_gradient, mode);
        let changed = frame(&changed_scene, mode);
        let settled = frame(&changed_scene, mode);
        assert_eq!(changed.frame(), settled.frame());
        let changed_glyph_count = changed_glyphs(&first, &moving);
        metrics.push(Metrics {
            mode,
            gradient_tone_mae: tone_mae(&first, &first_gradient),
            moving_changed_glyphs: changed_glyph_count,
            moving_flicker_fraction: f64::from(changed_glyph_count) / 12.0,
            gradient_changed_glyphs_vs_off: changed_glyphs(&first, &off_gradient),
            scene_cut_tone_mae: tone_mae(&changed, &changed_scene),
            scene_changed_glyphs_vs_off: changed_glyphs(&changed, &off_scene),
            scene_transition_changed_glyphs: changed_glyphs(&first, &changed),
            scene_cut_carryover_frames: u32::from(changed.frame() != settled.frame()),
        });
    }
    assert_eq!(
        fixture_hash,
        "73c009fc5946e391fcca501e89a4cfe96aba7bb385eef19422302eb9609aca33"
    );
    assert_eq!(
        config_hash,
        "9192795ae357a250499087e804163084cc222b03e0f17ab8c99369c8159a57c0"
    );
    // Ordered v2 values were measured on the pinned Windows fixture at 05a7e7d.
    let expected = [
        Metrics {
            mode: DitherMode::Off,
            gradient_tone_mae: 0.32316176396082397,
            moving_changed_glyphs: 3,
            moving_flicker_fraction: 0.25,
            gradient_changed_glyphs_vs_off: 0,
            scene_cut_tone_mae: 0.26862744998698074,
            scene_changed_glyphs_vs_off: 0,
            scene_transition_changed_glyphs: 3,
            scene_cut_carryover_frames: 0,
        },
        Metrics {
            mode: DitherMode::Ordered {
                pattern: OrderedPattern::Bayer8,
                seed: 23,
            },
            gradient_tone_mae: 0.32495914974730744,
            moving_changed_glyphs: 0,
            moving_flicker_fraction: 0.0,
            gradient_changed_glyphs_vs_off: 2,
            scene_cut_tone_mae: 0.26862744998698074,
            scene_changed_glyphs_vs_off: 0,
            scene_transition_changed_glyphs: 1,
            scene_cut_carryover_frames: 0,
        },
        Metrics {
            mode: DitherMode::ErrorDiffusion {
                kernel: ErrorDiffusionKernel::FloydSteinberg,
            },
            gradient_tone_mae: 0.3249591497473075,
            moving_changed_glyphs: 1,
            moving_flicker_fraction: 0.08333333333333333,
            gradient_changed_glyphs_vs_off: 2,
            scene_cut_tone_mae: 0.26862744998698074,
            scene_changed_glyphs_vs_off: 0,
            scene_transition_changed_glyphs: 1,
            scene_cut_carryover_frames: 0,
        },
    ];
    assert_eq!(metrics.as_slice(), expected.as_slice());
    println!("CNV-006 evidence fixture_sha256={fixture_hash} config_sha256={config_hash}");
    for metric in &metrics {
        println!("CNV-006 evidence metrics={metric:?}");
    }
}

#[test]
fn moving_sequence_and_cut_compare_with_independent_off_oracle() {
    // Cell-constant linear samples make the reference box average exactly the byte value / 255.
    // The seven motion frames revisit earlier positions, then the cut is held for three frames.
    let shifts = [0_usize, 1, 2, 3, 2, 1, 0];
    let mut images = Vec::new();
    for shift in shifts {
        images.push(
            (0..36)
                .flat_map(|y| {
                    (0..32).map(move |x| (20 + (x / 8 * 24 + shift * 9 + y / 12 * 7) % 200) as u8)
                })
                .collect::<Vec<_>>(),
        );
    }
    let cut: Vec<u8> = (0..36)
        .flat_map(|y| (0..32).map(move |x| if (x / 8 + y / 12) % 2 == 0 { 35 } else { 220 }))
        .collect();
    images.extend([cut.clone(), cut.clone(), cut]);

    let mut hash = Sha256::new();
    hash.update(b"CNV-006-sequence-v1\0");
    for image in &images {
        hash.update(image);
    }
    let fixture_hash = format!("{:x}", hash.finalize());
    let settings_hash = format!(
        "{:x}",
        Sha256::digest(b"CNV-006-sequence-settings-v1;gray8=linear;surface=32x36;cell=8x12;box;white-on-black;ordered=bayer8:23;diffusion=floyd-steinberg:ltr;shifts=0,1,2,3,2,1,0;cut=checker35,220x3")
    );
    assert_eq!(
        fixture_hash,
        "00a2ab47285238b7bf5ed77cf89389a44ff41972716bcc5dad03ad99417f1ba3"
    );
    assert_eq!(
        settings_hash,
        "196620745f151380e8f6c451bbc40f62354b060918d5871d0619f66ad8af1e8c"
    );

    let table = build_table();
    let cancellation = CancellationToken::new();
    // Independent scalar nearest-coverage oracle for the undithered baseline. It uses the
    // fixture's constant cell values rather than the production sampler or matcher.
    let oracle = |image: &[u8]| -> Vec<u32> {
        (0..12)
            .map(|index| {
                let sample = image[(index / 4) * 12 * 32 + (index % 4) * 8];
                let target = f64::from(f32::from(sample) / 255.0);
                let (position, _) = table
                    .glyphs()
                    .iter()
                    .enumerate()
                    .min_by(|(_, a), (_, b)| {
                        let da = (f64::from(a.mean_coverage()) - target).abs();
                        let db = (f64::from(b.mean_coverage()) - target).abs();
                        da.total_cmp(&db)
                            .then_with(|| a.glyph_index().cmp(&b.glyph_index()))
                            .then_with(|| (a.character() as u32).cmp(&(b.character() as u32)))
                    })
                    .expect("fixture contains glyphs");
                position as u32
            })
            .collect()
    };
    let convert = |image: &[u8], mode| {
        let configured = settings(
            &table,
            &cancellation,
            GridSizing::fixed_pixel_surface(32, 36),
            LinearRgb::WHITE,
            LinearRgb::BLACK,
        )
        .with_dither(mode);
        convert_density_detailed(
            linear_gray_raster(image, 32, 36, 32),
            &table,
            &configured,
            &budget(),
            unlimited_raster_resources(),
        )
        .expect("sequence frame converts")
        .frame()
        .cells()
        .iter()
        .map(|cell| cell.glyph())
        .collect::<Vec<_>>()
    };
    let baseline: Vec<Vec<u32>> = images.iter().map(|image| oracle(image)).collect();
    let modes = [
        DitherMode::Off,
        DitherMode::Ordered {
            pattern: OrderedPattern::Bayer8,
            seed: 23,
        },
        DitherMode::ErrorDiffusion {
            kernel: ErrorDiffusionKernel::FloydSteinberg,
        },
    ];
    println!(
        "CNV-006 sequence fixture_sha256={fixture_hash} settings_sha256={settings_hash} glyph_table_fingerprint_sha256={:x}",
        Sha256::digest(table.fingerprint())
    );
    for mode in modes {
        let frames: Vec<Vec<u32>> = images.iter().map(|image| convert(image, mode)).collect();
        if mode == DitherMode::Off {
            assert_eq!(
                frames, baseline,
                "undithered output must match scalar oracle"
            );
        }
        // Changed-glyph rate is a temporal activity proxy, not a perceptual flicker score.
        let changes = |a: &[u32], b: &[u32]| a.iter().zip(b).filter(|(x, y)| x != y).count();
        let motion_changes: usize = frames[..7]
            .windows(2)
            .map(|pair| changes(&pair[0], &pair[1]))
            .sum();
        let baseline_changes: usize = baseline[..7]
            .windows(2)
            .map(|pair| changes(&pair[0], &pair[1]))
            .sum();
        let reversals: usize = frames[..7]
            .windows(3)
            .map(|three| {
                three[0]
                    .iter()
                    .zip(&three[1])
                    .zip(&three[2])
                    .filter(|((a, b), c)| a == c && a != b)
                    .count()
            })
            .sum();
        let tone_mae = images
            .iter()
            .zip(&frames)
            .map(|(image, frame)| {
                frame
                    .iter()
                    .enumerate()
                    .map(|(index, glyph)| {
                        let target =
                            f64::from(image[(index / 4) * 12 * 32 + (index % 4) * 8]) / 255.0;
                        (target - f64::from(table.glyphs()[*glyph as usize].mean_coverage())).abs()
                    })
                    .sum::<f64>()
            })
            .sum::<f64>()
            / (images.len() * 12) as f64;
        let delta_vs_off: usize = frames
            .iter()
            .zip(&baseline)
            .map(|(a, b)| changes(a, b))
            .sum();
        let isolated_cut = convert(&images[7], mode);
        let cut_mismatches: Vec<usize> = frames[7..]
            .iter()
            .map(|frame| changes(frame, &isolated_cut))
            .collect();
        assert_eq!(
            cut_mismatches,
            [0, 0, 0],
            "cut must not inherit prior frames"
        );
        assert_eq!(
            frames[0], frames[6],
            "revisited source must retain its phase"
        );
        assert_eq!(
            frames[1], frames[5],
            "revisited source must retain its phase"
        );
        assert_eq!(
            frames[2], frames[4],
            "revisited source must retain its phase"
        );
        if mode
            == (DitherMode::Ordered {
                pattern: OrderedPattern::Bayer8,
                seed: 23,
            })
        {
            assert_eq!(tone_mae, 0.18552287553552707);
            assert_eq!(
                (motion_changes, baseline_changes, reversals, delta_vs_off),
                (4, 4, 0, 8)
            );
            assert_eq!(changes(&frames[6], &frames[7]), 2);
        }
        println!(
            "CNV-006 sequence mode={mode:?} tone_mae={tone_mae} motion_changes={motion_changes}/72 off_motion_changes={baseline_changes}/72 reversal_cells={reversals}/60 delta_vs_off={delta_vs_off}/120 cut_transition_changes={} cut_mismatches={cut_mismatches:?}",
            changes(&frames[6], &frames[7])
        );
    }
}
