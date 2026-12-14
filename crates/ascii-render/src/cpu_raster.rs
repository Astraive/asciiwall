//! Static CPU rasterization for diagnostics and explicit static fallback (RND-005).
//!
//! This draws one validated frame at one mask pixel per target pixel using the presenter's
//! visual contract (sRGB decode, coverage-modulated foreground composited premultiplied over a
//! premultiplied background, sRGB RGBA8 storage). It is intended for still output: there is no
//! promise that repeated CPU rasterization is cheap enough for animated software rendering.

use std::io::Write;

use ascii_convert::GlyphTable;
use ascii_core::{
    AsciiCell, AsciiFrame, Budget, BudgetKind, CancellationToken, Error, GlyphTableId,
    validate_frame,
};

use crate::png_export::PngExportError;

const POLL_INTERVAL: usize = 4096;

/// A still RGBA8 image in sRGB with premultiplied alpha, matching the GPU target contents.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StaticRaster {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

impl StaticRaster {
    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Tight row-major RGBA8 pixels.
    #[must_use]
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    /// Writes an sRGB RGBA8 PNG. Requires every pixel to be opaque, because the stored
    /// premultiplied alpha equals straight alpha only for opaque pixels.
    pub fn write_png(
        &self,
        output: impl Write,
        cancellation: &CancellationToken,
    ) -> Result<(), PngExportError> {
        if self
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .any(|pixel| pixel[3] != u8::MAX)
        {
            return Err(PngExportError::NonOpaqueBackground);
        }
        let mut encoder = png::Encoder::new(output, self.width, self.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
        encoder.set_compression(png::Compression::NoCompression);
        let mut writer = encoder.write_header()?;
        let mut stream = writer.stream_writer()?;
        let row_bytes = self.width as usize * 4;
        for row in self.pixels.chunks_exact(row_bytes) {
            if cancellation.is_cancelled() {
                return Err(Error::Cancelled.into());
            }
            stream.write_all(row).map_err(png::EncodingError::from)?;
        }
        stream.finish()?;
        writer.finish()?;
        Ok(())
    }
}

/// Rasterizes `frame` with `table` on the CPU.
///
/// The frame must be bound to `table`. Output bytes (`columns × cell_width × rows ×
/// cell_height × 4`) are charged to `max_raster_bytes`, and one unit per output pixel plus one
/// per cell to `max_work_units`, before allocation.
pub fn rasterize_static(
    frame: &AsciiFrame,
    table: &GlyphTable,
    budget: &Budget,
    cancellation: &CancellationToken,
) -> Result<StaticRaster, Error> {
    let glyph_count = u32::try_from(table.glyphs().len()).map_err(|_| Error::SizeOverflow)?;
    validate_frame(
        frame,
        GlyphTableId::new(*table.fingerprint()),
        glyph_count,
        budget,
        cancellation,
    )?;
    let (cell_width, cell_height) = (table.cell_width(), table.cell_height());
    let width = frame
        .size()
        .columns()
        .checked_mul(cell_width)
        .ok_or(Error::SizeOverflow)?;
    let height = frame
        .size()
        .rows()
        .checked_mul(cell_height)
        .ok_or(Error::SizeOverflow)?;
    let pixel_count = u64::from(width) * u64::from(height);
    let bytes = pixel_count.checked_mul(4).ok_or(Error::SizeOverflow)?;
    if bytes > budget.max_raster_bytes() {
        return Err(Error::BudgetExceeded(BudgetKind::RasterBytes));
    }
    let work = pixel_count
        .checked_add(frame.size().cell_count())
        .ok_or(Error::SizeOverflow)?;
    if work > budget.max_work_units() {
        return Err(Error::BudgetExceeded(BudgetKind::WorkUnits));
    }
    let byte_len = usize::try_from(bytes).map_err(|_| Error::SizeOverflow)?;
    let mut pixels = Vec::new();
    pixels
        .try_reserve_exact(byte_len)
        .map_err(|_| Error::AllocationFailed)?;
    pixels.resize(byte_len, 0);

    let columns = frame.size().columns() as usize;
    let (cell_width, cell_height) = (cell_width as usize, cell_height as usize);
    let row_bytes = width as usize * 4;
    let glyphs = table.glyphs();
    for (index, cell) in frame.cells().iter().enumerate() {
        if index % POLL_INTERVAL == 0 && cancellation.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let mask = glyphs[cell.glyph() as usize].mask();
        let origin_x = (index % columns) * cell_width;
        let origin_y = (index / columns) * cell_height;
        let palette = CellColors::new(*cell);
        for y in 0..cell_height {
            let row = (origin_y + y) * row_bytes;
            for x in 0..cell_width {
                let coverage = mask.get(y * cell_width + x).copied().unwrap_or(0);
                let offset = row + (origin_x + x) * 4;
                pixels[offset..offset + 4].copy_from_slice(&palette.pixel(coverage));
            }
        }
    }
    if cancellation.is_cancelled() {
        return Err(Error::Cancelled);
    }
    Ok(StaticRaster {
        width,
        height,
        pixels,
    })
}

struct CellColors {
    foreground: [f32; 3],
    foreground_alpha: f32,
    background: [f32; 3],
    background_alpha: f32,
}

impl CellColors {
    fn new(cell: AsciiCell) -> Self {
        let fg = cell.fg_srgba8();
        let bg = cell.bg_srgba8();
        let background_alpha = f32::from(bg[3]) / 255.0;
        // The background pass is stored in the sRGB target before glyphs are blended over it.
        let background = [0, 1, 2].map(|channel| {
            let stored = unorm(encode(
                decode(f32::from(bg[channel]) / 255.0) * background_alpha,
            ));
            decode(f32::from(stored) / 255.0)
        });
        Self {
            foreground: [0, 1, 2].map(|channel| decode(f32::from(fg[channel]) / 255.0)),
            foreground_alpha: f32::from(fg[3]) / 255.0,
            background,
            background_alpha,
        }
    }

    fn pixel(&self, coverage: u8) -> [u8; 4] {
        let alpha = self.foreground_alpha * f32::from(coverage) / 255.0;
        let mut out = [0; 4];
        for channel in 0..3 {
            out[channel] = unorm(encode(
                self.foreground[channel] * alpha + self.background[channel] * (1.0 - alpha),
            ));
        }
        out[3] = unorm(alpha + self.background_alpha * (1.0 - alpha));
        out
    }
}

fn decode(value: f32) -> f32 {
    if value <= 0.04045 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

fn encode(value: f32) -> f32 {
    if value <= 0.003_130_8 {
        value * 12.92
    } else {
        1.055 * value.powf(1.0 / 2.4) - 0.055
    }
}

fn unorm(value: f32) -> u8 {
    // Clamped to [0, 255] before conversion.
    (value.clamp(0.0, 1.0) * 255.0).round() as u8
}
