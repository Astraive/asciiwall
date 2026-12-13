//! CNV-012 calibration harness: a source-generated, reproducible comparison corpus with numeric
//! diagnostics for density, structural, contour and dither modes.
//!
//! The metrics are engineering diagnostics, not perceptual scores. Cost columns (wall time) are
//! informational and never enter evidence hashes.
#[allow(dead_code)]
mod support;

use std::fmt::Write as _;
use std::time::Instant;

use ascii_convert::{
    ContourOptions, ConversionSettings, DitherMode, ErrorDiffusionKernel, FitMode, GlyphConfig,
    GlyphRepertoire, GlyphTable, GridSizing, LinearRgb, NormalizedRasterResources, OrderedPattern,
    ReconstructionWeights, SamplingFilter, SamplingOptions, build_glyph_table, convert_contour,
    convert_density_detailed, convert_structural,
};
use ascii_core::{
    AlphaMode, AsciiFrame, Budget, CancellationToken, ColorDescription, ColorPrimaries,
    FrameMetadata, GlyphTableId, PixelFormat, RasterFrameView, RasterOrientation, TransferFunction,
};
use sha2::{Digest, Sha256};
use support::repertoire_font::complete_repertoire_font;

const CELL_W: u32 = 8;
const CELL_H: u32 = 12;
const COLS: u32 = 16;
const ROWS: u32 = 8;
const W: u32 = COLS * CELL_W;
const H: u32 = ROWS * CELL_H;
const BUDGET: Budget = Budget::new(4_000_000, 8_000_000, 400_000_000);
const FRAMES: usize = 8;
const CUT_AT: usize = 4;
const CORPUS_VERSION: &str = "cnv-012-corpus-v1";
const FONT_RASTER_SIZE: f32 = 8.0;
const FONT_BASELINE: u32 = 9;
const DITHER_SEED: u64 = 0x0C17_2012;
/// Documented tolerance for repeated metric runs; the pipeline is deterministic so we expect 0.
const REPRODUCIBILITY_TOLERANCE: f64 = 1.0e-12;

// ---------------------------------------------------------------------------------------------
// Corpus generation (all content is generated from source constants; no third-party media).
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Format {
    Gray,
    RgbaStraight,
}

struct Fixture {
    id: &'static str,
    seed: u64,
    format: Format,
    bytes: Vec<u8>,
    /// Luminance the reconstruction is compared against (alpha composited over black).
    reference: Vec<u8>,
}

impl Fixture {
    fn gray(id: &'static str, seed: u64, pixels: Vec<u8>) -> Self {
        Self {
            id,
            seed,
            format: Format::Gray,
            reference: pixels.clone(),
            bytes: pixels,
        }
    }

    fn digest(&self) -> String {
        let mut hasher = Sha256::new();
        hasher.update(CORPUS_VERSION.as_bytes());
        hasher.update(self.id.as_bytes());
        hasher.update(W.to_le_bytes());
        hasher.update(H.to_le_bytes());
        hasher.update([self.format as u8]);
        hasher.update(&self.bytes);
        hex(&hasher.finalize())
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}

fn sha_hex(text: &str) -> String {
    hex(&Sha256::digest(text.as_bytes()))
}

fn image(f: impl Fn(u32, u32) -> u8) -> Vec<u8> {
    (0..H)
        .flat_map(|y| (0..W).map(move |x| (x, y)))
        .map(|(x, y)| f(x, y))
        .collect()
}

fn lcg(state: &mut u64) -> u64 {
    *state = state
        .wrapping_mul(6_364_136_223_846_793_005)
        .wrapping_add(1_442_695_040_888_963_407);
    *state >> 33
}

fn disk(x: u32, y: u32, cx: f64, cy: f64, radius: f64) -> f64 {
    ((f64::from(x) - cx).powi(2) + (f64::from(y) - cy).powi(2)).sqrt() - radius
}

fn scene_a(shift: i64) -> Vec<u8> {
    // Bright disk and vertical bar on a dark ramp background; `shift` pans horizontally.
    image(|x, y| {
        let xs = (i64::from(x) - shift).rem_euclid(i64::from(W)) as u32;
        let ramp = (y * 90 / H) as u8;
        if disk(xs, y, 40.0, 48.0, 20.0) <= 0.0 || (88..100).contains(&xs) {
            230
        } else {
            ramp
        }
    })
}

fn scene_b() -> Vec<u8> {
    // Hard-edged checker on bright background; unrelated to scene A so a cut is unambiguous.
    image(|x, y| {
        if ((x / 16) + (y / 12)).is_multiple_of(2) {
            245
        } else {
            20
        }
    })
}

fn static_corpus() -> Vec<Fixture> {
    let alpha_rgba: Vec<u8> = (0..H)
        .flat_map(|y| (0..W).map(move |x| (x, y)))
        .flat_map(|(x, _)| {
            let value = (x * 255 / (W - 1)) as u8;
            let alpha = if x < W / 2 { 255 } else { 96 };
            [value, value, value, alpha]
        })
        .collect();
    let alpha_reference: Vec<u8> = alpha_rgba
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| ((u32::from(p[0]) * u32::from(p[3]) + 127) / 255) as u8)
        .collect();
    let mut text_state = 12;
    let bars: Vec<(u32, u32, u32)> = (0..90)
        .map(|_| {
            (
                (lcg(&mut text_state) % u64::from(W - 8)) as u32,
                (lcg(&mut text_state) % u64::from(H - 3)) as u32,
                2 + (lcg(&mut text_state) % 6) as u32,
            )
        })
        .collect();
    let mut corpus = vec![
        Fixture::gray(
            "synthetic-ramp-horizontal",
            0,
            image(|x, _| (x * 255 / (W - 1)) as u8),
        ),
        Fixture::gray(
            "synthetic-ramp-vertical",
            0,
            image(|_, y| (y * 255 / (H - 1)) as u8),
        ),
        Fixture::gray(
            "synthetic-checkerboard",
            0,
            image(|x, y| {
                if ((x / 4) + (y / 4)).is_multiple_of(2) {
                    255
                } else {
                    0
                }
            }),
        ),
        Fixture::gray(
            "synthetic-diagonals",
            0,
            image(|x, y| {
                if (x + 2 * y) % 24 < 2 || (x + 3 * (H - y)) % 36 < 2 {
                    255
                } else {
                    0
                }
            }),
        ),
        Fixture::gray(
            "synthetic-edges",
            0,
            image(|x, y| match (x < W / 2, y < H / 2) {
                (true, true) | (false, false) => 235,
                _ => 15,
            }),
        ),
        Fixture::gray(
            "synthetic-circles",
            0,
            image(|x, y| {
                let d = disk(x, y, 64.0, 48.0, 30.0);
                if (d <= 0.0 && d > -6.0) || disk(x, y, 64.0, 48.0, 12.0) <= 0.0 {
                    255
                } else {
                    0
                }
            }),
        ),
        Fixture::gray(
            "synthetic-text-like",
            12,
            image(|x, y| {
                if bars
                    .iter()
                    .any(|&(bx, by, len)| y >= by && y < by + 2 && x >= bx && x < bx + len)
                {
                    240
                } else {
                    10
                }
            }),
        ),
        Fixture::gray("synthetic-solid-mid", 0, image(|_, _| 128)),
        Fixture::gray("synthetic-solid-black", 0, image(|_, _| 0)),
        Fixture::gray(
            "synthetic-low-contrast",
            0,
            image(|x, y| 110 + if (x / 16 + y / 12) % 2 == 1 { 24 } else { 0 }),
        ),
        Fixture::gray(
            "synthetic-portrait-crop",
            0,
            // Tall subject (disk head over a bar torso) in a centered column.
            image(|x, y| {
                let inside = (48..80).contains(&x);
                if inside && (disk(x, y, 64.0, 28.0, 16.0) <= 0.0 || y > 56) {
                    210
                } else {
                    30
                }
            }),
        ),
    ];
    corpus.push(Fixture {
        id: "synthetic-alpha-boundary",
        seed: 0,
        format: Format::RgbaStraight,
        bytes: alpha_rgba,
        reference: alpha_reference,
    });
    corpus
}

struct Sequence {
    id: &'static str,
    cut_at: Option<usize>,
    frames: Vec<Vec<u8>>,
}

impl Sequence {
    fn digest(&self) -> String {
        let mut hasher = Sha256::new();
        hasher.update(CORPUS_VERSION.as_bytes());
        hasher.update(self.id.as_bytes());
        hasher.update([self.cut_at.map_or(255, |c| c as u8)]);
        for frame in &self.frames {
            hasher.update(frame);
        }
        hex(&hasher.finalize())
    }
}

fn sequences() -> Vec<Sequence> {
    let blend = |a: &[u8], b: &[u8], t: u32| -> Vec<u8> {
        a.iter()
            .zip(b)
            .map(|(&p, &q)| ((u32::from(p) * (7 - t) + u32::from(q) * t) / 7) as u8)
            .collect()
    };
    let a0 = scene_a(0);
    let b = scene_b();
    let mut noise_state = 5;
    let noise: Vec<Vec<u8>> = (0..FRAMES)
        .map(|_| {
            a0.iter()
                .map(|&v| {
                    (i32::from(v) + (lcg(&mut noise_state) % 25) as i32 - 12).clamp(0, 255) as u8
                })
                .collect()
        })
        .collect();
    let compressed: Vec<Vec<u8>> = (0..FRAMES)
        .map(|f| {
            let src = scene_a(2 * f as i64);
            image(|x, y| {
                let (bx, by) = (x / 8 * 8, y / 8 * 8);
                let mut sum = 0_u32;
                for yy in by..(by + 8).min(H) {
                    for xx in bx..(bx + 8).min(W) {
                        sum += u32::from(src[(yy * W + xx) as usize]);
                    }
                }
                (sum / 64 / 32 * 32) as u8
            })
        })
        .collect();
    vec![
        Sequence {
            id: "video-slow-pan",
            cut_at: None,
            frames: (0..FRAMES).map(|f| scene_a(2 * f as i64)).collect(),
        },
        Sequence {
            id: "video-fast-motion",
            cut_at: None,
            frames: (0..FRAMES).map(|f| scene_a(24 * f as i64)).collect(),
        },
        Sequence {
            id: "video-hard-cut",
            cut_at: Some(CUT_AT),
            frames: (0..FRAMES)
                .map(|f| if f < CUT_AT { scene_a(0) } else { b.clone() })
                .collect(),
        },
        Sequence {
            id: "video-fade",
            cut_at: None,
            frames: (0..FRAMES).map(|f| blend(&a0, &b, f as u32)).collect(),
        },
        Sequence {
            id: "video-camera-noise",
            cut_at: None,
            frames: noise,
        },
        Sequence {
            id: "video-compression-artifacts",
            cut_at: None,
            frames: compressed,
        },
    ]
}

// ---------------------------------------------------------------------------------------------
// Modes and conversion
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    Density,
    Structural(ReconstructionWeights),
    StructuralTemporal(ReconstructionWeights),
    Contour,
    DitherOrdered,
    DitherErrorDiffusion,
}

impl Mode {
    fn name(self) -> &'static str {
        match self {
            Mode::Density => "density",
            Mode::Structural(_) => "structural",
            Mode::StructuralTemporal(_) => "structural-temporal",
            Mode::Contour => "contour",
            Mode::DitherOrdered => "dither-ordered",
            Mode::DitherErrorDiffusion => "dither-error-diffusion",
        }
    }

    /// Canonical, versioned description of every parameter that affects output.
    fn settings_text(self, table: &GlyphTable) -> String {
        let weights = |w: ReconstructionWeights| format!("weights={w:?}");
        let params = match self {
            Mode::Density => "matcher=density-v1".to_string(),
            Mode::Structural(w) | Mode::StructuralTemporal(w) => {
                format!("matcher=structural-v1;{}", weights(w))
            }
            Mode::Contour => "matcher=contour-v1;shortlist=2;contrast=0.05;edge=0.02;tone=0.10;contour=0.80;shape=0.10".to_string(),
            Mode::DitherOrdered => format!("matcher=density-v1;dither=bayer8;seed={DITHER_SEED}"),
            Mode::DitherErrorDiffusion => "matcher=density-v1;dither=floyd-steinberg".to_string(),
        };
        format!(
            "corpus={CORPUS_VERSION};mode={};{params};grid={COLS}x{ROWS};cell={CELL_W}x{CELL_H};fit=contain-identity;crop=none;filter=box;palette=fg:white,bg:black;glyphs={}",
            self.name(),
            hex(table.fingerprint())
        )
    }
}

fn table() -> GlyphTable {
    let mut chars = String::from(" ");
    chars.extend((0x2580..=0x259f).filter_map(char::from_u32));
    chars.extend((0x2801..=0x28ff).filter_map(char::from_u32));
    build_glyph_table(
        &complete_repertoire_font(None),
        &GlyphRepertoire::new(&chars).expect("fixture repertoire"),
        &GlyphConfig::new(FONT_RASTER_SIZE, CELL_W, CELL_H, FONT_BASELINE).expect("geometry"),
        &BUDGET,
        &CancellationToken::new(),
    )
    .expect("calibration glyph table builds")
}

fn convert(
    table: &GlyphTable,
    mode: Mode,
    format: Format,
    pixels: &[u8],
    previous: Option<&AsciiFrame>,
) -> AsciiFrame {
    let cancellation = CancellationToken::new();
    let mut settings = ConversionSettings::new(
        GridSizing::fixed_pixel_surface(W, H),
        FrameMetadata::new(GlyphTableId::new(*table.fingerprint()), 1, 1, 0, 1),
        &cancellation,
        LinearRgb::WHITE,
        LinearRgb::BLACK,
    )
    .expect("settings")
    .with_sampling(SamplingOptions::new(
        FitMode::Contain,
        SamplingFilter::Box,
        None,
    ));
    let (pixel_format, alpha, channels) = match format {
        Format::Gray => (PixelFormat::gray8(), AlphaMode::Opaque, 1),
        Format::RgbaStraight => (PixelFormat::rgba8(), AlphaMode::Straight, 4),
    };
    let raster = RasterFrameView::new(
        W,
        H,
        (W as usize) * channels,
        pixel_format,
        ColorDescription::new(ColorPrimaries::Srgb, TransferFunction::Linear, alpha),
        RasterOrientation::TopDown,
        pixels,
    );
    match mode {
        Mode::Density | Mode::DitherOrdered | Mode::DitherErrorDiffusion => {
            if mode == Mode::DitherOrdered {
                settings = settings.with_dither(DitherMode::Ordered {
                    pattern: OrderedPattern::Bayer8,
                    seed: DITHER_SEED,
                });
            } else if mode == Mode::DitherErrorDiffusion {
                settings = settings.with_dither(DitherMode::ErrorDiffusion {
                    kernel: ErrorDiffusionKernel::FloydSteinberg,
                });
            }
            let resources = NormalizedRasterResources::new(8_000_000);
            convert_density_detailed(raster, table, &settings, &BUDGET, &resources)
                .expect("density conversion")
                .into_frame()
        }
        Mode::Structural(w) => {
            settings = settings.with_reconstruction_weights(w);
            convert_structural(raster, table, &settings, None, &BUDGET).expect("structural")
        }
        Mode::StructuralTemporal(w) => {
            settings = settings.with_reconstruction_weights(w);
            convert_structural(raster, table, &settings, previous, &BUDGET).expect("structural")
        }
        Mode::Contour => {
            let options = ContourOptions::new(2, 0.05, 0.02, 0.10, 0.80, 0.10).expect("contour");
            convert_contour(raster, table, &settings, options, &BUDGET)
                .expect("contour")
                .into_frame()
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Metrics
// ---------------------------------------------------------------------------------------------

/// Rebuilds a luminance raster by placing each cell's glyph mask (white on black).
fn reconstruct(table: &GlyphTable, frame: &AsciiFrame) -> Vec<u8> {
    let mut out = vec![0_u8; (W * H) as usize];
    for (index, cell) in frame.cells().iter().enumerate() {
        let (cx, cy) = (index as u32 % COLS, index as u32 / COLS);
        let mask = table.glyphs()[cell.glyph() as usize].mask();
        for y in 0..CELL_H {
            for x in 0..CELL_W {
                out[((cy * CELL_H + y) * W + cx * CELL_W + x) as usize] =
                    mask[(y * CELL_W + x) as usize];
            }
        }
    }
    out
}

fn cell_mean(pixels: &[u8], cx: u32, cy: u32) -> f64 {
    let mut sum = 0_u32;
    for y in 0..CELL_H {
        for x in 0..CELL_W {
            sum += u32::from(pixels[((cy * CELL_H + y) * W + cx * CELL_W + x) as usize]);
        }
    }
    f64::from(sum) / f64::from(CELL_W * CELL_H)
}

/// Normalized cell-scale tone error: mean absolute difference of per-cell mean luminance. A
/// binary glyph mask cannot match per-pixel gray, so tone is judged at the scale the matcher
/// controls (cell coverage), not per pixel.
fn tone_error(reference: &[u8], reconstructed: &[u8]) -> f64 {
    let mut total = 0.0;
    for cy in 0..ROWS {
        for cx in 0..COLS {
            total += (cell_mean(reference, cx, cy) - cell_mean(reconstructed, cx, cy)).abs();
        }
    }
    total / (f64::from(COLS * ROWS) * 255.0)
}

/// Four-bin (0, 45, 90, 135 degrees) magnitude-weighted orientation histogram per cell.
fn cell_histograms(pixels: &[u8]) -> Vec<[f64; 4]> {
    let at = |x: i64, y: i64| {
        let x = x.clamp(0, i64::from(W) - 1) as usize;
        let y = y.clamp(0, i64::from(H) - 1) as usize;
        f64::from(pixels[y * W as usize + x]) / 255.0
    };
    let mut hist = vec![[0.0; 4]; (COLS * ROWS) as usize];
    for y in 0..i64::from(H) {
        for x in 0..i64::from(W) {
            let gx = at(x + 1, y - 1) + 2.0 * at(x + 1, y) + at(x + 1, y + 1)
                - at(x - 1, y - 1)
                - 2.0 * at(x - 1, y)
                - at(x - 1, y + 1);
            let gy = at(x - 1, y + 1) + 2.0 * at(x, y + 1) + at(x + 1, y + 1)
                - at(x - 1, y - 1)
                - 2.0 * at(x, y - 1)
                - at(x + 1, y - 1);
            let magnitude = gx.hypot(gy);
            if magnitude < 1.0e-9 {
                continue;
            }
            // Edge direction is perpendicular to the gradient; fold into [0, 180) degrees.
            let angle = (gy.atan2(gx).to_degrees() + 90.0).rem_euclid(180.0);
            let bin = ((angle + 22.5) / 45.0) as usize % 4;
            let cell = (y as u32 / CELL_H * COLS + x as u32 / CELL_W) as usize;
            hist[cell][bin] += magnitude;
        }
    }
    hist
}

/// Normalized cell-scale edge/orientation error in `[0, 1]`: summed per-cell L1 distance over
/// summed per-cell total edge energy of both rasters (0 when both are edge-free).
fn edge_error(reference: &[u8], reconstructed: &[u8]) -> f64 {
    let (a, b) = (cell_histograms(reference), cell_histograms(reconstructed));
    let (mut distance, mut energy) = (0.0, 0.0);
    for (ha, hb) in a.iter().zip(&b) {
        for bin in 0..4 {
            distance += (ha[bin] - hb[bin]).abs();
            energy += ha[bin] + hb[bin];
        }
    }
    if energy == 0.0 {
        0.0
    } else {
        distance / energy
    }
}

/// Largest normalized channel deviation of any cell color from the declared white/black palette.
fn palette_error(frame: &AsciiFrame) -> f64 {
    frame
        .cells()
        .iter()
        .map(|cell| {
            let fg = cell.fg_srgba8();
            let bg = cell.bg_srgba8();
            let d = (0..3)
                .map(|c| (255 - u16::from(fg[c])).max(u16::from(bg[c])))
                .max()
                .unwrap_or(0);
            f64::from(d) / 255.0
        })
        .fold(0.0, f64::max)
}

fn changed_fraction(a: &AsciiFrame, b: &AsciiFrame) -> f64 {
    let changed = a
        .cells()
        .iter()
        .zip(b.cells())
        .filter(|(x, y)| x.glyph() != y.glyph())
        .count();
    changed as f64 / a.cells().len() as f64
}

#[derive(Clone, Debug)]
struct StaticRecord {
    fixture: &'static str,
    mode: &'static str,
    fixture_digest: String,
    settings_digest: String,
    tone: f64,
    edge: f64,
    palette: f64,
    output_digest: String,
    micros: u128,
}

impl StaticRecord {
    /// Deterministic evidence line; excludes wall-clock cost.
    fn evidence_line(&self) -> String {
        format!(
            "{}|{}|fixture={}|settings={}|tone={:.6}|edge={:.6}|palette={:.6}|out={}",
            self.fixture,
            self.mode,
            self.fixture_digest,
            self.settings_digest,
            self.tone,
            self.edge,
            self.palette,
            self.output_digest
        )
    }

    fn objective(&self) -> f64 {
        0.5 * self.tone + 0.5 * self.edge
    }
}

fn frame_digest(frame: &AsciiFrame) -> String {
    let mut hasher = Sha256::new();
    for cell in frame.cells() {
        hasher.update(cell.glyph().to_le_bytes());
        hasher.update(cell.fg_srgba8());
        hasher.update(cell.bg_srgba8());
    }
    hex(&hasher.finalize())
}

fn default_weights() -> ReconstructionWeights {
    ReconstructionWeights::new(0.70, 0.20, 0.10, 0.0).expect("weights")
}

fn static_modes() -> [Mode; 5] {
    [
        Mode::Density,
        Mode::Structural(default_weights()),
        Mode::Contour,
        Mode::DitherOrdered,
        Mode::DitherErrorDiffusion,
    ]
}

fn run_static(table: &GlyphTable, corpus: &[Fixture], modes: &[Mode]) -> Vec<StaticRecord> {
    let mut records = Vec::new();
    for fixture in corpus {
        for &mode in modes {
            let start = Instant::now();
            let frame = convert(table, mode, fixture.format, &fixture.bytes, None);
            let micros = start.elapsed().as_micros().max(1);
            let rebuilt = reconstruct(table, &frame);
            records.push(StaticRecord {
                fixture: fixture.id,
                mode: mode.name(),
                fixture_digest: fixture.digest(),
                settings_digest: sha_hex(&format!(
                    "{};seed={}",
                    mode.settings_text(table),
                    fixture.seed
                )),
                tone: tone_error(&fixture.reference, &rebuilt),
                edge: edge_error(&fixture.reference, &rebuilt),
                palette: palette_error(&frame),
                output_digest: frame_digest(&frame),
                micros,
            });
        }
    }
    records
}

fn evidence_digest(records: &[StaticRecord]) -> String {
    sha_hex(
        &records
            .iter()
            .map(StaticRecord::evidence_line)
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

fn corpus_digest(corpus: &[Fixture]) -> String {
    sha_hex(
        &corpus
            .iter()
            .map(|f| format!("{}={}", f.id, f.digest()))
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

fn mean(values: impl Iterator<Item = f64>) -> f64 {
    let (sum, n) = values.fold((0.0, 0_u32), |(s, n), v| (s + v, n + 1));
    if n == 0 { 0.0 } else { sum / f64::from(n) }
}

// ---------------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------------

#[test]
fn corpus_is_generated_from_source_and_matches_the_checked_in_manifest() {
    let corpus = static_corpus();
    let manifest = include_str!("../../../fixtures/quality/manifest.json");
    println!("corpus_digest={}", corpus_digest(&corpus));
    for fixture in &corpus {
        println!("fixture {} {}", fixture.id, fixture.digest());
    }
    for sequence in sequences() {
        println!("sequence {} {}", sequence.id, sequence.digest());
    }
    for fixture in &corpus {
        assert!(
            manifest.contains(&format!("\"{}\"", fixture.id)),
            "{} missing from manifest",
            fixture.id
        );
        assert!(
            manifest.contains(&fixture.digest()),
            "{} digest differs from fixtures/quality/manifest.json: {}",
            fixture.id,
            fixture.digest()
        );
    }
    for sequence in sequences() {
        assert!(manifest.contains(&format!("\"{}\"", sequence.id)));
        assert_eq!(sequence.frames.len(), FRAMES);
        assert!(
            manifest.contains(&sequence.digest()),
            "{} digest differs from manifest: {}",
            sequence.id,
            sequence.digest()
        );
    }
    println!("corpus_digest={}", corpus_digest(&corpus));
    assert!(
        manifest.contains(&corpus_digest(&corpus)),
        "corpus digest differs from manifest: {}",
        corpus_digest(&corpus)
    );
}

#[test]
fn reproducible_metrics() {
    let table = table();
    let corpus = static_corpus();
    let modes = static_modes();
    let first = run_static(&table, &corpus, &modes);
    let second = run_static(&table, &corpus, &modes);
    assert_eq!(first.len(), corpus.len() * modes.len());
    for (a, b) in first.iter().zip(&second) {
        assert_eq!(
            (a.fixture, a.mode, &a.fixture_digest, &a.settings_digest),
            (b.fixture, b.mode, &b.fixture_digest, &b.settings_digest),
            "diagnostic keys and inputs must match"
        );
        for (x, y) in [(a.tone, b.tone), (a.edge, b.edge), (a.palette, b.palette)] {
            assert!(
                (x - y).abs() <= REPRODUCIBILITY_TOLERANCE,
                "{} {} metric drift {x} vs {y}",
                a.fixture,
                a.mode
            );
            assert!((0.0..=1.0).contains(&x), "metrics are normalized");
        }
        assert_eq!(a.output_digest, b.output_digest, "output hashes recorded");
    }
    assert_eq!(evidence_digest(&first), evidence_digest(&second));
    // Modes of one fixture share the fixture digest but never a settings digest.
    for chunk in first.chunks(modes.len()) {
        assert!(
            chunk
                .iter()
                .all(|r| r.fixture_digest == chunk[0].fixture_digest)
        );
        let mut settings: Vec<_> = chunk.iter().map(|r| &r.settings_digest).collect();
        settings.sort();
        settings.dedup();
        assert_eq!(settings.len(), modes.len());
    }
    println!(
        "environment: os={} arch={} package={} corpus={CORPUS_VERSION}",
        std::env::consts::OS,
        std::env::consts::ARCH,
        env!("CARGO_PKG_VERSION")
    );
    println!("corpus_digest={}", corpus_digest(&corpus));
    println!(
        "font: sha256={} raster={FONT_RASTER_SIZE} cell={CELL_W}x{CELL_H} baseline={FONT_BASELINE} glyphs={} table={}",
        hex(&Sha256::digest(complete_repertoire_font(None))),
        table.glyphs().len(),
        hex(table.fingerprint())
    );
    println!("evidence_digest={}", evidence_digest(&first));
    println!("fixture|mode|tone|edge|palette|micros(informational)");
    for r in &first {
        println!(
            "{}|{}|{:.4}|{:.4}|{:.4}|{}",
            r.fixture, r.mode, r.tone, r.edge, r.palette, r.micros
        );
    }
    for mode in static_modes() {
        let rows: Vec<_> = first.iter().filter(|r| r.mode == mode.name()).collect();
        let mut times: Vec<_> = rows.iter().map(|r| r.micros).collect();
        times.sort_unstable();
        println!(
            "mean {}: tone={:.4} edge={:.4} palette={:.4} median_micros_per_frame={}",
            mode.name(),
            mean(rows.iter().map(|r| r.tone)),
            mean(rows.iter().map(|r| r.edge)),
            mean(rows.iter().map(|r| r.palette)),
            times[times.len() / 2]
        );
    }
}

#[derive(Debug)]
struct TemporalRecord {
    sequence: &'static str,
    mode: String,
    churn: f64,
    motion: f64,
    recon_error: f64,
    cut_lag: Option<usize>,
}

fn run_sequence(
    table: &GlyphTable,
    sequence: &Sequence,
    mode: Option<Mode>,
    label: &str,
    reset_history_at_cut: bool,
) -> TemporalRecord {
    let mut frames: Vec<AsciiFrame> = Vec::new();
    for (index, pixels) in sequence.frames.iter().enumerate() {
        // `convert_structural` has no reset input: a caller that knows about a cut (the
        // TemporalReset::HardCut contract) must drop the previous frame itself.
        let previous = if reset_history_at_cut && sequence.cut_at == Some(index) {
            None
        } else {
            frames.last()
        };
        let frame = match mode {
            Some(m) => convert(table, m, Format::Gray, pixels, previous),
            // Frozen control: always re-emit the (deterministic) first-frame output.
            None => convert(
                table,
                Mode::Density,
                Format::Gray,
                &sequence.frames[0],
                None,
            ),
        };
        frames.push(frame);
    }
    let errors: Vec<f64> = frames
        .iter()
        .zip(&sequence.frames)
        .map(|(f, p)| tone_error(p, &reconstruct(table, f)))
        .collect();
    let churn = mean(frames.windows(2).map(|w| changed_fraction(&w[0], &w[1])));
    // Source motion context: mean absolute luminance change between adjacent source frames.
    let motion = mean(sequence.frames.windows(2).map(|w| tone_error(&w[0], &w[1])));
    // Scene-cut response lag: frames after the cut until at least half of the cells whose source
    // cell-mean moved by more than 10% of full scale (versus the last pre-cut frame) have emitted
    // a different glyph than the last pre-cut output. `None` means the output never responded.
    let cut_lag = sequence.cut_at.and_then(|cut| {
        let before = &sequence.frames[cut - 1];
        let moved: Vec<usize> = (0..(COLS * ROWS) as usize)
            .filter(|&cell| {
                let (cx, cy) = (cell as u32 % COLS, cell as u32 / COLS);
                (cell_mean(&sequence.frames[cut], cx, cy) - cell_mean(before, cx, cy)).abs()
                    > 0.1 * 255.0
            })
            .collect();
        assert!(!moved.is_empty(), "a cut must move source cells");
        (cut..frames.len())
            .find(|&i| {
                let changed = moved
                    .iter()
                    .filter(|&&c| {
                        frames[i].cells()[c].glyph() != frames[cut - 1].cells()[c].glyph()
                    })
                    .count();
                changed * 2 >= moved.len()
            })
            .map(|i| i - cut)
    });
    TemporalRecord {
        sequence: sequence.id,
        mode: label.to_string(),
        churn,
        motion,
        recon_error: mean(errors.iter().copied()),
        cut_lag,
    }
}

#[test]
fn temporal_controls() {
    let table = table();
    let weights = ReconstructionWeights::new(0.65, 0.20, 0.05, 0.10).expect("temporal weights");
    let mut records = Vec::new();
    let all = sequences();
    for sequence in &all {
        records.push(run_sequence(
            &table,
            sequence,
            None,
            "frozen-control",
            false,
        ));
        records.push(run_sequence(
            &table,
            sequence,
            Some(Mode::Density),
            "density",
            false,
        ));
        records.push(run_sequence(
            &table,
            sequence,
            Some(Mode::Structural(default_weights())),
            "structural",
            false,
        ));
        records.push(run_sequence(
            &table,
            sequence,
            Some(Mode::StructuralTemporal(weights)),
            "structural-temporal",
            true,
        ));
        records.push(run_sequence(
            &table,
            sequence,
            Some(Mode::StructuralTemporal(weights)),
            "structural-temporal-no-reset",
            false,
        ));
    }
    println!(
        "sequence|mode|changed_glyph_fraction|mean_abs_source_motion|recon_error|cut_lag_frames"
    );
    for r in &records {
        println!(
            "{}|{}|{:.4}|{:.4}|{:.4}|{}",
            r.sequence,
            r.mode,
            r.churn,
            r.motion,
            r.recon_error,
            r.cut_lag.map_or("never".to_string(), |l| l.to_string())
        );
    }
    let find = |seq: &str, mode: &str| {
        records
            .iter()
            .find(|r| r.sequence == seq && r.mode == mode)
            .expect("record")
    };
    // The frozen control has zero churn everywhere yet never responds to a cut and carries a high
    // reconstruction error: low churn alone is not a quality win.
    for sequence in &all {
        assert_eq!(find(sequence.id, "frozen-control").churn, 0.0);
    }
    let frozen_cut = find("video-hard-cut", "frozen-control");
    assert_eq!(
        frozen_cut.cut_lag, None,
        "frozen output never responds to a cut"
    );
    for mode in ["density", "structural", "structural-temporal"] {
        let live = find("video-hard-cut", mode);
        assert_eq!(live.cut_lag, Some(0), "{mode} responds on the cut frame");
    }
    // Control: temporal history carried across a cut without the caller's reset never responds.
    assert_eq!(
        find("video-hard-cut", "structural-temporal-no-reset").cut_lag,
        None
    );
    // Reconstruction error is reported next to churn, never replaced by it.
    assert!(
        find("video-hard-cut", "density").recon_error < frozen_cut.recon_error,
        "density beats the frozen control on reconstruction error"
    );
    // Density is stateless and explainable: its churn follows source change, so a static scene
    // with camera noise churns no more than fast motion.
    assert!(
        find("video-camera-noise", "density").churn
            <= find("video-fast-motion", "density").churn + 1.0e-12
    );
    println!(
        "cost context: {} glyphs per table; per-frame wall times are reported by reproducible_metrics",
        table.glyphs().len()
    );
}

fn tune(table: &GlyphTable, corpus: &[Fixture]) -> (f64, [f64; 3]) {
    let mut best: Option<(f64, [f64; 3])> = None;
    let steps: [f64; 3] = [0.0, 0.5, 1.0];
    for &recon in &steps {
        for &desc in &steps {
            let tone = 1.0 - recon - desc;
            if tone < -1.0e-9 {
                continue;
            }
            let tone = tone.max(0.0);
            let Ok(w) = ReconstructionWeights::new(recon, desc, tone, 0.0) else {
                continue;
            };
            let records = run_static(table, corpus, &[Mode::Structural(w)]);
            let objective = mean(records.iter().map(StaticRecord::objective));
            // Strictly better replaces; ties keep the first in stable enumeration order.
            if best.is_none_or(|(b, _)| objective < b - 1.0e-12) {
                best = Some((objective, [recon, desc, tone]));
            }
        }
    }
    best.expect("at least one candidate")
}

#[test]
fn tuned_weights_are_reproducible_and_promotion_is_rule_based() {
    let table = table();
    let corpus = static_corpus();
    let first = tune(&table, &corpus);
    let second = tune(&table, &corpus);
    assert_eq!(first, second, "tuning is reproducible");
    println!(
        "tuned structural weights recon={} descriptor={} tone={} objective={:.6}",
        first.1[0], first.1[1], first.1[2], first.0
    );

    let tuned = ReconstructionWeights::new(first.1[0], first.1[1], first.1[2], 0.0).expect("w");
    let records = run_static(&table, &corpus, &[Mode::Density, Mode::Structural(tuned)]);
    let (mut wins, mut losses, mut ties) = (Vec::new(), Vec::new(), 0);
    for fixture in &corpus {
        let objective = |mode: &str| {
            records
                .iter()
                .find(|r| r.fixture == fixture.id && r.mode == mode)
                .expect("record")
                .objective()
        };
        let delta = objective("density") - objective("structural");
        if delta > 1.0e-9 {
            wins.push((fixture.id, delta));
        } else if delta < -1.0e-9 {
            losses.push((fixture.id, -delta));
        } else {
            ties += 1;
        }
    }
    let mode_mean = |mode: &str| {
        mean(
            records
                .iter()
                .filter(|r| r.mode == mode)
                .map(StaticRecord::objective),
        )
    };
    let (density_mean, structural_mean) = (mode_mean("density"), mode_mean("structural"));
    println!("positives (structural better than density): {wins:?}");
    println!("regressions (structural worse than density): {losses:?}");
    println!("ties: {ties}");
    // Promotion rule: balanced-corpus mean improvement AND more wins than regressions. Cost is
    // reported by reproducible_metrics; the rule makes no universal perceptual claim.
    let promote = structural_mean < density_mean && wins.len() > losses.len();
    println!(
        "balanced-corpus objective density={density_mean:.6} structural={structural_mean:.6}; promotion verdict: {}",
        if promote {
            "criteria met on this synthetic corpus only"
        } else {
            "NOT promoted"
        }
    );
    assert_eq!(wins.len() + losses.len() + ties, corpus.len());
}
