// End-to-end temporal structural conversion over deterministic synthetic video sequences.
//
// Metrics per sequence: churn (published glyph changes after the first frame), reconstruction
// error (sum of |source - selected glyph mask| over every pixel), and lag (frames a published
// glyph trails a changed independent winner that then stays put).

use crate::support::synthetic_font::equal_area_orientation_font;
use ascii_convert::{
    ConversionSettings, GlyphConfig, GlyphRepertoire, GlyphTable, GridSizing, LinearRgb,
    TemporalFrameContext, TemporalOptions, TemporalReset, TemporalStructuralConverter,
    build_glyph_table, convert_structural,
};
use ascii_core::{
    AlphaMode, AsciiFrame, Budget, CancellationToken, ColorDescription, ColorPrimaries, Error,
    FrameMetadata, GlyphTableId, PixelFormat, RasterFrameView, RasterOrientation, TransferFunction,
};

const CELL_WIDTH: u32 = 8;
const CELL_HEIGHT: u32 = 12;
const COLUMNS: u32 = 8;
const ROWS: u32 = 4;
const WIDTH: u32 = COLUMNS * CELL_WIDTH;
const HEIGHT: u32 = ROWS * CELL_HEIGHT;
const FRAME_NS: u64 = 33_333_333;
const BUDGET: Budget = Budget::new(4_000_000, 16_000_000, 64_000_000);
const SOURCE: [u8; 32] = [3; 32];
const SETTINGS: [u8; 32] = [5; 32];

fn table() -> GlyphTable {
    build_glyph_table(
        &equal_area_orientation_font(),
        &GlyphRepertoire::new(" AB").expect("fixture repertoire is valid"),
        &GlyphConfig::new(8.0, CELL_WIDTH, CELL_HEIGHT, 9).expect("fixture geometry is valid"),
        &BUDGET,
        &CancellationToken::new(),
    )
    .expect("synthetic fixture font builds")
}

fn view(pixels: &[u8]) -> RasterFrameView<'_> {
    RasterFrameView::new(
        WIDTH,
        HEIGHT,
        WIDTH as usize,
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

fn settings<'a>(table: &GlyphTable, cancellation: &'a CancellationToken) -> ConversionSettings<'a> {
    ConversionSettings::new(
        GridSizing::fixed_pixel_surface(WIDTH, HEIGHT),
        FrameMetadata::new(GlyphTableId::new(*table.fingerprint()), 1, 0, 0, 1),
        cancellation,
        LinearRgb::WHITE,
        LinearRgb::BLACK,
    )
    .expect("fixture settings are valid")
}

fn context(table: &GlyphTable, generation: u64, frame: u64) -> TemporalFrameContext {
    TemporalFrameContext::new(
        generation,
        (frame + 1) * FRAME_NS,
        COLUMNS,
        ROWS,
        SOURCE,
        *table.fingerprint(),
        SETTINGS,
    )
}

fn converter(weight: f64) -> TemporalStructuralConverter {
    TemporalStructuralConverter::new(
        TemporalOptions::new(weight, 1.0, 2_000_000_000).expect("valid temporal options"),
        0.25,
    )
    .expect("valid motion scale")
}

/// Deterministic xorshift noise in `[-amplitude, amplitude]`.
fn noise(seed: &mut u64, amplitude: i32) -> i32 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 7;
    *seed ^= *seed << 17;
    (*seed % (2 * amplitude as u64 + 1)) as i32 - amplitude
}

/// Horizontal bars (`A`-like) in even cell columns and vertical posts (`B`-like) in odd ones,
/// shifted right by `offset` pixels.
fn bars(offset: u32, swap: bool) -> Vec<u8> {
    (0..HEIGHT)
        .flat_map(|y| {
            (0..WIDTH).map(move |x| {
                let shifted = (x + WIDTH - offset % WIDTH) % WIDTH;
                let (column, local_x, local_y) =
                    (shifted / CELL_WIDTH, shifted % CELL_WIDTH, y % CELL_HEIGHT);
                let horizontal = (column % 2 == 0) != swap;
                let lit = if horizontal {
                    (4..8).contains(&local_y)
                } else {
                    (3..6).contains(&local_x)
                };
                if lit { 255 } else { 0 }
            })
        })
        .collect()
}

/// A faint, orientation-ambiguous field with fresh per-frame sensor noise.
fn noisy_static(seed: &mut u64) -> Vec<u8> {
    (0..WIDTH * HEIGHT)
        .map(|_| (48 + noise(seed, 40)).clamp(0, 255) as u8)
        .collect()
}

fn reconstruction_error(table: &GlyphTable, frame: &AsciiFrame, source: &[u8]) -> u64 {
    let mut error = 0;
    for row in 0..ROWS {
        for column in 0..COLUMNS {
            let glyph = frame.cells()[(row * COLUMNS + column) as usize].glyph();
            let mask = table.glyphs()[glyph as usize].mask();
            for y in 0..CELL_HEIGHT {
                for x in 0..CELL_WIDTH {
                    let value = source
                        [((row * CELL_HEIGHT + y) * WIDTH + column * CELL_WIDTH + x) as usize];
                    error += u64::from(value.abs_diff(mask[(y * CELL_WIDTH + x) as usize]));
                }
            }
        }
    }
    error
}

#[derive(Debug, Default)]
struct Metrics {
    churn: usize,
    independent_churn: usize,
    error: u64,
    independent_error: u64,
    max_lag: usize,
    retained: usize,
}

/// Runs one sequence; `resets[i]` is the reset reason for frame `i`.
fn run_sequence(
    table: &GlyphTable,
    weight: f64,
    frames: &[Vec<u8>],
    resets: &[TemporalReset],
) -> (Metrics, Vec<Vec<u32>>) {
    let cancellation = CancellationToken::new();
    let settings = settings(table, &cancellation);
    let mut converter = converter(weight);
    let mut metrics = Metrics::default();
    let mut published: Vec<Vec<u32>> = Vec::new();
    let mut independent: Vec<Vec<u32>> = Vec::new();
    for (index, pixels) in frames.iter().enumerate() {
        let result = converter
            .convert(
                view(pixels),
                table,
                &settings,
                context(table, 1, index as u64).with_reset(resets[index]),
                &BUDGET,
            )
            .expect("temporal structural frame converts");
        let direct = convert_structural(view(pixels), table, &settings, None, &BUDGET)
            .expect("independent structural frame converts");
        let glyphs: Vec<u32> = result
            .frame()
            .cells()
            .iter()
            .map(|cell| cell.glyph())
            .collect();
        let direct_glyphs: Vec<u32> = direct.cells().iter().map(|cell| cell.glyph()).collect();
        assert_eq!(result.independent_glyphs(), direct_glyphs.as_slice());
        if index > 0 {
            if resets[index] == TemporalReset::None {
                assert_eq!(
                    result.changed_cells(),
                    glyphs
                        .iter()
                        .zip(&published[index - 1])
                        .filter(|(a, b)| a != b)
                        .count()
                );
            } else {
                assert_eq!(
                    result.changed_cells(),
                    glyphs.len(),
                    "reset counts every cell"
                );
            }
            metrics.churn += glyphs
                .iter()
                .zip(&published[index - 1])
                .filter(|(a, b)| a != b)
                .count();
            metrics.independent_churn += direct_glyphs
                .iter()
                .zip(&independent[index - 1])
                .filter(|(a, b)| a != b)
                .count();
        }
        metrics.retained += result.retained_cells();
        metrics.error += reconstruction_error(table, result.frame(), pixels);
        metrics.independent_error += reconstruction_error(table, &direct, pixels);
        published.push(glyphs);
        independent.push(direct_glyphs);
    }
    // Lag: frames a published glyph trails an independent winner that then stays unchanged.
    for cell in 0..(COLUMNS * ROWS) as usize {
        for start in 1..frames.len() {
            if independent[start][cell] == independent[start - 1][cell] {
                continue;
            }
            let target = independent[start][cell];
            let stable_until = (start..frames.len())
                .take_while(|&frame| independent[frame][cell] == target)
                .last()
                .expect("start is stable");
            let adopted = (start..=stable_until).find(|&frame| published[frame][cell] == target);
            if let Some(adopted) = adopted {
                metrics.max_lag = metrics.max_lag.max(adopted - start);
            } else if stable_until + 1 == frames.len() {
                metrics.max_lag = metrics.max_lag.max(stable_until + 1 - start);
            }
        }
    }
    (metrics, published)
}

#[test]
fn motion_response_synthetic_video_noisy_static_slow_pan_fast_detail_and_hard_cut() {
    let table = table();
    let mut seed = 0x9e37_79b9_7f4a_7c15;
    let noisy: Vec<Vec<u8>> = (0..24).map(|_| noisy_static(&mut seed)).collect();
    let pan: Vec<Vec<u8>> = (0..24).map(|frame| bars(frame / 2, false)).collect();
    let fast: Vec<Vec<u8>> = (0..24).map(|frame| bars(0, frame % 2 == 1)).collect();
    let mut cut: Vec<Vec<u8>> = (0..12).map(|_| bars(0, false)).collect();
    cut.extend((0..12).map(|_| bars(0, true)));
    let none = vec![TemporalReset::None; 24];
    let mut cut_resets = none.clone();
    cut_resets[12] = TemporalReset::HardCut;

    let mut report = Vec::new();
    for (name, frames, resets) in [
        ("noisy_static", &noisy, &none),
        ("slow_pan", &pan, &none),
        ("fast_detail", &fast, &none),
        ("hard_cut", &cut, &cut_resets),
    ] {
        let (independent, independent_glyphs) = run_sequence(&table, 0.0, frames, resets);
        let (temporal, temporal_glyphs) = run_sequence(&table, 1.0, frames, resets);
        println!(
            "{name:>12}: churn {} -> {}, error {} -> {}, max_lag {} -> {}, retained {}",
            independent.churn,
            temporal.churn,
            independent.error,
            temporal.error,
            independent.max_lag,
            temporal.max_lag,
            temporal.retained,
        );
        // Zero weight is exactly the independent-frame result.
        assert_eq!(independent.churn, independent.independent_churn);
        assert_eq!(independent.error, independent.independent_error);
        assert_eq!(independent.retained, 0);
        assert_eq!(independent.max_lag, 0);
        report.push((
            name,
            independent,
            temporal,
            independent_glyphs,
            temporal_glyphs,
        ));
    }
    let [noisy, pan, fast, cut] = &report[..] else {
        unreachable!()
    };
    // Noisy static: hysteresis removes most noise-driven churn at a bounded fidelity cost.
    assert!(
        noisy.1.churn > 0,
        "fixture noise must flip independent winners"
    );
    assert!(
        noisy.2.churn * 2 <= noisy.1.churn,
        "temporal churn is at most half"
    );
    assert!(
        noisy.2.error * 100 <= noisy.1.error * 105,
        "error grows by at most 5%"
    );
    // Slow pan: edges still move within one frame of the independent matcher.
    assert!(pan.2.max_lag <= 1);
    // Fast detail: local motion disables retention, so output equals independent frames.
    assert_eq!(fast.3, fast.4);
    assert_eq!(fast.2.max_lag, 0);
    // Hard cut: the reset frame and everything after it publish the new scene immediately.
    assert_eq!(cut.3[12..], cut.4[12..]);
    assert_eq!(cut.2.max_lag, 0);
}

#[test]
fn stale_completion_structural_generation_is_rejected_and_history_restarts() {
    let table = table();
    let cancellation = CancellationToken::new();
    let settings = settings(&table, &cancellation);
    let mut converter = converter(1.0);
    let first = bars(0, false);
    converter
        .convert(
            view(&first),
            &table,
            &settings,
            context(&table, 1, 0),
            &BUDGET,
        )
        .expect("generation one publishes");
    converter.invalidate(2);
    // An in-flight frame from the superseded generation cannot publish or roll back.
    assert_eq!(
        converter.convert(
            view(&first),
            &table,
            &settings,
            context(&table, 1, 1),
            &BUDGET
        ),
        Err(Error::Cancelled)
    );
    converter.invalidate(1);
    let swapped = bars(0, true);
    let fresh = converter
        .convert(
            view(&swapped),
            &table,
            &settings,
            context(&table, 2, 2),
            &BUDGET,
        )
        .expect("current generation publishes");
    assert_eq!(fresh.changed_cells(), (COLUMNS * ROWS) as usize);
    assert_eq!(fresh.retained_cells(), 0);
    assert_eq!(
        fresh.frame(),
        &convert_structural(view(&swapped), &table, &settings, None, &BUDGET).unwrap()
    );
}

#[test]
fn reset_matrix_structural_resets_and_failures_publish_independent_winners() {
    let table = table();
    let mut seed = 7;
    let frames: Vec<Vec<u8>> = (0..4).map(|_| noisy_static(&mut seed)).collect();
    for reset in [
        TemporalReset::HardCut,
        TemporalReset::Seek,
        TemporalReset::SourceChange,
        TemporalReset::FontOrGridChange,
        TemporalReset::DecodeDiscontinuity,
    ] {
        let cancellation = CancellationToken::new();
        let settings = settings(&table, &cancellation);
        let mut converter = converter(1.0);
        for (index, pixels) in frames[..3].iter().enumerate() {
            converter
                .convert(
                    view(pixels),
                    &table,
                    &settings,
                    context(&table, 1, index as u64),
                    &BUDGET,
                )
                .expect("history builds");
        }
        let result = converter
            .convert(
                view(&frames[3]),
                &table,
                &settings,
                context(&table, 1, 3).with_reset(reset),
                &BUDGET,
            )
            .expect("reset frame converts");
        assert_eq!(result.retained_cells(), 0, "{reset:?} discards history");
        let independent: Vec<u32> = result
            .frame()
            .cells()
            .iter()
            .map(|cell| cell.glyph())
            .collect();
        assert_eq!(result.independent_glyphs(), independent.as_slice());
    }

    // A failed (cancelled) frame publishes nothing; the next frame still compares with the last
    // published history, and a budget failure is recoverable.
    let cancellation = CancellationToken::new();
    let settings = settings(&table, &cancellation);
    let mut converter = converter(1.0);
    converter
        .convert(
            view(&frames[0]),
            &table,
            &settings,
            context(&table, 1, 0),
            &BUDGET,
        )
        .unwrap();
    let tiny = Budget::new(4_000_000, 16_000_000, 10);
    assert!(matches!(
        converter.convert(
            view(&frames[1]),
            &table,
            &settings,
            context(&table, 1, 1),
            &tiny
        ),
        Err(Error::BudgetExceeded(_))
    ));
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert_eq!(
        converter.convert(
            view(&frames[1]),
            &table,
            &settings_with(&table, &cancelled),
            context(&table, 1, 1),
            &BUDGET,
        ),
        Err(Error::Cancelled)
    );
    converter
        .convert(
            view(&frames[1]),
            &table,
            &settings,
            context(&table, 1, 1),
            &BUDGET,
        )
        .expect("conversion recovers after failures");
}

fn settings_with<'a>(
    table: &GlyphTable,
    cancellation: &'a CancellationToken,
) -> ConversionSettings<'a> {
    settings(table, cancellation)
}

#[test]
fn motion_response_structural_invalid_motion_scale_is_rejected() {
    let options = TemporalOptions::new(1.0, 1.0, 1_000_000_000).unwrap();
    for scale in [0.0, -0.1, 1.5, f64::NAN, f64::INFINITY] {
        assert!(TemporalStructuralConverter::new(options, scale).is_err());
    }
}

#[test]
fn reset_matrix_zero_weight_structural_equals_independent_frames_across_resets() {
    let table = table();
    let cancellation = CancellationToken::new();
    let settings = settings(&table, &cancellation);
    let mut converter = converter(0.0);
    let mut seed = 11;
    let resets = [
        TemporalReset::None,
        TemporalReset::Seek,
        TemporalReset::None,
        TemporalReset::SourceChange,
        TemporalReset::FontOrGridChange,
        TemporalReset::DecodeDiscontinuity,
        TemporalReset::HardCut,
        TemporalReset::None,
    ];
    for (index, reset) in resets.into_iter().enumerate() {
        let pixels = if index % 3 == 0 {
            noisy_static(&mut seed)
        } else {
            bars(index as u32, index % 2 == 0)
        };
        let result = converter
            .convert(
                view(&pixels),
                &table,
                &settings,
                context(&table, 1, index as u64).with_reset(reset),
                &BUDGET,
            )
            .expect("zero-weight frame converts");
        assert_eq!(result.retained_cells(), 0);
        assert_eq!(
            result.frame(),
            &convert_structural(view(&pixels), &table, &settings, None, &BUDGET).unwrap(),
            "frame {index} ({reset:?}) equals independent conversion"
        );
    }
}
