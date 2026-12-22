//! APP-001: the incremental CPU presenter draws the presenter's pixels, redraws only changed
//! cells and reports exactly the damaged rectangles.

use std::sync::Arc;

use ascii_convert::{GlyphConfig, GlyphRepertoire, GlyphTable, build_glyph_table};
use ascii_core::{
    AsciiCell, AsciiFrame, Budget, BudgetKind, CancellationToken, Error, FrameMetadata,
    GlyphTableId, GridSize,
};
use ascii_render::{PixelRect, SoftwareCanvas, SoftwareGlyphs, rasterize_viewport};

#[allow(dead_code)]
#[path = "../examples/support/cell_font.rs"]
mod cell_font;

fn budget() -> Budget {
    Budget::new(64 * 1024 * 1024, 64 * 1024 * 1024, 1_000_000_000)
}

fn table() -> Arc<GlyphTable> {
    Arc::new(
        build_glyph_table(
            &cell_font::cell_font_v2(),
            &GlyphRepertoire::new(cell_font::CELL_FONT_V2_CHARACTERS).unwrap(),
            &GlyphConfig::new(13.0, 8, 16, 12).unwrap(),
            &budget(),
            &CancellationToken::new(),
        )
        .unwrap(),
    )
}

/// A deterministic xorshift generator, so failures reproduce.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn byte(&mut self) -> u8 {
        (self.next() >> 24) as u8
    }

    fn cell(&mut self, glyphs: u32) -> AsciiCell {
        let glyph = (self.next() % u64::from(glyphs)) as u32;
        // Mix opaque, translucent and transparent colors.
        let alpha = |rng: &mut Self| match rng.next() % 4 {
            0 => 0,
            1 => rng.byte(),
            _ => 255,
        };
        let fg = [self.byte(), self.byte(), self.byte(), alpha(self)];
        let bg = [self.byte(), self.byte(), self.byte(), alpha(self)];
        AsciiCell::new(glyph, fg, bg)
    }
}

fn frame(table: &GlyphTable, size: GridSize, cells: Vec<AsciiCell>) -> AsciiFrame {
    AsciiFrame::try_new(
        size,
        FrameMetadata::new(GlyphTableId::new(*table.fingerprint()), 1, 1, 0, 16_666),
        cells,
        table.glyphs().len() as u32,
        &budget(),
        &CancellationToken::new(),
    )
    .unwrap()
}

fn random_cells(rng: &mut Rng, table: &GlyphTable, size: GridSize) -> Vec<AsciiCell> {
    (0..size.cell_count())
        .map(|_| rng.cell(table.glyphs().len() as u32))
        .collect()
}

fn canvas(table: &Arc<GlyphTable>, width: u32, height: u32) -> SoftwareCanvas {
    let glyphs = Arc::new(
        SoftwareGlyphs::new(Arc::clone(table), &budget(), &CancellationToken::new()).unwrap(),
    );
    SoftwareCanvas::new(glyphs, width, height, &budget()).unwrap()
}

fn render(
    canvas: &mut SoftwareCanvas,
    frame: &AsciiFrame,
    preserve: bool,
    pixels: &mut [u32],
) -> Vec<PixelRect> {
    canvas
        .render(
            frame,
            preserve,
            pixels,
            &budget(),
            &CancellationToken::new(),
        )
        .unwrap()
        .to_vec()
}

/// Largest channel difference between BGRX pixels and the reference's RGBA bytes.
fn max_delta(pixels: &[u32], reference: &[u8]) -> u8 {
    pixels
        .iter()
        .zip(reference.as_chunks::<4>().0)
        .map(|(&pixel, rgba)| {
            assert_eq!(pixel >> 24, 0xFF, "every pixel is opaque");
            let bgr = [(pixel >> 16) as u8, (pixel >> 8) as u8, pixel as u8];
            (0..3).map(|c| bgr[c].abs_diff(rgba[c])).max().unwrap()
        })
        .max()
        .unwrap()
}

#[test]
fn full_draw_matches_the_viewport_reference_at_native_and_stretched_sizes() {
    let table = table();
    let mut rng = Rng(0x00C0_FFEE);
    let size = GridSize::new(23, 9);
    let source = frame(&table, size, random_cells(&mut rng, &table, size));
    // Native (8 x 16 cells), stretched, shrunk and odd sizes.
    for (width, height) in [(184, 144), (250, 170), (101, 77), (37, 400)] {
        let mut canvas = canvas(&table, width, height);
        let mut pixels = vec![0; canvas.pixel_count()];
        let damage = render(&mut canvas, &source, false, &mut pixels);
        assert_eq!(
            damage,
            [PixelRect {
                x: 0,
                y: 0,
                width,
                height
            }]
        );
        let reference = rasterize_viewport(
            &source,
            &table,
            width,
            height,
            &budget(),
            &CancellationToken::new(),
        )
        .unwrap();
        let delta = max_delta(&pixels, reference.pixels());
        assert!(delta <= 1, "{width}x{height}: channel delta {delta}");
    }
}

#[test]
fn incremental_draws_equal_full_draws_and_damage_covers_only_changed_rows() {
    let table = table();
    let mut rng = Rng(0x5EED_1234);
    let size = GridSize::new(31, 13);
    let (width, height) = (311, 227);
    let mut canvas = canvas(&table, width, height);
    let mut pixels = vec![0; canvas.pixel_count()];
    let mut cells = random_cells(&mut rng, &table, size);
    render(
        &mut canvas,
        &frame(&table, size, cells.clone()),
        true,
        &mut pixels,
    );

    for step in 0..40 {
        let before = pixels.clone();
        let changes = (rng.next() % 12) as usize;
        let mut changed_rows = std::collections::BTreeMap::<usize, (usize, usize)>::new();
        for _ in 0..changes {
            let index = (rng.next() % cells.len() as u64) as usize;
            let cell = rng.cell(table.glyphs().len() as u32);
            if cells[index] == cell {
                continue;
            }
            cells[index] = cell;
            let (row, column) = (index / 31, index % 31);
            let span = changed_rows.entry(row).or_insert((column, column));
            span.0 = span.0.min(column);
            span.1 = span.1.max(column);
        }
        let next = frame(&table, size, cells.clone());
        let damage = render(&mut canvas, &next, true, &mut pixels);
        assert_eq!(damage.len(), changed_rows.len(), "step {step}");

        let mut fresh = self::canvas(&table, width, height);
        let mut expected = vec![0; fresh.pixel_count()];
        render(&mut fresh, &next, true, &mut expected);
        assert_eq!(
            pixels, expected,
            "step {step}: incremental differs from full"
        );

        // Every changed pixel lies inside a reported rectangle.
        for (index, (&old, &new)) in before.iter().zip(&pixels).enumerate() {
            if old != new {
                let (x, y) = (
                    (index % width as usize) as u32,
                    (index / width as usize) as u32,
                );
                assert!(
                    damage.iter().any(|rect| x >= rect.x
                        && x < rect.x + rect.width
                        && y >= rect.y
                        && y < rect.y + rect.height),
                    "step {step}: pixel {x},{y} changed outside the damage"
                );
            }
        }
        // Rectangles stay inside the target.
        for rect in &damage {
            assert!(rect.width > 0 && rect.height > 0);
            assert!(rect.x + rect.width <= width && rect.y + rect.height <= height);
        }
    }
    // An unchanged frame damages nothing.
    let same = frame(&table, size, cells.clone());
    assert!(render(&mut canvas, &same, true, &mut pixels).is_empty());
    // Invalidation and an aspect-mode change redraw everything.
    canvas.invalidate();
    assert_eq!(render(&mut canvas, &same, true, &mut pixels).len(), 1);
    assert_eq!(render(&mut canvas, &same, false, &mut pixels).len(), 1);
}

#[test]
fn preserved_glyph_aspect_letterboxes_glyphs_inside_their_cells() {
    let table = table();
    let full_glyph = (0..table.glyphs().len())
        .max_by_key(|&index| {
            table.glyphs()[index]
                .mask()
                .iter()
                .filter(|&&value| value == 255)
                .count()
        })
        .unwrap() as u32;
    let size = GridSize::new(4, 2);
    let cell = AsciiCell::new(full_glyph, [255, 255, 255, 255], [0, 0, 0, 255]);
    let source = frame(&table, size, vec![cell; 8]);
    // Twice as wide as the native 32 x 32 grid: each 16-pixel cell holds an 8-pixel glyph.
    let mut canvas = canvas(&table, 64, 32);
    let mut pixels = vec![0; canvas.pixel_count()];
    render(&mut canvas, &source, true, &mut pixels);
    let row = pixels[8 * 64..9 * 64].to_vec();
    for (x, &pixel) in row.iter().enumerate() {
        let inside = (4..12).contains(&(x % 16));
        if !inside {
            assert_eq!(pixel, 0xFF00_0000, "x {x} is letterbox background");
        }
    }
    // Stretched without aspect preservation, the same glyph spans the whole cell width.
    render(&mut canvas, &source, false, &mut pixels);
    let stretched = &pixels[8 * 64..9 * 64];
    assert_ne!(row.as_slice(), stretched);
}

#[test]
fn invalid_frames_targets_and_budgets_are_refused_and_forget_the_contents() {
    let table = table();
    let mut rng = Rng(7);
    let size = GridSize::new(5, 3);
    let good = frame(&table, size, random_cells(&mut rng, &table, size));
    let mut canvas = canvas(&table, 40, 48);
    let mut pixels = vec![0; canvas.pixel_count()];
    render(&mut canvas, &good, false, &mut pixels);

    // A frame bound to another glyph table is rejected before any pixel is written.
    let foreign = AsciiFrame::try_new(
        size,
        FrameMetadata::new(GlyphTableId::new([9; 32]), 1, 1, 0, 16_666),
        good.cells().to_vec(),
        table.glyphs().len() as u32,
        &budget(),
        &CancellationToken::new(),
    )
    .unwrap();
    let before = pixels.clone();
    assert!(
        canvas
            .render(
                &foreign,
                false,
                &mut pixels,
                &budget(),
                &CancellationToken::new()
            )
            .is_err()
    );
    assert_eq!(pixels, before);
    // The failure forgot the contents: the next good frame redraws everything.
    assert_eq!(render(&mut canvas, &good, false, &mut pixels).len(), 1);

    // A buffer of the wrong size is refused.
    let mut short = vec![0; 10];
    assert!(
        canvas
            .render(
                &good,
                false,
                &mut short,
                &budget(),
                &CancellationToken::new()
            )
            .is_err()
    );

    // Cancellation is honoured.
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    canvas.invalidate();
    assert_eq!(
        canvas
            .render(&good, false, &mut pixels, &budget(), &cancelled)
            .unwrap_err(),
        Error::Cancelled
    );

    // Target size limits and the raster budget are checked before the host allocates.
    let glyphs = Arc::new(
        SoftwareGlyphs::new(Arc::clone(&table), &budget(), &CancellationToken::new()).unwrap(),
    );
    assert!(SoftwareCanvas::new(Arc::clone(&glyphs), 0, 10, &budget()).is_err());
    assert!(SoftwareCanvas::new(Arc::clone(&glyphs), 20_000, 10, &budget()).is_err());
    let tight = Budget::new(1 << 20, 1000, 1_000_000);
    assert_eq!(
        SoftwareCanvas::new(glyphs, 100, 100, &tight).unwrap_err(),
        Error::BudgetExceeded(BudgetKind::RasterBytes)
    );
    assert_eq!(
        SoftwareGlyphs::new(table, &tight, &CancellationToken::new()).unwrap_err(),
        Error::BudgetExceeded(BudgetKind::RasterBytes)
    );
}

#[test]
fn cached_palettes_stay_exact_across_repeated_and_overflowing_colour_pairs() {
    let table = table();
    let mut rng = Rng(0x0BAD_CAFE);
    // A one-colour scene (the common case) reuses one palette per glyph across frames.
    let size = GridSize::new(40, 12);
    let (width, height) = (320, 192);
    let mut canvas = canvas(&table, width, height);
    let mut pixels = vec![0; canvas.pixel_count()];
    let glyphs = table.glyphs().len() as u32;
    let fg = [255, 181, 71, 255];
    let bg = [12, 12, 12, 255];
    for step in 0..6 {
        let cells: Vec<AsciiCell> = (0..size.cell_count())
            .map(|_| AsciiCell::new((rng.next() % u64::from(glyphs)) as u32, fg, bg))
            .collect();
        let next = frame(&table, size, cells);
        render(&mut canvas, &next, false, &mut pixels);
        let reference = rasterize_viewport(
            &next,
            &table,
            width,
            height,
            &budget(),
            &CancellationToken::new(),
        )
        .unwrap();
        let delta = max_delta(&pixels, reference.pixels());
        assert!(delta <= 1, "one-colour step {step}: channel delta {delta}");
    }
    // Far more distinct colour pairs than the bounded cache holds: it starts over and every
    // frame still matches a fresh canvas exactly.
    let size = GridSize::new(120, 68);
    let (width, height) = (480, 272);
    let mut canvas = self::canvas(&table, width, height);
    let mut pixels = vec![0; canvas.pixel_count()];
    for step in 0..3 {
        let next = frame(&table, size, random_cells(&mut rng, &table, size));
        render(&mut canvas, &next, false, &mut pixels);
        let mut fresh = self::canvas(&table, width, height);
        let mut expected = vec![0; fresh.pixel_count()];
        render(&mut fresh, &next, false, &mut expected);
        assert_eq!(pixels, expected, "overflow step {step}");
    }
}
