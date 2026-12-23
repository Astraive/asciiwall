mod support;

use ascii_convert::{
    ConversionSettings, CropRect, DensityConversion, DensityConversionError, FitMode, FitTransform,
    GlyphConfig, GlyphTable, GridSizing, LinearRgb, PatchDimensions, SamplingFilter,
    SamplingOptions, build_glyph_table, convert_density_detailed,
};
use ascii_core::{
    AlphaMode, Budget, BudgetKind, CancellationToken, ColorDescription, Error, FrameMetadata,
    GlyphTableId, MalformedReason, PixelChannels, PixelFormat, RasterFrameView, RasterOrientation,
    TransferFunction,
};
use sha2::{Digest, Sha256};

use support::synthetic_font::synthetic_font;

const CELL_WIDTH: u32 = 8;
const CELL_HEIGHT: u32 = 12;

fn build_table() -> GlyphTable {
    build_glyph_table(
        &synthetic_font(false),
        "BA ",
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
    FrameMetadata::new(
        GlyphTableId::new(*table.fingerprint()),
        73,
        4,
        1_250,
        33_000,
    )
}

fn convert_with(
    table: &GlyphTable,
    input: RasterFrameView<'_>,
    cancellation: &CancellationToken,
    options: SamplingOptions,
    limits: &Budget,
) -> Result<DensityConversion, DensityConversionError> {
    convert_with_surface(table, input, cancellation, options, limits, 8, 12)
}

fn convert_with_surface(
    table: &GlyphTable,
    input: RasterFrameView<'_>,
    cancellation: &CancellationToken,
    options: SamplingOptions,
    limits: &Budget,
    surface_width: u32,
    surface_height: u32,
) -> Result<DensityConversion, DensityConversionError> {
    let settings = ConversionSettings::new(
        GridSizing::fixed_pixel_surface(surface_width, surface_height),
        metadata(table),
        cancellation,
        LinearRgb::WHITE,
        LinearRgb::BLACK,
    )
    .expect("conversion colors and sizing are valid")
    .with_sampling(options);
    convert_density_detailed(input, table, &settings, limits)
}

fn box_options(patch: Option<PatchDimensions>) -> SamplingOptions {
    SamplingOptions::new(FitMode::Contain, SamplingFilter::Box, patch)
}

fn assert_near(actual: f64, expected: f64, tolerance: f64) {
    assert!(
        (actual - expected).abs() <= tolerance,
        "expected {actual} to be within {tolerance} of {expected}"
    );
}

fn fixed_filter_fixture_sha256(fixtures: &[(&str, &[u8], f64, f64)]) -> String {
    let mut hash = Sha256::new();
    hash.update(b"asciiwall-cnv-003-filter-fixtures-v1\0");
    hash.update(
        b"src=4x6,gray8,srgb,linear,opaque,top-down,stride4;surface=8x12;grid=1x1;cell=8x12;fit=contain;patch=1x1;filters=box,nearest;foreground=linear-white;background=linear-black;font=synthetic_font(false),glyphs=BA-space,raster=8,cell=8x12,baseline=9;dependencies=fontdue-0.9.3,ttf-parser-0.21.1,sha2-0.10.9;features=fontdue-no-default-hashbrown,ttf-parser-default,ascii-convert-default\0",
    );
    hash.update(synthetic_font(false));
    for (label, pixels, expected_box, expected_nearest) in fixtures {
        hash.update((label.len() as u64).to_le_bytes());
        hash.update(label.as_bytes());
        hash.update((pixels.len() as u64).to_le_bytes());
        hash.update(*pixels);
        hash.update(expected_box.to_bits().to_le_bytes());
        hash.update(expected_nearest.to_bits().to_le_bytes());
    }
    format!("{:x}", hash.finalize())
}

#[test]
fn contain_cover_and_custom_crop_expose_the_exact_mapping() {
    let contain =
        FitTransform::new(200, 100, 80, 120, FitMode::Contain).expect("contain geometry is valid");
    assert_eq!(contain.source_dimensions(), (200, 100));
    assert_eq!(contain.display_dimensions(), (80, 120));
    assert_eq!(contain.source_rect().x(), 0.0);
    assert_eq!(contain.source_rect().y(), 0.0);
    assert_eq!(contain.source_rect().width(), 200.0);
    assert_eq!(contain.source_rect().height(), 100.0);
    assert_eq!(contain.display_rect().x(), 0.0);
    assert_eq!(contain.display_rect().y(), 40.0);
    assert_eq!(contain.display_rect().width(), 80.0);
    assert_eq!(contain.display_rect().height(), 40.0);
    assert_eq!(contain.map_display_to_source(40.0, 20.0), None);
    assert_eq!(contain.map_display_to_source(40.0, 100.0), None);

    let cover =
        FitTransform::new(200, 100, 80, 120, FitMode::Cover).expect("cover geometry is valid");
    assert_near(cover.source_rect().x(), 200.0 / 3.0, 1.0e-12);
    assert_eq!(cover.source_rect().y(), 0.0);
    assert_near(cover.source_rect().width(), 200.0 / 3.0, 1.0e-12);
    assert_eq!(cover.source_rect().height(), 100.0);
    assert_eq!(cover.display_rect().x(), 0.0);
    assert_eq!(cover.display_rect().y(), 0.0);
    assert_eq!(cover.display_rect().width(), 80.0);
    assert_eq!(cover.display_rect().height(), 120.0);
    assert_eq!(cover.map_source_to_display(0.0, 50.0), None);
    assert_eq!(cover.map_display_to_source(-0.1, 60.0), None);
    assert_eq!(cover.map_display_to_source(80.1, 60.0), None);

    let crop = CropRect::new(0.25, 0.2, 0.75, 0.8).expect("normalized crop is valid");
    let custom = FitTransform::new(200, 100, 80, 120, FitMode::CustomCrop(crop))
        .expect("custom crop geometry is valid");
    assert_eq!(custom.source_rect().x(), 50.0);
    assert_eq!(custom.source_rect().y(), 20.0);
    assert_eq!(custom.source_rect().width(), 100.0);
    assert_eq!(custom.source_rect().height(), 60.0);
    assert_eq!(custom.display_rect().width(), 80.0);
    assert_eq!(custom.display_rect().height(), 120.0);
    assert_eq!(custom.map_source_to_display(49.9, 50.0), None);
    assert_eq!(custom.map_source_to_display(100.0, 80.1), None);
    assert_eq!(custom.map_display_to_source(80.01, 60.0), None);
    assert_eq!(custom.map_source_to_display(50.0, 20.0), Some((0.0, 0.0)));
    assert_eq!(
        custom.map_source_to_display(150.0, 80.0),
        Some((80.0, 120.0))
    );
    assert_eq!(
        custom.map_display_to_source(80.0, 120.0),
        Some((150.0, 80.0))
    );
}

#[test]
fn source_display_mapping_round_trips_across_aspects_and_pixel_edges() {
    let custom_crop = CropRect::new(0.2, 0.1, 0.8, 0.9).unwrap();
    let cases = [
        FitTransform::new(200, 100, 80, 120, FitMode::Contain).unwrap(),
        FitTransform::new(100, 240, 160, 48, FitMode::Cover).unwrap(),
        FitTransform::new(1, 1, 8, 12, FitMode::Contain).unwrap(),
        FitTransform::new(100, 100, 80, 120, FitMode::CustomCrop(custom_crop)).unwrap(),
        FitTransform::new(1, 97, 8, 12, FitMode::Contain).unwrap(),
        FitTransform::new(97, 1, 8, 12, FitMode::Cover).unwrap(),
    ];
    for transform in cases {
        let source = transform.source_rect();
        let source_points = [
            (source.x(), source.y()),
            (source.x() + source.width(), source.y() + source.height()),
            (
                source.x() + source.width() * 0.37,
                source.y() + source.height() * 0.61,
            ),
        ];
        for (source_x, source_y) in source_points {
            let (display_x, display_y) = transform
                .map_source_to_display(source_x, source_y)
                .expect("point is on or inside the mapped source region");
            let (round_x, round_y) = transform
                .map_display_to_source(display_x, display_y)
                .expect("mapped point is on or inside display content");
            assert_near(round_x, source_x, 1.0e-9);
            assert_near(round_y, source_y, 1.0e-9);
        }
        assert_eq!(transform.map_source_to_display(f64::NAN, 0.0), None);
        assert_eq!(transform.map_display_to_source(0.0, f64::INFINITY), None);
    }
}

#[test]
fn contain_preserves_circle_aspect_and_cover_rejects_cropped_source_points() {
    let contain = FitTransform::new(200, 100, 80, 120, FitMode::Contain).unwrap();
    let center = contain.map_source_to_display(100.0, 50.0).unwrap();
    let horizontal = contain.map_source_to_display(125.0, 50.0).unwrap();
    let vertical = contain.map_source_to_display(100.0, 75.0).unwrap();
    assert_near(
        (horizontal.0 - center.0).abs(),
        (vertical.1 - center.1).abs(),
        1.0e-12,
    );

    let cover = FitTransform::new(200, 100, 80, 120, FitMode::Cover).unwrap();
    let center = cover.map_source_to_display(100.0, 50.0).unwrap();
    let round_trip = cover.map_display_to_source(center.0, center.1).unwrap();
    assert_near(round_trip.0, 100.0, 1.0e-12);
    assert_near(round_trip.1, 50.0, 1.0e-12);
    assert!(cover.map_source_to_display(20.0, 50.0).is_none());
}
#[test]
fn conversion_samples_the_same_contain_cover_and_custom_crop_regions_as_its_transform() {
    let table = build_table();
    let cancellation = CancellationToken::new();
    let pixels: Vec<u8> = (0..48)
        .map(|index| if index % 8 < 4 { 0 } else { 255 })
        .collect();
    let input = raster(&pixels, 8, 6, 8);
    let patch = Some(PatchDimensions::new(1, 1).unwrap());

    let contain =
        convert_with(&table, input, &cancellation, box_options(patch), &budget()).unwrap();
    assert_eq!(
        contain.transform(),
        FitTransform::new(8, 6, 8, 12, FitMode::Contain).unwrap()
    );
    assert_eq!(contain.transform().map_display_to_source(4.0, 2.0), None);
    assert_eq!(
        contain.transform().map_display_to_source(4.0, 6.0),
        Some((4.0, 3.0))
    );
    let contain_mean = contain.patches().unwrap().luminance_for_cell(0).unwrap()[0];
    assert_near(f64::from(contain_mean), 0.25, 1.0e-7);

    let cover_options = SamplingOptions::new(FitMode::Cover, SamplingFilter::Box, patch);
    let cover = convert_with(&table, input, &cancellation, cover_options, &budget()).unwrap();
    assert_eq!(
        cover.transform(),
        FitTransform::new(8, 6, 8, 12, FitMode::Cover).unwrap()
    );
    assert_eq!(cover.transform().map_source_to_display(1.0, 3.0), None);
    assert_eq!(
        cover.transform().map_display_to_source(4.0, 6.0),
        Some((4.0, 3.0))
    );
    let cover_mean = cover.patches().unwrap().luminance_for_cell(0).unwrap()[0];
    assert_near(f64::from(cover_mean), 0.5, 1.0e-7);

    let left_crop = SamplingOptions::new(
        FitMode::CustomCrop(CropRect::new(0.0, 0.0, 0.5, 1.0).unwrap()),
        SamplingFilter::Box,
        patch,
    );
    let left = convert_with(&table, input, &cancellation, left_crop, &budget()).unwrap();
    assert_eq!(
        left.transform(),
        FitTransform::new(
            8,
            6,
            8,
            12,
            FitMode::CustomCrop(CropRect::new(0.0, 0.0, 0.5, 1.0).unwrap())
        )
        .unwrap()
    );
    assert_eq!(
        left.patches().unwrap().luminance_for_cell(0).unwrap(),
        &[0.0]
    );
    let right_crop = SamplingOptions::new(
        FitMode::CustomCrop(CropRect::new(0.5, 0.0, 1.0, 1.0).unwrap()),
        SamplingFilter::Box,
        patch,
    );
    let right = convert_with(&table, input, &cancellation, right_crop, &budget()).unwrap();
    assert_eq!(
        right.patches().unwrap().luminance_for_cell(0).unwrap(),
        &[1.0]
    );
}

#[test]
fn tiny_custom_crop_box_sampling_survives_area_underflow() {
    let table = build_table();
    let cancellation = CancellationToken::new();
    let pixels = [255_u8];
    let crop = CropRect::new(0.0, 0.0, 1.0e-300, 1.0e-300).unwrap();
    let fit = FitMode::CustomCrop(crop);
    let expected_transform = FitTransform::new(1, 1, 8, 12, fit).unwrap();
    assert_eq!(expected_transform.source_rect().width(), 1.0e-300);
    assert_eq!(expected_transform.source_rect().height(), 1.0e-300);

    let options = SamplingOptions::new(
        fit,
        SamplingFilter::Box,
        Some(PatchDimensions::new(1, 1).unwrap()),
    );
    let converted = convert_with(
        &table,
        raster(&pixels, 1, 1, 1),
        &cancellation,
        options,
        &budget(),
    )
    .expect("a positive tiny crop remains sampleable");

    assert_eq!(converted.transform(), expected_transform);
    assert_eq!(
        converted.patches().unwrap().luminance_for_cell(0).unwrap(),
        &[1.0]
    );
}

#[test]
fn fixed_surface_leftovers_are_excluded_from_the_grid_and_transform() {
    let table = build_table();
    let cancellation = CancellationToken::new();
    let pixels = vec![127_u8; 16 * 24];
    let input = raster(&pixels, 16, 24, 16);
    let options = box_options(None);

    let with_leftovers =
        convert_with_surface(&table, input, &cancellation, options, &budget(), 17, 25).unwrap();
    assert_eq!(
        GridSizing::fixed_pixel_surface(17, 25).fixed_surface_leftovers(CELL_WIDTH, CELL_HEIGHT),
        Some((1, 1))
    );
    assert_eq!(with_leftovers.frame().size().columns(), 2);
    assert_eq!(with_leftovers.frame().size().rows(), 2);
    assert_eq!(with_leftovers.transform().display_dimensions(), (16, 24));

    let exact_surface =
        convert_with_surface(&table, input, &cancellation, options, &budget(), 16, 24).unwrap();
    assert_eq!(with_leftovers.transform(), exact_surface.transform());
    assert_eq!(
        with_leftovers.sampling_identity(),
        exact_surface.sampling_identity()
    );
}

#[test]
fn quality_sampling_handles_a_one_pixel_source_across_subcells() {
    let table = build_table();
    let cancellation = CancellationToken::new();
    let pixel = [83_u8];
    let patch = Some(PatchDimensions::new(2, 2).unwrap());
    let cover = SamplingOptions::new(FitMode::Cover, SamplingFilter::Box, patch);
    let result = convert_with(
        &table,
        raster(&pixel, 1, 1, 1),
        &cancellation,
        cover,
        &budget(),
    )
    .unwrap();

    assert_eq!(result.transform().source_dimensions(), (1, 1));
    assert_eq!(result.transform().display_dimensions(), (8, 12));
    let values = result.patches().unwrap().luminance_for_cell(0).unwrap();
    assert_eq!(values.len(), 4);
    for value in values {
        assert_near(f64::from(*value), 83.0 / 255.0, 1.0e-7);
    }
}

#[test]
fn box_integration_conserves_thin_lines_and_checkerboard_coverage() {
    let table = build_table();
    let cancellation = CancellationToken::new();
    let patch = Some(PatchDimensions::new(1, 1).unwrap());
    let mut thin_line = vec![0_u8; 4 * 6];
    for row in 0..6 {
        thin_line[row * 4 + 1] = 255;
    }
    let line_result = convert_with(
        &table,
        raster(&thin_line, 4, 6, 4),
        &cancellation,
        box_options(patch),
        &budget(),
    )
    .expect("thin-line area sampling succeeds");
    let line_patch = line_result
        .patches()
        .unwrap()
        .luminance_for_cell(0)
        .unwrap();
    assert_near(f64::from(line_patch[0]), 0.25, 1.0e-7);

    let checkerboard: Vec<u8> = (0..24)
        .map(|index| {
            if (index % 4 + index / 4) % 2 == 0 {
                0
            } else {
                255
            }
        })
        .collect();
    let checker_result = convert_with(
        &table,
        raster(&checkerboard, 4, 6, 4),
        &cancellation,
        box_options(patch),
        &budget(),
    )
    .expect("checkerboard area sampling succeeds");
    let checker_patch = checker_result
        .patches()
        .unwrap()
        .luminance_for_cell(0)
        .unwrap();
    assert_near(f64::from(checker_patch[0]), 0.5, 1.0e-7);
    let mut fractional_line = vec![0_u8; 5 * 7];
    for row in 0..7 {
        fractional_line[row * 5] = 255;
    }
    let fractional_result = convert_with(
        &table,
        raster(&fractional_line, 5, 7, 5),
        &cancellation,
        box_options(patch),
        &budget(),
    )
    .expect("fractional contain boundaries are integrated");
    let fractional_coverage = fractional_result
        .patches()
        .unwrap()
        .luminance_for_cell(0)
        .unwrap()[0];
    assert_near(f64::from(fractional_coverage), 14.0 / 75.0, 1.0e-7);
}
#[test]
fn nearest_sampling_uses_the_documented_floor_boundary_policy() {
    let table = build_table();
    let cancellation = CancellationToken::new();
    let mut pixels = vec![0_u8; 4 * 6];
    pixels[3 * 4 + 2] = 255;
    let input = raster(&pixels, 4, 6, 4);
    let patch = Some(PatchDimensions::new(1, 1).unwrap());
    let nearest = SamplingOptions::new(FitMode::Contain, SamplingFilter::Nearest, patch);
    let nearest_result = convert_with(&table, input, &cancellation, nearest, &budget()).unwrap();
    let nearest_value = nearest_result
        .patches()
        .unwrap()
        .luminance_for_cell(0)
        .unwrap()[0];
    assert_eq!(nearest_value, 1.0);

    let box_result =
        convert_with(&table, input, &cancellation, box_options(patch), &budget()).unwrap();
    let box_value = box_result.patches().unwrap().luminance_for_cell(0).unwrap()[0];
    assert_near(f64::from(box_value), 1.0 / 24.0, 1.0e-7);
}

#[test]
fn nearest_filter_is_compared_to_box_on_fixed_rendering_patterns() {
    let table = build_table();
    let cancellation = CancellationToken::new();
    let patch = Some(PatchDimensions::new(1, 1).unwrap());
    // Code-defined rights-cleared patterns; "photo-like" is a synthetic ramp, not an external photo.
    let thin_line = [
        0, 255, 0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0, 255, 0, 0,
    ];
    let checkerboard = [
        0, 255, 0, 255, 255, 0, 255, 0, 0, 255, 0, 255, 255, 0, 255, 0, 0, 255, 0, 255, 255, 0,
        255, 0,
    ];
    let text = [
        0, 255, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255, 0, 0, 255, 255, 0, 0, 255, 255, 0,
        0, 255,
    ];
    let photo_like = [
        0, 32, 64, 96, 32, 64, 96, 128, 64, 96, 128, 160, 96, 128, 160, 192, 128, 160, 192, 224,
        160, 192, 224, 255,
    ];
    let fixtures: [(&str, &[u8], f64, f64); 4] = [
        ("thin line", &thin_line, 0.25, 0.0),
        ("checkerboard", &checkerboard, 0.5, 1.0),
        ("text-like", &text, 7.0 / 12.0, 0.0),
        ("photo-like", &photo_like, 3071.0 / 6120.0, 32.0 / 51.0),
    ];
    eprintln!(
        "CNV-003 fixed-filter fixture/settings SHA-256: {}",
        fixed_filter_fixture_sha256(&fixtures)
    );

    for (label, pixels, expected_box, expected_nearest) in fixtures {
        let input = raster(pixels, 4, 6, 4);
        let box_result =
            convert_with(&table, input, &cancellation, box_options(patch), &budget()).unwrap();
        let nearest_options =
            SamplingOptions::new(FitMode::Contain, SamplingFilter::Nearest, patch);
        let nearest_result =
            convert_with(&table, input, &cancellation, nearest_options, &budget()).unwrap();
        assert_eq!(box_result.frame().size(), nearest_result.frame().size());
        assert_eq!(box_result.transform(), nearest_result.transform());
        let box_value = f64::from(box_result.patches().unwrap().luminance_for_cell(0).unwrap()[0]);
        let nearest_value = f64::from(
            nearest_result
                .patches()
                .unwrap()
                .luminance_for_cell(0)
                .unwrap()[0],
        );

        assert!(
            (box_value - expected_box).abs() <= 1.0e-7,
            "{label}: box baseline coverage was {box_value}, expected {expected_box}"
        );
        assert!(
            (nearest_value - expected_nearest).abs() <= 1.0e-7,
            "{label}: nearest coverage was {nearest_value}, expected {expected_nearest}"
        );
        assert_ne!(
            box_result.sampling_identity(),
            nearest_result.sampling_identity(),
            "{label}: changing the filter must change sampling identity"
        );
    }
}

#[test]
fn padded_source_stride_does_not_change_integrated_patch_or_identity() {
    let table = build_table();
    let cancellation = CancellationToken::new();
    let options = box_options(Some(PatchDimensions::new(2, 2).unwrap()));
    let packed: Vec<u8> = (0..24)
        .map(|index| if index % 4 < 2 { 0 } else { 255 })
        .collect();
    let mut padded = vec![91_u8; 6 * 7];
    for row in 0..6 {
        padded[row * 7..row * 7 + 4].copy_from_slice(&packed[row * 4..row * 4 + 4]);
    }
    let packed_result = convert_with(
        &table,
        raster(&packed, 4, 6, 4),
        &cancellation,
        options,
        &budget(),
    )
    .unwrap();
    let padded_result = convert_with(
        &table,
        raster(&padded, 4, 6, 7),
        &cancellation,
        options,
        &budget(),
    )
    .unwrap();
    let packed_patches = packed_result.patches().unwrap();
    let padded_patches = padded_result.patches().unwrap();
    assert_eq!(packed_result.frame().cells(), padded_result.frame().cells());
    assert_eq!(
        packed_patches.luminance_for_cell(0),
        padded_patches.luminance_for_cell(0)
    );
    assert_eq!(
        packed_result.sampling_identity(),
        padded_result.sampling_identity()
    );
}

#[test]
fn quality_patches_have_descriptors_and_sampling_identity_tracks_configuration() {
    let table = build_table();
    let cancellation = CancellationToken::new();
    let input_pixels: Vec<u8> = (0..24)
        .map(|index| if index % 4 < 2 { 0 } else { 255 })
        .collect();
    let input = raster(&input_pixels, 4, 6, 4);
    let options = box_options(Some(PatchDimensions::new(2, 2).unwrap()));
    let result = convert_with(&table, input, &cancellation, options, &budget()).unwrap();
    let patches = result.patches().expect("quality patch data is retained");
    assert_eq!(patches.dimensions(), PatchDimensions::new(2, 2).unwrap());
    assert_eq!(patches.cell_count(), 1);
    let values = patches.luminance_for_cell(0).unwrap();
    assert_eq!(values, &[0.0, 1.0, 0.0, 1.0]);
    let descriptor = patches.descriptor(0).unwrap();
    assert_near(f64::from(descriptor.mean_luminance()), 0.5, 1.0e-7);
    assert_near(f64::from(descriptor.mean_absolute_dx()), 1.0, 1.0e-7);
    assert_eq!(descriptor.mean_absolute_dy(), 0.0);

    let repeat = convert_with(&table, input, &cancellation, options, &budget()).unwrap();
    assert_eq!(result.sampling_identity(), repeat.sampling_identity());
    let small_patch = box_options(Some(PatchDimensions::new(1, 1).unwrap()));
    let changed_size = convert_with(&table, input, &cancellation, small_patch, &budget()).unwrap();
    assert_ne!(result.sampling_identity(), changed_size.sampling_identity());
    let nearest = SamplingOptions::new(
        FitMode::Contain,
        SamplingFilter::Nearest,
        Some(PatchDimensions::new(2, 2).unwrap()),
    );
    let changed_filter = convert_with(&table, input, &cancellation, nearest, &budget()).unwrap();
    assert_ne!(
        result.sampling_identity(),
        changed_filter.sampling_identity()
    );
    let cover = SamplingOptions::new(
        FitMode::Cover,
        SamplingFilter::Box,
        Some(PatchDimensions::new(2, 2).unwrap()),
    );
    let changed_fit = convert_with(&table, input, &cancellation, cover, &budget()).unwrap();
    assert_ne!(result.sampling_identity(), changed_fit.sampling_identity());
    let custom_full = SamplingOptions::new(
        FitMode::CustomCrop(CropRect::new(0.0, 0.0, 1.0, 1.0).unwrap()),
        SamplingFilter::Box,
        Some(PatchDimensions::new(2, 2).unwrap()),
    );
    let custom_center = SamplingOptions::new(
        FitMode::CustomCrop(CropRect::new(0.1, 0.1, 0.9, 0.9).unwrap()),
        SamplingFilter::Box,
        Some(PatchDimensions::new(2, 2).unwrap()),
    );
    let full_crop = convert_with(&table, input, &cancellation, custom_full, &budget()).unwrap();
    let center_crop = convert_with(&table, input, &cancellation, custom_center, &budget()).unwrap();
    assert_ne!(
        full_crop.sampling_identity(),
        center_crop.sampling_identity()
    );
}

#[test]
fn patch_budget_is_rejected_before_normalization_and_cancellation_is_typed() {
    let table = build_table();
    let cancellation = CancellationToken::new();
    assert_eq!(
        PatchDimensions::new(65, 1),
        Err(Error::Malformed(MalformedReason::InvalidConfiguration))
    );
    let oversized_patch = SamplingOptions::new(
        FitMode::Contain,
        SamplingFilter::Box,
        Some(PatchDimensions::new(64, 64).unwrap()),
    );
    let unsupported = RasterFrameView::new(
        1,
        1,
        1,
        PixelFormat::new(PixelChannels::Other(5), 8),
        ColorDescription::srgb(AlphaMode::Opaque),
        RasterOrientation::TopDown,
        &[0],
    );
    let tiny_raster_budget = Budget::new(8_000_000, 800, 1_000_000);
    assert_eq!(
        convert_with(
            &table,
            unsupported,
            &cancellation,
            oversized_patch,
            &tiny_raster_budget,
        ),
        Err(DensityConversionError::Core(Error::BudgetExceeded(
            BudgetKind::RasterBytes
        )))
    );

    let cancelled = CancellationToken::new();
    cancelled.cancel();
    let valid = [255_u8];
    assert_eq!(
        convert_with(
            &table,
            raster(&valid, 1, 1, 1),
            &cancelled,
            box_options(Some(PatchDimensions::new(2, 2).unwrap())),
            &budget(),
        ),
        Err(DensityConversionError::Core(Error::Cancelled))
    );
}

#[test]
fn patch_storage_initialization_is_included_in_work_preflight() {
    let table = build_table();
    let cancellation = CancellationToken::new();
    let patch_samples = 4_u64;
    let glyph_work = u64::try_from(table.glyphs().len()).unwrap();
    let work_without_storage_initialization = 1 + glyph_work + patch_samples + patch_samples * 3;
    // Leave exactly one unit beyond prior work for the one-cell frame-validation scan.
    let limits = Budget::new(
        1_000_000,
        64_000_000,
        work_without_storage_initialization + 1,
    );
    let pixels = [255_u8];
    let options = SamplingOptions::new(
        FitMode::Contain,
        SamplingFilter::Nearest,
        Some(PatchDimensions::new(2, 2).unwrap()),
    );

    assert_eq!(
        convert_with(
            &table,
            raster(&pixels, 1, 1, 1),
            &cancellation,
            options,
            &limits,
        ),
        Err(DensityConversionError::Core(Error::BudgetExceeded(
            BudgetKind::WorkUnits
        )))
    );
}
