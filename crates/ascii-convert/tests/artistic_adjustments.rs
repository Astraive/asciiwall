#[allow(dead_code)]
mod support;

use std::mem::size_of;

use ascii_convert::{
    AdjustmentError, AdjustmentSettings, ContourOptions, ConversionSettings, DensityConversion,
    EdgeSettings, FitMode, GlyphConfig, GlyphRepertoire, GlyphTable, GridSizing, LinearRgb,
    NormalizedRasterResources, PatchDimensions, SamplingFilter, SamplingOptions, apply_adjustments,
    build_glyph_table, convert_contour, convert_density_detailed, convert_structural,
};
use ascii_core::{
    AlphaMode, Budget, BudgetKind, CancellationToken, ColorDescription, ColorPrimaries, Error,
    FrameMetadata, GlyphTableId, PixelFormat, RasterFrameView, RasterOrientation, TransferFunction,
};
use sha2::{Digest, Sha256};
use support::synthetic_font::synthetic_font;

fn rgb(r: f64, g: f64, b: f64) -> LinearRgb {
    LinearRgb::new(r, g, b).unwrap()
}

fn run(samples: &[LinearRgb], width: usize, settings: AdjustmentSettings) -> Vec<LinearRgb> {
    apply_adjustments(
        samples,
        width,
        samples.len() / width,
        settings,
        &Budget::new(u64::MAX, u64::MAX, u64::MAX),
        &CancellationToken::new(),
    )
    .unwrap()
}

fn close(actual: f64, expected: f64) {
    assert!((actual - expected).abs() < 1e-12, "{actual} != {expected}");
}

#[test]
fn exposure_clamps_before_contrast_gamma_and_saturation() {
    // Synthetic fitted linear RGB; deliberately overexposes red before reducing contrast.
    let input = [rgb(0.8, 0.4, 0.1)];
    let settings = AdjustmentSettings {
        exposure: 1.0,
        contrast: 0.5,
        gamma: 2.0,
        saturation: 0.0,
        edge: None,
    };
    let output = run(&input, 1, settings)[0];
    let expected = 0.2126 * 0.75_f64.sqrt() + 0.7152 * 0.65_f64.sqrt() + 0.0722 * 0.35_f64.sqrt();
    close(output.red(), expected);
    close(output.green(), expected);
    close(output.blue(), expected);
}

#[test]
fn zero_edge_gain_is_exact_baseline_and_needs_no_edge_work_budget() {
    let input = [rgb(0.123456789, 0.3, 0.8), rgb(0.9, 0.2, 0.01)];
    let settings = AdjustmentSettings {
        edge: Some(EdgeSettings { gain: 0.0 }),
        ..AdjustmentSettings::default()
    };
    let budget = Budget::new(0, (2 * input.len() * size_of::<LinearRgb>()) as u64, 2);
    assert_eq!(
        apply_adjustments(&input, 2, 1, settings, &budget, &CancellationToken::new()),
        Ok(input.to_vec())
    );
    let nonidentity = AdjustmentSettings {
        gamma: 2.0,
        ..settings
    };
    assert_eq!(
        run(&input, 2, nonidentity),
        run(
            &input,
            2,
            AdjustmentSettings {
                edge: None,
                ..nonidentity
            }
        )
    );
}

#[test]
fn edge_bounds_thin_line_compares_radius_one_halo_to_baseline() {
    // Self-generated 3x1 linear-light grayscale line; no external media or decoder.
    let input = [
        rgb(0.25, 0.25, 0.25),
        rgb(0.75, 0.75, 0.75),
        rgb(0.25, 0.25, 0.25),
    ];
    let baseline = run(&input, 3, AdjustmentSettings::default());
    for gain in [0.0, 0.5, 1.0] {
        let settings = AdjustmentSettings {
            edge: Some(EdgeSettings { gain }),
            ..AdjustmentSettings::default()
        };
        let output = run(&input, 3, settings);
        close(output[0].red(), 0.25 - gain / 6.0);
        close(output[1].red(), (0.75 + gain / 3.0).min(1.0));
        close(output[2].red(), output[0].red());
        assert!(
            output
                .iter()
                .all(|pixel| (0.0..=1.0).contains(&pixel.red()))
        );
        if gain == 0.0 {
            assert_eq!(output, baseline);
        }
    }
    let fixture = b"linear-rgb-gray-3x1:0.25,0.75,0.25;edge-gains:0,0.5,1;clamp-border";
    println!("fixture/settings sha256: {:x}", Sha256::digest(fixture));
}

#[test]
fn invalid_settings_and_budget_fail_without_preventing_recovery() {
    let input = [rgb(0.2, 0.4, 0.6)];
    let token = CancellationToken::new();
    let budget = Budget::new(0, u64::MAX, u64::MAX);
    for settings in [
        AdjustmentSettings {
            contrast: f64::NAN,
            ..AdjustmentSettings::default()
        },
        AdjustmentSettings {
            gamma: 0.0,
            ..AdjustmentSettings::default()
        },
        AdjustmentSettings {
            saturation: f64::INFINITY,
            ..AdjustmentSettings::default()
        },
        AdjustmentSettings {
            edge: Some(EdgeSettings { gain: 1.01 }),
            ..AdjustmentSettings::default()
        },
    ] {
        assert_eq!(
            apply_adjustments(&input, 1, 1, settings, &budget, &token),
            Err(AdjustmentError::InvalidSettings)
        );
    }
    let insufficient = Budget::new(0, (2 * size_of::<LinearRgb>() - 1) as u64, u64::MAX);
    assert_eq!(
        apply_adjustments(
            &input,
            1,
            1,
            AdjustmentSettings::default(),
            &insufficient,
            &token
        ),
        Err(AdjustmentError::Operation(Error::BudgetExceeded(
            BudgetKind::RasterBytes
        )))
    );
    assert_eq!(
        apply_adjustments(&input, 1, 1, AdjustmentSettings::default(), &budget, &token),
        Ok(input.to_vec())
    );
}

// ---------------------------------------------------------------------------------------------
// Pipeline order: adjustments run on fitted samples after resampling and before quantization.
// ---------------------------------------------------------------------------------------------

const CELL_W: u32 = 8;
const CELL_H: u32 = 12;
const PIPELINE_BUDGET: Budget = Budget::new(8_000_000, 64_000_000, 64_000_000);

fn pipeline_table() -> GlyphTable {
    build_glyph_table(
        &synthetic_font(false),
        &GlyphRepertoire::new("BA ").expect("fixture repertoire is supported"),
        &GlyphConfig::new(8.0, CELL_W, CELL_H, 9).expect("fixture glyph geometry is valid"),
        &Budget::new(1_000_000, 2_000_000, 2_000_000),
        &CancellationToken::new(),
    )
    .expect("synthetic font builds a measured table")
}

fn linear_gray(pixels: &[u8], width: u32, height: u32) -> RasterFrameView<'_> {
    RasterFrameView::new(
        width,
        height,
        width as usize,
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

fn patch_settings<'a>(
    table: &GlyphTable,
    cancellation: &'a CancellationToken,
    sizing: GridSizing,
    fit: FitMode,
) -> ConversionSettings<'a> {
    ConversionSettings::new(
        sizing,
        FrameMetadata::new(GlyphTableId::new(*table.fingerprint()), 1, 1, 0, 0),
        cancellation,
        LinearRgb::WHITE,
        LinearRgb::BLACK,
    )
    .expect("fixture settings are valid")
    .with_sampling(SamplingOptions::new(
        fit,
        SamplingFilter::Box,
        Some(PatchDimensions::new(2, 2).expect("2x2 patch is valid")),
    ))
}

fn convert(
    view: RasterFrameView<'_>,
    table: &GlyphTable,
    settings: &ConversionSettings<'_>,
    resources: &NormalizedRasterResources,
) -> DensityConversion {
    convert_density_detailed(view, table, settings, &PIPELINE_BUDGET, resources)
        .expect("bounded conversion succeeds")
}

fn patch_values(conversion: &DensityConversion) -> Vec<f32> {
    let patches = conversion.patches().expect("patches are retained");
    (0..patches.cell_count())
        .flat_map(|cell| patches.luminance_for_cell(cell).unwrap().to_vec())
        .collect()
}

#[test]
fn pipeline_identity_settings_are_bit_exact_for_every_matcher() {
    let table = pipeline_table();
    let cancellation = CancellationToken::new();
    let resources = NormalizedRasterResources::new(u64::MAX);
    let pixels: Vec<u8> = (0..16 * 16).map(|i| ((i * 37) % 256) as u8).collect();
    let view = linear_gray(&pixels, 16, 16);
    let base = patch_settings(
        &table,
        &cancellation,
        GridSizing::columns(4),
        FitMode::Contain,
    );
    let identity = base
        .with_adjustments(AdjustmentSettings {
            edge: Some(EdgeSettings { gain: 0.0 }),
            ..AdjustmentSettings::default()
        })
        .expect("identity settings are valid");
    assert_eq!(
        identity.adjustments(),
        None,
        "identity is stored as no stage"
    );
    let plain = convert(view, &table, &base, &resources);
    let same = convert(view, &table, &identity, &resources);
    assert_eq!(plain, same);
    assert_eq!(same.adjustment_identity(), None);

    let structural_base = base.with_sampling(SamplingOptions::default());
    let structural_identity = identity.with_sampling(SamplingOptions::default());
    assert_eq!(
        convert_structural(view, &table, &structural_base, None, &PIPELINE_BUDGET),
        convert_structural(view, &table, &structural_identity, None, &PIPELINE_BUDGET)
    );
    let contour = ContourOptions::new(2, 0.1, 0.1, 0.2, 0.6, 0.2).expect("valid contour");
    assert_eq!(
        convert_contour(view, &table, &structural_base, contour, &PIPELINE_BUDGET),
        convert_contour(
            view,
            &table,
            &structural_identity,
            contour,
            &PIPELINE_BUDGET
        )
    );
    assert_eq!(resources.retained_bytes_in_use(), 0);
}

#[test]
fn pipeline_applies_exposure_to_fitted_samples_before_quantization() {
    let table = pipeline_table();
    let cancellation = CancellationToken::new();
    let resources = NormalizedRasterResources::new(u64::MAX);
    // Linear 51/255 = 0.2 everywhere; +1 stop doubles fitted luminance to 0.4.
    let dim = vec![51_u8; 16 * 24];
    let bright = vec![102_u8; 16 * 24];
    let settings = patch_settings(
        &table,
        &cancellation,
        GridSizing::columns(2),
        FitMode::Contain,
    );
    let exposed = settings
        .with_adjustments(AdjustmentSettings {
            exposure: 1.0,
            ..AdjustmentSettings::default()
        })
        .expect("valid exposure");
    let adjusted = convert(linear_gray(&dim, 16, 24), &table, &exposed, &resources);
    let reference = convert(linear_gray(&bright, 16, 24), &table, &settings, &resources);
    for (actual, expected) in patch_values(&adjusted)
        .into_iter()
        .zip(patch_values(&reference))
    {
        assert!((actual - expected).abs() < 1e-6, "{actual} != {expected}");
        assert!((actual - 0.4).abs() < 1e-6);
    }
    assert_eq!(adjusted.frame().cells(), reference.frame().cells());
    // Geometry published to preview/pointer consumers is the original fit, not the lattice pass.
    let plain = convert(linear_gray(&dim, 16, 24), &table, &settings, &resources);
    assert_eq!(adjusted.transform(), plain.transform());
    assert_eq!(adjusted.sampling_identity(), plain.sampling_identity());
    assert_eq!(
        adjusted.adjustment_identity(),
        Some(
            exposed
                .adjustments()
                .expect("non-identity stage")
                .identity()
                .unwrap()
        )
    );
    assert_eq!(resources.retained_bytes_in_use(), 0);
}

#[test]
fn pipeline_gamma_is_artistic_and_runs_after_area_resampling() {
    let table = pipeline_table();
    let cancellation = CancellationToken::new();
    let resources = NormalizedRasterResources::new(u64::MAX);
    // A linear 0/1 checkerboard at source resolution averages to 0.5 per 2x2 patch sample.
    // Artistic gamma 2 maps x to x^(1/2) after resampling, giving sqrt(0.5); applying it per
    // source pixel before resampling would leave 0^(1/2) and 1^(1/2) averaging to 0.5.
    let checker: Vec<u8> = (0..16 * 24)
        .map(|i| if (i % 16 + i / 16) % 2 == 0 { 0 } else { 255 })
        .collect();
    let settings = patch_settings(
        &table,
        &cancellation,
        GridSizing::columns(2),
        FitMode::Contain,
    )
    .with_adjustments(AdjustmentSettings {
        gamma: 2.0,
        ..AdjustmentSettings::default()
    })
    .expect("valid gamma");
    let conversion = convert(linear_gray(&checker, 16, 24), &table, &settings, &resources);
    for value in patch_values(&conversion) {
        assert!((value - 0.5_f32.sqrt()).abs() < 1e-6, "{value}");
    }
}

#[test]
fn pipeline_letterbox_stays_background_under_exposure_and_edge_emphasis() {
    let table = pipeline_table();
    let cancellation = CancellationToken::new();
    let resources = NormalizedRasterResources::new(u64::MAX);
    // A wide 32x4 source in a contain fit on a 4x4-cell surface leaves top/bottom letterboxes.
    let pixels = vec![128_u8; 32 * 4];
    let settings = patch_settings(
        &table,
        &cancellation,
        GridSizing::fixed_pixel_surface(4 * CELL_W, 4 * CELL_H),
        FitMode::Contain,
    );
    let adjusted_settings = settings
        .with_adjustments(AdjustmentSettings {
            exposure: 3.0,
            edge: Some(EdgeSettings { gain: 1.0 }),
            ..AdjustmentSettings::default()
        })
        .expect("valid settings");
    let plain = convert(linear_gray(&pixels, 32, 4), &table, &settings, &resources);
    let adjusted = convert(
        linear_gray(&pixels, 32, 4),
        &table,
        &adjusted_settings,
        &resources,
    );
    let display = plain.transform().display_rect();
    assert!(display.y() > 0.0, "fixture must letterbox vertically");
    let columns = plain.frame().size().columns() as usize;
    let plain_patches = plain.patches().unwrap();
    let adjusted_patches = adjusted.patches().unwrap();
    for cell in 0..plain_patches.cell_count() {
        let row = (cell / columns) as f64;
        let top = row * f64::from(CELL_H);
        let bottom = top + f64::from(CELL_H);
        let fully_letterboxed = bottom <= display.y() || top >= display.y() + display.height();
        if fully_letterboxed {
            assert_eq!(
                plain_patches.luminance_for_cell(cell),
                adjusted_patches.luminance_for_cell(cell),
                "letterbox cell {cell} must remain the background"
            );
            assert!(
                adjusted_patches
                    .luminance_for_cell(cell)
                    .unwrap()
                    .iter()
                    .all(|value| *value == 0.0)
            );
        }
    }
    // Content brightens (128/255 linear * 8 clamps to 1 before re-mixing with its exact
    // coverage); edge emphasis output stays clamped in [0, 1].
    let plain_values = patch_values(&plain);
    let adjusted_values = patch_values(&adjusted);
    assert!(
        adjusted_values
            .iter()
            .all(|value| (0.0..=1.0).contains(value))
    );
    assert!(
        adjusted_values
            .iter()
            .zip(&plain_values)
            .all(|(adjusted, plain)| adjusted >= plain)
    );
    assert!(
        adjusted_values
            .iter()
            .zip(&plain_values)
            .any(|(adjusted, plain)| *plain > 0.0 && adjusted > plain)
    );
}

#[test]
fn pipeline_color_fit_and_structural_matchers_consume_adjusted_samples() {
    let table = pipeline_table();
    let cancellation = CancellationToken::new();
    let resources = NormalizedRasterResources::new(u64::MAX);
    let dim = vec![26_u8; 16 * 24];
    let bright = vec![104_u8; 16 * 24];
    let settings = ConversionSettings::new(
        GridSizing::columns(2),
        FrameMetadata::new(GlyphTableId::new(*table.fingerprint()), 1, 1, 0, 0),
        &cancellation,
        LinearRgb::WHITE,
        LinearRgb::BLACK,
    )
    .unwrap();
    // Two stops brighten 26/255 to 104/255 exactly in linear light.
    let exposed = settings
        .with_adjustments(AdjustmentSettings {
            exposure: 2.0,
            ..AdjustmentSettings::default()
        })
        .unwrap();
    assert_eq!(
        convert_structural(
            linear_gray(&dim, 16, 24),
            &table,
            &exposed,
            None,
            &PIPELINE_BUDGET
        ),
        convert_structural(
            linear_gray(&bright, 16, 24),
            &table,
            &settings,
            None,
            &PIPELINE_BUDGET
        )
    );
    let density = convert(linear_gray(&dim, 16, 24), &table, &exposed, &resources);
    let reference = convert(linear_gray(&bright, 16, 24), &table, &settings, &resources);
    assert_eq!(density.frame(), reference.frame());
}

#[test]
fn pipeline_rejects_invalid_settings_and_budgets_before_publishing() {
    let table = pipeline_table();
    let cancellation = CancellationToken::new();
    let settings = patch_settings(
        &table,
        &cancellation,
        GridSizing::columns(4),
        FitMode::Cover,
    );
    for invalid in [f64::NAN, f64::INFINITY, 8.5] {
        assert_eq!(
            settings
                .with_adjustments(AdjustmentSettings {
                    exposure: invalid,
                    ..AdjustmentSettings::default()
                })
                .err(),
            Some(AdjustmentError::InvalidSettings)
        );
    }
    let adjusted = settings
        .with_adjustments(AdjustmentSettings {
            contrast: 2.0,
            ..AdjustmentSettings::default()
        })
        .unwrap();
    let pixels = vec![90_u8; 64 * 64];
    let resources = NormalizedRasterResources::new(u64::MAX);
    // Enough for the source and normalization, not for the fitted lattice.
    let tight = Budget::new(8_000_000, 64 * 64 + 64 * 64 * 32 + 64, 64_000_000);
    assert!(matches!(
        convert_density_detailed(
            linear_gray(&pixels, 64, 64),
            &table,
            &adjusted,
            &tight,
            &resources
        ),
        Err(ascii_convert::DensityConversionError::Core(
            Error::BudgetExceeded(BudgetKind::RasterBytes)
        ))
    ));
    assert_eq!(resources.retained_bytes_in_use(), 0);
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    let cancelled_settings =
        patch_settings(&table, &cancelled, GridSizing::columns(4), FitMode::Cover)
            .with_adjustments(AdjustmentSettings {
                contrast: 2.0,
                ..AdjustmentSettings::default()
            })
            .unwrap();
    assert!(matches!(
        convert_density_detailed(
            linear_gray(&pixels, 64, 64),
            &table,
            &cancelled_settings,
            &PIPELINE_BUDGET,
            &resources
        ),
        Err(ascii_convert::DensityConversionError::Core(
            Error::Cancelled
        ))
    ));
    assert_eq!(resources.retained_bytes_in_use(), 0);
    // Recovery: the same request succeeds under the normal budget afterwards.
    convert(linear_gray(&pixels, 64, 64), &table, &adjusted, &resources);
    assert_eq!(resources.retained_bytes_in_use(), 0);
}

#[test]
fn invalidation_tint_skips_decode_and_conversion_while_gamma_reuses_normalized_source() {
    use std::cell::Cell;

    use ascii_convert::{
        ConversionPipeline, MatcherMode, PipelineRequest, PostRenderTint, SourceKey, StageReport,
    };

    let table = pipeline_table();
    let cancellation = CancellationToken::new();
    let pixels: Vec<u8> = (0..16 * 24).map(|i| (i * 11 % 256) as u8).collect();
    let key = SourceKey::from_content(&pixels);
    let decodes = Cell::new(0);
    let mut pipeline = ConversionPipeline::new(NormalizedRasterResources::new(u64::MAX), u64::MAX);
    let mut run = |settings: ConversionSettings<'_>, tint: Option<PostRenderTint>| {
        let request = PipelineRequest::new(key, settings, MatcherMode::Density);
        let request = tint.map_or(request, |tint| request.with_tint(tint));
        pipeline
            .convert(&request, &table, &PIPELINE_BUDGET, |_| {
                decodes.set(decodes.get() + 1);
                Ok::<_, ()>(linear_gray(&pixels, 16, 24))
            })
            .expect("pipeline conversion succeeds")
            .stages()
    };
    let base = patch_settings(
        &table,
        &cancellation,
        GridSizing::columns(2),
        FitMode::Contain,
    );
    let warm = base
        .with_adjustments(AdjustmentSettings {
            gamma: 1.4,
            ..AdjustmentSettings::default()
        })
        .unwrap();
    assert!(run(warm, None).decoded);
    let tint = PostRenderTint::new([0, 128, 255], 0.25).unwrap();
    assert_eq!(
        run(warm, Some(tint)),
        StageReport {
            tinted: true,
            ..StageReport::default()
        },
        "post-render tint invokes neither decode nor conversion"
    );
    let cooler = base
        .with_adjustments(AdjustmentSettings {
            gamma: 0.8,
            ..AdjustmentSettings::default()
        })
        .unwrap();
    assert_eq!(
        run(cooler, None),
        StageReport {
            adjusted: true,
            matched: true,
            ..StageReport::default()
        },
        "gamma reconverts from the cached normalized source and fitted lattice"
    );
    assert_eq!(decodes.get(), 1);
}
