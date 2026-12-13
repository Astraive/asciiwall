//! Stage-cache invalidation for the staged conversion pipeline (CNV-003 / CNV-004).
//!
//! Every fixture is generated from source constants; decoder invocations are counted so a test can
//! prove that a tint, adjustment, or matcher change never re-decodes the source.

#[allow(dead_code)]
mod support;

use std::cell::Cell;

use ascii_convert::{
    AdjustmentSettings, ContourOptions, ConversionPipeline, ConversionSettings, CropRect,
    DensityConversionError, EdgeSettings, FitMode, GlyphConfig, GlyphRepertoire, GlyphTable,
    GridSizing, LinearRgb, MatcherMode, NormalizedRasterResources, PatchDimensions, PipelineError,
    PipelineRequest, PointerTarget, PostRenderTint, SamplingFilter, SamplingOptions, SourceKey,
    StageReport, build_glyph_table, convert_contour, convert_density_detailed, convert_structural,
};
use ascii_core::{
    AlphaMode, Budget, BudgetKind, CancellationToken, ColorDescription, Error, FrameMetadata,
    GlyphTableId, PixelFormat, RasterFrameView, RasterOrientation,
};
use support::synthetic_font::synthetic_font;

const WIDTH: u32 = 40;
const HEIGHT: u32 = 24;
const BUDGET: Budget = Budget::new(8_000_000, 64_000_000, 64_000_000);

fn table() -> GlyphTable {
    build_glyph_table(
        &synthetic_font(false),
        &GlyphRepertoire::new("BA ").expect("fixture repertoire is supported"),
        &GlyphConfig::new(8.0, 8, 12, 9).expect("fixture glyph geometry is valid"),
        &Budget::new(1_000_000, 2_000_000, 2_000_000),
        &CancellationToken::new(),
    )
    .expect("synthetic font builds a measured table")
}

fn source_pixels(seed: u32) -> Vec<u8> {
    (0..WIDTH * HEIGHT)
        .flat_map(|index| {
            let x = index % WIDTH;
            let y = index / WIDTH;
            let value = ((x * 13 + y * 7 + seed * 31) % 256) as u8;
            [value, value / 2, 255 - value]
        })
        .collect()
}

fn view(pixels: &[u8]) -> RasterFrameView<'_> {
    RasterFrameView::new(
        WIDTH,
        HEIGHT,
        WIDTH as usize * 3,
        PixelFormat::rgb8(),
        ColorDescription::srgb(AlphaMode::Opaque),
        RasterOrientation::TopDown,
        pixels,
    )
}

fn settings<'a>(table: &GlyphTable, cancellation: &'a CancellationToken) -> ConversionSettings<'a> {
    ConversionSettings::new(
        GridSizing::columns(5),
        FrameMetadata::new(GlyphTableId::new(*table.fingerprint()), 3, 9, 0, 0),
        cancellation,
        LinearRgb::WHITE,
        LinearRgb::BLACK,
    )
    .expect("fixture settings are valid")
}

fn gamma(value: f64) -> AdjustmentSettings {
    AdjustmentSettings {
        gamma: value,
        ..AdjustmentSettings::default()
    }
}

fn contour() -> ContourOptions {
    ContourOptions::new(2, 0.1, 0.1, 0.2, 0.6, 0.2).expect("valid contour options")
}

/// Runs one request with a decoder that counts invocations.
fn run(
    pipeline: &mut ConversionPipeline,
    request: &PipelineRequest<'_>,
    table: &GlyphTable,
    pixels: &[u8],
    decodes: &Cell<u32>,
) -> ascii_convert::PipelineOutput {
    pipeline
        .convert(request, table, &BUDGET, |_| {
            decodes.set(decodes.get() + 1);
            Ok::<_, ()>(view(pixels))
        })
        .expect("pipeline conversion succeeds")
}

#[test]
fn invalidation_tint_only_never_decodes_normalizes_or_rematches() {
    let table = table();
    let cancellation = CancellationToken::new();
    let resources = NormalizedRasterResources::new(u64::MAX);
    let mut pipeline = ConversionPipeline::new(resources.clone(), u64::MAX);
    let pixels = source_pixels(0);
    let decodes = Cell::new(0);
    let key = SourceKey::from_content(&pixels);
    let base = PipelineRequest::new(key, settings(&table, &cancellation), MatcherMode::Density);

    let first = run(&mut pipeline, &base, &table, &pixels, &decodes);
    assert_eq!(
        first.stages(),
        StageReport {
            decoded: true,
            matched: true,
            ..StageReport::default()
        }
    );
    let tint = PostRenderTint::new([255, 0, 0], 0.5).expect("valid tint");
    let tinted = run(
        &mut pipeline,
        &base.with_tint(tint),
        &table,
        &pixels,
        &decodes,
    );
    assert_eq!(
        tinted.stages(),
        StageReport {
            tinted: true,
            ..StageReport::default()
        }
    );
    assert_eq!(decodes.get(), 1, "tint must not invoke the decoder");
    assert_eq!(pipeline.stats().matches, 1, "tint must not rerun matching");
    for (plain, tinted) in first.frame().cells().iter().zip(tinted.frame().cells()) {
        assert_eq!(plain.glyph(), tinted.glyph());
        // White foreground halfway to red: (255, 128, 128); black background: (128, 0, 0).
        assert_eq!(tinted.fg_srgba8(), [255, 128, 128, 255]);
        assert_eq!(tinted.bg_srgba8(), [128, 0, 0, 255]);
    }
    assert_eq!(first.grid_mapping(), tinted.grid_mapping());
    assert!(matches!(
        PostRenderTint::new([0, 0, 0], f64::NAN),
        Err(Error::Malformed(_))
    ));
}

#[test]
fn invalidation_gamma_reconverts_cached_normalized_source_without_decode() {
    let table = table();
    let cancellation = CancellationToken::new();
    let resources = NormalizedRasterResources::new(u64::MAX);
    let mut pipeline = ConversionPipeline::new(resources.clone(), u64::MAX);
    let pixels = source_pixels(1);
    let decodes = Cell::new(0);
    let key = SourceKey::from_content(&pixels);
    let base = settings(&table, &cancellation);

    for (step, value) in [1.5, 2.5, 0.5].into_iter().enumerate() {
        let adjusted = base.with_adjustments(gamma(value)).expect("valid gamma");
        let output = run(
            &mut pipeline,
            &PipelineRequest::new(key, adjusted, MatcherMode::Density),
            &table,
            &pixels,
            &decodes,
        );
        assert_eq!(
            output.stages(),
            StageReport {
                decoded: step == 0,
                fitted: step == 0,
                adjusted: true,
                matched: true,
                tinted: false,
            }
        );
        // The cached stages reproduce the one-shot conversion exactly.
        let direct =
            convert_density_detailed(view(&pixels), &table, &adjusted, &BUDGET, &resources)
                .expect("direct conversion succeeds");
        assert_eq!(output.frame(), direct.frame());
        assert_eq!(output.grid_mapping(), direct.grid_mapping());
        assert_eq!(output.sampling_identity(), direct.sampling_identity());
        assert_eq!(output.adjustment_identity(), direct.adjustment_identity());
    }
    assert_eq!(decodes.get(), 1, "gamma changes must not decode again");
    let stats = pipeline.stats();
    assert_eq!((stats.decodes, stats.fits, stats.adjustments), (1, 1, 3));

    // Returning to identity settings matches straight from the cached normalized raster.
    let output = run(
        &mut pipeline,
        &PipelineRequest::new(key, base, MatcherMode::Density),
        &table,
        &pixels,
        &decodes,
    );
    assert_eq!(
        output.stages(),
        StageReport {
            matched: true,
            ..StageReport::default()
        }
    );
    assert_eq!(output.adjustment_identity(), None);
    assert_eq!(decodes.get(), 1);
}

#[test]
fn invalidation_sampling_identity_changes_refit_and_identical_requests_hit() {
    let table = table();
    let cancellation = CancellationToken::new();
    let mut pipeline = ConversionPipeline::new(NormalizedRasterResources::new(u64::MAX), u64::MAX);
    let pixels = source_pixels(2);
    let decodes = Cell::new(0);
    let key = SourceKey::from_content(&pixels);
    let adjusted = settings(&table, &cancellation)
        .with_adjustments(gamma(2.0))
        .expect("valid gamma");
    let crop = CropRect::new(0.1, 0.05, 0.9, 0.95).expect("valid crop");
    let variants = [
        SamplingOptions::new(FitMode::Contain, SamplingFilter::Box, None),
        SamplingOptions::new(FitMode::Cover, SamplingFilter::Box, None),
        SamplingOptions::new(FitMode::CustomCrop(crop), SamplingFilter::Box, None),
        SamplingOptions::new(FitMode::Contain, SamplingFilter::Nearest, None),
        SamplingOptions::new(
            FitMode::Contain,
            SamplingFilter::Box,
            Some(PatchDimensions::new(4, 6).expect("valid patch")),
        ),
        SamplingOptions::new(
            FitMode::Contain,
            SamplingFilter::Box,
            Some(PatchDimensions::new(2, 3).expect("valid patch")),
        ),
    ];
    let mut identities = Vec::new();
    for sampling in variants {
        let request =
            PipelineRequest::new(key, adjusted.with_sampling(sampling), MatcherMode::Density);
        let first = run(&mut pipeline, &request, &table, &pixels, &decodes);
        assert!(first.stages().fitted, "{sampling:?} must refit");
        assert!(first.stages().adjusted && first.stages().matched);
        identities.push(first.sampling_identity());
        let again = run(&mut pipeline, &request, &table, &pixels, &decodes);
        assert_eq!(
            again.stages(),
            StageReport::default(),
            "identical request is a hit"
        );
        assert_eq!(again.frame(), first.frame());
    }
    for (index, identity) in identities.iter().enumerate() {
        assert!(
            identities[index + 1..]
                .iter()
                .all(|other| other != identity),
            "every fit/filter/patch change has a distinct sampling identity"
        );
    }
    assert_eq!(decodes.get(), 1);
    assert_eq!(pipeline.stats().matched_hits, 6);
}

#[test]
fn invalidation_matcher_change_reuses_fitted_and_adjusted_stages() {
    let table = table();
    let cancellation = CancellationToken::new();
    let resources = NormalizedRasterResources::new(u64::MAX);
    let mut pipeline = ConversionPipeline::new(resources.clone(), u64::MAX);
    let pixels = source_pixels(3);
    let decodes = Cell::new(0);
    let key = SourceKey::from_content(&pixels);
    let adjusted = settings(&table, &cancellation)
        .with_adjustments(AdjustmentSettings {
            contrast: 1.5,
            edge: Some(EdgeSettings { gain: 0.5 }),
            ..AdjustmentSettings::default()
        })
        .expect("valid adjustments");

    let structural = run(
        &mut pipeline,
        &PipelineRequest::new(key, adjusted, MatcherMode::Structural),
        &table,
        &pixels,
        &decodes,
    );
    assert_eq!(
        structural.frame(),
        &convert_structural(view(&pixels), &table, &adjusted, None, &BUDGET).unwrap()
    );
    let contour_output = run(
        &mut pipeline,
        &PipelineRequest::new(key, adjusted, MatcherMode::Contour(contour())),
        &table,
        &pixels,
        &decodes,
    );
    assert_eq!(
        contour_output.stages(),
        StageReport {
            matched: true,
            ..StageReport::default()
        },
        "structural and contour read the same cell-sized lattice"
    );
    assert_eq!(
        contour_output.frame(),
        convert_contour(view(&pixels), &table, &adjusted, contour(), &BUDGET)
            .unwrap()
            .frame()
    );
    assert_ne!(
        structural.matcher_identity(),
        contour_output.matcher_identity()
    );
    // A foreground color change is a matcher-only change.
    let recolored = ConversionSettings::new(
        GridSizing::columns(5),
        FrameMetadata::new(GlyphTableId::new(*table.fingerprint()), 3, 9, 0, 0),
        &cancellation,
        LinearRgb::new(0.9, 0.8, 0.1).unwrap(),
        LinearRgb::BLACK,
    )
    .unwrap()
    .with_adjustments(adjusted.adjustments().unwrap())
    .unwrap();
    let output = run(
        &mut pipeline,
        &PipelineRequest::new(key, recolored, MatcherMode::Structural),
        &table,
        &pixels,
        &decodes,
    );
    assert_eq!(
        output.stages(),
        StageReport {
            matched: true,
            ..StageReport::default()
        }
    );
    assert_eq!(decodes.get(), 1);
}

#[test]
fn source_change_decodes_once_and_drops_downstream_stages() {
    let table = table();
    let cancellation = CancellationToken::new();
    let resources = NormalizedRasterResources::new(u64::MAX);
    let mut pipeline = ConversionPipeline::new(resources.clone(), u64::MAX);
    let first_pixels = source_pixels(4);
    let second_pixels = source_pixels(5);
    let decodes = Cell::new(0);
    let adjusted = settings(&table, &cancellation)
        .with_adjustments(gamma(1.7))
        .unwrap();
    for pixels in [&first_pixels, &second_pixels, &first_pixels] {
        let output = run(
            &mut pipeline,
            &PipelineRequest::new(
                SourceKey::from_content(pixels),
                adjusted,
                MatcherMode::Density,
            ),
            &table,
            pixels,
            &decodes,
        );
        assert_eq!(
            output.stages(),
            StageReport {
                decoded: true,
                fitted: true,
                adjusted: true,
                matched: true,
                tinted: false,
            }
        );
    }
    assert_eq!(decodes.get(), 3);
    assert!(resources.retained_bytes_in_use() > 0);
    assert!(pipeline.retained_bytes() >= resources.retained_bytes_in_use());
    pipeline.clear();
    assert_eq!(resources.retained_bytes_in_use(), 0);
    assert_eq!(pipeline.retained_bytes(), 0);
}

#[test]
fn decode_failure_cancellation_and_ceilings_publish_nothing_and_recover() {
    let table = table();
    let resources = NormalizedRasterResources::new(u64::MAX);
    let mut pipeline = ConversionPipeline::new(resources.clone(), u64::MAX);
    let pixels = source_pixels(6);
    let key = SourceKey::from_content(&pixels);
    let cancellation = CancellationToken::new();
    let request = PipelineRequest::new(
        key,
        settings(&table, &cancellation)
            .with_adjustments(gamma(2.0))
            .unwrap(),
        MatcherMode::Density,
    );

    let failed = pipeline.convert(&request, &table, &BUDGET, |_| {
        Err::<RasterFrameView<'_>, _>("decoder rejected the stream")
    });
    assert_eq!(
        failed,
        Err(PipelineError::Decode("decoder rejected the stream"))
    );
    assert_eq!(pipeline.retained_bytes(), 0);

    // Cancellation observed by the decoder callback publishes nothing.
    let cancelled = CancellationToken::new();
    let cancelled_request = PipelineRequest::new(
        key,
        settings(&table, &cancelled)
            .with_adjustments(gamma(2.0))
            .unwrap(),
        MatcherMode::Density,
    );
    let result = pipeline.convert(&cancelled_request, &table, &BUDGET, |token| {
        cancelled.cancel();
        assert!(token.is_cancelled());
        Ok::<_, ()>(view(&pixels))
    });
    assert_eq!(
        result,
        Err(PipelineError::Conversion(
            DensityConversionError::ColorNormalization(
                ascii_convert::ColorNormalizationError::Raster(Error::Cancelled)
            )
        ))
    );
    assert_eq!(resources.retained_bytes_in_use(), 0);

    // A retained ceiling below the fitted stage rejects before publishing a frame.
    // Normalized source (32 B/px) plus 10 matched cells fit; the 296-byte fitted lattice does not.
    let mut tight =
        ConversionPipeline::new(resources.clone(), 32 * u64::from(WIDTH * HEIGHT) + 200);
    let decodes = Cell::new(0);
    let rejected = tight.convert(&request, &table, &BUDGET, |_| {
        decodes.set(decodes.get() + 1);
        Ok::<_, ()>(view(&pixels))
    });
    assert_eq!(
        rejected,
        Err(PipelineError::Conversion(DensityConversionError::Core(
            Error::BudgetExceeded(BudgetKind::RasterBytes)
        )))
    );
    // The normalized source stays cached: the identity request reuses it without decoding.
    let identity = PipelineRequest::new(key, settings(&table, &cancellation), MatcherMode::Density);
    let output = run(&mut tight, &identity, &table, &pixels, &decodes);
    assert!(!output.stages().decoded);
    assert_eq!(decodes.get(), 1);
    drop(tight);

    // Recovery on the original pipeline.
    let decodes = Cell::new(0);
    let output = run(&mut pipeline, &request, &table, &pixels, &decodes);
    assert!(output.stages().decoded && output.stages().matched);
    drop(pipeline);
    assert_eq!(resources.retained_bytes_in_use(), 0);
}

#[test]
fn pipeline_output_mapping_drives_pointer_hits_and_preview_regions() {
    let table = table();
    let cancellation = CancellationToken::new();
    let mut pipeline = ConversionPipeline::new(NormalizedRasterResources::new(u64::MAX), u64::MAX);
    let pixels = source_pixels(7);
    let decodes = Cell::new(0);
    // A 40x24 source in a 5x5-cell (40x60 px) surface letterboxes 18 px above and below.
    let contained = settings(&table, &cancellation)
        .with_adjustments(gamma(1.2))
        .unwrap();
    let contained = ConversionSettings::new(
        GridSizing::fixed_pixel_surface(40, 60),
        contained.metadata(),
        &cancellation,
        LinearRgb::WHITE,
        LinearRgb::BLACK,
    )
    .unwrap()
    .with_adjustments(contained.adjustments().unwrap())
    .unwrap();
    let output = run(
        &mut pipeline,
        &PipelineRequest::new(
            SourceKey::from_content(&pixels),
            contained,
            MatcherMode::Density,
        ),
        &table,
        &pixels,
        &decodes,
    );
    let mapping = output.grid_mapping();
    assert_eq!(mapping.transform(), output.transform());
    assert_eq!(
        mapping.locate(4.0, 2.0),
        PointerTarget::Letterbox { column: 0, row: 0 }
    );
    assert_eq!(
        mapping.locate(20.0, 30.0),
        PointerTarget::Content {
            column: 2,
            row: 2,
            source_x: 20.0,
            source_y: 12.0,
        }
    );
    assert_eq!(mapping.locate(40.0, 30.0), PointerTarget::Outside);
    assert_eq!(mapping.cell_source_rect(0, 0), None);
    let preview = mapping
        .cell_source_rect(2, 1)
        .expect("row 1 overlaps content");
    assert_eq!(
        (preview.x(), preview.y(), preview.width(), preview.height()),
        (16.0, 0.0, 8.0, 6.0)
    );
    assert_eq!(mapping.source_to_cell(20.0, 12.0), Some((2, 2)));
    assert_eq!(mapping.source_to_cell(40.0, 24.0), Some((4, 3)));
}
