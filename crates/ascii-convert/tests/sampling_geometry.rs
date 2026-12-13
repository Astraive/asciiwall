use ascii_convert::{
    ConversionSettings, CropRect, DensityConversion, DensityConversionError, FitMode, FitTransform,
    GlyphConfig, GlyphRepertoire, GlyphTable, GridMapping, GridSizing, LinearRgb,
    NormalizedRasterResources, PatchDimensions, PointerTarget, SamplingFilter, SamplingOptions,
    build_glyph_table, convert_density_detailed, preflight_sampling,
};
use ascii_core::{
    AlphaMode, Budget, BudgetKind, CancellationToken, ColorDescription, ColorPrimaries, Error,
    FrameMetadata, GlyphTableId, GridSize, PixelFormat, RasterFrameView, RasterOrientation,
    TransferFunction,
};
use sha2::{Digest, Sha256};

#[allow(dead_code)]
mod support;

#[test]
fn contain_rejects_extreme_unrepresentable_centering_through_public_api() {
    let maximum_exact_f64_integer = 1_u64 << 53;

    assert_eq!(
        FitTransform::new(1, 1, maximum_exact_f64_integer, 1, FitMode::Contain),
        Err(Error::SizeOverflow)
    );
    // A wider rectangle can pass the extent tolerance while its margins still skew.
    assert_eq!(
        FitTransform::new(5, 1, maximum_exact_f64_integer, 1, FitMode::Contain),
        Err(Error::SizeOverflow)
    );
}

#[test]
fn contain_keeps_ordinary_letterbox_margins_equal() {
    let transform = FitTransform::new(1, 1, 100, 1, FitMode::Contain)
        .expect("ordinary centered geometry is representable");
    let display_rect = transform.display_rect();
    let left_margin = display_rect.x();
    let right_margin = 100.0 - (display_rect.x() + display_rect.width());

    assert_eq!(display_rect.width(), 1.0);
    assert_eq!(left_margin, 49.5);
    assert_eq!(right_margin, 49.5);
}
#[test]
fn contain_cover_and_custom_crop_share_invertible_pixel_edge_regions() {
    let contain =
        FitTransform::new(2, 1, 4, 4, FitMode::Contain).expect("contain geometry is representable");
    let contain_rect = contain.display_rect();
    assert_eq!(contain_rect.y(), 1.0);
    assert_eq!(contain_rect.height(), 2.0);
    assert_eq!(contain.map_display_to_source(2.0, 1.0), Some((1.0, 0.0)));
    assert_eq!(contain.map_display_to_source(2.0, 0.0), None);
    assert_eq!(contain.map_source_to_display(1.0, 0.0), Some((2.0, 1.0)));

    let cover =
        FitTransform::new(4, 2, 2, 2, FitMode::Cover).expect("cover geometry is representable");
    assert_eq!(cover.source_rect().x(), 1.0);
    assert_eq!(cover.map_source_to_display(0.0, 1.0), None);
    assert_eq!(cover.map_source_to_display(1.0, 1.0), Some((0.0, 1.0)));

    let crop = CropRect::new(0.25, 0.0, 0.75, 1.0).expect("normalized crop is valid");
    let custom = FitTransform::new(4, 2, 4, 2, FitMode::CustomCrop(crop))
        .expect("custom crop geometry is representable");
    assert_eq!(custom.source_rect().x(), 1.0);
    assert_eq!(custom.map_display_to_source(0.0, 1.0), Some((1.0, 1.0)));
    assert_eq!(custom.map_source_to_display(0.0, 1.0), None);
}

// ---------------------------------------------------------------------------------------------
// Golden coverage conservation, transform round trips, and patch budget/cache identity.
// Fixtures are generated from the constants below; their SHA-256 is printed with --nocapture.
// ---------------------------------------------------------------------------------------------

const CELL_W: u32 = 8;
const CELL_H: u32 = 12;
const BUDGET: Budget = Budget::new(16_000_000, 128_000_000, 256_000_000);

fn table() -> GlyphTable {
    build_glyph_table(
        &support::synthetic_font::synthetic_font(false),
        &GlyphRepertoire::new("BA ").expect("fixture repertoire is supported"),
        &GlyphConfig::new(8.0, CELL_W, CELL_H, 9).expect("fixture glyph geometry is valid"),
        &Budget::new(1_000_000, 2_000_000, 2_000_000),
        &CancellationToken::new(),
    )
    .expect("synthetic font builds a measured table")
}

fn linear_gray(pixels: &[u8], width: u32, height: u32, stride: usize) -> RasterFrameView<'_> {
    RasterFrameView::new(
        width,
        height,
        stride,
        PixelFormat::gray8(),
        ColorDescription::new(
            ColorPrimaries::Srgb,
            TransferFunction::Linear,
            AlphaMode::Opaque,
        ),
        RasterOrientation::TopDown,
        pixels,
    )
}

/// Thin lines, a checkerboard, and an antialiased-free circle, all linear 0/255.
fn fixture(kind: &str, width: u32, height: u32) -> Vec<u8> {
    (0..height)
        .flat_map(|y| {
            (0..width).map(move |x| {
                let on = match kind {
                    "lines" => x % 7 == 3 || y % 11 == 5,
                    "checker" => (x + y) % 2 == 0,
                    _ => {
                        let dx = f64::from(x) + 0.5 - f64::from(width) / 2.0;
                        let dy = f64::from(y) + 0.5 - f64::from(height) / 2.0;
                        dx * dx + dy * dy <= (f64::from(width.min(height)) * 0.4).powi(2)
                    }
                };
                if on { 255 } else { 0 }
            })
        })
        .collect()
}

fn conversion(
    table: &GlyphTable,
    view: RasterFrameView<'_>,
    sizing: GridSizing,
    sampling: SamplingOptions,
    budget: &Budget,
    resources: &NormalizedRasterResources,
) -> Result<DensityConversion, DensityConversionError> {
    let cancellation = CancellationToken::new();
    let settings = ConversionSettings::new(
        sizing,
        FrameMetadata::new(GlyphTableId::new(*table.fingerprint()), 1, 1, 0, 0),
        &cancellation,
        LinearRgb::WHITE,
        LinearRgb::BLACK,
    )
    .expect("fixture settings are valid")
    .with_sampling(sampling);
    convert_density_detailed(view, table, &settings, budget, resources)
}

/// Exact area integral of source luminance over a pixel-edge source rectangle.
fn source_integral(pixels: &[u8], width: u32, x0: f64, y0: f64, x1: f64, y1: f64) -> f64 {
    let height = pixels.len() as u32 / width;
    let mut total = 0.0;
    for y in 0..height {
        let wy = (f64::from(y + 1).min(y1) - f64::from(y).max(y0)).max(0.0);
        if wy == 0.0 {
            continue;
        }
        for x in 0..width {
            let wx = (f64::from(x + 1).min(x1) - f64::from(x).max(x0)).max(0.0);
            total += wx * wy * f64::from(pixels[(y * width + x) as usize]) / 255.0;
        }
    }
    total
}

#[test]
fn golden_averaged_coverage_is_conserved_under_fractional_contain_cover_and_crop() {
    let table = table();
    let resources = NormalizedRasterResources::new(u64::MAX);
    let patch = Some(PatchDimensions::new(4, 4).expect("valid patch"));
    let crop = CropRect::new(0.13, 0.07, 0.91, 0.83).expect("fractional crop is valid");
    let mut evidence = Sha256::new();
    for kind in ["lines", "checker", "circle"] {
        let (width, height) = (61_u32, 37_u32);
        let pixels = fixture(kind, width, height);
        evidence.update(&pixels);
        for fit in [FitMode::Contain, FitMode::Cover, FitMode::CustomCrop(crop)] {
            let result = conversion(
                &table,
                linear_gray(&pixels, width, height, width as usize),
                GridSizing::fixed_pixel_surface(7 * CELL_W + 5, 5 * CELL_H + 3),
                SamplingOptions::new(fit, SamplingFilter::Box, patch),
                &BUDGET,
                &resources,
            )
            .expect("bounded conversion succeeds");
            let transform = result.transform();
            let source = transform.source_rect();
            let display = transform.display_rect();
            let (display_w, display_h) = transform.display_dimensions();
            let patches = result.patches().expect("patches retained");
            let values: Vec<f64> = (0..patches.cell_count())
                .flat_map(|cell| patches.luminance_for_cell(cell).unwrap().to_vec())
                .map(f64::from)
                .collect();
            let display_mean = values.iter().sum::<f64>() / values.len() as f64;
            // Display mean = content fraction * mean source luminance over the published crop.
            let content_fraction =
                display.width() * display.height() / (display_w as f64 * display_h as f64);
            let source_mean = source_integral(
                &pixels,
                width,
                source.x(),
                source.y(),
                source.x() + source.width(),
                source.y() + source.height(),
            ) / (source.width() * source.height());
            let expected = content_fraction * source_mean;
            assert!(
                (display_mean - expected).abs() < 1e-5,
                "{kind} {fit:?}: display mean {display_mean} vs published-transform integral {expected}"
            );
            // Aspect agrees with the published transform: contain/cover preserve it exactly.
            if !matches!(fit, FitMode::CustomCrop(_)) {
                let source_aspect = source.width() / source.height();
                let display_aspect = display.width() / display.height();
                assert!((source_aspect - display_aspect).abs() < 1e-9);
            }
        }
    }
    println!("golden fixture sha256: {:x}", evidence.finalize());
}

fn assert_round_trip(transform: FitTransform) {
    let display = transform.display_rect();
    for step_x in 0..=16 {
        for step_y in 0..=16 {
            let x = display.x() + display.width() * f64::from(step_x) / 16.0;
            let y = display.y() + display.height() * f64::from(step_y) / 16.0;
            let (sx, sy) = transform
                .map_display_to_source(x, y)
                .expect("content points map to source");
            let (dx, dy) = transform
                .map_source_to_display(sx, sy)
                .expect("mapped source points lie inside the crop");
            let tolerance = 1e-9 * (1.0 + x.abs().max(y.abs()));
            assert!(
                (dx - x).abs() <= tolerance && (dy - y).abs() <= tolerance,
                "{transform:?}: ({x}, {y}) -> ({sx}, {sy}) -> ({dx}, {dy})"
            );
        }
    }
}

#[test]
fn transform_roundtrip_portrait_wide_and_one_pixel_boundaries() {
    let crop = CropRect::new(0.25, 0.1, 0.75, 0.9).expect("valid crop");
    let shapes = [(3, 200), (200, 3), (1, 1), (1, 97), (97, 1), (1920, 1080)];
    let surfaces = [(40, 60), (64, 24), (8, 12), (2048, 1152)];
    for (source_w, source_h) in shapes {
        for (display_w, display_h) in surfaces {
            for fit in [FitMode::Contain, FitMode::Cover, FitMode::CustomCrop(crop)] {
                let transform = FitTransform::new(source_w, source_h, display_w, display_h, fit)
                    .expect("ordinary geometry is representable");
                assert_round_trip(transform);
                let display = transform.display_rect();
                // Letterbox and out-of-crop points are rejected, never clamped.
                if display.x() > 0.0 {
                    assert_eq!(
                        transform.map_display_to_source(display.x() - 0.25, display.y()),
                        None
                    );
                }
                if display.y() > 0.0 {
                    assert_eq!(
                        transform.map_display_to_source(display.x(), display.y() - 0.25),
                        None
                    );
                }
                let source = transform.source_rect();
                if source.x() > 0.0 {
                    assert_eq!(
                        transform.map_source_to_display(source.x() - 0.25, source.y()),
                        None
                    );
                }
                // The grid mapping uses the same region with half-open cell ownership.
                let columns = (display_w / u64::from(CELL_W)) as u32;
                let rows = (display_h / u64::from(CELL_H)) as u32;
                if columns == 0
                    || rows == 0
                    || u64::from(columns * CELL_W) != display_w
                    || u64::from(rows * CELL_H) != display_h
                {
                    assert!(
                        GridMapping::new(
                            transform,
                            GridSize::new(columns.max(1), rows.max(1)),
                            CELL_W,
                            CELL_H
                        )
                        .is_err(),
                        "a mapping must cover exactly the transform's display surface"
                    );
                    continue;
                }
                let mapping =
                    GridMapping::new(transform, GridSize::new(columns, rows), CELL_W, CELL_H)
                        .expect("grid matches display surface");
                // Probe the center of the cell holding the content center: cell edges are
                // half-open, so a probe exactly on an edge could round into either neighbor.
                let center_x = ((display.x() + display.width() / 2.0) / f64::from(CELL_W)).floor()
                    * f64::from(CELL_W)
                    + f64::from(CELL_W) / 2.0;
                let center_y = ((display.y() + display.height() / 2.0) / f64::from(CELL_H)).floor()
                    * f64::from(CELL_H)
                    + f64::from(CELL_H) / 2.0;
                // Sub-cell content (for example 3x200 in a wide surface) may not contain that
                // cell center; then probe the exact content center, which may sit on an edge.
                let on_edge = transform
                    .map_display_to_source(center_x, center_y)
                    .is_none();
                let (center_x, center_y) = if on_edge {
                    (
                        display.x() + display.width() / 2.0,
                        display.y() + display.height() / 2.0,
                    )
                } else {
                    (center_x, center_y)
                };
                match mapping.locate(center_x, center_y) {
                    PointerTarget::Content {
                        column,
                        row,
                        source_x,
                        source_y,
                    } => {
                        assert_eq!(
                            Some((source_x, source_y)),
                            transform.map_display_to_source(center_x, center_y)
                        );
                        let (mapped_column, mapped_row) = mapping
                            .source_to_cell(source_x, source_y)
                            .expect("content source points map to a cell");
                        if on_edge {
                            assert!(mapped_column.abs_diff(column) <= 1);
                            assert!(mapped_row.abs_diff(row) <= 1);
                        } else {
                            assert_eq!((mapped_column, mapped_row), (column, row));
                        }
                        let region = mapping
                            .cell_source_rect(column, row)
                            .expect("content cell has a source region");
                        assert!(region.x() <= source_x && source_x <= region.x() + region.width());
                        assert!(region.y() <= source_y && source_y <= region.y() + region.height());
                    }
                    other => panic!("center must be content, got {other:?}"),
                }
                assert_eq!(
                    mapping.locate(display_w as f64, 0.0),
                    PointerTarget::Outside,
                    "the outer surface edge is outside under half-open ownership"
                );
                assert_eq!(mapping.locate(-0.5, 0.0), PointerTarget::Outside);
                assert_eq!(mapping.locate(f64::NAN, 0.0), PointerTarget::Outside);
            }
        }
    }
}

#[test]
fn patch_budget_cache_identity_padded_strides_and_preallocation_rejection() {
    let table = table();
    let cancellation = CancellationToken::new();
    let settings = |sampling| {
        ConversionSettings::new(
            GridSizing::columns(6),
            FrameMetadata::new(GlyphTableId::new(*table.fingerprint()), 1, 1, 0, 0),
            &cancellation,
            LinearRgb::WHITE,
            LinearRgb::BLACK,
        )
        .unwrap()
        .with_sampling(sampling)
    };
    // Extreme ratio, padded stride: 3 padding bytes per row are never read.
    let (width, height, stride) = (300_u32, 40_u32, 303_usize);
    let mut padded = vec![0xEE_u8; stride * height as usize];
    for y in 0..height as usize {
        for x in 0..width as usize {
            padded[y * stride + x] = ((x * 5 + y * 3) % 256) as u8;
        }
    }
    let tight: Vec<u8> = (0..height as usize)
        .flat_map(|y| padded[y * stride..y * stride + width as usize].to_vec())
        .collect();
    let patch_a = PatchDimensions::new(4, 6).unwrap();
    let patch_b = PatchDimensions::new(8, 12).unwrap();
    let options = [
        SamplingOptions::new(FitMode::Contain, SamplingFilter::Box, Some(patch_a)),
        SamplingOptions::new(FitMode::Contain, SamplingFilter::Box, Some(patch_b)),
        SamplingOptions::new(FitMode::Contain, SamplingFilter::Nearest, Some(patch_a)),
        SamplingOptions::new(FitMode::Cover, SamplingFilter::Box, Some(patch_a)),
    ];
    let mut identities = Vec::new();
    for sampling in options {
        let preflight = preflight_sampling(
            linear_gray(&padded, width, height, stride),
            &table,
            &settings(sampling),
            &BUDGET,
        )
        .expect("preflight succeeds");
        assert!(!identities.contains(&preflight.sampling_identity()));
        identities.push(preflight.sampling_identity());
        let resources = NormalizedRasterResources::new(u64::MAX);
        let from_padded = convert_density_detailed(
            linear_gray(&padded, width, height, stride),
            &table,
            &settings(sampling),
            &BUDGET,
            &resources,
        )
        .expect("padded conversion succeeds");
        let from_tight = convert_density_detailed(
            linear_gray(&tight, width, height, width as usize),
            &table,
            &settings(sampling),
            &BUDGET,
            &resources,
        )
        .expect("tight conversion succeeds");
        assert_eq!(
            from_padded.frame(),
            from_tight.frame(),
            "padding is never sampled"
        );
        assert_eq!(from_padded.patches(), from_tight.patches());
        assert_eq!(
            from_padded.sampling_identity(),
            preflight.sampling_identity()
        );
    }
    // Patch dimensions beyond 64 per axis or 4096 samples are invalid before any conversion.
    assert!(PatchDimensions::new(65, 1).is_err());
    assert!(PatchDimensions::new(64, 65).is_err());
    // Retained patches that exceed the raster budget fail before allocation and reserve nothing.
    let resources = NormalizedRasterResources::new(u64::MAX);
    let big = SamplingOptions::new(
        FitMode::Contain,
        SamplingFilter::Box,
        Some(PatchDimensions::new(64, 64).unwrap()),
    );
    let small_raster = Budget::new(16_000_000, 200_000, 256_000_000);
    assert_eq!(
        convert_density_detailed(
            linear_gray(&padded, width, height, stride),
            &table,
            &settings(big),
            &small_raster,
            &resources,
        )
        .map(|_| ()),
        Err(DensityConversionError::Core(Error::BudgetExceeded(
            BudgetKind::RasterBytes
        )))
    );
    assert_eq!(resources.retained_bytes_in_use(), 0);
}
