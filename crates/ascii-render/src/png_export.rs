//! Bounded PNG still export through the host's real wgpu renderer.
//!
//! The returned PNG is a raster still: it preserves the rendered appearance, but not cell
//! editability or motion. This module returns validated bytes and does not write destinations.

use std::{
    io::{self, Cursor, Write},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
};

use ascii_convert::GlyphTable;
use ascii_core::{
    AsciiFrame, Budget, BudgetKind, CancellationToken, GlyphTableId, validate_frame,
};

use crate::{
    DeviceStatus, PresentOutcome, RecoverableReason, RenderTarget, Renderer, SkippedReason,
    SHADER_REVISION,
};

const PNG_SIGNATURE_BYTES: usize = 8;
const PNG_STREAM_CHUNK_BYTES: usize = 4 * 1024;
const PNG_WRITE_CHUNK_BYTES: usize = 16 * 1024;
const PIXEL_POLL_INTERVAL: usize = 4 * 1024;
const PNG_CODEC_WORKSPACE_BYTES: u64 = 1024 * 1024;
const RENDERER_NAME: &str = "AsciiWall wgpu glyph presenter";
static NEXT_TARGET_ID: AtomicU64 = AtomicU64::new(1);

/// Explicit sRGB offscreen storage used by the renderer before canonical RGBA PNG encoding.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PngColorTarget {
    /// Four-channel RGBA8 with sRGB primaries and transfer function.
    SrgbRgba8,
    /// Four-channel BGRA8 with sRGB primaries and transfer function; reordered for PNG output.
    SrgbBgra8,
}

impl PngColorTarget {
    const fn texture_format(self) -> wgpu::TextureFormat {
        match self {
            Self::SrgbRgba8 => wgpu::TextureFormat::Rgba8UnormSrgb,
            Self::SrgbBgra8 => wgpu::TextureFormat::Bgra8UnormSrgb,
        }
    }
}

/// Renderer and backend identity captured from the adapter selected by the host.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RendererReceipt {
    /// Stable engine renderer name.
    pub name: &'static str,
    /// Engine-owned shader revision used for the rendering pass.
    pub shader_revision: &'static str,
    /// Backend reported by the adapter from which the host requested this device.
    pub backend: wgpu::Backend,
    /// Adapter name reported by that adapter.
    pub adapter_name: String,
    /// Driver identifier reported by that adapter.
    pub driver: String,
}

/// Auditable identity and geometry for one validated PNG export.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PngReceipt {
    /// Raster width in pixels.
    pub width: u32,
    /// Raster height in pixels.
    pub height: u32,
    /// Source ASCII cell grid.
    pub grid: ascii_core::GridSize,
    /// Exact immutable glyph-table fingerprint accepted by the renderer.
    pub font_fingerprint: [u8; 32],
    /// Glyph cell geometry in pixels.
    pub cell_width: u32,
    /// Glyph cell geometry in pixels.
    pub cell_height: u32,
    /// Explicit sRGB target selected for rendering.
    pub color_target: PngColorTarget,
    /// Renderer/backend that produced the raster.
    pub renderer: RendererReceipt,
}

/// Complete PNG bytes plus the identity of the raster encoded in them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PngStill {
    bytes: Vec<u8>,
    receipt: PngReceipt,
}

impl PngStill {
    /// Returns the completed, decoded-and-dimension-validated PNG bytes.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Returns the explicit rendering and font receipt for these bytes.
    #[must_use]
    pub const fn receipt(&self) -> &PngReceipt {
        &self.receipt
    }

    /// Consumes the still and returns its validated bytes and receipt.
    #[must_use]
    pub fn into_parts(self) -> (Vec<u8>, PngReceipt) {
        (self.bytes, self.receipt)
    }
}

/// Typed failure; no partially encoded PNG is returned on any path.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PngExportError {
    /// A portable frame, cancellation, allocation, or explicit budget failure.
    Core(ascii_core::Error),
    /// A typed presenter failure from the renderer.
    Renderer(crate::Error),
    /// Creating the paired device and queue from the selected adapter failed.
    DeviceRequestFailed,
    /// The host-reported device-loss signal was set.
    DeviceLost,
    /// Device texture or readback-buffer limits reject the requested image.
    DeviceLimit(&'static str),
    /// A recoverable presenter outcome did not produce an image.
    RendererRecoverable(RecoverableReason),
    /// The presenter intentionally skipped instead of drawing the requested still.
    RendererSkipped(SkippedReason),
    /// The created target did not match the explicit selected color target.
    ColorTargetMismatch,
    /// A mapped readback was unavailable, malformed, or failed to complete.
    ReadbackFailed,
    /// A checked Rust allocation failed.
    AllocationFailed,
    /// PNG encoding failed or exceeded the export byte budget.
    EncodingFailed,
    /// The finished bytes failed PNG decoding, exact pixel validation, or dimensions validation.
    InvalidPng,
    /// A process-wide offscreen target identity could not be allocated without reuse.
    TargetIdentityExhausted,
}

impl From<ascii_core::Error> for PngExportError {
    fn from(error: ascii_core::Error) -> Self {
        Self::Core(error)
    }
}

impl From<crate::Error> for PngExportError {
    fn from(error: crate::Error) -> Self {
        match error {
            crate::Error::Core(error) => Self::Core(error),
            other => Self::Renderer(other),
        }
    }
}

impl std::fmt::Display for PngExportError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "PNG export failed: {self:?}")
    }
}
impl std::error::Error for PngExportError {}

#[derive(Clone, Copy, Debug)]
struct RasterPlan {
    width: u32,
    height: u32,
    row_bytes: usize,
    padded_bytes_per_row: u32,
    readback_bytes: usize,
    pixel_bytes: usize,
    pixel_bytes_u64: u64,
    encoder_workspace_u64: u64,
    encoded_limit: usize,
}

fn raster_plan(
    frame: &AsciiFrame,
    table: &GlyphTable,
    budget: Budget,
    limits: &wgpu::Limits,
) -> Result<RasterPlan, PngExportError> {
    let width = u64::from(frame.size().columns())
        .checked_mul(u64::from(table.cell_width()))
        .ok_or(ascii_core::Error::SizeOverflow)?;
    let height = u64::from(frame.size().rows())
        .checked_mul(u64::from(table.cell_height()))
        .ok_or(ascii_core::Error::SizeOverflow)?;
    if width == 0 || height == 0 {
        return Err(ascii_core::Error::Malformed(ascii_core::MalformedReason::EmptyDimensions).into());
    }
    let width = u32::try_from(width).map_err(|_| ascii_core::Error::SizeOverflow)?;
    let height = u32::try_from(height).map_err(|_| ascii_core::Error::SizeOverflow)?;
    if width > limits.max_texture_dimension_2d || height > limits.max_texture_dimension_2d {
        return Err(PngExportError::DeviceLimit("offscreen texture dimensions"));
    }

    let row_bytes_u64 = u64::from(width)
        .checked_mul(4)
        .ok_or(ascii_core::Error::SizeOverflow)?;
    let alignment = u64::from(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let padded_bytes_per_row = row_bytes_u64
        .checked_add(alignment - 1)
        .map(|row| (row / alignment) * alignment)
        .ok_or(ascii_core::Error::SizeOverflow)?;
    let padded_bytes_per_row = u32::try_from(padded_bytes_per_row)
        .map_err(|_| ascii_core::Error::SizeOverflow)?;
    let pixel_bytes_u64 = row_bytes_u64
        .checked_mul(u64::from(height))
        .ok_or(ascii_core::Error::SizeOverflow)?;
    let readback_bytes_u64 = u64::from(padded_bytes_per_row)
        .checked_mul(u64::from(height))
        .ok_or(ascii_core::Error::SizeOverflow)?;
    if readback_bytes_u64 > limits.max_buffer_size {
        return Err(PngExportError::DeviceLimit("PNG readback buffer"));
    }

    let pixel_bytes = checked_vec_len(pixel_bytes_u64)?;
    let readback_bytes = checked_vec_len(readback_bytes_u64)?;
    let row_bytes = checked_vec_len(row_bytes_u64)?;
    // Include the whole GPU target, padded mapped readback range, and tight CPU image at peak.
    let readback_peak = pixel_bytes_u64
        .checked_mul(2)
        .and_then(|bytes| bytes.checked_add(readback_bytes_u64))
        .ok_or(ascii_core::Error::SizeOverflow)?;
    require_raster_budget(readback_peak, budget)?;
    // Charge every mapped/staging byte (including row padding), plus per-pixel conversion,
    // encoding, and completed-byte validation work before submitting an uncancellable GPU copy.
    let export_work = readback_bytes_u64
        .checked_add(
            pixel_bytes_u64
                .checked_div(4)
                .and_then(|pixels| pixels.checked_mul(3))
                .ok_or(ascii_core::Error::SizeOverflow)?,
        )
        .ok_or(ascii_core::Error::SizeOverflow)?;
    require_work_budget(export_work, budget)?;
    // Validation holds two raw images; streaming encoding holds two row filters, one bounded PNG
    // chunk, and a pinned codec workspace. Reserve all of them before allowing output growth.
    let row_workspace = row_bytes_u64
        .checked_mul(2)
        .and_then(|bytes| bytes.checked_add(PNG_STREAM_CHUNK_BYTES as u64))
        .and_then(|bytes| bytes.checked_add(PNG_CODEC_WORKSPACE_BYTES))
        .ok_or(ascii_core::Error::SizeOverflow)?;
    let reserved = pixel_bytes_u64
        .checked_mul(2)
        .and_then(|bytes| bytes.checked_add(row_workspace))
        .ok_or(ascii_core::Error::SizeOverflow)?;
    let encoded_limit_u64 = budget
        .max_raster_bytes()
        .checked_sub(reserved)
        .ok_or(ascii_core::Error::BudgetExceeded(BudgetKind::RasterBytes))?;
    let encoded_limit = checked_vec_len(encoded_limit_u64)?;
    Ok(RasterPlan {
        width,
        height,
        row_bytes,
        padded_bytes_per_row,
        readback_bytes,
        pixel_bytes,
        pixel_bytes_u64,
        encoder_workspace_u64: row_workspace,
        encoded_limit,
    })
}

fn checked_vec_len(bytes: u64) -> Result<usize, PngExportError> {
    let length = usize::try_from(bytes).map_err(|_| ascii_core::Error::SizeOverflow)?;
    let _ = isize::try_from(length).map_err(|_| ascii_core::Error::SizeOverflow)?;
    Ok(length)
}

fn require_raster_budget(bytes: u64, budget: Budget) -> Result<(), PngExportError> {
    if bytes > budget.max_raster_bytes() {
        return Err(ascii_core::Error::BudgetExceeded(BudgetKind::RasterBytes).into());
    }
    Ok(())
}
fn require_work_budget(work: u64, budget: Budget) -> Result<(), PngExportError> {
    if work > budget.max_work_units() {
        return Err(ascii_core::Error::BudgetExceeded(BudgetKind::WorkUnits).into());
    }
    Ok(())
}
fn allocate_zeroed(length: usize) -> Result<Vec<u8>, PngExportError> {
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(length)
        .map_err(|_| PngExportError::AllocationFailed)?;
    if bytes.capacity() > length {
        return Err(PngExportError::AllocationFailed);
    }
    bytes.resize(length, 0);
    Ok(bytes)
}

fn next_target_id() -> Result<u64, PngExportError> {
    NEXT_TARGET_ID
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
            current.checked_add(1)
        })
        .map_err(|_| PngExportError::TargetIdentityExhausted)
}

/// Owns a real renderer and a device/queue pair requested together from the host-selected adapter.
///
/// The exporter creates its paired device itself, so callers cannot provide mismatched wgpu
/// handles. Device-loss detection remains host-owned: mark the exported status clone from the
/// device's lost callback. No software renderer or replacement font is used.
pub struct PngExporter {
    device: Arc<wgpu::Device>,
    queue: Arc<wgpu::Queue>,
    table: Arc<GlyphTable>,
    budget: Budget,
    cancellation: Arc<CancellationToken>,
    status: DeviceStatus,
    renderer: Renderer,
    renderer_receipt: RendererReceipt,
}

impl PngExporter {
    /// Requests a matching device and queue from the selected adapter and binds the renderer.
    pub async fn new(
        adapter: &wgpu::Adapter,
        required_features: wgpu::Features,
        required_limits: wgpu::Limits,
        table: Arc<GlyphTable>,
        budget: Budget,
        cancellation: Arc<CancellationToken>,
        status: DeviceStatus,
    ) -> Result<Self, PngExportError> {
        let adapter_info = adapter.get_info();
        let (device, queue) = adapter
            .request_device(
                &wgpu::DeviceDescriptor {
                    label: Some("asciiwall bounded PNG exporter"),
                    required_features,
                    required_limits,
                },
                None,
            )
            .await
            .map_err(|_| PngExportError::DeviceRequestFailed)?;
        let device = Arc::new(device);
        let queue = Arc::new(queue);
        let renderer_receipt = RendererReceipt {
            name: RENDERER_NAME,
            shader_revision: SHADER_REVISION,
            backend: adapter_info.backend,
            adapter_name: adapter_info.name,
            driver: adapter_info.driver,
        };
        let renderer = Renderer::new(
            device.clone(),
            queue.clone(),
            table.clone(),
            budget,
            cancellation.clone(),
            status.clone(),
        );
        Ok(Self {
            device,
            queue,
            table,
            budget,
            cancellation,
            status,
            renderer,
            renderer_receipt,
        })
    }

    /// Returns the device created from the selected adapter for host loss-callback installation.
    #[must_use]
    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }

    /// Returns a clone for the host's wgpu device-lost callback to mark.
    #[must_use]
    pub fn device_status(&self) -> DeviceStatus {
        self.status.clone()
    }

    /// Renders one exact frame to a bounded offscreen texture and returns validated PNG bytes.
    pub fn export(
        &mut self,
        frame: &AsciiFrame,
        color_target: PngColorTarget,
    ) -> Result<PngStill, PngExportError> {
        if self.cancellation.is_cancelled() {
            return Err(ascii_core::Error::Cancelled.into());
        }
        if self.status.is_lost() {
            return Err(PngExportError::DeviceLost);
        }
        let glyph_count = u32::try_from(self.table.glyphs().len())
            .map_err(|_| ascii_core::Error::SizeOverflow)?;
        validate_frame(
            frame,
            GlyphTableId::new(*self.table.fingerprint()),
            glyph_count,
            &self.budget,
            &self.cancellation,
        )?;
        let plan = raster_plan(frame, &self.table, self.budget, &self.device.limits())?;
        let pixels = self.render_to_pixels(frame, plan, color_target)?;
        if self.cancellation.is_cancelled() {
            return Err(ascii_core::Error::Cancelled.into());
        }
        let bytes = encode_png(&pixels, plan, self.budget, &self.cancellation)?;
        if self.status.is_lost() {
            return Err(PngExportError::DeviceLost);
        }
        if self.cancellation.is_cancelled() {
            return Err(ascii_core::Error::Cancelled.into());
        }
        validate_png(&bytes, &pixels, plan, self.budget)?;
        if self.status.is_lost() {
            return Err(PngExportError::DeviceLost);
        }
        if self.cancellation.is_cancelled() {
            return Err(ascii_core::Error::Cancelled.into());
        }
        Ok(PngStill {
            bytes,
            receipt: PngReceipt {
                width: plan.width,
                height: plan.height,
                grid: frame.size(),
                font_fingerprint: *self.table.fingerprint(),
                cell_width: self.table.cell_width(),
                cell_height: self.table.cell_height(),
                color_target,
                renderer: self.renderer_receipt.clone(),
            },
        })
    }

    fn render_to_pixels(
        &mut self,
        frame: &AsciiFrame,
        plan: RasterPlan,
        color_target: PngColorTarget,
    ) -> Result<Vec<u8>, PngExportError> {
        let mut pixels = allocate_zeroed(plan.pixel_bytes)?;
        let format = color_target.texture_format();
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("asciiwall bounded PNG target"),
            size: wgpu::Extent3d {
                width: plan.width,
                height: plan.height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        if texture.width() != plan.width
            || texture.height() != plan.height
            || texture.format() != format
            || texture.dimension() != wgpu::TextureDimension::D2
            || texture.depth_or_array_layers() != 1
            || texture.mip_level_count() != 1
            || texture.sample_count() != 1
            || !texture
                .usage()
                .contains(wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC)
        {
            return Err(PngExportError::ColorTargetMismatch);
        }
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("asciiwall bounded PNG readback"),
            size: u64::try_from(plan.readback_bytes)
                .map_err(|_| ascii_core::Error::SizeOverflow)?,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let target = RenderTarget::texture(&texture, next_target_id()?, 0);
        match self.renderer.present(frame, &target)? {
            PresentOutcome::Presented { .. } => {}
            PresentOutcome::Recoverable(RecoverableReason::DeviceLost) => {
                return Err(PngExportError::DeviceLost);
            }
            PresentOutcome::Recoverable(reason) => {
                return Err(PngExportError::RendererRecoverable(reason));
            }
            PresentOutcome::Skipped(SkippedReason::ZeroSized) => {
                return Err(ascii_core::Error::Malformed(
                    ascii_core::MalformedReason::EmptyDimensions,
                )
                .into());
            }
            PresentOutcome::Skipped(reason) => {
                return Err(PngExportError::RendererSkipped(reason));
            }
        }

        if self.cancellation.is_cancelled() || self.status.is_lost() {
            // `present` submitted work against this local texture. Retain it until the queue has
            // drained before returning a cancellation/device-loss outcome.
            let _ = self.device.poll(wgpu::Maintain::Wait);
            return if self.status.is_lost() {
                Err(PngExportError::DeviceLost)
            } else {
                Err(ascii_core::Error::Cancelled.into())
            };
        }
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("asciiwall PNG texture readback"),
            });
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::ImageCopyBuffer {
                buffer: &buffer,
                layout: wgpu::ImageDataLayout {
                    offset: 0,
                    bytes_per_row: Some(plan.padded_bytes_per_row),
                    rows_per_image: Some(plan.height),
                },
            },
            wgpu::Extent3d {
                width: plan.width,
                height: plan.height,
                depth_or_array_layers: 1,
            },
        );
        let submission = self.queue.submit(Some(encoder.finish()));
        let (sender, receiver) = mpsc::channel();
        buffer.slice(..).map_async(wgpu::MapMode::Read, move |result| {
            let _ = sender.send(result);
        });
        let _ = self
            .device
            .poll(wgpu::Maintain::WaitForSubmissionIndex(submission));
        let map_result = match receiver.recv() {
            Ok(result) => result,
            Err(_) => {
                return if self.status.is_lost() {
                    Err(PngExportError::DeviceLost)
                } else if self.cancellation.is_cancelled() {
                    Err(ascii_core::Error::Cancelled.into())
                } else {
                    Err(PngExportError::ReadbackFailed)
                };
            }
        };
        if let Err(_map_error) = map_result {
            return if self.status.is_lost() {
                Err(PngExportError::DeviceLost)
            } else if self.cancellation.is_cancelled() {
                Err(ascii_core::Error::Cancelled.into())
            } else {
                Err(PngExportError::ReadbackFailed)
            };
        }

        let copy_result = {
            let mapped = buffer.slice(..).get_mapped_range();
            copy_padded_rows(
                &mapped,
                &mut pixels,
                plan,
                color_target,
                &self.cancellation,
            )
        };
        buffer.unmap();
        copy_result?;
        if self.status.is_lost() {
            return Err(PngExportError::DeviceLost);
        }
        Ok(pixels)
    }
}

fn copy_padded_rows(
    mapped: &[u8],
    pixels: &mut [u8],
    plan: RasterPlan,
    color_target: PngColorTarget,
    cancellation: &CancellationToken,
) -> Result<(), PngExportError> {
    if mapped.len() < plan.readback_bytes || pixels.len() != plan.pixel_bytes {
        return Err(PngExportError::ReadbackFailed);
    }
    let padded = usize::try_from(plan.padded_bytes_per_row)
        .map_err(|_| ascii_core::Error::SizeOverflow)?;
    for row in 0..usize::try_from(plan.height).map_err(|_| ascii_core::Error::SizeOverflow)? {
        if row.is_multiple_of(64) && cancellation.is_cancelled() {
            return Err(ascii_core::Error::Cancelled.into());
        }
        let source_start = row
            .checked_mul(padded)
            .ok_or(ascii_core::Error::SizeOverflow)?;
        let source_end = source_start
            .checked_add(plan.row_bytes)
            .ok_or(ascii_core::Error::SizeOverflow)?;
        let destination_start = row
            .checked_mul(plan.row_bytes)
            .ok_or(ascii_core::Error::SizeOverflow)?;
        let destination_end = destination_start
            .checked_add(plan.row_bytes)
            .ok_or(ascii_core::Error::SizeOverflow)?;
        let source = mapped
            .get(source_start..source_end)
            .ok_or(PngExportError::ReadbackFailed)?;
        let destination = pixels
            .get_mut(destination_start..destination_end)
            .ok_or(PngExportError::ReadbackFailed)?;
        for (index, (source, destination)) in source
            .chunks_exact(4)
            .zip(destination.chunks_exact_mut(4))
            .enumerate()
        {
            if index.is_multiple_of(PIXEL_POLL_INTERVAL) && cancellation.is_cancelled() {
                return Err(ascii_core::Error::Cancelled.into());
            }
            let (red, green, blue) = match color_target {
                PngColorTarget::SrgbRgba8 => (source[0], source[1], source[2]),
                PngColorTarget::SrgbBgra8 => (source[2], source[1], source[0]),
            };
            let alpha = source[3];
            destination[3] = alpha;
            if alpha == 0 {
                destination[..3].fill(0);
            } else {
                let alpha = f32::from(alpha) / 255.0;
                destination[0] = straight_srgb(red, alpha);
                destination[1] = straight_srgb(green, alpha);
                destination[2] = straight_srgb(blue, alpha);
            }
        }
    }
    if cancellation.is_cancelled() {
        return Err(ascii_core::Error::Cancelled.into());
    }
    Ok(())
}

fn straight_srgb(premultiplied_srgb8: u8, alpha: f32) -> u8 {
    let encoded = f32::from(premultiplied_srgb8) / 255.0;
    let linear = if encoded <= 0.04045 {
        encoded / 12.92
    } else {
        ((encoded + 0.055) / 1.055).powf(2.4)
    };
    let straight_linear = (linear / alpha).clamp(0.0, 1.0);
    let straight_encoded = if straight_linear <= 0.0031308 {
        straight_linear * 12.92
    } else {
        1.055 * straight_linear.powf(1.0 / 2.4) - 0.055
    };
    (straight_encoded * 255.0).round() as u8
}

struct BoundedWriter {
    bytes: Vec<u8>,
    limit: usize,
}

impl BoundedWriter {
    fn new(limit: usize) -> Self {
        Self {
            bytes: Vec::new(),
            limit,
        }
    }

    fn into_inner(self) -> Vec<u8> {
        self.bytes
    }
}

impl Write for BoundedWriter {
    fn write(&mut self, input: &[u8]) -> io::Result<usize> {
        let new_len = self
            .bytes
            .len()
            .checked_add(input.len())
            .ok_or_else(|| io::Error::other("PNG output length overflow"))?;
        if new_len > self.limit {
            return Err(io::Error::other("PNG output exceeds raster budget"));
        }
        self.bytes
            .try_reserve_exact(input.len())
            .map_err(|_| io::Error::other("PNG output allocation failed"))?;
        if self.bytes.capacity() > self.limit {
            return Err(io::Error::other("PNG output capacity exceeds raster budget"));
        }
        self.bytes.extend_from_slice(input);
        Ok(input.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn encode_png(
    pixels: &[u8],
    plan: RasterPlan,
    budget: Budget,
    cancellation: &CancellationToken,
) -> Result<Vec<u8>, PngExportError> {
    if pixels.len() != plan.pixel_bytes {
        return Err(PngExportError::InvalidPng);
    }
    let encoded_limit_u64 =
        u64::try_from(plan.encoded_limit).map_err(|_| ascii_core::Error::SizeOverflow)?;
    let accounted = plan
        .pixel_bytes_u64
        .checked_mul(2)
        .and_then(|bytes| bytes.checked_add(plan.encoder_workspace_u64))
        .and_then(|bytes| bytes.checked_add(encoded_limit_u64))
        .ok_or(ascii_core::Error::SizeOverflow)?;
    require_raster_budget(accounted, budget)?;

    let mut output = BoundedWriter::new(plan.encoded_limit);
    {
        let mut encoder = png::Encoder::new(&mut output, plan.width, plan.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
        let mut writer = encoder
            .write_header()
            .map_err(|_| PngExportError::EncodingFailed)?;
        if cancellation.is_cancelled() {
            return Err(ascii_core::Error::Cancelled.into());
        }
        let mut stream = writer
            .stream_writer_with_size(PNG_STREAM_CHUNK_BYTES)
            .map_err(|_| PngExportError::EncodingFailed)?;
        for chunk in pixels.chunks(PNG_WRITE_CHUNK_BYTES) {
            if cancellation.is_cancelled() {
                return Err(ascii_core::Error::Cancelled.into());
            }
            if stream.write_all(chunk).is_err() {
                return if cancellation.is_cancelled() {
                    Err(ascii_core::Error::Cancelled.into())
                } else {
                    Err(PngExportError::EncodingFailed)
                };
            }
        }
        if stream.finish().is_err() {
            return if cancellation.is_cancelled() {
                Err(ascii_core::Error::Cancelled.into())
            } else {
                Err(PngExportError::EncodingFailed)
            };
        }
        if writer.finish().is_err() {
            return if cancellation.is_cancelled() {
                Err(ascii_core::Error::Cancelled.into())
            } else {
                Err(PngExportError::EncodingFailed)
            };
        }
    }
    if cancellation.is_cancelled() {
        return Err(ascii_core::Error::Cancelled.into());
    }
    let bytes = output.into_inner();
    if bytes.len() < PNG_SIGNATURE_BYTES {
        return Err(PngExportError::InvalidPng);
    }
    Ok(bytes)
}

fn validate_png(
    bytes: &[u8],
    expected_pixels: &[u8],
    plan: RasterPlan,
    budget: Budget,
) -> Result<(), PngExportError> {
    if bytes.len() < PNG_SIGNATURE_BYTES {
        return Err(PngExportError::InvalidPng);
    }
    let encoded_bytes =
        u64::try_from(bytes.len()).map_err(|_| ascii_core::Error::SizeOverflow)?;
    let decoder_fixed_bytes = plan
        .pixel_bytes_u64
        .checked_mul(2)
        .and_then(|value| value.checked_add(encoded_bytes))
        .ok_or(ascii_core::Error::SizeOverflow)?;
    let decoder_budget = budget
        .max_raster_bytes()
        .checked_sub(decoder_fixed_bytes)
        .ok_or(ascii_core::Error::BudgetExceeded(BudgetKind::RasterBytes))?
        .min(PNG_CODEC_WORKSPACE_BYTES);
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_limits(png::Limits {
        bytes: checked_vec_len(decoder_budget)?,
    });
    decoder.set_transformations(png::Transformations::IDENTITY);
    let mut reader = decoder.read_info().map_err(|_| PngExportError::InvalidPng)?;
    if reader.info().width != plan.width
        || reader.info().height != plan.height
        || reader.info().color_type != png::ColorType::Rgba
        || reader.info().bit_depth != png::BitDepth::Eight
        || reader.output_buffer_size() != plan.pixel_bytes
    {
        return Err(PngExportError::InvalidPng);
    }
    let mut decoded = allocate_zeroed(reader.output_buffer_size())?;
    let info = reader
        .next_frame(&mut decoded)
        .map_err(|_| PngExportError::InvalidPng)?;
    if info.width != plan.width
        || info.height != plan.height
        || info.color_type != png::ColorType::Rgba
        || info.bit_depth != png::BitDepth::Eight
        || info.buffer_size() != expected_pixels.len()
        || decoded.as_slice() != expected_pixels
    {
        return Err(PngExportError::InvalidPng);
    }
    reader.finish().map_err(|_| PngExportError::InvalidPng)?;
    Ok(())
}

