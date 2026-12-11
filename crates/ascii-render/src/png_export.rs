//! Preflight and scanline encoding for offscreen density exports.

use std::io::Write;

use ascii_core::{Budget, BudgetKind, CancellationToken, Error as CoreError};

use crate::renderer::Error;

const CHUNK_BYTES: usize = 4096;
// png 0.18.0's NoCompression stream uses flate2's 32 KiB output buffer and the
// locked miniz_oxide backend's fixed compressor storage (dictionary, Huffman tables,
// and LZ/output buffers). Charge a conservative bound, separately from PNG rows/chunks.
const DEFLATE_SCRATCH_BYTES: u64 = 512 * 1024;

/// Failures while rendering or writing a PNG export.
#[derive(Debug)]
pub enum PngExportError {
    /// The frame or device limits prevented rendering.
    Render(Error),
    /// This export requires an opaque background in every cell.
    NonOpaqueBackground,
    /// The renderer's host or wgpu error callback reported loss of the device.
    DeviceLost,
    /// An uncaptured wgpu validation or other device error interrupted export.
    DeviceFailure,
    /// The rendered pixels could not be mapped for CPU reads.
    Readback,
    /// The PNG encoder or supplied output stream failed.
    Encode(png::EncodingError),
}

impl From<Error> for PngExportError {
    fn from(error: Error) -> Self {
        Self::Render(error)
    }
}

impl From<CoreError> for PngExportError {
    fn from(error: CoreError) -> Self {
        Self::Render(error.into())
    }
}

impl From<png::EncodingError> for PngExportError {
    fn from(error: png::EncodingError) -> Self {
        Self::Encode(error)
    }
}

impl std::fmt::Display for PngExportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Render(error) => write!(f, "{error}"),
            Self::NonOpaqueBackground => f.write_str("PNG export requires opaque cell backgrounds"),
            Self::DeviceLost => f.write_str("PNG export device was lost"),
            Self::DeviceFailure => f.write_str("PNG export device reported an uncaptured error"),
            Self::Readback => f.write_str("could not map PNG export pixels"),
            Self::Encode(error) => write!(f, "PNG encoding failed: {error}"),
        }
    }
}

impl std::error::Error for PngExportError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Render(error) => Some(error),
            Self::Encode(error) => Some(error),
            _ => None,
        }
    }
}

pub(crate) struct ExportLayout {
    pub(crate) extent: wgpu::Extent3d,
    pub(crate) row_pitch: u32,
    pub(crate) readback_bytes: u64,
    pub(crate) render_budget: Budget,
    row_bytes: usize,
}

impl ExportLayout {
    pub(crate) fn new(
        width: u32,
        height: u32,
        cells: u64,
        limits: &wgpu::Limits,
        budget: Budget,
    ) -> Result<Self, Error> {
        if width == 0 || height == 0 {
            return Err(CoreError::Malformed(ascii_core::MalformedReason::EmptyDimensions).into());
        }
        let max_dim = limits.max_texture_dimension_2d.min(i32::MAX as u32);
        if width > max_dim || height > max_dim {
            return Err(Error::DeviceLimit("PNG texture dimensions"));
        }

        let row_bytes = u64::from(width) * 4;
        let align = u64::from(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let row_pitch = row_bytes.div_ceil(align) * align;
        let row_pitch_u32 = u32::try_from(row_pitch).map_err(|_| CoreError::SizeOverflow)?;
        let readback_bytes = row_pitch
            .checked_mul(u64::from(height))
            .ok_or(CoreError::SizeOverflow)?;
        let _ = isize::try_from(readback_bytes).map_err(|_| CoreError::SizeOverflow)?;
        if readback_bytes > limits.max_buffer_size {
            return Err(Error::DeviceLimit("PNG readback buffer"));
        }
        // The linear footprint of the RGBA8 attachment, the full padded readback,
        // and the encoder's three tight scanlines and fixed scratch are all charged.
        let texture_bytes = row_bytes * u64::from(height);
        let codec_bytes = row_bytes * 3 + CHUNK_BYTES as u64 + DEFLATE_SCRATCH_BYTES;
        let raster = texture_bytes
            .checked_add(readback_bytes)
            .and_then(|bytes| bytes.checked_add(codec_bytes))
            .ok_or(CoreError::SizeOverflow)?;
        let raster_left = budget
            .max_raster_bytes()
            .checked_sub(raster)
            .ok_or(CoreError::BudgetExceeded(BudgetKind::RasterBytes))?;
        let scanline_bytes = texture_bytes
            .checked_add(u64::from(height))
            .ok_or(CoreError::SizeOverflow)?;
        // Account for opaque-background validation, staging initialization/copy,
        // codec scratch initialization, and linear filtering/encoding of each row.
        let work = readback_bytes
            .checked_mul(2)
            .and_then(|work| work.checked_add(codec_bytes))
            .and_then(|work| work.checked_add(cells))
            .and_then(|work| work.checked_add(scanline_bytes.checked_mul(8)?))
            .ok_or(CoreError::SizeOverflow)?;
        let work_left = budget
            .max_work_units()
            .checked_sub(work)
            .ok_or(CoreError::BudgetExceeded(BudgetKind::WorkUnits))?;

        Ok(Self {
            extent: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            row_pitch: row_pitch_u32,
            readback_bytes,
            render_budget: Budget::new(budget.max_frame_bytes(), raster_left, work_left),
            row_bytes: row_bytes as usize,
        })
    }

    pub(crate) fn encode(
        &self,
        mapped: &[u8],
        output: impl Write,
        cancellation: &CancellationToken,
    ) -> Result<(), PngExportError> {
        let mut encoder = png::Encoder::new(output, self.extent.width, self.extent.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
        encoder.set_compression(png::Compression::NoCompression);
        let mut writer = encoder.write_header()?;
        let mut stream = writer.stream_writer_with_size(CHUNK_BYTES)?;
        for row in mapped.chunks_exact(self.row_pitch as usize) {
            if cancellation.is_cancelled() {
                return Err(CoreError::Cancelled.into());
            }
            stream
                .write_all(&row[..self.row_bytes])
                .map_err(png::EncodingError::from)?;
        }
        stream.finish()?;
        writer.finish()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_preflight_charges_padded_readback_and_encoder_storage() {
        let mut limits = wgpu::Limits::downlevel_defaults();
        // Two 260-byte rows need a 512-byte pitch. The logical texture is not padded.
        let (width, height) = (65, 2);
        let codec = 3 * 260 + CHUNK_BYTES as u64 + DEFLATE_SCRATCH_BYTES;
        let raster = 520 + 1024 + codec;
        let work = 2 * 1024 + codec + 1 + 8 * 522;
        let exact = Budget::new(64, raster, work);
        let layout = ExportLayout::new(width, height, 1, &limits, exact).unwrap();
        assert_eq!(
            (layout.row_bytes, layout.row_pitch, layout.readback_bytes),
            (260, 512, 1024)
        );
        assert_eq!(layout.render_budget.max_raster_bytes(), 0);
        assert_eq!(layout.render_budget.max_work_units(), 0);
        for (budget, kind) in [
            (Budget::new(64, raster - 1, work), BudgetKind::RasterBytes),
            (Budget::new(64, raster, work - 1), BudgetKind::WorkUnits),
        ] {
            assert!(matches!(
                ExportLayout::new(width, height, 1, &limits, budget),
                Err(Error::Core(CoreError::BudgetExceeded(actual))) if actual == kind
            ));
        }
        limits.max_buffer_size = 1023;
        assert!(matches!(
            ExportLayout::new(width, height, 1, &limits, exact),
            Err(Error::DeviceLimit("PNG readback buffer"))
        ));
        limits.max_texture_dimension_2d = 64;
        assert!(matches!(
            ExportLayout::new(width, height, 1, &limits, exact),
            Err(Error::DeviceLimit("PNG texture dimensions"))
        ));
    }
}
