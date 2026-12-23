//! Incremental CPU presentation of animated frames for the resident wallpaper (APP-001).
//!
//! The always-on daemon cannot afford a GPU swapchain: on the reference machine a Vulkan or
//! Direct3D 12 swapchain for one 1080p output commits 60 to 75 MB of driver memory before the
//! first frame (docs/quality/daemon-efficiency.md). [`SoftwareCanvas`] draws the same pixels as
//! the wgpu presenter into a host-owned 32-bit BGRX buffer instead, and redraws only the cells
//! that changed since the last frame, so the host copies only damaged rectangles to the window.
//!
//! The pixel model is the presenter's (`presenter.wgsl`, revision `ascii-presenter-4`, integer
//! texture loads):
//!
//! - The grid is stretched uniformly over the target; a pixel belongs to the cell containing its
//!   centre, and samples the glyph mask with nearest filtering at its position inside the cell,
//!   optionally fitted to preserve the glyph aspect ratio (pixels outside the fitted glyph show
//!   only the background).
//! - The background pass stores `encode(linear(bg) * bg_alpha)` in the sRGB target; the glyph
//!   pass composites `linear(fg)` with alpha `fg_alpha * coverage` over the decoded stored
//!   background and encodes once ([`crate::COLOR_POLICY`]).
//! - The target is presented opaque, so stored alpha is not shown and every written pixel has an
//!   alpha byte of 255.
//!
//! The transfer function is evaluated through lookup tables (exact decode of 8-bit values, a
//! 16,384-entry encode table), which keeps every channel within one 8-bit step of
//! [`crate::rasterize_viewport`].
//!
//! Glyph masks are prepared once per glyph table in [`SoftwareGlyphs`] and shared by every
//! canvas, the software counterpart of one glyph atlas per adapter shared across outputs.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::{Arc, OnceLock};

use ascii_convert::GlyphTable;
use ascii_core::{
    AsciiCell, AsciiFrame, Budget, BudgetKind, CancellationToken, Error, GlyphTableId, GridSize,
    MalformedReason, validate_frame,
};

use crate::layout::MAX_TARGET_EXTENT;

/// Mask position of a target pixel that lies outside the fitted glyph: only the background.
const OUTSIDE: u16 = u16::MAX;
/// Entries of the linear-to-sRGB encode table.
const ENCODE_STEPS: usize = 1 << 14;
/// Cells drawn between cancellation checks.
const POLL_INTERVAL: usize = 4096;
/// An opaque pixel's alpha byte in the BGRX target.
const OPAQUE: u32 = 0xFF00_0000;
/// Composited colours the tile cache keeps (4 bytes each, 512 KiB) before it starts over.
const TILE_CACHE_COLORS: usize = 128 * 1024;

/// One glyph mask reduced to its distinct coverage values.
#[derive(Debug)]
struct PreparedGlyph {
    /// The distinct coverage values of the mask, in first-seen order.
    levels: Vec<u8>,
    /// Per mask pixel, the index of its coverage in `levels`.
    indices: Box<[u8]>,
    /// The mask has no coverage at all, such as a space.
    blank: bool,
}

/// Glyph masks prepared once per glyph table for CPU presentation and shared by every canvas.
#[derive(Debug)]
pub struct SoftwareGlyphs {
    table: Arc<GlyphTable>,
    glyphs: Vec<PreparedGlyph>,
}

impl SoftwareGlyphs {
    /// Prepares every glyph of `table`. The prepared index masks (one byte per mask pixel) are
    /// charged to `max_raster_bytes` before allocation.
    ///
    /// # Errors
    ///
    /// Returns a budget, allocation, malformed-table or cancellation error.
    pub fn new(
        table: Arc<GlyphTable>,
        budget: &Budget,
        cancellation: &CancellationToken,
    ) -> Result<Self, Error> {
        let mask_len = usize::try_from(
            u64::from(table.cell_width())
                .checked_mul(u64::from(table.cell_height()))
                .ok_or(Error::SizeOverflow)?,
        )
        .map_err(|_| Error::SizeOverflow)?;
        if mask_len == 0 || table.glyphs().is_empty() {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        let total = u64::try_from(mask_len)
            .ok()
            .and_then(|len| len.checked_mul(u64::try_from(table.glyphs().len()).ok()?))
            .ok_or(Error::SizeOverflow)?;
        if total > budget.max_raster_bytes() {
            return Err(Error::BudgetExceeded(BudgetKind::RasterBytes));
        }
        let mut glyphs = Vec::new();
        glyphs
            .try_reserve_exact(table.glyphs().len())
            .map_err(|_| Error::AllocationFailed)?;
        for record in table.glyphs() {
            if cancellation.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let mask = record.mask();
            if mask.len() != mask_len {
                return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
            }
            // A u8 mask has at most 256 distinct values, so every index fits a u8.
            let mut slot: [Option<u8>; 256] = [None; 256];
            let mut levels = Vec::new();
            let mut indices = Vec::new();
            indices
                .try_reserve_exact(mask_len)
                .map_err(|_| Error::AllocationFailed)?;
            for &coverage in mask {
                let index = match slot[usize::from(coverage)] {
                    Some(index) => index,
                    None => {
                        let index = u8::try_from(levels.len()).map_err(|_| Error::SizeOverflow)?;
                        levels.push(coverage);
                        slot[usize::from(coverage)] = Some(index);
                        index
                    }
                };
                indices.push(index);
            }
            let blank = levels.iter().all(|&coverage| coverage == 0);
            glyphs.push(PreparedGlyph {
                levels,
                indices: indices.into_boxed_slice(),
                blank,
            });
        }
        Ok(Self { table, glyphs })
    }

    /// The glyph table these masks were prepared from.
    #[must_use]
    pub fn table(&self) -> &Arc<GlyphTable> {
        &self.table
    }
}

/// A damaged rectangle of a canvas, in target pixels.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PixelRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Where each target pixel lands for one grid size and aspect mode.
#[derive(Debug)]
struct CanvasLayout {
    size: GridSize,
    preserve_glyph_aspect: bool,
    /// First target column of every grid column, plus the target width.
    column_starts: Vec<u32>,
    /// First target row of every grid row, plus the target height.
    row_starts: Vec<u32>,
    /// Mask column sampled by every target column, or the cell width (one past the last mask
    /// column) for a pixel outside the fitted glyph.
    column_masks: Vec<u16>,
    /// Mask row sampled by every target row, or [`OUTSIDE`].
    row_masks: Vec<u16>,
    /// Per grid column, which distinct target-column sampling pattern its pixels use; cells
    /// with the same pattern (and glyph and colours) have identical pixels.
    column_variants: Vec<u32>,
    /// Per grid row, which distinct target-row sampling pattern its pixels use.
    row_variants: Vec<u32>,
}

/// An incremental CPU presenter for one target of a fixed pixel size.
#[derive(Debug)]
pub struct SoftwareCanvas {
    glyphs: Arc<SoftwareGlyphs>,
    width: u32,
    height: u32,
    layout: Option<CanvasLayout>,
    /// The cells whose pixels the target currently holds; empty when nothing valid is drawn.
    drawn: Vec<AsciiCell>,
    tiles: TileCache,
    damage: Vec<PixelRect>,
}

/// Identity of a pre-scaled cell tile: glyph, foreground, background and the column and row
/// sampling variants of the cell's position.
type TileKey = (u32, [u8; 4], [u8; 4], u32, u32);

/// Cells drawn in target pixels, reused across cells and frames. Scenes draw few colour pairs
/// (often one) and a uniformly stretched grid repeats few sampling patterns, so most cells are a
/// copy of a cached tile, row by row, instead of a per-pixel mask lookup. The cache is bounded
/// and starts over when full.
#[derive(Debug, Default)]
struct TileCache {
    /// Pixels of every cached tile, back to back, row-major.
    pixels: Vec<u32>,
    /// Where each cached tile starts in `pixels`.
    index: HashMap<TileKey, usize, BuildHasherDefault<TileHasher>>,
    /// Composited colour of every coverage level (scratch, reused).
    levels: Vec<u32>,
}

/// A multiply-rotate hasher for the tile index, looked up once per drawn cell. Keys are cell
/// contents a scene produces, never attacker-chosen network input, and the cache is bounded, so a
/// collision-resistant hasher buys nothing here.
#[derive(Debug, Default)]
struct TileHasher(u64);

impl Hasher for TileHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.write_u64(u64::from(byte));
        }
    }

    fn write_u32(&mut self, value: u32) {
        self.write_u64(u64::from(value));
    }

    fn write_u64(&mut self, value: u64) {
        self.0 = (self.0.rotate_left(5) ^ value).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }

    fn write_usize(&mut self, value: usize) {
        self.write_u64(value as u64);
    }
}

impl TileCache {
    fn clear(&mut self) {
        self.pixels.clear();
        self.index.clear();
    }

    /// The `columns.len() x rows.len()` tile of `glyph` drawn with the cell's foreground over
    /// `stored` (the encoded premultiplied background), built on first use. `columns` holds the
    /// mask column of each target column (`cell_width` outside the fitted glyph) and `rows` the
    /// mask row of each target row ([`OUTSIDE`] outside it).
    fn tile(
        &mut self,
        key: TileKey,
        glyph: &PreparedGlyph,
        stored: [u8; 3],
        cell_width: usize,
        (columns, rows): (&[u16], &[u16]),
    ) -> &[u32] {
        let len = columns.len() * rows.len();
        let start = match self.index.get(&key) {
            Some(&start) => start,
            None => {
                if self.pixels.len() + len > TILE_CACHE_COLORS {
                    self.clear();
                }
                let start = self.pixels.len();
                self.levels.clear();
                composite_levels(glyph, key.1, stored, &mut self.levels);
                let background = pack(stored);
                for &mask_row in rows {
                    if mask_row == OUTSIDE {
                        self.pixels
                            .extend(std::iter::repeat_n(background, columns.len()));
                        continue;
                    }
                    let indices =
                        &glyph.indices[usize::from(mask_row) * cell_width..][..cell_width];
                    self.pixels.extend(columns.iter().map(|&mask_column| {
                        indices
                            .get(usize::from(mask_column))
                            .map_or(background, |&level| self.levels[usize::from(level)])
                    }));
                }
                self.index.insert(key, start);
                start
            }
        };
        &self.pixels[start..start + len]
    }
}

impl SoftwareCanvas {
    /// Creates a canvas for a `width x height` target. The target's 4-byte pixels are charged to
    /// `max_raster_bytes`; the host allocates them.
    ///
    /// # Errors
    ///
    /// Returns a malformed-size, budget or size-overflow error.
    pub fn new(
        glyphs: Arc<SoftwareGlyphs>,
        width: u32,
        height: u32,
        budget: &Budget,
    ) -> Result<Self, Error> {
        if width == 0 || height == 0 {
            return Err(Error::Malformed(MalformedReason::EmptyDimensions));
        }
        if width > MAX_TARGET_EXTENT || height > MAX_TARGET_EXTENT {
            return Err(Error::SizeOverflow);
        }
        let bytes = u64::from(width) * u64::from(height) * 4;
        if bytes > budget.max_raster_bytes() {
            return Err(Error::BudgetExceeded(BudgetKind::RasterBytes));
        }
        Ok(Self {
            glyphs,
            width,
            height,
            layout: None,
            drawn: Vec::new(),
            tiles: TileCache::default(),
            damage: Vec::new(),
        })
    }

    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Pixels in the target, the length a host buffer must have.
    #[must_use]
    pub fn pixel_count(&self) -> usize {
        self.width as usize * self.height as usize
    }

    /// Forgets what the target holds, so the next [`Self::render`] redraws every cell.
    pub fn invalidate(&mut self) {
        self.drawn.clear();
    }

    /// Draws `frame` into `pixels` (row-major BGRX, `width` pixels per row) and returns the
    /// damaged rectangles: every cell whose contents changed since the last successful call, or
    /// the whole target after creation, [`Self::invalidate`] or a grid-size change. An empty
    /// result means the target already shows `frame`.
    ///
    /// The frame is validated against the glyph table first. On any error the canvas forgets
    /// its contents, so a failed draw is never mistaken for a presented one.
    ///
    /// # Errors
    ///
    /// Returns a validation, budget, allocation or cancellation error, or a malformed-size
    /// error when `pixels` does not match the target.
    pub fn render(
        &mut self,
        frame: &AsciiFrame,
        preserve_glyph_aspect: bool,
        pixels: &mut [u32],
        budget: &Budget,
        cancellation: &CancellationToken,
    ) -> Result<&[PixelRect], Error> {
        let result = self.render_inner(frame, preserve_glyph_aspect, pixels, budget, cancellation);
        if result.is_err() {
            self.drawn.clear();
            self.damage.clear();
        }
        result?;
        Ok(&self.damage)
    }

    fn render_inner(
        &mut self,
        frame: &AsciiFrame,
        preserve_glyph_aspect: bool,
        pixels: &mut [u32],
        budget: &Budget,
        cancellation: &CancellationToken,
    ) -> Result<(), Error> {
        self.damage.clear();
        let table = Arc::clone(&self.glyphs.table);
        let glyph_count = u32::try_from(table.glyphs().len()).map_err(|_| Error::SizeOverflow)?;
        validate_frame(
            frame,
            GlyphTableId::new(*table.fingerprint()),
            glyph_count,
            budget,
            cancellation,
        )?;
        if pixels.len() != self.pixel_count() {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        let cells = frame.cells();
        if !self.layout.as_ref().is_some_and(|layout| {
            layout.size == frame.size() && layout.preserve_glyph_aspect == preserve_glyph_aspect
        }) {
            self.drawn.clear();
            // Tiles are keyed by the old layout's sampling variants.
            self.tiles.clear();
            self.layout = Some(CanvasLayout::new(
                frame.size(),
                preserve_glyph_aspect,
                (table.cell_width(), table.cell_height()),
                (self.width, self.height),
            )?);
        }
        let full = self.drawn.len() != cells.len();
        if full {
            self.drawn.clear();
            self.drawn
                .try_reserve_exact(cells.len())
                .map_err(|_| Error::AllocationFailed)?;
        }
        let layout = self.layout.as_ref().expect("layout was just ensured");
        let columns = frame.size().columns() as usize;
        let cell_width = table.cell_width() as usize;
        let mut drawn_cells = 0usize;
        for (row, row_cells) in cells.chunks_exact(columns).enumerate() {
            let mut changed: Option<(usize, usize)> = None;
            for (column, &cell) in row_cells.iter().enumerate() {
                let index = row * columns + column;
                if !full && self.drawn[index] == cell {
                    continue;
                }
                if drawn_cells.is_multiple_of(POLL_INTERVAL) && cancellation.is_cancelled() {
                    return Err(Error::Cancelled);
                }
                drawn_cells += 1;
                draw_cell(
                    &self.glyphs.glyphs[cell.glyph() as usize],
                    cell,
                    layout,
                    (column, row),
                    cell_width,
                    self.width as usize,
                    &mut self.tiles,
                    pixels,
                );
                changed = Some(changed.map_or((column, column), |(first, _)| (first, column)));
            }
            if let Some((first, last)) = changed.filter(|_| !full) {
                let x = layout.column_starts[first];
                let y = layout.row_starts[row];
                self.damage.push(PixelRect {
                    x,
                    y,
                    width: layout.column_starts[last + 1] - x,
                    height: layout.row_starts[row + 1] - y,
                });
            }
        }
        if full {
            self.drawn.extend_from_slice(cells);
            self.damage.push(PixelRect {
                x: 0,
                y: 0,
                width: self.width,
                height: self.height,
            });
        } else {
            self.drawn.copy_from_slice(cells);
        }
        Ok(())
    }
}

impl CanvasLayout {
    fn new(
        size: GridSize,
        preserve_glyph_aspect: bool,
        cell: (u32, u32),
        target: (u32, u32),
    ) -> Result<Self, Error> {
        let (columns, rows) = (size.columns(), size.rows());
        if columns == 0 || rows == 0 {
            return Err(Error::Malformed(MalformedReason::EmptyDimensions));
        }
        // The presenter's glyph fit (renderer.rs), computed in f64 and handed to WGSL as f32.
        let scale = if preserve_glyph_aspect {
            let horizontal = f64::from(target.0) / (f64::from(columns) * f64::from(cell.0));
            let vertical = f64::from(target.1) / (f64::from(rows) * f64::from(cell.1));
            let fit = horizontal.min(vertical);
            [
                f64::from((horizontal / fit) as f32),
                f64::from((vertical / fit) as f32),
            ]
        } else {
            [1.0; 2]
        };
        let (column_starts, mut column_masks) = axis(columns, target.0, cell.0, scale[0])?;
        // `axis` bounds the cell width to at most OUTSIDE, so it fits a u16.
        let outside_column = cell.0 as u16;
        for mask in &mut column_masks {
            if *mask == OUTSIDE {
                *mask = outside_column;
            }
        }
        let (row_starts, row_masks) = axis(rows, target.1, cell.1, scale[1])?;
        let column_variants = variants(&column_starts, &column_masks)?;
        let row_variants = variants(&row_starts, &row_masks)?;
        Ok(Self {
            size,
            preserve_glyph_aspect,
            column_starts,
            row_starts,
            column_masks,
            row_masks,
            column_variants,
            row_variants,
        })
    }
}

/// Numbers the distinct sampling patterns of the cells along one axis (`starts` as from
/// [`axis`]): a uniform stretch repeats a few patterns, so cells share pre-scaled tiles.
fn variants(starts: &[u32], masks: &[u16]) -> Result<Vec<u32>, Error> {
    let mut seen: HashMap<&[u16], u32> = HashMap::new();
    let mut variants = Vec::new();
    variants
        .try_reserve_exact(starts.len().saturating_sub(1))
        .map_err(|_| Error::AllocationFailed)?;
    for span in starts.windows(2) {
        let pattern = &masks[span[0] as usize..span[1] as usize];
        let next = u32::try_from(seen.len()).map_err(|_| Error::SizeOverflow)?;
        variants.push(*seen.entry(pattern).or_insert(next));
    }
    Ok(variants)
}

/// Maps `extent` target pixels onto `count` cells of `cell_extent` mask pixels: the first pixel
/// of every cell (plus `extent`) and the mask position of every pixel.
fn axis(
    count: u32,
    extent: u32,
    cell_extent: u32,
    scale: f64,
) -> Result<(Vec<u32>, Vec<u16>), Error> {
    if cell_extent == 0 || cell_extent > u32::from(OUTSIDE) {
        return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
    }
    let mut starts = Vec::new();
    starts
        .try_reserve_exact(count as usize + 1)
        .map_err(|_| Error::AllocationFailed)?;
    let mut masks = Vec::new();
    masks
        .try_reserve_exact(extent as usize)
        .map_err(|_| Error::AllocationFailed)?;
    let (count_wide, extent_wide) = (u64::from(count), u64::from(extent));
    let mut next_cell = 0u64;
    for pixel in 0..extent {
        // The pixel centre (pixel + 0.5) / extent, in cell units; exact in integers.
        let numerator = (2 * u64::from(pixel) + 1) * count_wide;
        let cell = numerator / (2 * extent_wide);
        while next_cell <= cell {
            starts.push(pixel);
            next_cell += 1;
        }
        let local = (numerator - cell * 2 * extent_wide) as f64 / (2 * extent_wide) as f64;
        let fitted = (local - 0.5) * scale + 0.5;
        masks.push(if (0.0..1.0).contains(&fitted) {
            ((fitted * f64::from(cell_extent)) as u32).min(cell_extent - 1) as u16
        } else {
            OUTSIDE
        });
    }
    // A grid with more cells than pixels leaves trailing cells without pixels.
    while starts.len() <= count as usize {
        starts.push(extent);
    }
    Ok((starts, masks))
}

#[allow(clippy::too_many_arguments)]
fn draw_cell(
    glyph: &PreparedGlyph,
    cell: AsciiCell,
    layout: &CanvasLayout,
    (column, row): (usize, usize),
    cell_width: usize,
    stride: usize,
    tiles: &mut TileCache,
    pixels: &mut [u32],
) {
    let x_range = layout.column_starts[column] as usize..layout.column_starts[column + 1] as usize;
    let y_range = layout.row_starts[row] as usize..layout.row_starts[row + 1] as usize;
    if x_range.is_empty() || y_range.is_empty() {
        return;
    }
    let decode = decode_table();
    let encode = encode_table();
    let fg = cell.fg_srgba8();
    let bg = cell.bg_srgba8();
    // Background pass: premultiplied linear background stored in the 8-bit sRGB target.
    let background_alpha = f32::from(bg[3]) / 255.0;
    let stored = [0, 1, 2]
        .map(|channel| encode_unorm(encode, decode[usize::from(bg[channel])] * background_alpha));
    let background = pack(stored);
    if glyph.blank || fg[3] == 0 {
        for y in y_range {
            pixels[y * stride + x_range.start..y * stride + x_range.end].fill(background);
        }
        return;
    }
    let key = (
        cell.glyph(),
        fg,
        bg,
        layout.column_variants[column],
        layout.row_variants[row],
    );
    let width = x_range.len();
    let tile = tiles.tile(
        key,
        glyph,
        stored,
        cell_width,
        (
            &layout.column_masks[x_range.clone()],
            &layout.row_masks[y_range.clone()],
        ),
    );
    for (y, tile_row) in y_range.zip(tile.chunks_exact(width)) {
        pixels[y * stride + x_range.start..y * stride + x_range.end].copy_from_slice(tile_row);
    }
}

/// Appends the composited colour of every coverage level of `glyph`: `fg` with alpha
/// `fg_alpha * coverage` over `stored`, the encoded premultiplied background, encoded once.
fn composite_levels(glyph: &PreparedGlyph, fg: [u8; 4], stored: [u8; 3], colors: &mut Vec<u32>) {
    let decode = decode_table();
    let encode = encode_table();
    let background = pack(stored);
    let stored_linear = stored.map(|value| decode[usize::from(value)]);
    let foreground = [0, 1, 2].map(|channel| decode[usize::from(fg[channel])]);
    let foreground_alpha = f32::from(fg[3]) / 255.0;
    colors.extend(glyph.levels.iter().map(|&coverage| {
        if coverage == 0 {
            return background;
        }
        let alpha = foreground_alpha * f32::from(coverage) / 255.0;
        pack([0, 1, 2].map(|channel| {
            encode_unorm(
                encode,
                foreground[channel] * alpha + stored_linear[channel] * (1.0 - alpha),
            )
        }))
    }));
}

const fn pack([red, green, blue]: [u8; 3]) -> u32 {
    OPAQUE | (red as u32) << 16 | (green as u32) << 8 | blue as u32
}

fn encode_unorm(table: &[u8], linear: f32) -> u8 {
    // The clamp bounds the index to the table.
    table[(linear.clamp(0.0, 1.0) * (ENCODE_STEPS - 1) as f32 + 0.5) as usize]
}

fn decode_table() -> &'static [f32; 256] {
    static TABLE: OnceLock<[f32; 256]> = OnceLock::new();
    TABLE.get_or_init(|| std::array::from_fn(|value| crate::srgb_to_linear(value as f32 / 255.0)))
}

fn encode_table() -> &'static [u8] {
    static TABLE: OnceLock<Box<[u8]>> = OnceLock::new();
    TABLE.get_or_init(|| {
        (0..ENCODE_STEPS)
            .map(|step| {
                let linear = step as f32 / (ENCODE_STEPS - 1) as f32;
                (crate::linear_to_srgb(linear).clamp(0.0, 1.0) * 255.0).round() as u8
            })
            .collect()
    })
}
