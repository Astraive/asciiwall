//! Bounded parallel density conversion (CNV-011): determinism across worker counts, generation
//! supersession, cancellation, and aggregate admission. Fixtures are generated from constants.

#[allow(dead_code)]
mod support;

use core::num::{NonZeroU32, NonZeroUsize};
use std::sync::Arc;

use ascii_convert::{
    AdjustmentSettings, ColorFitStrategy, ConversionSettings, ConversionWorkerPool,
    DensityConversion, DensityConversionError, DitherMode, ErrorDiffusionKernel, FitMode,
    GenerationController, GlyphConfig, GlyphRepertoire, GlyphTable, GridSizing, LinearRgb,
    NormalizedRasterResources, OrderedPattern, Palette, PaletteDefinition, PaletteDistanceSpace,
    PatchDimensions, SamplingFilter, SamplingOptions, WorkerOptions, build_glyph_table,
    convert_density_detailed, convert_density_workers,
};
use ascii_core::{
    AlphaMode, Budget, BudgetKind, CancellationToken, ColorDescription, Error, FrameMetadata,
    GlyphTableId, PixelFormat, RasterFrameView, RasterOrientation,
};
use support::synthetic_font::synthetic_font;

const BUDGET: Budget = Budget::new(64_000_000, 256_000_000, 2_000_000_000);
const POOL_BYTES: u64 = 512_000_000;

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

fn pixels(width: u32, height: u32, seed: u32) -> Vec<u8> {
    (0..width * height)
        .flat_map(|index| {
            let (x, y) = (index % width, index / width);
            let value = ((x * 13 + y * 7 + seed * 31) % 256) as u8;
            [value, value / 2, 255 - value]
        })
        .collect()
}

fn view(width: u32, height: u32, pixels: &[u8]) -> RasterFrameView<'_> {
    RasterFrameView::new(
        width,
        height,
        width as usize * 3,
        PixelFormat::rgb8(),
        ColorDescription::srgb(AlphaMode::Opaque),
        RasterOrientation::TopDown,
        pixels,
    )
}

fn settings<'a>(
    table: &GlyphTable,
    columns: u32,
    cancellation: &'a CancellationToken,
) -> ConversionSettings<'a> {
    ConversionSettings::new(
        GridSizing::columns(columns),
        FrameMetadata::new(GlyphTableId::new(*table.fingerprint()), 3, 9, 0, 0),
        cancellation,
        LinearRgb::WHITE,
        LinearRgb::BLACK,
    )
    .expect("fixture settings are valid")
}

fn options(workers: usize, tile_rows: u32) -> WorkerOptions {
    WorkerOptions::new(
        NonZeroUsize::new(workers).unwrap(),
        NonZeroU32::new(tile_rows).unwrap(),
    )
    .expect("valid worker options")
}

fn pool(bytes: u64, workers: usize) -> ConversionWorkerPool {
    ConversionWorkerPool::new(bytes, NonZeroUsize::new(workers).unwrap()).expect("valid pool")
}

fn is_cancelled(error: &DensityConversionError) -> bool {
    matches!(error, DensityConversionError::Core(Error::Cancelled))
}

fn assert_same(parallel: &DensityConversion, serial: &DensityConversion, label: &str) {
    assert_eq!(parallel.frame(), serial.frame(), "{label}: frame");
    assert_eq!(
        parallel.sampling_identity(),
        serial.sampling_identity(),
        "{label}"
    );
    match (parallel.patches(), serial.patches()) {
        (Some(left), Some(right)) => {
            assert_eq!(
                left.descriptors(),
                right.descriptors(),
                "{label}: descriptors"
            );
            for cell in 0..left.descriptors().len() {
                assert_eq!(
                    left.luminance_for_cell(cell),
                    right.luminance_for_cell(cell),
                    "{label}: patch {cell}"
                );
            }
        }
        (None, None) => {}
        _ => panic!("{label}: patch presence differs"),
    }
}

#[test]
fn deterministic_pool_matches_serial_for_every_worker_count_tile_and_mode() {
    let table = table();
    let (width, height) = (96, 120);
    let source = pixels(width, height, 1);
    let cancellation = CancellationToken::new();
    let palette = Palette::new(
        PaletteDefinition::Original,
        PaletteDistanceSpace::LinearRgb,
        &BUDGET,
        &cancellation,
    )
    .expect("original palette builds");
    let base = settings(&table, 12, &cancellation);
    let patch = SamplingOptions::new(
        FitMode::Contain,
        SamplingFilter::Box,
        Some(PatchDimensions::new(4, 6).expect("valid patch")),
    );
    let modes: Vec<(&str, ConversionSettings<'_>, bool)> = vec![
        ("plain", base, false),
        ("patches", base.with_sampling(patch), false),
        (
            "color_fit_patches",
            base.with_sampling(patch)
                .with_color_fit(&palette, ColorFitStrategy::TwoColorLeastSquares),
            false,
        ),
        (
            "ordered_dither",
            base.with_dither(DitherMode::Ordered {
                pattern: OrderedPattern::Bayer8,
                seed: 5,
            }),
            false,
        ),
        (
            "error_diffusion_serial",
            base.with_dither(DitherMode::ErrorDiffusion {
                kernel: ErrorDiffusionKernel::FloydSteinberg,
            }),
            true,
        ),
        (
            "adjusted_serial",
            base.with_adjustments(AdjustmentSettings {
                gamma: 1.8,
                ..AdjustmentSettings::default()
            })
            .expect("valid adjustments"),
            true,
        ),
    ];
    let generations = GenerationController::new(1);
    let resources = NormalizedRasterResources::new(u64::MAX);
    for (label, settings, serial_only) in &modes {
        let serial = convert_density_detailed(
            view(width, height, &source),
            &table,
            settings,
            &BUDGET,
            &resources,
        )
        .expect("serial reference converts");
        for workers in [1, 2, 3, 8] {
            for tile_rows in [1, 3, 64] {
                let pool = pool(POOL_BYTES, 8);
                let result = convert_density_workers(
                    view(width, height, &source),
                    &table,
                    settings,
                    &BUDGET,
                    &resources,
                    &pool,
                    &generations,
                    1,
                    options(workers, tile_rows),
                )
                .unwrap_or_else(|error| panic!("{label} x{workers}/{tile_rows}: {error:?}"));
                let expected_workers = if *serial_only {
                    1
                } else {
                    workers.min(result.tiles())
                };
                assert_eq!(
                    result.workers(),
                    expected_workers,
                    "{label} admitted workers"
                );
                assert_same(
                    result.conversion(),
                    &serial,
                    &format!("{label} workers={workers} tile_rows={tile_rows}"),
                );
                assert_eq!(pool.active_workers(), 0);
                pool.trim();
                assert_eq!(
                    pool.active_bytes(),
                    0,
                    "{label}: reservations return to baseline"
                );
                assert!(pool.peak_bytes() <= pool.max_bytes());
            }
        }
    }
    println!(
        "deterministic_pool: {} modes x workers [1,2,3,8] x tile rows [1,3,64] equal serial",
        modes.len()
    );
}

#[test]
fn generations_only_current_generation_publishes_and_superseded_work_releases_buffers() {
    let table = Arc::new(table());
    let (width, height) = (1600, 1200);
    let source = Arc::new(pixels(width, height, 2));
    let pool = pool(POOL_BYTES, 4);
    let generations = Arc::new(GenerationController::new(1));
    let resources = NormalizedRasterResources::new(u64::MAX);

    // Generation A: slow (color fit over many cells) on one worker, superseded while running.
    let slow = {
        let (table, source, pool, generations, resources) = (
            Arc::clone(&table),
            Arc::clone(&source),
            pool.clone(),
            Arc::clone(&generations),
            resources.clone(),
        );
        std::thread::spawn(move || {
            let cancellation = CancellationToken::new();
            let palette = Palette::new(
                PaletteDefinition::Original,
                PaletteDistanceSpace::LinearRgb,
                &BUDGET,
                &cancellation,
            )
            .unwrap();
            let settings = settings(&table, 200, &cancellation)
                .with_color_fit(&palette, ColorFitStrategy::TwoColorLeastSquares);
            convert_density_workers(
                view(width, height, &source),
                &table,
                &settings,
                &BUDGET,
                &resources,
                &pool,
                &generations,
                1,
                options(1, 1),
            )
            .map(|result| {
                let mut published = false;
                let accepted = result.publish_if_current(&generations, |_| published = true);
                (accepted, published)
            })
        })
    };
    while pool.active_workers() == 0 && !slow.is_finished() {
        std::thread::yield_now();
    }
    let b = generations.advance().expect("generation B");
    assert_eq!(b, 2);

    // Generation B: quick, publishes.
    let cancellation = CancellationToken::new();
    let quick_settings = settings(&table, 8, &cancellation);
    let quick_source = pixels(64, 48, 3);
    let mut published_b = None;
    let quick = convert_density_workers(
        view(64, 48, &quick_source),
        &table,
        &quick_settings,
        &BUDGET,
        &resources,
        &pool,
        &generations,
        b,
        options(2, 2),
    )
    .expect("generation B converts");
    assert!(quick.publish_if_current(&generations, |conversion| published_b = Some(conversion)));

    match slow.join().expect("slow worker thread") {
        Err(error) if is_cancelled(&error) => {}
        Ok((accepted, published)) => {
            assert!(
                !accepted && !published,
                "stale A completion must not publish"
            );
        }
        Err(other) => panic!("unexpected A failure: {other:?}"),
    }
    assert!(published_b.is_some());
    assert_eq!(generations.publications(), 1, "only B published");
    assert_eq!(pool.active_workers(), 0);
    pool.trim();
    assert_eq!(pool.active_bytes(), 0, "A and B buffers released");

    // A job that is already stale at admission reserves nothing.
    assert_eq!(
        convert_density_workers(
            view(64, 48, &quick_source),
            &table,
            &quick_settings,
            &BUDGET,
            &resources,
            &pool,
            &generations,
            1,
            options(2, 2),
        )
        .err(),
        Some(DensityConversionError::Core(Error::Cancelled))
    );
    assert_eq!(pool.active_bytes(), 0);

    // Cancellation from another thread stops a running job at a tile boundary.
    let cancel = Arc::new(CancellationToken::new());
    let canceller = {
        let cancel = Arc::clone(&cancel);
        let pool = pool.clone();
        std::thread::spawn(move || {
            let start = pool.completed_tiles();
            while pool.completed_tiles() == start {
                std::thread::yield_now();
            }
            cancel.cancel();
            pool.completed_tiles()
        })
    };
    let palette = Palette::new(
        PaletteDefinition::Original,
        PaletteDistanceSpace::LinearRgb,
        &BUDGET,
        &cancellation,
    )
    .unwrap();
    let cancelled = convert_density_workers(
        view(width, height, &source),
        &table,
        &settings(&table, 200, &cancel)
            .with_color_fit(&palette, ColorFitStrategy::TwoColorLeastSquares),
        &BUDGET,
        &resources,
        &pool,
        &generations,
        b,
        options(4, 1),
    );
    let at_cancel = canceller.join().unwrap();
    assert!(cancelled.as_ref().is_err_and(is_cancelled), "{cancelled:?}");
    let overrun = pool.completed_tiles() - at_cancel;
    println!("generations: tiles completed after cancellation = {overrun} (bound: 4 workers)");
    assert!(overrun <= 4, "each worker stops within its current tile");
    assert_eq!(pool.active_workers(), 0);
    pool.trim();
    assert_eq!(pool.active_bytes(), 0);
}

#[test]
fn aggregate_budget_admission_rejects_explicitly_and_recovers_after_failure() {
    let table = table();
    let cancellation = CancellationToken::new();
    let palette = Palette::new(
        PaletteDefinition::Original,
        PaletteDistanceSpace::LinearRgb,
        &BUDGET,
        &cancellation,
    )
    .unwrap();
    let resources = NormalizedRasterResources::new(u64::MAX);
    let generations = GenerationController::new(1);
    let small = pixels(64, 48, 4);
    let large = pixels(320, 240, 5);
    let small_settings = settings(&table, 8, &cancellation)
        .with_color_fit(&palette, ColorFitStrategy::TwoColorLeastSquares);
    let large_settings = settings(&table, 40, &cancellation)
        .with_color_fit(&palette, ColorFitStrategy::TwoColorLeastSquares);
    let run = |pool: &ConversionWorkerPool, source: &[u8], width, height, settings, budget| {
        convert_density_workers(
            view(width, height, source),
            &table,
            settings,
            budget,
            &resources,
            pool,
            &generations,
            1,
            options(2, 2),
        )
    };

    // Measure each job's reservation on an unconstrained pool.
    let probe = pool(POOL_BYTES, 2);
    let small_bytes = run(&probe, &small, 64, 48, &small_settings, &BUDGET)
        .unwrap()
        .reserved_bytes();
    let idle = probe.idle_scratch_bytes();
    assert!(idle > 0, "color-fit scratch is retained for reuse");
    let large_bytes = run(&probe, &large, 320, 240, &large_settings, &BUDGET)
        .unwrap()
        .reserved_bytes();
    println!(
        "aggregate_budget: small job {small_bytes} B, large job {large_bytes} B, idle scratch {idle} B"
    );

    // A pool that fits the small job plus its retained scratch, but not the large job.
    let pool = pool(small_bytes + idle, 2);
    run(&pool, &small, 64, 48, &small_settings, &BUDGET).expect("small job admitted");
    let retained = pool.active_bytes();
    assert_eq!(retained, pool.idle_scratch_bytes());
    run(&pool, &small, 64, 48, &small_settings, &BUDGET).expect("reuses idle scratch");
    assert_eq!(
        pool.active_bytes(),
        retained,
        "scratch reused, not reallocated"
    );
    assert_eq!(
        run(&pool, &large, 320, 240, &large_settings, &BUDGET).err(),
        Some(DensityConversionError::Core(Error::BudgetExceeded(
            BudgetKind::RasterBytes
        ))),
        "competing job is rejected explicitly before allocation"
    );
    assert_eq!(pool.active_bytes(), retained, "rejection reserves nothing");
    assert!(pool.peak_bytes() <= pool.max_bytes());

    // A failing job (work budget) returns its reservation.
    let starved = Budget::new(64_000_000, 256_000_000, 10);
    assert!(matches!(
        run(&pool, &small, 64, 48, &small_settings, &starved),
        Err(DensityConversionError::Core(Error::BudgetExceeded(_)))
    ));
    assert_eq!(pool.active_bytes(), retained);
    pool.trim();
    assert_eq!(pool.active_bytes(), 0);

    // Two previews racing for one worker slot and one job's bytes: each is admitted or rejected
    // explicitly, the ceiling is never exceeded, and everything returns to baseline.
    let shared =
        ConversionWorkerPool::new(small_bytes + idle, NonZeroUsize::new(1).unwrap()).unwrap();
    let outcomes: Vec<_> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..2)
            .map(|_| {
                scope.spawn(|| run(&shared, &small, 64, 48, &small_settings, &BUDGET).map(|_| ()))
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect()
    });
    assert!(outcomes.iter().any(Result::is_ok));
    for outcome in &outcomes {
        if let Err(error) = outcome {
            assert!(matches!(
                error,
                DensityConversionError::Core(Error::BudgetExceeded(
                    BudgetKind::RasterBytes | BudgetKind::WorkUnits
                ))
            ));
        }
    }
    assert!(shared.peak_bytes() <= shared.max_bytes());
    assert_eq!(shared.active_workers(), 0);
    shared.trim();
    assert_eq!(shared.active_bytes(), 0);

    // Configuration bounds.
    assert!(
        WorkerOptions::new(NonZeroUsize::new(65).unwrap(), NonZeroU32::new(1).unwrap()).is_err()
    );
    assert!(
        WorkerOptions::new(NonZeroUsize::new(1).unwrap(), NonZeroU32::new(65).unwrap()).is_err()
    );
    assert!(ConversionWorkerPool::new(1, NonZeroUsize::new(65).unwrap()).is_err());
}
