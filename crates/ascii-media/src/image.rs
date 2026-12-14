//! Content-sniffed PNG/JPEG still and bounded APNG/GIF animation decoding.

use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::num::NonZeroU64;

use ascii_convert::{EncodedSrgb, LinearRgb, decode_srgb, encode_srgb};

use ascii_core::{
    AlphaMode, Budget, BudgetKind, CancellationToken, ColorDescription, ColorPrimaries, ColorRange,
    Error, MalformedReason, PixelChannels, SourceProfile, TransferFunction, UnsupportedReason,
};
use image::metadata::Orientation;
use zune_core::{colorspace::ColorSpace, options::DecoderOptions};
use zune_jpeg::{JpegDecoder, errors::DecodeErrors};

use crate::DecodedFrame;
use crate::animation::{Animation, AnimationLoops, MAX_ANIMATION_FRAMES};
use crate::decoded_frame::DecodedFrameData;
use crate::resources::{DecodeResources, MemoryPermit};

const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
const INPUT_PREFIX_BYTES: usize = 12;
/// Maximum bytes requested from caller streams and buffered between codec input checks.
const CODEC_READER_BUFFER_BYTES: usize = 128;
const NORMALIZATION_CANCEL_INTERVAL_PIXELS: usize = 128;
const PNG_FIXED_SCRATCH_BYTES: u64 = 128 * 1024;
const JPEG_FIXED_SCRATCH_BYTES: u64 = 64 * 1024;
const GIF_FIXED_SCRATCH_BYTES: u64 = 64 * 1024;
const JPEG_EXIF_SCRATCH_BYTES: u64 = 64 * 1024;
const PNG_CRC_WORK_PER_BYTE: u64 = 8;
const PNG_SRGB_GAMMA: u32 = 45_455;
const PNG_SRGB_CHROMATICITIES: [u32; 8] = [
    31_270, 32_900, 64_000, 33_000, 30_000, 60_000, 15_000, 6_000,
];

/// A caller-supplied seekable stream. The decoder never opens paths or URLs.
pub trait ReadSeek: Read + Seek {}

impl<T: Read + Seek + ?Sized> ReadSeek for T {}

/// Per-operation decoder and codec limits.
#[derive(Clone, Debug)]
pub struct DecodeLimits {
    /// Core per-operation raster and work ceiling.
    pub budget: Budget,
    /// Shared ledger; clone and reuse it across all decodes in the same job or process.
    pub resources: DecodeResources,
    /// Maximum permitted width and height after EXIF/display orientation.
    pub max_width: u32,
    pub max_height: u32,
    /// Maximum encoded stream bytes accepted from the caller's current position.
    pub max_encoded_bytes: u64,
    /// Maximum simultaneous codec scratch and temporary decoded-source bytes.
    /// The owned encoded snapshot and retained output are charged separately to `budget` and
    /// `resources`.
    pub max_decoder_bytes: u64,
}

impl DecodeLimits {
    #[must_use]
    pub const fn new(
        budget: Budget,
        resources: DecodeResources,
        max_width: u32,
        max_height: u32,
        max_encoded_bytes: u64,
        max_decoder_bytes: u64,
    ) -> Self {
        Self {
            budget,
            resources,
            max_width,
            max_height,
            max_encoded_bytes,
            max_decoder_bytes,
        }
    }
}

/// Decodes an owned, size-bounded PNG/JPEG still; WebP is classified but not pixel-decoded.
///
/// PNG input is fully checked through its final IEND chunk and CRCs before publication. JPEG
/// input is parsed through EOI, then decoded by pure-Rust `zune-jpeg` with strict errors, bounded
/// dimensions, and a scan ceiling. GIF is animation-only and cannot publish a first frame as a
/// still. WebP is inspected only for RIFF structure, image headers, and animation. No WebP
/// decoder in the build meets the scratch and work contract, so recognized still WebP returns
/// `Unsupported(StillWebp)` without decoding pixels.
///
/// Caller-stream snapshot reads request no more than 128 bytes per `Read` and check cancellation
/// between completed calls. A blocking caller `Read` cannot be interrupted by this API. The WebP
/// container scan checks cancellation between chunks. GIF checks cancellation between compressed
/// input refills and composition rows. Codec work over already-buffered data cannot be preempted.
///
/// Normalization checks cancellation at row boundaries and every 128 pixels within each row.
///
/// Output is top-down, tightly packed 8-bit RGB or straight-alpha RGBA. Untagged input is assumed
/// sRGB. PNGs with `gAMA` or `cHRM` but no `sRGB` declaration, and embedded ICC profiles, are
/// rejected rather than silently mislabeled. JPEG EXIF display orientation is applied once.
pub fn decode_image(
    input: &mut dyn ReadSeek,
    limits: &DecodeLimits,
    cancel: &CancellationToken,
) -> Result<DecodedFrame, Error> {
    decode_image_with_jpeg_poller(input, limits, cancel, |offset| {
        check_cancel_periodically(cancel, offset)
    })
}
/// Decodes APNG or GIF into budgeted, full-canvas frames on one normalized timeline.
///
/// GIF uses a direct bounded decoder path; animated WebP and unsupported APNG variants return
/// typed errors. The caller's input remains local and is never opened by path.
pub fn decode_animation(
    input: &mut dyn ReadSeek,
    limits: &DecodeLimits,
    cancel: &CancellationToken,
) -> Result<Animation, Error> {
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    if limits.max_width == 0
        || limits.max_height == 0
        || limits.max_encoded_bytes == 0
        || limits.max_decoder_bytes == 0
    {
        return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
    }
    let _decode_permit = limits.resources.try_acquire_decode()?;
    let (start, encoded_len) = inspect_extent(input, limits.max_encoded_bytes, cancel)?;
    if encoded_len == 0 || encoded_len > limits.budget.max_raster_bytes() {
        return Err(Error::BudgetExceeded(BudgetKind::RasterBytes));
    }
    let mut prefix = [0_u8; INPUT_PREFIX_BYTES];
    let prefix_len = read_prefix(input, start, encoded_len, &mut prefix, cancel)?;
    let codec = sniff_format(&prefix[..prefix_len])?;
    if codec == Codec::Webp {
        if encoded_len > limits.budget.max_work_units() {
            return Err(Error::BudgetExceeded(BudgetKind::WorkUnits));
        }
        let snapshot_permit = limits.resources.try_reserve_memory(encoded_len)?;
        let mut snapshot =
            zeroed_bytes(usize::try_from(encoded_len).map_err(|_| Error::SizeOverflow)?)?;
        snapshot[..prefix_len].copy_from_slice(&prefix[..prefix_len]);
        read_snapshot_remainder(input, &mut snapshot[prefix_len..], cancel)?;
        let classification = classify_webp(&snapshot, cancel);
        drop(snapshot);
        drop(snapshot_permit);
        return Err(classification);
    }
    if codec == Codec::Gif {
        if encoded_len > limits.budget.max_work_units() {
            return Err(Error::BudgetExceeded(BudgetKind::WorkUnits));
        }
        let snapshot_permit = limits.resources.try_reserve_memory(encoded_len)?;
        let mut snapshot =
            zeroed_bytes(usize::try_from(encoded_len).map_err(|_| Error::SizeOverflow)?)?;
        snapshot[..prefix_len].copy_from_slice(&prefix[..prefix_len]);
        read_snapshot_remainder(input, &mut snapshot[prefix_len..], cancel)?;
        let result = decode_gif_snapshot(&snapshot, limits, cancel, || cancel.is_cancelled());
        drop(snapshot);
        drop(snapshot_permit);
        return result;
    }
    if codec != Codec::Png {
        return Err(Error::Unsupported(UnsupportedReason::UnsupportedFormat));
    }
    let header_work = encoded_len
        .checked_mul(PNG_CRC_WORK_PER_BYTE)
        .ok_or(Error::SizeOverflow)?;
    if header_work > limits.budget.max_work_units() {
        return Err(Error::BudgetExceeded(BudgetKind::WorkUnits));
    }
    let snapshot_permit = limits.resources.try_reserve_memory(encoded_len)?;
    let mut snapshot =
        zeroed_bytes(usize::try_from(encoded_len).map_err(|_| Error::SizeOverflow)?)?;
    snapshot[..prefix_len].copy_from_slice(&prefix[..prefix_len]);
    read_snapshot_remainder(input, &mut snapshot[prefix_len..], cancel)?;
    let result = decode_apng_snapshot(&snapshot, limits, cancel, || cancel.is_cancelled());
    drop(snapshot);
    drop(snapshot_permit);
    result
}

fn decode_apng_snapshot(
    encoded: &[u8],
    limits: &DecodeLimits,
    cancel: &CancellationToken,
    mut is_cancelled: impl FnMut() -> bool,
) -> Result<Animation, Error> {
    let header = inspect_png(encoded, cancel)?;
    let (declared_frames, play_count) = header
        .animation
        .ok_or(Error::Unsupported(UnsupportedReason::UnsupportedFormat))?;
    let frame_count = usize::try_from(declared_frames).map_err(|_| Error::SizeOverflow)?;
    if frame_count > MAX_ANIMATION_FRAMES {
        return Err(Error::BudgetExceeded(BudgetKind::WorkUnits));
    }
    // Reader::finish discards trailing frames without checking acTL's count.
    if header.frame_controls != declared_frames {
        return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
    }
    if let Some(reason) = header.unsupported {
        return Err(Error::Unsupported(reason));
    }
    let canvas_layout = match header.bit_depth {
        8 => SampleLayout::Rgba8,
        16 => SampleLayout::Rgba16,
        _ => return Err(Error::Unsupported(UnsupportedReason::SampleDepth)),
    };
    let canvas_bpp = canvas_layout.bytes_per_pixel();
    let plan = plan_raster(
        header.width,
        header.height,
        canvas_layout,
        header.orientation,
        limits,
    )?;
    let canvas_bytes = u64::from(header.width)
        .checked_mul(u64::from(header.height))
        .and_then(|pixels| pixels.checked_mul(canvas_bpp as u64))
        .ok_or(Error::SizeOverflow)?;
    let retained_bytes = plan
        .output_bytes
        .checked_mul(u64::try_from(frame_count).map_err(|_| Error::SizeOverflow)?)
        .ok_or(Error::SizeOverflow)?;
    let encoded_bytes = u64::try_from(encoded.len()).map_err(|_| Error::SizeOverflow)?;
    let png_scratch = png_scratch_bound(&header, plan)?;
    let workspace_bytes = png_scratch
        .checked_add(canvas_bytes.checked_mul(3).ok_or(Error::SizeOverflow)?)
        .ok_or(Error::SizeOverflow)?;
    let total_bytes = encoded_bytes
        .checked_add(workspace_bytes)
        .and_then(|bytes| bytes.checked_add(retained_bytes))
        .ok_or(Error::SizeOverflow)?;
    if workspace_bytes > limits.max_decoder_bytes || total_bytes > limits.budget.max_raster_bytes()
    {
        return Err(Error::BudgetExceeded(BudgetKind::RasterBytes));
    }
    let canvas_pixels = u64::from(header.width)
        .checked_mul(u64::from(header.height))
        .ok_or(Error::SizeOverflow)?;
    // Include one full default image, even when it does not participate.
    let frame_work = canvas_pixels
        .checked_mul(
            u64::try_from(frame_count)
                .map_err(|_| Error::SizeOverflow)?
                .checked_add(1)
                .ok_or(Error::SizeOverflow)?,
        )
        .and_then(|work| work.checked_mul(canvas_bpp as u64))
        .ok_or(Error::SizeOverflow)?;
    let work_units = encoded_bytes
        .checked_mul(PNG_CRC_WORK_PER_BYTE)
        .and_then(|work| work.checked_add(frame_work))
        .ok_or(Error::SizeOverflow)?;
    if work_units > limits.budget.max_work_units() {
        return Err(Error::BudgetExceeded(BudgetKind::WorkUnits));
    }
    let _workspace_permit = limits.resources.try_reserve_memory(workspace_bytes)?;
    let mut canvas = zeroed_bytes(usize::try_from(canvas_bytes).map_err(|_| Error::SizeOverflow)?)?;
    let mut raw = zeroed_bytes(usize::try_from(canvas_bytes).map_err(|_| Error::SizeOverflow)?)?;

    let buffered = BufReader::with_capacity(
        CODEC_READER_BUFFER_BYTES,
        SnapshotReader::new(encoded, cancel),
    );
    let mut decoder = png::Decoder::new_with_limits(
        buffered,
        png::Limits {
            bytes: usize::try_from(png_scratch).map_err(|_| Error::SizeOverflow)?,
        },
    );
    decoder.set_ignore_text_chunk(true);
    decoder.set_ignore_iccp_chunk(true);
    decoder.set_transformations(png::Transformations::EXPAND);
    let mut reader = decoder
        .read_info()
        .map_err(|error| map_png_error(error, cancel))?;
    if reader.info().width != header.width
        || reader.info().height != header.height
        || reader
            .info()
            .animation_control()
            .is_none_or(|control| control.num_frames != declared_frames)
    {
        return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
    }
    let (source_layout, source_is_16_bit) = png_output_layout(reader.output_color_type())?;
    if source_is_16_bit != (header.bit_depth == 16)
        || reader
            .output_buffer_size()
            .is_none_or(|required| required > raw.len())
    {
        return Err(Error::Unsupported(UnsupportedReason::SampleDepth));
    }

    // A separate default image is not an animation frame and must not seed the
    // animation canvas. Decode it for validation, then start from transparency.
    let separate_default = reader.info().frame_control().is_none();
    if separate_default {
        check_cancel(cancel)?;
        reader
            .next_frame(&mut raw)
            .map_err(|error| map_png_error(error, cancel))?;
    }

    let mut frames = Vec::with_capacity(frame_count);
    let mut pending_disposal: Option<PendingApngDisposal> = None;
    for frame_index in 0..frame_count {
        if is_cancelled() {
            return Err(Error::Cancelled);
        }
        let control = if frame_index == 0 && !separate_default {
            reader.info().frame_control().copied()
        } else {
            Some(
                *reader
                    .next_frame_info()
                    .map_err(|error| map_png_error(error, cancel))?,
            )
        };
        let control = control.ok_or(if frame_index == 0 {
            Error::Unsupported(UnsupportedReason::UnsupportedFormat)
        } else {
            Error::Malformed(MalformedReason::InvalidEncodedData)
        })?;
        validate_frame_rect(
            control.x_offset,
            control.y_offset,
            control.width,
            control.height,
            header.width,
            header.height,
        )?;

        if let Some((dispose, rect, previous)) = pending_disposal.take() {
            match dispose {
                png::DisposeOp::None => {}
                png::DisposeOp::Background => {
                    clear_canvas_rect(&mut canvas, header.width, rect, canvas_bpp, cancel)?;
                }
                png::DisposeOp::Previous => {
                    let previous = previous
                        .as_deref()
                        .ok_or(Error::Malformed(MalformedReason::InvalidEncodedData))?;
                    restore_canvas_rect(
                        &mut canvas,
                        header.width,
                        rect,
                        previous,
                        canvas_bpp,
                        cancel,
                    )?;
                }
            }
        }

        let current_rect = (
            control.x_offset,
            control.y_offset,
            control.width,
            control.height,
        );
        let history = if control.dispose_op == png::DisposeOp::Previous {
            Some(copy_canvas_rect(
                &canvas,
                header.width,
                current_rect,
                canvas_bpp,
                cancel,
            )?)
        } else {
            None
        };
        let decoded = reader
            .next_frame(&mut raw)
            .map_err(|error| map_png_error(error, cancel))?;
        if decoded.width != control.width || decoded.height != control.height {
            return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
        }
        // png 0.18 expands Adam7 subframes into rows spaced by the IHDR canvas
        // width, even though OutputInfo::line_size reports the subframe width.
        let source_stride = if reader.info().interlaced {
            usize::try_from(header.width)
                .map_err(|_| Error::SizeOverflow)?
                .checked_mul(source_layout.bytes_per_pixel())
                .ok_or(Error::SizeOverflow)?
        } else {
            decoded.line_size
        };
        compose_apng_subframe(
            &mut canvas,
            header.width,
            ApngSubframe {
                source: &raw,
                source_stride,
                layout: source_layout,
                rect: current_rect,
                blend: control.blend_op,
                canvas_bpp,
            },
            cancel,
        )?;
        let duration = apng_frame_duration(control.delay_num, control.delay_den)?;
        let output_permit = limits.resources.try_reserve_memory(plan.output_bytes)?;
        let mut normalized =
            zeroed_bytes(usize::try_from(plan.output_bytes).map_err(|_| Error::SizeOverflow)?)?;
        normalize_pixels(&canvas, &mut normalized, plan, true, &mut || {
            check_cancel(cancel)
        })?;
        let color = ColorDescription::new(
            ColorPrimaries::Srgb,
            TransferFunction::Srgb,
            AlphaMode::Straight,
        )
        .with_source_metadata(header.source_profile, ColorRange::Full);
        let frame = DecodedFrame::new(
            DecodedFrameData {
                width: plan.output_width,
                height: plan.output_height,
                row_stride: plan.row_stride,
                channels: PixelChannels::Rgba,
                color,
                pixels: normalized,
                memory_permit: output_permit,
            },
            &limits.budget,
            cancel,
        )?;
        frames.push((frame, duration));
        pending_disposal = Some((control.dispose_op, current_rect, history));
    }
    reader
        .finish()
        .map_err(|error| map_png_error(error, cancel))?;
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    let loops = if play_count == 0 {
        AnimationLoops::Infinite
    } else {
        AnimationLoops::Finite(play_count)
    };
    Animation::from_composed_frames(frames, loops)
}

// The gif decoder retains XMP and ICC application data during initialization
// independently of our workspace reservation, and does not report later ICC
// extensions. Inspect block boundaries before giving it any untrusted input.
fn inspect_gif_extensions(encoded: &[u8], cancel: &CancellationToken) -> Result<(), Error> {
    let malformed = || Error::Malformed(MalformedReason::InvalidEncodedData);
    let mut remaining = encoded.get(13..).ok_or_else(malformed)?;
    if encoded[10] & 0x80 != 0 {
        let palette_bytes = 3_usize << ((encoded[10] & 7) + 1);
        remaining = remaining.get(palette_bytes..).ok_or_else(malformed)?;
    }
    loop {
        check_cancel(cancel)?;
        let (&marker, rest) = remaining.split_first().ok_or_else(malformed)?;
        remaining = rest;
        match marker {
            0x3b => return Ok(()),
            0x21 => {
                let (&label, rest) = remaining.split_first().ok_or_else(malformed)?;
                remaining = rest;
                // Plain Text is a graphic rendering block, not ignorable
                // metadata: it consumes a preceding graphic control extension.
                if label == 0x01 {
                    return Err(Error::Unsupported(UnsupportedReason::UnsupportedFormat));
                }
                if label == 0xff {
                    let (&length, data) = remaining.split_first().ok_or_else(malformed)?;
                    let name = data.get(..usize::from(length)).ok_or_else(malformed)?;
                    if name == b"ICCRGBG1012" {
                        return Err(Error::Unsupported(UnsupportedReason::ColorDescription));
                    }
                    if name == b"XMP DataXMP" {
                        return Err(Error::Unsupported(UnsupportedReason::UnsupportedFormat));
                    }
                }
                if label == 0xf9 {
                    let control = remaining.get(..6).ok_or_else(malformed)?;
                    if control[0] != 4 || control[5] != 0 {
                        return Err(malformed());
                    }
                    if (control[1] >> 2) & 7 >= 4 {
                        return Err(Error::Unsupported(UnsupportedReason::UnsupportedFormat));
                    }
                }
                remaining = skip_gif_sub_blocks(remaining, cancel)?;
            }
            0x2c => {
                let descriptor = remaining.get(..9).ok_or_else(malformed)?;
                let packed = descriptor[8];
                remaining = &remaining[9..];
                if packed & 0x80 != 0 {
                    let palette_bytes = 3_usize << ((packed & 7) + 1);
                    remaining = remaining.get(palette_bytes..).ok_or_else(malformed)?;
                }
                remaining = remaining.get(1..).ok_or_else(malformed)?;
                remaining = skip_gif_sub_blocks(remaining, cancel)?;
            }
            _ => return Err(malformed()),
        }
    }
}

fn skip_gif_sub_blocks<'a>(
    mut remaining: &'a [u8],
    cancel: &CancellationToken,
) -> Result<&'a [u8], Error> {
    loop {
        check_cancel(cancel)?;
        let (&length, data) = remaining
            .split_first()
            .ok_or(Error::Malformed(MalformedReason::InvalidEncodedData))?;
        remaining = data
            .get(usize::from(length)..)
            .ok_or(Error::Malformed(MalformedReason::InvalidEncodedData))?;
        if length == 0 {
            return Ok(remaining);
        }
    }
}

fn decode_gif_snapshot(
    encoded: &[u8],
    limits: &DecodeLimits,
    cancel: &CancellationToken,
    mut is_cancelled: impl FnMut() -> bool,
) -> Result<Animation, Error> {
    let encoded_bytes = u64::try_from(encoded.len()).map_err(|_| Error::SizeOverflow)?;
    if encoded_bytes.checked_mul(2).ok_or(Error::SizeOverflow)? > limits.budget.max_work_units() {
        return Err(Error::BudgetExceeded(BudgetKind::WorkUnits));
    }
    if encoded.len() < 13 {
        return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
    }
    let width = u32::from(u16::from_le_bytes([encoded[6], encoded[7]]));
    let height = u32::from(u16::from_le_bytes([encoded[8], encoded[9]]));
    if width == 0 || height == 0 {
        return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
    }
    if width > limits.max_width || height > limits.max_height {
        return Err(Error::BudgetExceeded(BudgetKind::RasterBytes));
    }
    inspect_gif_extensions(encoded, cancel)?;
    let plan = plan_raster(
        width,
        height,
        SampleLayout::Rgba8,
        Orientation::NoTransforms,
        limits,
    )?;
    let canvas_pixels = u64::from(width)
        .checked_mul(u64::from(height))
        .ok_or(Error::SizeOverflow)?;
    let canvas_bytes = canvas_pixels.checked_mul(4).ok_or(Error::SizeOverflow)?;
    // Charge canvas zeroing and background fill before either operation. These
    // two canvas passes were previously included in the first frame's allowance.
    let mut work_units = encoded_bytes
        .checked_mul(2)
        .and_then(|work| work.checked_add(canvas_pixels.checked_mul(2)?))
        .ok_or(Error::SizeOverflow)?;
    if work_units > limits.budget.max_work_units() {
        return Err(Error::BudgetExceeded(BudgetKind::WorkUnits));
    }
    // `decode_animation` already charges the owned encoded snapshot; this is decoder workspace only.
    let workspace_bytes = canvas_bytes
        .checked_mul(3)
        .and_then(|bytes| bytes.checked_add(canvas_pixels))
        .and_then(|bytes| bytes.checked_add(GIF_FIXED_SCRATCH_BYTES))
        .ok_or(Error::SizeOverflow)?;
    if workspace_bytes > limits.max_decoder_bytes {
        return Err(Error::BudgetExceeded(BudgetKind::RasterBytes));
    }
    let minimum_total = encoded_bytes
        .checked_add(workspace_bytes)
        .and_then(|bytes| bytes.checked_add(plan.output_bytes))
        .ok_or(Error::SizeOverflow)?;
    if minimum_total > limits.budget.max_raster_bytes() {
        return Err(Error::BudgetExceeded(BudgetKind::RasterBytes));
    }
    let _workspace_permit = limits.resources.try_reserve_memory(workspace_bytes)?;
    let mut options = gif::DecodeOptions::new();
    options.set_color_output(gif::ColorOutput::Indexed);
    options.set_memory_limit(gif::MemoryLimit::Bytes(
        NonZeroU64::new(limits.max_decoder_bytes)
            .ok_or(Error::Malformed(MalformedReason::InvalidConfiguration))?,
    ));
    options.check_frame_consistency(true);
    // `check_lzw_end_code` stays off: gif 0.14 reports a missing end code for valid streams
    // whenever the end code was not yet buffered when the frame's pixels filled up, so the
    // verdict depends on read chunking rather than on the file. Short streams still fail
    // through frame-consistency and buffer-fill checks.
    let mut decoder = options
        .read_info(SnapshotReader::new(encoded, cancel))
        .map_err(|error| map_gif_error(error, cancel))?;
    if decoder.width() != width as u16 || decoder.height() != height as u16 {
        return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
    }
    if decoder.icc_profile().is_some() {
        return Err(Error::Unsupported(UnsupportedReason::ColorDescription));
    }
    let repeat = decoder.repeat();
    let mut canvas = zeroed_bytes(usize::try_from(canvas_bytes).map_err(|_| Error::SizeOverflow)?)?;
    let background = gif_background_pixel(&decoder);
    fill_canvas_rect(
        &mut canvas,
        width,
        (0, 0, width, height),
        background,
        cancel,
    )?;
    let mut frames = Vec::with_capacity(MAX_ANIMATION_FRAMES);
    let mut pending_disposal: Option<PendingGifDisposal> = None;

    loop {
        if is_cancelled() {
            return Err(Error::Cancelled);
        }
        let metadata = decoder
            .next_frame_info()
            .map_err(|error| map_gif_error(error, cancel))?
            .map(|metadata| GifFrameMetadata {
                rect: (
                    u32::from(metadata.left),
                    u32::from(metadata.top),
                    u32::from(metadata.width),
                    u32::from(metadata.height),
                ),
                disposal: metadata.dispose,
                delay: metadata.delay,
                needs_user_input: metadata.needs_user_input,
                transparent: metadata.transparent,
            });
        let Some(metadata) = metadata else {
            break;
        };
        if decoder.icc_profile().is_some() {
            return Err(Error::Unsupported(UnsupportedReason::ColorDescription));
        }
        if frames.len() == MAX_ANIMATION_FRAMES {
            return Err(Error::BudgetExceeded(BudgetKind::WorkUnits));
        }
        let rect = metadata.rect;
        let disposal = metadata.disposal;
        let delay = metadata.delay;
        let needs_user_input = metadata.needs_user_input;
        let transparent = metadata.transparent;
        if needs_user_input {
            return Err(Error::Unsupported(UnsupportedReason::UnsupportedFormat));
        }
        validate_frame_rect(rect.0, rect.1, rect.2, rect.3, width, height)?;
        let frame_pixels = u64::from(rect.2)
            .checked_mul(u64::from(rect.3))
            .ok_or(Error::SizeOverflow)?;
        let frame_work = canvas_pixels
            .checked_mul(if frames.is_empty() { 4 } else { 6 })
            .and_then(|work| work.checked_add(frame_pixels))
            .ok_or(Error::SizeOverflow)?;
        work_units = work_units
            .checked_add(frame_work)
            .ok_or(Error::SizeOverflow)?;
        let retained_bytes = plan
            .output_bytes
            .checked_mul(u64::try_from(frames.len() + 1).map_err(|_| Error::SizeOverflow)?)
            .ok_or(Error::SizeOverflow)?;
        let total_bytes = encoded_bytes
            .checked_add(workspace_bytes)
            .and_then(|bytes| bytes.checked_add(retained_bytes))
            .ok_or(Error::SizeOverflow)?;
        if work_units > limits.budget.max_work_units() {
            return Err(Error::BudgetExceeded(BudgetKind::WorkUnits));
        }
        if total_bytes > limits.budget.max_raster_bytes() {
            return Err(Error::BudgetExceeded(BudgetKind::RasterBytes));
        }

        if let Some((dispose, previous_rect, previous)) = pending_disposal.take() {
            match dispose {
                gif::DisposalMethod::Any | gif::DisposalMethod::Keep => {}
                gif::DisposalMethod::Background => {
                    fill_canvas_rect(&mut canvas, width, previous_rect, background, cancel)?;
                }
                gif::DisposalMethod::Previous => {
                    let previous = previous
                        .as_deref()
                        .ok_or(Error::Malformed(MalformedReason::InvalidEncodedData))?;
                    restore_canvas_rect(&mut canvas, width, previous_rect, previous, 4, cancel)?;
                }
            }
        }
        let history = if disposal == gif::DisposalMethod::Previous {
            Some(copy_canvas_rect(&canvas, width, rect, 4, cancel)?)
        } else {
            None
        };
        let raw_len = decoder.buffer_size();
        let expected_raw_len = usize::try_from(frame_pixels).map_err(|_| Error::SizeOverflow)?;
        if raw_len != expected_raw_len {
            return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
        }
        let mut raw = zeroed_bytes(raw_len)?;
        decoder
            .read_into_buffer(&mut raw)
            .map_err(|error| map_gif_error(error, cancel))?;
        let palette = decoder
            .palette()
            .map_err(|error| map_gif_error(error, cancel))?;
        compose_gif_subframe(&mut canvas, width, &raw, palette, transparent, rect, cancel)?;
        let duration = std::time::Duration::from_millis(
            u64::from(delay)
                .checked_mul(10)
                .ok_or(Error::SizeOverflow)?,
        );
        let output_permit = limits.resources.try_reserve_memory(plan.output_bytes)?;
        let mut normalized =
            zeroed_bytes(usize::try_from(plan.output_bytes).map_err(|_| Error::SizeOverflow)?)?;
        normalize_pixels(&canvas, &mut normalized, plan, true, &mut || {
            check_cancel(cancel)
        })?;
        let color = ColorDescription::new(
            ColorPrimaries::Srgb,
            TransferFunction::Srgb,
            AlphaMode::Straight,
        )
        .with_source_metadata(SourceProfile::AssumedSrgb, ColorRange::Full);
        let frame = DecodedFrame::new(
            DecodedFrameData {
                width: plan.output_width,
                height: plan.output_height,
                row_stride: plan.row_stride,
                channels: PixelChannels::Rgba,
                color,
                pixels: normalized,
                memory_permit: output_permit,
            },
            &limits.budget,
            cancel,
        )?;
        frames.push((frame, duration));
        pending_disposal = Some((disposal, rect, history));
    }
    if frames.is_empty() {
        return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
    }
    let loops = match repeat {
        gif::Repeat::Infinite => AnimationLoops::Infinite,
        gif::Repeat::Finite(repetitions) => {
            AnimationLoops::Finite(u32::from(repetitions).saturating_add(1))
        }
    };
    Animation::from_composed_frames(frames, loops)
}

type PendingGifDisposal = (gif::DisposalMethod, ApngRect, Option<Vec<u8>>);

#[derive(Clone, Copy)]
struct GifFrameMetadata {
    rect: ApngRect,
    disposal: gif::DisposalMethod,
    delay: u16,
    needs_user_input: bool,
    transparent: Option<u8>,
}

fn gif_background_pixel<R: Read>(decoder: &gif::Decoder<R>) -> [u8; 4] {
    decoder
        .bg_color()
        .and_then(|index| {
            let palette = decoder.global_palette()?;
            let offset = index.checked_mul(3)?;
            let color = palette.get(offset..offset.checked_add(3)?)?;
            Some([color[0], color[1], color[2], 255])
        })
        .unwrap_or([0, 0, 0, 0])
}

type ApngRect = (u32, u32, u32, u32);
type PendingApngDisposal = (png::DisposeOp, ApngRect, Option<Vec<u8>>);

struct ApngSubframe<'a> {
    source: &'a [u8],
    source_stride: usize,
    layout: SampleLayout,
    rect: ApngRect,
    blend: png::BlendOp,
    canvas_bpp: usize,
}

fn validate_frame_rect(
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    canvas_width: u32,
    canvas_height: u32,
) -> Result<(), Error> {
    if width == 0
        || height == 0
        || x.checked_add(width).is_none_or(|end| end > canvas_width)
        || y.checked_add(height).is_none_or(|end| end > canvas_height)
    {
        return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
    }
    Ok(())
}

fn apng_frame_duration(numerator: u16, denominator: u16) -> Result<std::time::Duration, Error> {
    let denominator = if denominator == 0 { 100 } else { denominator };
    let micros = u128::from(numerator)
        .checked_mul(1_000_000)
        .ok_or(Error::SizeOverflow)?
        / u128::from(denominator);
    Ok(std::time::Duration::from_micros(
        u64::try_from(micros).map_err(|_| Error::SizeOverflow)?,
    ))
}

fn compose_apng_subframe(
    canvas: &mut [u8],
    canvas_width: u32,
    subframe: ApngSubframe<'_>,
    cancel: &CancellationToken,
) -> Result<(), Error> {
    let ApngSubframe {
        source,
        source_stride,
        layout,
        rect,
        blend,
        canvas_bpp,
    } = subframe;
    let (x, y, width, height) = rect;
    let source_bpp = layout.bytes_per_pixel();
    let source_row = usize::try_from(width)
        .map_err(|_| Error::SizeOverflow)?
        .checked_mul(source_bpp)
        .ok_or(Error::SizeOverflow)?;
    if source_stride < source_row
        || source.len()
            < source_stride
                .checked_mul(usize::try_from(height).map_err(|_| Error::SizeOverflow)?)
                .ok_or(Error::SizeOverflow)?
    {
        return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
    }
    for row in 0..height {
        check_cancel(cancel)?;
        for col in 0..width {
            if col > 0 && (col as usize).is_multiple_of(NORMALIZATION_CANCEL_INTERVAL_PIXELS) {
                check_cancel(cancel)?;
            }
            let source_offset = usize::try_from(row)
                .map_err(|_| Error::SizeOverflow)?
                .checked_mul(source_stride)
                .and_then(|offset| {
                    usize::try_from(col)
                        .ok()
                        .and_then(|col| col.checked_mul(source_bpp))
                        .and_then(|col| offset.checked_add(col))
                })
                .ok_or(Error::SizeOverflow)?;
            let destination_offset = usize::try_from(y + row)
                .map_err(|_| Error::SizeOverflow)?
                .checked_mul(usize::try_from(canvas_width).map_err(|_| Error::SizeOverflow)?)
                .and_then(|offset| offset.checked_add(usize::try_from(x + col).ok()?))
                .and_then(|offset| offset.checked_mul(canvas_bpp))
                .ok_or(Error::SizeOverflow)?;
            let destination = &mut canvas[destination_offset..destination_offset + canvas_bpp];
            if canvas_bpp == 8 {
                let pixel = source_pixel_16(source, source_offset, layout)?;
                if blend == png::BlendOp::Source {
                    for (channel, value) in destination.as_chunks_mut::<2>().0.iter_mut().zip(pixel)
                    {
                        channel.copy_from_slice(&value.to_be_bytes());
                    }
                } else {
                    let original = [
                        u16::from_be_bytes([destination[0], destination[1]]),
                        u16::from_be_bytes([destination[2], destination[3]]),
                        u16::from_be_bytes([destination[4], destination[5]]),
                        u16::from_be_bytes([destination[6], destination[7]]),
                    ];
                    for (channel, value) in destination
                        .as_chunks_mut::<2>()
                        .0
                        .iter_mut()
                        .zip(apng_source_over(original, pixel, u16::MAX))
                    {
                        channel.copy_from_slice(&value.to_be_bytes());
                    }
                }
            } else {
                let pixel = source_pixel(source, source_offset, layout)?;
                if blend == png::BlendOp::Source {
                    destination.copy_from_slice(&pixel);
                } else {
                    let original = [
                        u16::from(destination[0]),
                        u16::from(destination[1]),
                        u16::from(destination[2]),
                        u16::from(destination[3]),
                    ];
                    let pixel = pixel.map(u16::from);
                    for (channel, value) in destination.iter_mut().zip(apng_source_over(
                        original,
                        pixel,
                        u8::MAX.into(),
                    )) {
                        *channel = value as u8;
                    }
                }
            }
        }
    }
    Ok(())
}

fn compose_gif_subframe(
    canvas: &mut [u8],
    canvas_width: u32,
    indices: &[u8],
    palette: &[u8],
    transparent: Option<u8>,
    rect: ApngRect,
    cancel: &CancellationToken,
) -> Result<(), Error> {
    let (x, y, width, height) = rect;
    let expected_len = usize::try_from(width)
        .map_err(|_| Error::SizeOverflow)?
        .checked_mul(usize::try_from(height).map_err(|_| Error::SizeOverflow)?)
        .ok_or(Error::SizeOverflow)?;
    if indices.len() != expected_len || palette.is_empty() || !palette.as_chunks::<3>().1.is_empty()
    {
        return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
    }
    let canvas_width = usize::try_from(canvas_width).map_err(|_| Error::SizeOverflow)?;
    let x = usize::try_from(x).map_err(|_| Error::SizeOverflow)?;
    let width = usize::try_from(width).map_err(|_| Error::SizeOverflow)?;
    for row in 0..height {
        check_cancel(cancel)?;
        let source_start = usize::try_from(row)
            .map_err(|_| Error::SizeOverflow)?
            .checked_mul(width)
            .ok_or(Error::SizeOverflow)?;
        let canvas_row = usize::try_from(y + row)
            .map_err(|_| Error::SizeOverflow)?
            .checked_mul(canvas_width)
            .and_then(|offset| offset.checked_add(x))
            .and_then(|offset| offset.checked_mul(4))
            .ok_or(Error::SizeOverflow)?;
        for col in 0..width {
            let source_offset = source_start.checked_add(col).ok_or(Error::SizeOverflow)?;
            let index = indices[source_offset];
            let palette_offset = usize::from(index)
                .checked_mul(3)
                .ok_or(Error::SizeOverflow)?;
            let color = palette
                .get(palette_offset..palette_offset + 3)
                .ok_or(Error::Malformed(MalformedReason::InvalidEncodedData))?;
            let destination_offset = canvas_row
                .checked_add(col.checked_mul(4).ok_or(Error::SizeOverflow)?)
                .ok_or(Error::SizeOverflow)?;
            source_over(
                &mut canvas[destination_offset..destination_offset + 4],
                [
                    color[0],
                    color[1],
                    color[2],
                    if transparent == Some(index) { 0 } else { 255 },
                ],
            );
        }
    }
    Ok(())
}

fn source_pixel(source: &[u8], offset: usize, layout: SampleLayout) -> Result<[u8; 4], Error> {
    match layout {
        SampleLayout::Gray8 => Ok([source[offset], source[offset], source[offset], 255]),
        SampleLayout::GrayAlpha8 => Ok([
            source[offset],
            source[offset],
            source[offset],
            source[offset + 1],
        ]),
        SampleLayout::Rgb8 => Ok([source[offset], source[offset + 1], source[offset + 2], 255]),
        SampleLayout::Rgba8 => Ok([
            source[offset],
            source[offset + 1],
            source[offset + 2],
            source[offset + 3],
        ]),
        _ => Err(Error::Unsupported(UnsupportedReason::SampleDepth)),
    }
}

fn source_over(destination: &mut [u8], source: [u8; 4]) {
    let source_alpha = u32::from(source[3]);
    let destination_alpha = u32::from(destination[3]);
    let inverse_source_alpha = 255 - source_alpha;
    let alpha_numerator = source_alpha * 255 + destination_alpha * inverse_source_alpha;
    if alpha_numerator == 0 {
        destination.copy_from_slice(&[0, 0, 0, 0]);
        return;
    }
    for channel in 0..3 {
        let numerator = u32::from(source[channel]) * source_alpha * 255
            + u32::from(destination[channel]) * destination_alpha * inverse_source_alpha;
        destination[channel] =
            u8::try_from((numerator + alpha_numerator / 2) / alpha_numerator).unwrap_or(255);
    }
    destination[3] = u8::try_from((alpha_numerator + 127) / 255).unwrap_or(255);
}

// PNG's 16-bit samples and our 16-bit composition canvas are big-endian.
fn source_pixel_16(source: &[u8], offset: usize, layout: SampleLayout) -> Result<[u16; 4], Error> {
    let end = offset
        .checked_add(layout.bytes_per_pixel())
        .ok_or(Error::SizeOverflow)?;
    let sample = source
        .get(offset..end)
        .ok_or(Error::Malformed(MalformedReason::InvalidEncodedData))?;
    let read = |channel: usize| u16::from_be_bytes([sample[channel * 2], sample[channel * 2 + 1]]);
    match layout {
        SampleLayout::Gray16 => Ok([read(0), read(0), read(0), u16::MAX]),
        SampleLayout::GrayAlpha16 => Ok([read(0), read(0), read(0), read(1)]),
        SampleLayout::Rgb16 => Ok([read(0), read(1), read(2), u16::MAX]),
        SampleLayout::Rgba16 => Ok([read(0), read(1), read(2), read(3)]),
        _ => Err(Error::Unsupported(UnsupportedReason::SampleDepth)),
    }
}

// Composite unassociated sRGB samples in linear light; alpha is always linear.
// Keep the canvas at the source sample depth, rounding only after each OVER.
fn apng_source_over(destination: [u16; 4], source: [u16; 4], maximum: u16) -> [u16; 4] {
    let max = u64::from(maximum);
    let source_alpha = u64::from(source[3]);
    let destination_alpha = u64::from(destination[3]);
    let alpha_numerator = source_alpha * max + destination_alpha * (max - source_alpha);
    if alpha_numerator == 0 {
        return [0; 4];
    }
    if source_alpha == 0 {
        return destination;
    }
    if source_alpha == max || destination_alpha == 0 {
        return source;
    }
    let max_f = f64::from(maximum);
    let decode = |pixel: [u16; 4]| {
        decode_srgb(
            EncodedSrgb::new(
                f64::from(pixel[0]) / max_f,
                f64::from(pixel[1]) / max_f,
                f64::from(pixel[2]) / max_f,
            )
            .expect("integer samples are in the unit interval"),
        )
    };
    let src = decode(source);
    let dst = decode(destination);
    let weight = (source_alpha * max) as f64 / alpha_numerator as f64;
    let mix = |s: f64, d: f64| (s * weight + d * (1.0 - weight)).clamp(0.0, 1.0);
    let linear = LinearRgb::new(
        mix(src.red(), dst.red()),
        mix(src.green(), dst.green()),
        mix(src.blue(), dst.blue()),
    )
    .expect("a convex combination of unit samples remains in range");
    let encoded = encode_srgb(linear);
    let quantize = |value: f64| (value.clamp(0.0, 1.0) * max_f).round() as u16;
    [
        quantize(encoded.red()),
        quantize(encoded.green()),
        quantize(encoded.blue()),
        ((alpha_numerator + max / 2) / max) as u16,
    ]
}

fn clear_canvas_rect(
    canvas: &mut [u8],
    canvas_width: u32,
    rect: (u32, u32, u32, u32),
    bytes_per_pixel: usize,
    cancel: &CancellationToken,
) -> Result<(), Error> {
    let (x, y, width, height) = rect;
    let canvas_width = usize::try_from(canvas_width).map_err(|_| Error::SizeOverflow)?;
    let x = usize::try_from(x).map_err(|_| Error::SizeOverflow)?;
    let row_bytes = usize::try_from(width)
        .map_err(|_| Error::SizeOverflow)?
        .checked_mul(bytes_per_pixel)
        .ok_or(Error::SizeOverflow)?;
    for row in y..y + height {
        check_cancel(cancel)?;
        let start = usize::try_from(row)
            .map_err(|_| Error::SizeOverflow)?
            .checked_mul(canvas_width)
            .and_then(|offset| offset.checked_add(x))
            .and_then(|offset| offset.checked_mul(bytes_per_pixel))
            .ok_or(Error::SizeOverflow)?;
        canvas[start..start + row_bytes].fill(0);
    }
    Ok(())
}

fn fill_canvas_rect(
    canvas: &mut [u8],
    canvas_width: u32,
    rect: (u32, u32, u32, u32),
    pixel: [u8; 4],
    cancel: &CancellationToken,
) -> Result<(), Error> {
    let (x, y, width, height) = rect;
    let canvas_width = usize::try_from(canvas_width).map_err(|_| Error::SizeOverflow)?;
    let x = usize::try_from(x).map_err(|_| Error::SizeOverflow)?;
    let row_bytes = usize::try_from(width)
        .map_err(|_| Error::SizeOverflow)?
        .checked_mul(4)
        .ok_or(Error::SizeOverflow)?;
    for row in y..y + height {
        check_cancel(cancel)?;
        let start = (usize::try_from(row)
            .map_err(|_| Error::SizeOverflow)?
            .checked_mul(canvas_width)
            .and_then(|offset| offset.checked_add(x))
            .ok_or(Error::SizeOverflow)?)
        .checked_mul(4)
        .ok_or(Error::SizeOverflow)?;
        let end = start.checked_add(row_bytes).ok_or(Error::SizeOverflow)?;
        for destination in canvas[start..end].chunks_mut(4) {
            destination.copy_from_slice(&pixel);
        }
    }
    Ok(())
}

fn copy_canvas_rect(
    canvas: &[u8],
    canvas_width: u32,
    rect: (u32, u32, u32, u32),
    bytes_per_pixel: usize,
    cancel: &CancellationToken,
) -> Result<Vec<u8>, Error> {
    let (x, y, width, height) = rect;
    let len = usize::try_from(width)
        .map_err(|_| Error::SizeOverflow)?
        .checked_mul(usize::try_from(height).map_err(|_| Error::SizeOverflow)?)
        .and_then(|pixels| pixels.checked_mul(bytes_per_pixel))
        .ok_or(Error::SizeOverflow)?;
    let mut copy = zeroed_bytes(len)?;
    let row_bytes = usize::try_from(width)
        .map_err(|_| Error::SizeOverflow)?
        .checked_mul(bytes_per_pixel)
        .ok_or(Error::SizeOverflow)?;
    let canvas_width = usize::try_from(canvas_width).map_err(|_| Error::SizeOverflow)?;
    let x = usize::try_from(x).map_err(|_| Error::SizeOverflow)?;
    for row in 0..height {
        check_cancel(cancel)?;
        let source_start = (usize::try_from(y + row)
            .map_err(|_| Error::SizeOverflow)?
            .checked_mul(canvas_width)
            .and_then(|offset| offset.checked_add(x))
            .ok_or(Error::SizeOverflow)?)
        .checked_mul(bytes_per_pixel)
        .ok_or(Error::SizeOverflow)?;
        let destination_start = usize::try_from(row)
            .map_err(|_| Error::SizeOverflow)?
            .checked_mul(row_bytes)
            .ok_or(Error::SizeOverflow)?;
        copy[destination_start..destination_start + row_bytes]
            .copy_from_slice(&canvas[source_start..source_start + row_bytes]);
    }
    Ok(copy)
}

fn restore_canvas_rect(
    canvas: &mut [u8],
    canvas_width: u32,
    rect: (u32, u32, u32, u32),
    previous: &[u8],
    bytes_per_pixel: usize,
    cancel: &CancellationToken,
) -> Result<(), Error> {
    let (x, y, width, height) = rect;
    let row_bytes = usize::try_from(width)
        .map_err(|_| Error::SizeOverflow)?
        .checked_mul(bytes_per_pixel)
        .ok_or(Error::SizeOverflow)?;
    let canvas_width = usize::try_from(canvas_width).map_err(|_| Error::SizeOverflow)?;
    let x = usize::try_from(x).map_err(|_| Error::SizeOverflow)?;
    for row in 0..height {
        check_cancel(cancel)?;
        let destination_start = (usize::try_from(y + row)
            .map_err(|_| Error::SizeOverflow)?
            .checked_mul(canvas_width)
            .and_then(|offset| offset.checked_add(x))
            .ok_or(Error::SizeOverflow)?)
        .checked_mul(bytes_per_pixel)
        .ok_or(Error::SizeOverflow)?;
        let source_start = usize::try_from(row)
            .map_err(|_| Error::SizeOverflow)?
            .checked_mul(row_bytes)
            .ok_or(Error::SizeOverflow)?;
        canvas[destination_start..destination_start + row_bytes]
            .copy_from_slice(&previous[source_start..source_start + row_bytes]);
    }
    Ok(())
}

fn decode_image_with_jpeg_poller<F>(
    input: &mut dyn ReadSeek,
    limits: &DecodeLimits,
    cancel: &CancellationToken,
    jpeg_cancel_poller: F,
) -> Result<DecodedFrame, Error>
where
    F: FnMut(usize) -> Result<(), Error>,
{
    decode_image_with_pollers(
        input,
        limits,
        cancel,
        jpeg_cancel_poller,
        || check_cancel(cancel),
        zeroed_bytes,
    )
}

fn decode_image_with_pollers<F, G, A>(
    input: &mut dyn ReadSeek,
    limits: &DecodeLimits,
    cancel: &CancellationToken,
    mut jpeg_cancel_poller: F,
    mut normalization_cancel_poller: G,
    mut allocate_output: A,
) -> Result<DecodedFrame, Error>
where
    F: FnMut(usize) -> Result<(), Error>,
    G: FnMut() -> Result<(), Error>,
    A: FnMut(usize) -> Result<Vec<u8>, Error>,
{
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    if limits.max_width == 0
        || limits.max_height == 0
        || limits.max_encoded_bytes == 0
        || limits.max_decoder_bytes == 0
    {
        return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
    }

    let _decode_permit = limits.resources.try_acquire_decode()?;
    let (start, encoded_len) = inspect_extent(input, limits.max_encoded_bytes, cancel)?;
    if encoded_len == 0 {
        return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
    }
    if encoded_len > limits.budget.max_raster_bytes() {
        return Err(Error::BudgetExceeded(BudgetKind::RasterBytes));
    }

    let mut prefix = [0_u8; INPUT_PREFIX_BYTES];
    let prefix_len = read_prefix(input, start, encoded_len, &mut prefix, cancel)?;
    let codec = sniff_format(&prefix[..prefix_len])?;
    if codec == Codec::Gif {
        return Err(Error::Unsupported(UnsupportedReason::UnsupportedFormat));
    }
    if limits.max_decoder_bytes < CODEC_READER_BUFFER_BYTES as u64 {
        return Err(Error::BudgetExceeded(BudgetKind::RasterBytes));
    }
    let header_work = match codec {
        Codec::Png => encoded_len
            .checked_mul(PNG_CRC_WORK_PER_BYTE)
            .ok_or(Error::SizeOverflow)?,
        Codec::Jpeg | Codec::Gif | Codec::Webp => encoded_len,
    };
    if header_work > limits.budget.max_work_units() {
        return Err(Error::BudgetExceeded(BudgetKind::WorkUnits));
    }

    let snapshot_permit = limits.resources.try_reserve_memory(encoded_len)?;
    let snapshot_len = usize::try_from(encoded_len).map_err(|_| Error::SizeOverflow)?;
    let mut snapshot = zeroed_bytes(snapshot_len)?;
    snapshot[..prefix_len].copy_from_slice(&prefix[..prefix_len]);
    read_snapshot_remainder(input, &mut snapshot[prefix_len..], cancel)?;
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }

    let result = match codec {
        Codec::Gif => Err(Error::Unsupported(UnsupportedReason::UnsupportedFormat)),
        Codec::Png => decode_png(&snapshot, limits, cancel, &mut normalization_cancel_poller),
        Codec::Webp => Err(classify_webp(&snapshot, cancel)),
        Codec::Jpeg => decode_jpeg_with_reader_and_pollers_and_output_allocator(
            &snapshot,
            limits,
            cancel,
            SnapshotReader::new(&snapshot, cancel),
            &mut jpeg_cancel_poller,
            &mut normalization_cancel_poller,
            &mut allocate_output,
        ),
    };
    drop(snapshot);
    drop(snapshot_permit);
    result
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Codec {
    Png,
    Jpeg,
    Gif,
    Webp,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SampleLayout {
    Gray8,
    GrayAlpha8,
    Rgb8,
    Rgba8,
    Gray16,
    GrayAlpha16,
    Rgb16,
    Rgba16,
}

impl SampleLayout {
    const fn bytes_per_pixel(self) -> usize {
        match self {
            Self::Gray8 => 1,
            Self::GrayAlpha8 => 2,
            Self::Rgb8 => 3,
            Self::Rgba8 => 4,
            Self::Gray16 => 2,
            Self::GrayAlpha16 => 4,
            Self::Rgb16 => 6,
            Self::Rgba16 => 8,
        }
    }

    const fn has_alpha(self) -> bool {
        matches!(
            self,
            Self::GrayAlpha8 | Self::Rgba8 | Self::GrayAlpha16 | Self::Rgba16
        )
    }

    const fn is_rgb(self) -> bool {
        matches!(self, Self::Rgb8 | Self::Rgba8 | Self::Rgb16 | Self::Rgba16)
    }

    const fn is_sixteen_bit(self) -> bool {
        matches!(
            self,
            Self::Gray16 | Self::GrayAlpha16 | Self::Rgb16 | Self::Rgba16
        )
    }

    const fn output_channels(self) -> usize {
        if self.has_alpha() { 4 } else { 3 }
    }
}

#[derive(Clone, Copy, Debug)]
struct RasterPlan {
    source_width: u32,
    source_height: u32,
    output_width: u32,
    output_height: u32,
    row_stride: usize,
    source_row_stride: usize,
    source_bytes: u64,
    output_bytes: u64,
    temporary_source_bytes: u64,
    pixel_count: u64,
    layout: SampleLayout,
    orientation: Orientation,
}

fn plan_raster(
    source_width: u32,
    source_height: u32,
    layout: SampleLayout,
    orientation: Orientation,
    limits: &DecodeLimits,
) -> Result<RasterPlan, Error> {
    if source_width == 0 || source_height == 0 {
        return Err(Error::Malformed(MalformedReason::EmptyDimensions));
    }
    let (output_width, output_height) = if orientation_swaps_axes(orientation) {
        (source_height, source_width)
    } else {
        (source_width, source_height)
    };
    if output_width > limits.max_width || output_height > limits.max_height {
        return Err(Error::BudgetExceeded(BudgetKind::WorkUnits));
    }

    let source_width_usize = usize::try_from(source_width).map_err(|_| Error::SizeOverflow)?;
    let source_height_usize = usize::try_from(source_height).map_err(|_| Error::SizeOverflow)?;
    let source_row_stride = source_width_usize
        .checked_mul(layout.bytes_per_pixel())
        .ok_or(Error::SizeOverflow)?;
    let source_len = source_row_stride
        .checked_mul(source_height_usize)
        .ok_or(Error::SizeOverflow)?;
    let source_layout =
        std::alloc::Layout::array::<u8>(source_len).map_err(|_| Error::SizeOverflow)?;

    let output_width_usize = usize::try_from(output_width).map_err(|_| Error::SizeOverflow)?;
    let output_height_usize = usize::try_from(output_height).map_err(|_| Error::SizeOverflow)?;
    let output_channels = layout.output_channels();
    let row_stride = output_width_usize
        .checked_mul(output_channels)
        .ok_or(Error::SizeOverflow)?;
    let output_len = row_stride
        .checked_mul(output_height_usize)
        .ok_or(Error::SizeOverflow)?;
    let output_layout =
        std::alloc::Layout::array::<u8>(output_len).map_err(|_| Error::SizeOverflow)?;
    let pixel_count = u64::from(source_width)
        .checked_mul(u64::from(source_height))
        .ok_or(Error::SizeOverflow)?;
    let source_bytes = u64::try_from(source_layout.size()).map_err(|_| Error::SizeOverflow)?;
    let output_bytes = u64::try_from(output_layout.size()).map_err(|_| Error::SizeOverflow)?;
    let direct_output = orientation == Orientation::NoTransforms
        && matches!(layout, SampleLayout::Rgb8 | SampleLayout::Rgba8)
        && source_bytes == output_bytes;

    Ok(RasterPlan {
        source_width,
        source_height,
        output_width,
        output_height,
        row_stride,
        source_row_stride,
        source_bytes,
        output_bytes,
        temporary_source_bytes: if direct_output { 0 } else { source_bytes },
        pixel_count,
        layout,
        orientation,
    })
}

fn reserve_plan(
    plan: RasterPlan,
    encoded_bytes: u64,
    scratch_bytes: u64,
    work_units: u64,
    limits: &DecodeLimits,
) -> Result<(MemoryPermit, Option<MemoryPermit>, MemoryPermit), Error> {
    let local_decoder_bytes = scratch_bytes
        .checked_add(plan.temporary_source_bytes)
        .ok_or(Error::SizeOverflow)?;
    if local_decoder_bytes > limits.max_decoder_bytes {
        return Err(Error::BudgetExceeded(BudgetKind::RasterBytes));
    }
    let job_bytes = encoded_bytes
        .checked_add(local_decoder_bytes)
        .and_then(|bytes| bytes.checked_add(plan.output_bytes))
        .ok_or(Error::SizeOverflow)?;
    if job_bytes > limits.budget.max_raster_bytes() {
        return Err(Error::BudgetExceeded(BudgetKind::RasterBytes));
    }
    if work_units > limits.budget.max_work_units() {
        return Err(Error::BudgetExceeded(BudgetKind::WorkUnits));
    }

    let scratch_permit = limits.resources.try_reserve_memory(scratch_bytes)?;
    let source_permit = if plan.temporary_source_bytes == 0 {
        None
    } else {
        Some(
            limits
                .resources
                .try_reserve_memory(plan.temporary_source_bytes)?,
        )
    };
    let output_permit = limits.resources.try_reserve_memory(plan.output_bytes)?;
    Ok((scratch_permit, source_permit, output_permit))
}

fn classify_webp(encoded: &[u8], cancel: &CancellationToken) -> Error {
    match inspect_webp_container(encoded, cancel) {
        Err(error) => error,
        Ok(container) if container.animated => Error::Unsupported(UnsupportedReason::AnimatedImage),
        Ok(_) => Error::Unsupported(UnsupportedReason::StillWebp),
    }
}

fn decode_png(
    encoded: &[u8],
    limits: &DecodeLimits,
    cancel: &CancellationToken,
    normalization_cancel_poller: &mut impl FnMut() -> Result<(), Error>,
) -> Result<DecodedFrame, Error> {
    decode_png_with_reader_and_normalization_poller(
        encoded,
        limits,
        cancel,
        SnapshotReader::new(encoded, cancel),
        normalization_cancel_poller,
    )
}

#[cfg(test)]
fn decode_png_with_reader<R: Read + Seek>(
    encoded: &[u8],
    limits: &DecodeLimits,
    cancel: &CancellationToken,
    codec_source: R,
) -> Result<DecodedFrame, Error> {
    let mut normalization_cancel_poller = || check_cancel(cancel);
    decode_png_with_reader_and_normalization_poller(
        encoded,
        limits,
        cancel,
        codec_source,
        &mut normalization_cancel_poller,
    )
}

fn decode_png_with_reader_and_normalization_poller<R, F>(
    encoded: &[u8],
    limits: &DecodeLimits,
    cancel: &CancellationToken,
    codec_source: R,
    normalization_cancel_poller: &mut F,
) -> Result<DecodedFrame, Error>
where
    R: Read + Seek,
    F: FnMut() -> Result<(), Error>,
{
    let header = inspect_png(encoded, cancel)?;
    if header.animation.is_some() {
        return Err(Error::Unsupported(UnsupportedReason::AnimatedImage));
    }
    if let Some(reason) = header.unsupported {
        return Err(Error::Unsupported(reason));
    }
    let layout = header.sample_layout()?;
    let plan = plan_raster(
        header.width,
        header.height,
        layout,
        header.orientation,
        limits,
    )?;
    let scratch_bytes = png_scratch_bound(&header, plan)?;
    let encoded_bytes = u64::try_from(encoded.len()).map_err(|_| Error::SizeOverflow)?;
    let work_units = png_work_units(encoded_bytes, plan)?;
    let (_scratch_permit, _source_permit, output_permit) =
        reserve_plan(plan, encoded_bytes, scratch_bytes, work_units, limits)?;
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }

    let buffered = BufReader::with_capacity(CODEC_READER_BUFFER_BYTES, codec_source);
    let png_limits = png::Limits {
        bytes: usize::try_from(scratch_bytes).map_err(|_| Error::SizeOverflow)?,
    };
    let mut decoder = png::Decoder::new_with_limits(buffered, png_limits);
    decoder.set_ignore_text_chunk(true);
    decoder.set_ignore_iccp_chunk(true);
    decoder.set_transformations(png::Transformations::EXPAND);
    let mut reader = decoder
        .read_info()
        .map_err(|error| map_png_error(error, cancel))?;

    let (actual_layout, actual_depth) = png_output_layout(reader.output_color_type())?;
    if actual_layout != layout
        || actual_depth != layout.is_sixteen_bit()
        || reader.info().width != header.width
        || reader.info().height != header.height
        || reader.output_buffer_size()
            != Some(usize::try_from(plan.source_bytes).map_err(|_| Error::SizeOverflow)?)
    {
        return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
    }

    let mut output =
        zeroed_bytes(usize::try_from(plan.output_bytes).map_err(|_| Error::SizeOverflow)?)?;
    let mut source = if plan.temporary_source_bytes == 0 {
        None
    } else {
        Some(zeroed_bytes(
            usize::try_from(plan.source_bytes).map_err(|_| Error::SizeOverflow)?,
        )?)
    };
    let frame_info = match source.as_mut() {
        Some(source) => reader.next_frame(source),
        None => reader.next_frame(&mut output),
    }
    .map_err(|error| map_png_error(error, cancel))?;
    if frame_info.width != header.width
        || frame_info.height != header.height
        || frame_info.line_size != plan.source_row_stride
    {
        return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
    }
    reader
        .finish()
        .map_err(|error| map_png_error(error, cancel))?;
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }

    if let Some(source) = source.as_ref() {
        normalize_pixels(source, &mut output, plan, true, normalization_cancel_poller)?;
    }
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    let (channels, alpha) = if layout.has_alpha() {
        (PixelChannels::Rgba, AlphaMode::Straight)
    } else {
        (PixelChannels::Rgb, AlphaMode::Opaque)
    };
    let color = ColorDescription::new(ColorPrimaries::Srgb, TransferFunction::Srgb, alpha)
        .with_source_metadata(header.source_profile, ColorRange::Full);
    DecodedFrame::new(
        DecodedFrameData {
            width: plan.output_width,
            height: plan.output_height,
            row_stride: plan.row_stride,
            channels,
            color,
            pixels: output,
            memory_permit: output_permit,
        },
        &limits.budget,
        cancel,
    )
}

#[derive(Clone, Copy, Debug)]
struct PngHeader {
    width: u32,
    height: u32,
    bit_depth: u8,
    color_type: u8,
    max_non_idat_chunk_bytes: usize,
    palette_entries: usize,
    transparency_len: Option<usize>,
    orientation: Orientation,
    source_profile: SourceProfile,
    has_srgb: bool,
    gamma: Option<u32>,
    chromaticities: Option<[u32; 8]>,
    animation: Option<(u32, u32)>,
    frame_controls: u32,
    unsupported: Option<UnsupportedReason>,
}

impl PngHeader {
    fn sample_layout(self) -> Result<SampleLayout, Error> {
        let transparent = self.transparency_len.is_some();
        let layout = match (self.color_type, self.bit_depth, transparent) {
            (0, 1 | 2 | 4 | 8, false) => SampleLayout::Gray8,
            (0, 1 | 2 | 4 | 8, true) => SampleLayout::GrayAlpha8,
            (0, 16, false) => SampleLayout::Gray16,
            (0, 16, true) => SampleLayout::GrayAlpha16,
            (2, 8, false) => SampleLayout::Rgb8,
            (2, 8, true) => SampleLayout::Rgba8,
            (2, 16, false) => SampleLayout::Rgb16,
            (2, 16, true) => SampleLayout::Rgba16,
            (3, _, false) => SampleLayout::Rgb8,
            (3, _, true) => SampleLayout::Rgba8,
            (4, 8, _) => SampleLayout::GrayAlpha8,
            (4, 16, _) => SampleLayout::GrayAlpha16,
            (6, 8, _) => SampleLayout::Rgba8,
            (6, 16, _) => SampleLayout::Rgba16,
            _ => return Err(Error::Unsupported(UnsupportedReason::SampleDepth)),
        };
        Ok(layout)
    }
}

fn inspect_png(encoded: &[u8], cancel: &CancellationToken) -> Result<PngHeader, Error> {
    if encoded.len() < PNG_SIGNATURE.len() || &encoded[..PNG_SIGNATURE.len()] != PNG_SIGNATURE {
        return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
    }
    let mut header = PngHeader {
        width: 0,
        height: 0,
        bit_depth: 0,
        color_type: 0,
        max_non_idat_chunk_bytes: 0,
        palette_entries: 0,
        transparency_len: None,
        orientation: Orientation::NoTransforms,
        source_profile: SourceProfile::AssumedSrgb,
        has_srgb: false,
        gamma: None,
        chromaticities: None,
        animation: None,
        frame_controls: 0,
        unsupported: None,
    };
    let mut offset = PNG_SIGNATURE.len();
    let mut seen_ihdr = false;
    let mut seen_plte = false;
    let mut seen_trns = false;
    let mut seen_exif = false;
    let mut seen_idat = false;
    let mut idat_ended = false;
    let mut seen_iend = false;

    while offset < encoded.len() {
        check_cancel_periodically(cancel, offset)?;
        let fixed_end = offset.checked_add(12).ok_or(Error::SizeOverflow)?;
        if fixed_end > encoded.len() {
            return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
        }
        let chunk_len_u32 = u32::from_be_bytes([
            encoded[offset],
            encoded[offset + 1],
            encoded[offset + 2],
            encoded[offset + 3],
        ]);
        let chunk_len = usize::try_from(chunk_len_u32).map_err(|_| Error::SizeOverflow)?;
        let payload_start = offset.checked_add(8).ok_or(Error::SizeOverflow)?;
        let payload_end = payload_start
            .checked_add(chunk_len)
            .ok_or(Error::SizeOverflow)?;
        let chunk_end = payload_end.checked_add(4).ok_or(Error::SizeOverflow)?;
        if chunk_end > encoded.len() {
            return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
        }
        let chunk_type: [u8; 4] = encoded[offset + 4..offset + 8]
            .try_into()
            .map_err(|_| Error::Malformed(MalformedReason::InvalidEncodedData))?;
        if &chunk_type != b"IDAT" {
            header.max_non_idat_chunk_bytes = header.max_non_idat_chunk_bytes.max(chunk_len);
        }
        let payload = &encoded[payload_start..payload_end];
        let expected_crc = u32::from_be_bytes(
            encoded[payload_end..chunk_end]
                .try_into()
                .map_err(|_| Error::Malformed(MalformedReason::InvalidEncodedData))?,
        );
        if png_crc32(&encoded[offset + 4..payload_end], cancel)? != expected_crc {
            return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
        }
        if !chunk_type.iter().all(u8::is_ascii_alphabetic) || chunk_type[2].is_ascii_lowercase() {
            return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
        }
        if !seen_ihdr {
            if &chunk_type != b"IHDR" || chunk_len != 13 {
                return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
            }
            seen_ihdr = true;
        } else if &chunk_type == b"IHDR" {
            return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
        }
        if seen_idat && &chunk_type != b"IDAT" {
            idat_ended = true;
        }
        if &chunk_type == b"IDAT" {
            if idat_ended {
                return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
            }
            seen_idat = true;
        }

        match &chunk_type {
            b"IHDR" => {
                header.width = u32::from_be_bytes(
                    payload[0..4]
                        .try_into()
                        .map_err(|_| Error::Malformed(MalformedReason::InvalidEncodedData))?,
                );
                header.height = u32::from_be_bytes(
                    payload[4..8]
                        .try_into()
                        .map_err(|_| Error::Malformed(MalformedReason::InvalidEncodedData))?,
                );
                header.bit_depth = payload[8];
                header.color_type = payload[9];
                if payload[10] != 0 || payload[11] != 0 || payload[12] > 1 {
                    return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
                }
                if header.width == 0 || header.height == 0 {
                    return Err(Error::Malformed(MalformedReason::EmptyDimensions));
                }
                if header.width > 0x7fff_ffff || header.height > 0x7fff_ffff {
                    return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
                }
                validate_png_depth(header.color_type, header.bit_depth)?;
            }
            b"PLTE" => {
                if seen_plte || seen_idat || chunk_len == 0 || chunk_len > 768 || chunk_len % 3 != 0
                {
                    return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
                }
                if matches!(header.color_type, 0 | 4) {
                    return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
                }
                seen_plte = true;
                header.palette_entries = chunk_len / 3;
            }
            b"tRNS" => {
                if seen_trns || seen_idat {
                    return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
                }
                seen_trns = true;
                header.transparency_len = Some(chunk_len);
            }
            b"gAMA" => {
                if header.gamma.is_some() || seen_idat || chunk_len != 4 {
                    return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
                }
                let gamma = u32::from_be_bytes(
                    payload
                        .try_into()
                        .map_err(|_| Error::Malformed(MalformedReason::InvalidEncodedData))?,
                );
                if gamma == 0 {
                    return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
                }
                header.gamma = Some(gamma);
            }
            b"cHRM" => {
                if header.chromaticities.is_some() || seen_idat || chunk_len != 32 {
                    return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
                }
                let mut values = [0_u32; 8];
                for (index, value) in values.iter_mut().enumerate() {
                    let start = index.checked_mul(4).ok_or(Error::SizeOverflow)?;
                    *value = u32::from_be_bytes(
                        payload[start..start + 4]
                            .try_into()
                            .map_err(|_| Error::Malformed(MalformedReason::InvalidEncodedData))?,
                    );
                }
                if values.iter().any(|value| *value > 100_000)
                    || values
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .any(|xy| xy[0] + xy[1] > 100_000)
                {
                    return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
                }
                header.chromaticities = Some(values);
            }
            b"sRGB" => {
                if header.has_srgb || seen_idat || chunk_len != 1 || payload[0] > 3 {
                    return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
                }
                header.has_srgb = true;
                header.source_profile = SourceProfile::Srgb;
            }
            b"iCCP" => {
                if seen_idat {
                    return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
                }
                validate_iccp(payload)?;
                header.source_profile = SourceProfile::EmbeddedIcc;
                header.unsupported = Some(UnsupportedReason::ColorDescription);
            }
            b"eXIf" => {
                if seen_exif || seen_idat {
                    return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
                }
                seen_exif = true;
                let metadata = parse_tiff_metadata(payload)?;
                if let Some(orientation) = metadata.orientation {
                    header.orientation = orientation;
                }
                if let Some(profile) = metadata.source_profile {
                    header.source_profile = profile;
                    if profile != SourceProfile::Srgb {
                        header
                            .unsupported
                            .get_or_insert(UnsupportedReason::ColorDescription);
                    }
                }
            }
            b"acTL" => {
                if header.animation.is_some() || seen_idat || chunk_len != 8 {
                    return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
                }
                let frame_count = u32::from_be_bytes(
                    payload[0..4]
                        .try_into()
                        .map_err(|_| Error::Malformed(MalformedReason::InvalidEncodedData))?,
                );
                let plays = u32::from_be_bytes(
                    payload[4..8]
                        .try_into()
                        .map_err(|_| Error::Malformed(MalformedReason::InvalidEncodedData))?,
                );
                if frame_count == 0 {
                    return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
                }
                header.animation = Some((frame_count, plays));
            }
            b"fcTL" => {
                if header.animation.is_none() {
                    header
                        .unsupported
                        .get_or_insert(UnsupportedReason::AnimatedImage);
                }
                header.frame_controls = header
                    .frame_controls
                    .checked_add(1)
                    .ok_or(Error::SizeOverflow)?;
            }
            b"fdAT" => {
                if header.animation.is_none() {
                    header
                        .unsupported
                        .get_or_insert(UnsupportedReason::AnimatedImage);
                }
            }
            b"cICP" | b"mDCv" | b"cLLi" => {
                header
                    .unsupported
                    .get_or_insert(UnsupportedReason::ColorDescription);
            }
            b"IDAT" => {}
            b"IEND" => {
                if chunk_len != 0 || !seen_idat || chunk_end != encoded.len() {
                    return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
                }
                seen_iend = true;
                offset = chunk_end;
                break;
            }
            _ => {
                if chunk_type[0].is_ascii_uppercase() {
                    header
                        .unsupported
                        .get_or_insert(UnsupportedReason::UnsupportedFormat);
                }
            }
        }
        offset = chunk_end;
    }

    if !seen_ihdr || !seen_idat || !seen_iend || offset != encoded.len() {
        return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
    }
    if header.color_type == 3
        && (!seen_plte
            || header.palette_entries > (1_usize << header.bit_depth)
            || header
                .transparency_len
                .is_some_and(|length| length > header.palette_entries))
    {
        return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
    }
    if let Some(length) = header.transparency_len {
        let valid = match header.color_type {
            0 => length == 2,
            2 => length == 6,
            3 => length > 0 && length <= header.palette_entries,
            _ => false,
        };
        if !valid {
            return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
        }
    }
    if !header.has_srgb && (header.gamma.is_some() || header.chromaticities.is_some()) {
        header
            .unsupported
            .get_or_insert(UnsupportedReason::ColorDescription);
    }
    if header.has_srgb
        && (header.gamma.is_some_and(|gamma| gamma != PNG_SRGB_GAMMA)
            || header
                .chromaticities
                .is_some_and(|values| values != PNG_SRGB_CHROMATICITIES))
    {
        header
            .unsupported
            .get_or_insert(UnsupportedReason::ColorDescription);
    }
    Ok(header)
}

fn validate_png_depth(color_type: u8, bit_depth: u8) -> Result<(), Error> {
    let supported_combination = match color_type {
        0 => matches!(bit_depth, 1 | 2 | 4 | 8 | 16),
        2 => matches!(bit_depth, 8 | 16),
        3 => matches!(bit_depth, 1 | 2 | 4 | 8),
        4 => matches!(bit_depth, 8 | 16),
        6 => matches!(bit_depth, 8 | 16),
        _ => false,
    };
    if supported_combination {
        Ok(())
    } else {
        Err(Error::Malformed(MalformedReason::InvalidEncodedData))
    }
}

fn validate_iccp(payload: &[u8]) -> Result<(), Error> {
    let name_end = payload
        .iter()
        .position(|byte| *byte == 0)
        .ok_or(Error::Malformed(MalformedReason::InvalidEncodedData))?;
    if !(1..=79).contains(&name_end)
        || payload.get(name_end + 1) != Some(&0)
        || payload.len() <= name_end + 2
    {
        return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
    }
    Ok(())
}

fn png_crc32(bytes: &[u8], cancel: &CancellationToken) -> Result<u32, Error> {
    let mut crc = !0_u32;
    for (index, byte) in bytes.iter().copied().enumerate() {
        check_cancel_periodically(cancel, index)?;
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = 0_u32.wrapping_sub(crc & 1);
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    Ok(!crc)
}

fn png_output_layout(
    (color, depth): (png::ColorType, png::BitDepth),
) -> Result<(SampleLayout, bool), Error> {
    let layout = match (color, depth) {
        (png::ColorType::Grayscale, png::BitDepth::Eight) => SampleLayout::Gray8,
        (png::ColorType::GrayscaleAlpha, png::BitDepth::Eight) => SampleLayout::GrayAlpha8,
        (png::ColorType::Rgb, png::BitDepth::Eight) => SampleLayout::Rgb8,
        (png::ColorType::Rgba, png::BitDepth::Eight) => SampleLayout::Rgba8,
        (png::ColorType::Grayscale, png::BitDepth::Sixteen) => SampleLayout::Gray16,
        (png::ColorType::GrayscaleAlpha, png::BitDepth::Sixteen) => SampleLayout::GrayAlpha16,
        (png::ColorType::Rgb, png::BitDepth::Sixteen) => SampleLayout::Rgb16,
        (png::ColorType::Rgba, png::BitDepth::Sixteen) => SampleLayout::Rgba16,
        _ => return Err(Error::Unsupported(UnsupportedReason::SampleDepth)),
    };
    Ok((layout, layout.is_sixteen_bit()))
}

fn png_scratch_bound(header: &PngHeader, plan: RasterPlan) -> Result<u64, Error> {
    let encoded_samples = match header.color_type {
        0 | 3 => 1_u64,
        2 => 3,
        4 => 2,
        6 => 4,
        _ => return Err(Error::Malformed(MalformedReason::InvalidEncodedData)),
    };
    let raw_bits = u64::from(header.width)
        .checked_mul(encoded_samples)
        .and_then(|value| value.checked_mul(u64::from(header.bit_depth)))
        .ok_or(Error::SizeOverflow)?;
    let raw_row = raw_bits
        .checked_add(7)
        .map(|value| value / 8)
        .and_then(|value| value.checked_add(1))
        .ok_or(Error::SizeOverflow)?;
    let decoded_row = u64::try_from(plan.source_row_stride).map_err(|_| Error::SizeOverflow)?;
    let row_scratch = raw_row
        .checked_mul(2)
        .and_then(|value| value.checked_add(decoded_row.checked_mul(2)?))
        .ok_or(Error::SizeOverflow)?;
    // The PNG stream decoder buffers one complete non-IDAT chunk at a time; IDAT is streamed.
    let chunk_buffer_capacity = header
        .max_non_idat_chunk_bytes
        .max(CODEC_READER_BUFFER_BYTES)
        .checked_next_power_of_two()
        .ok_or(Error::SizeOverflow)?;
    let chunk_buffer_bytes =
        u64::try_from(chunk_buffer_capacity).map_err(|_| Error::SizeOverflow)?;
    PNG_FIXED_SCRATCH_BYTES
        .checked_add(row_scratch)
        .and_then(|value| value.checked_add(CODEC_READER_BUFFER_BYTES as u64))
        .and_then(|value| value.checked_add(chunk_buffer_bytes))
        .ok_or(Error::SizeOverflow)
}

fn png_work_units(encoded_bytes: u64, plan: RasterPlan) -> Result<u64, Error> {
    let decoded = plan.pixel_count.checked_mul(2).ok_or(Error::SizeOverflow)?;
    encoded_bytes
        .checked_mul(PNG_CRC_WORK_PER_BYTE)
        .and_then(|value| value.checked_add(decoded))
        .ok_or(Error::SizeOverflow)
}

#[derive(Clone, Copy, Debug, Default)]
struct JpegComponent {
    id: u8,
    horizontal_sampling: u8,
    vertical_sampling: u8,
}

#[derive(Clone, Copy, Debug)]
struct JpegHeader {
    width: u32,
    height: u32,
    precision: u8,
    progressive: bool,
    components: [JpegComponent; 4],
    component_count: usize,
    max_horizontal_sampling: u8,
    max_vertical_sampling: u8,
    scan_count: usize,
    first_scan_components: usize,
    scan_block_work: u64,
    exif_bytes: u64,
    orientation: Orientation,
    source_profile: SourceProfile,
    unsupported: Option<UnsupportedReason>,
}

#[cfg(test)]
fn decode_jpeg_with_reader_and_poller<R, F>(
    encoded: &[u8],
    limits: &DecodeLimits,
    cancel: &CancellationToken,
    codec_source: R,
    cancel_poller: &mut F,
) -> Result<DecodedFrame, Error>
where
    R: Read + Seek,
    F: FnMut(usize) -> Result<(), Error>,
{
    let mut normalization_cancel_poller = || check_cancel(cancel);
    let mut allocate_output = |len| zeroed_bytes(len);
    decode_jpeg_with_reader_and_pollers_and_output_allocator(
        encoded,
        limits,
        cancel,
        codec_source,
        cancel_poller,
        &mut normalization_cancel_poller,
        &mut allocate_output,
    )
}

fn decode_jpeg_with_reader_and_pollers_and_output_allocator<R, F, G, A>(
    encoded: &[u8],
    limits: &DecodeLimits,
    cancel: &CancellationToken,
    codec_source: R,
    cancel_poller: &mut F,
    normalization_cancel_poller: &mut G,
    allocate_output: &mut A,
) -> Result<DecodedFrame, Error>
where
    R: Read + Seek,
    F: FnMut(usize) -> Result<(), Error>,
    G: FnMut() -> Result<(), Error>,
    A: FnMut(usize) -> Result<Vec<u8>, Error>,
{
    let header = inspect_jpeg_with_poller(encoded, cancel_poller)?;
    if let Some(reason) = header.unsupported {
        return Err(Error::Unsupported(reason));
    }
    if header.precision != 8 {
        return Err(Error::Unsupported(UnsupportedReason::SampleDepth));
    }
    let layout = match header.component_count {
        1 => SampleLayout::Gray8,
        3 => SampleLayout::Rgb8,
        _ => return Err(Error::Unsupported(UnsupportedReason::PixelFormat)),
    };
    let plan = plan_raster(
        header.width,
        header.height,
        layout,
        header.orientation,
        limits,
    )?;
    let scratch_bytes = jpeg_scratch_bound(header)?;
    let encoded_bytes = u64::try_from(encoded.len()).map_err(|_| Error::SizeOverflow)?;
    let work_units = jpeg_work_units(header, plan, encoded_bytes)?;
    let (_scratch_permit, _source_permit, output_permit) =
        reserve_plan(plan, encoded_bytes, scratch_bytes, work_units, limits)?;
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }

    let options = DecoderOptions::new_safe()
        .set_max_width(
            usize::try_from(limits.max_width.max(header.width)).map_err(|_| Error::SizeOverflow)?,
        )
        .set_max_height(
            usize::try_from(limits.max_height.max(header.height))
                .map_err(|_| Error::SizeOverflow)?,
        )
        .set_strict_mode(true)
        .set_use_unsafe(false)
        .jpeg_set_max_scans(header.scan_count)
        .jpeg_set_out_colorspace(if layout == SampleLayout::Gray8 {
            ColorSpace::Luma
        } else {
            ColorSpace::RGB
        });
    if header.scan_count == 0 {
        return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
    }
    let buffered = BufReader::with_capacity(CODEC_READER_BUFFER_BYTES, codec_source);
    let mut decoder = JpegDecoder::new_with_options(buffered, options);
    decoder
        .decode_headers()
        .map_err(|error| map_jpeg_error(error, cancel))?;
    if decoder.dimensions()
        != Some((
            usize::try_from(header.width).map_err(|_| Error::SizeOverflow)?,
            usize::try_from(header.height).map_err(|_| Error::SizeOverflow)?,
        ))
    {
        return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
    }
    let input_color = decoder
        .input_colorspace()
        .ok_or(Error::Malformed(MalformedReason::InvalidEncodedData))?;
    if (header.component_count == 1 && input_color != ColorSpace::Luma)
        || (header.component_count == 3
            && !matches!(input_color, ColorSpace::RGB | ColorSpace::YCbCr))
    {
        return Err(Error::Unsupported(UnsupportedReason::PixelFormat));
    }
    let expected_color = if layout == SampleLayout::Gray8 {
        ColorSpace::Luma
    } else {
        ColorSpace::RGB
    };
    if decoder.output_colorspace() != Some(expected_color)
        || decoder.output_buffer_size()
            != Some(usize::try_from(plan.source_bytes).map_err(|_| Error::SizeOverflow)?)
    {
        return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
    }
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }

    let mut output =
        allocate_output(usize::try_from(plan.output_bytes).map_err(|_| Error::SizeOverflow)?)?;
    let mut source = if plan.temporary_source_bytes == 0 {
        None
    } else {
        Some(zeroed_bytes(
            usize::try_from(plan.source_bytes).map_err(|_| Error::SizeOverflow)?,
        )?)
    };
    match source.as_mut() {
        Some(source) => decoder.decode_into(source),
        None => decoder.decode_into(&mut output),
    }
    .map_err(|error| map_jpeg_error(error, cancel))?;
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    if let Some(source) = source.as_ref() {
        normalize_pixels(
            source,
            &mut output,
            plan,
            false,
            normalization_cancel_poller,
        )?;
    }
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    DecodedFrame::new(
        DecodedFrameData {
            width: plan.output_width,
            height: plan.output_height,
            row_stride: plan.row_stride,
            channels: PixelChannels::Rgb,
            color: ColorDescription::new(
                ColorPrimaries::Srgb,
                TransferFunction::Srgb,
                AlphaMode::Opaque,
            )
            .with_source_metadata(header.source_profile, ColorRange::Unspecified),
            pixels: output,
            memory_permit: output_permit,
        },
        &limits.budget,
        cancel,
    )
}

fn inspect_jpeg_with_poller<F>(encoded: &[u8], cancel_poller: &mut F) -> Result<JpegHeader, Error>
where
    F: FnMut(usize) -> Result<(), Error>,
{
    if encoded.len() < 4 || encoded[..2] != [0xff, 0xd8] {
        return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
    }
    let mut header = JpegHeader {
        width: 0,
        height: 0,
        precision: 0,
        progressive: false,
        components: [JpegComponent::default(); 4],
        component_count: 0,
        max_horizontal_sampling: 0,
        max_vertical_sampling: 0,
        scan_count: 0,
        first_scan_components: 0,
        scan_block_work: 0,
        exif_bytes: 0,
        orientation: Orientation::NoTransforms,
        source_profile: SourceProfile::AssumedSrgb,
        unsupported: None,
    };
    let mut offset = 2_usize;
    let mut pending_marker = None;
    let mut saw_sof = false;
    let mut saw_sos = false;
    let mut saw_exif = false;

    loop {
        cancel_poller(offset)?;
        let marker = match pending_marker.take() {
            Some(marker) => marker,
            None => read_jpeg_marker(encoded, &mut offset, cancel_poller)?,
        };
        if marker == 0xd9 {
            if !saw_sos || offset != encoded.len() {
                return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
            }
            break;
        }
        if marker == 0xd8 || marker == 0x01 || (0xd0..=0xd7).contains(&marker) {
            if marker == 0xd8 {
                return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
            }
            continue;
        }
        let length_end = offset.checked_add(2).ok_or(Error::SizeOverflow)?;
        if length_end > encoded.len() {
            return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
        }
        let segment_len = usize::from(u16::from_be_bytes([encoded[offset], encoded[offset + 1]]));
        if segment_len < 2 {
            return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
        }
        let payload_start = length_end;
        let payload_len = segment_len - 2;
        let payload_end = payload_start
            .checked_add(payload_len)
            .filter(|end| *end <= encoded.len())
            .ok_or(Error::Malformed(MalformedReason::InvalidEncodedData))?;
        let payload = &encoded[payload_start..payload_end];
        offset = payload_end;

        if is_jpeg_sof(marker) {
            if saw_sof {
                return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
            }
            saw_sof = true;
            parse_jpeg_sof(marker, payload, &mut header)?;
        }
        match marker {
            0xe1 => {
                if payload.starts_with(b"Exif\0\0") {
                    if saw_exif {
                        return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
                    }
                    saw_exif = true;
                    let tiff = &payload[6..];
                    header.exif_bytes =
                        u64::try_from(tiff.len()).map_err(|_| Error::SizeOverflow)?;
                    let metadata = parse_tiff_metadata(tiff)?;
                    if let Some(orientation) = metadata.orientation {
                        header.orientation = orientation;
                    }
                    if let Some(profile) = metadata.source_profile {
                        header.source_profile = profile;
                        if profile != SourceProfile::Srgb {
                            header
                                .unsupported
                                .get_or_insert(UnsupportedReason::ColorDescription);
                        }
                    }
                } else {
                    header
                        .unsupported
                        .get_or_insert(UnsupportedReason::UnsupportedFormat);
                }
            }
            0xe2 => {
                if payload.starts_with(b"ICC_PROFILE\0") {
                    if payload.len() < 14
                        || payload[12] == 0
                        || payload[13] == 0
                        || payload[12] > payload[13]
                    {
                        return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
                    }
                    header
                        .unsupported
                        .get_or_insert(UnsupportedReason::ColorDescription);
                } else {
                    header
                        .unsupported
                        .get_or_insert(UnsupportedReason::UnsupportedFormat);
                }
            }
            0xed => {
                header
                    .unsupported
                    .get_or_insert(UnsupportedReason::UnsupportedFormat);
            }
            0xda => {
                if !saw_sof {
                    return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
                }
                let scan_components = parse_jpeg_sos(payload, &header)?;
                if header.scan_count == 0 {
                    header.first_scan_components = scan_components;
                }
                header.scan_count = header
                    .scan_count
                    .checked_add(1)
                    .ok_or(Error::SizeOverflow)?;
                header.scan_block_work = header
                    .scan_block_work
                    .checked_add(jpeg_scan_blocks(payload, &header)?)
                    .ok_or(Error::SizeOverflow)?;
                saw_sos = true;
                let (marker, has_entropy_data) =
                    scan_until_marker(encoded, &mut offset, cancel_poller)?;
                if !has_entropy_data {
                    return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
                }
                pending_marker = Some(marker);
            }
            0xc4 | 0xdb | 0xdd | 0xfe | 0xe0 | 0xee => {}
            _ if is_jpeg_sof(marker) => {}
            _ if (0xe0..=0xef).contains(&marker) => {
                header
                    .unsupported
                    .get_or_insert(UnsupportedReason::UnsupportedFormat);
            }
            _ => {
                header
                    .unsupported
                    .get_or_insert(UnsupportedReason::UnsupportedFormat);
            }
        }
    }
    if !saw_sof || !saw_sos {
        return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
    }
    Ok(header)
}

fn is_jpeg_sof(marker: u8) -> bool {
    (0xc0..=0xcf).contains(&marker) && !matches!(marker, 0xc4 | 0xc8 | 0xcc)
}

fn parse_jpeg_sof(marker: u8, payload: &[u8], header: &mut JpegHeader) -> Result<(), Error> {
    if payload.len() < 6 {
        return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
    }
    header.precision = payload[0];
    header.height = u32::from(u16::from_be_bytes([payload[1], payload[2]]));
    header.width = u32::from(u16::from_be_bytes([payload[3], payload[4]]));
    let component_count = usize::from(payload[5]);
    let required_len = 6_usize
        .checked_add(component_count.checked_mul(3).ok_or(Error::SizeOverflow)?)
        .ok_or(Error::SizeOverflow)?;
    if component_count == 0 || payload.len() != required_len {
        return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
    }
    if header.width == 0 || header.height == 0 {
        return Err(Error::Malformed(MalformedReason::EmptyDimensions));
    }
    if marker != 0xc0 && marker != 0xc2 {
        header
            .unsupported
            .get_or_insert(UnsupportedReason::UnsupportedFormat);
    }
    header.progressive = marker == 0xc2;
    if component_count > header.components.len() {
        return Err(Error::Unsupported(UnsupportedReason::PixelFormat));
    }
    if !matches!(component_count, 1 | 3) {
        header
            .unsupported
            .get_or_insert(UnsupportedReason::PixelFormat);
    }
    if !matches!(header.precision, 8 | 12 | 16) {
        return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
    }
    if header.precision != 8 {
        header
            .unsupported
            .get_or_insert(UnsupportedReason::SampleDepth);
    }
    header.component_count = component_count;
    for index in 0..component_count {
        let base = 6_usize
            .checked_add(index.checked_mul(3).ok_or(Error::SizeOverflow)?)
            .ok_or(Error::SizeOverflow)?;
        let id = payload[base];
        let sampling = payload[base + 1];
        let horizontal_sampling = sampling >> 4;
        let vertical_sampling = sampling & 0x0f;
        let quant_table = payload[base + 2];
        if horizontal_sampling == 0
            || horizontal_sampling > 4
            || vertical_sampling == 0
            || vertical_sampling > 4
            || quant_table > 3
            || header.components[..index]
                .iter()
                .any(|component| component.id == id)
        {
            return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
        }
        header.components[index] = JpegComponent {
            id,
            horizontal_sampling,
            vertical_sampling,
        };
        header.max_horizontal_sampling = header.max_horizontal_sampling.max(horizontal_sampling);
        header.max_vertical_sampling = header.max_vertical_sampling.max(vertical_sampling);
    }
    Ok(())
}

fn parse_jpeg_sos(payload: &[u8], header: &JpegHeader) -> Result<usize, Error> {
    if payload.is_empty() {
        return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
    }
    let count = usize::from(payload[0]);
    let expected_len = 4_usize
        .checked_add(count.checked_mul(2).ok_or(Error::SizeOverflow)?)
        .ok_or(Error::SizeOverflow)?;
    if count == 0 || count > header.component_count || payload.len() != expected_len {
        return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
    }
    for index in 0..count {
        let id = payload[1 + index * 2];
        if !header.components[..header.component_count]
            .iter()
            .any(|component| component.id == id)
        {
            return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
        }
        if payload[1..1 + index * 2]
            .as_chunks::<2>()
            .0
            .iter()
            .any(|previous| previous[0] == id)
        {
            return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
        }
    }
    Ok(count)
}

fn jpeg_scan_blocks(payload: &[u8], header: &JpegHeader) -> Result<u64, Error> {
    let scan_count = usize::from(payload[0]);
    let width = u64::from(header.width);
    let height = u64::from(header.height);
    if scan_count == 1 {
        let id = payload[1];
        let component = header.components[..header.component_count]
            .iter()
            .find(|component| component.id == id)
            .ok_or(Error::Malformed(MalformedReason::InvalidEncodedData))?;
        let columns = width.checked_add(7).ok_or(Error::SizeOverflow)? / 8;
        let rows = height.checked_add(7).ok_or(Error::SizeOverflow)? / 8;
        return columns
            .checked_mul(rows)
            .and_then(|blocks| blocks.checked_mul(u64::from(component.horizontal_sampling)))
            .and_then(|blocks| blocks.checked_mul(u64::from(component.vertical_sampling)))
            .ok_or(Error::SizeOverflow);
    }
    let mcu_width = u64::from(header.max_horizontal_sampling)
        .checked_mul(8)
        .ok_or(Error::SizeOverflow)?;
    let mcu_height = u64::from(header.max_vertical_sampling)
        .checked_mul(8)
        .ok_or(Error::SizeOverflow)?;
    let columns = width
        .checked_add(mcu_width - 1)
        .ok_or(Error::SizeOverflow)?
        / mcu_width;
    let rows = height
        .checked_add(mcu_height - 1)
        .ok_or(Error::SizeOverflow)?
        / mcu_height;
    let mcu_count = columns.checked_mul(rows).ok_or(Error::SizeOverflow)?;
    let mut blocks_per_mcu = 0_u64;
    for index in 0..scan_count {
        let id = payload[1 + index * 2];
        let component = header.components[..header.component_count]
            .iter()
            .find(|component| component.id == id)
            .ok_or(Error::Malformed(MalformedReason::InvalidEncodedData))?;
        blocks_per_mcu = blocks_per_mcu
            .checked_add(
                u64::from(component.horizontal_sampling)
                    .checked_mul(u64::from(component.vertical_sampling))
                    .ok_or(Error::SizeOverflow)?,
            )
            .ok_or(Error::SizeOverflow)?;
    }
    mcu_count
        .checked_mul(blocks_per_mcu)
        .ok_or(Error::SizeOverflow)
}

fn jpeg_scratch_bound(header: JpegHeader) -> Result<u64, Error> {
    let mut row_scratch = 0_u64;
    let mut sampling_products = 0_u64;
    let max_sampling_ratio = u64::from(header.max_horizontal_sampling)
        .checked_mul(u64::from(header.max_vertical_sampling))
        .ok_or(Error::SizeOverflow)?;
    let mut first_component_width_stride = 0_u64;

    for (index, component) in header.components[..header.component_count]
        .iter()
        .enumerate()
    {
        let mcu_columns = u64::from(header.width)
            .checked_add(
                u64::from(header.max_horizontal_sampling)
                    .checked_mul(8)
                    .ok_or(Error::SizeOverflow)?
                    - 1,
            )
            .ok_or(Error::SizeOverflow)?
            / (u64::from(header.max_horizontal_sampling) * 8);
        let component_width_stride = mcu_columns
            .checked_mul(u64::from(component.horizontal_sampling))
            .ok_or(Error::SizeOverflow)?;
        if index == 0 {
            first_component_width_stride = component_width_stride;
        }
        let component_width = component_width_stride
            .checked_mul(8)
            .ok_or(Error::SizeOverflow)?;
        let vertical = u64::from(component.vertical_sampling);
        let component_row = component_width
            .checked_mul(vertical)
            .and_then(|value| value.checked_mul(8))
            .and_then(|value| value.checked_mul(2))
            // zune-jpeg keeps two previous/current sample rows and two
            // upsampling buffers per component while decoding subsampled JPEGs.
            .and_then(|value| {
                let row_buffers = component_width
                    .checked_mul(vertical)?
                    .checked_mul(4)?
                    .checked_add(
                        component_width
                            .checked_mul(vertical)?
                            .checked_mul(max_sampling_ratio)?
                            .checked_mul(2)?,
                    )?
                    .checked_add(
                        component_width
                            .checked_mul(max_sampling_ratio)?
                            .checked_mul(16)?,
                    )?;
                value.checked_add(row_buffers)
            })
            .ok_or(Error::SizeOverflow)?;
        row_scratch = row_scratch
            .checked_add(component_row)
            .ok_or(Error::SizeOverflow)?;
        sampling_products = sampling_products
            .checked_add(
                u64::from(component.horizontal_sampling)
                    .checked_mul(u64::from(component.vertical_sampling))
                    .ok_or(Error::SizeOverflow)?,
            )
            .ok_or(Error::SizeOverflow)?;
    }
    // Progressive or non-interleaved scans retain coefficient blocks per
    // frame. The sum of sampling products bounds all component block grids.
    let coefficient_scratch =
        if header.progressive || header.first_scan_components < header.component_count {
            let block_columns = u64::from(header.width)
                .checked_add(7)
                .ok_or(Error::SizeOverflow)?
                / 8;
            let block_rows = u64::from(header.height)
                .checked_add(7)
                .ok_or(Error::SizeOverflow)?
                / 8;
            block_columns
                .checked_mul(block_rows)
                .and_then(|blocks| blocks.checked_mul(sampling_products))
                .and_then(|blocks| blocks.checked_mul(64))
                .and_then(|values| values.checked_mul(2))
                .ok_or(Error::SizeOverflow)?
        } else {
            0
        };
    let interleaved_scan_scratch = first_component_width_stride
        .checked_mul(2)
        .ok_or(Error::SizeOverflow)?;
    JPEG_FIXED_SCRATCH_BYTES
        .checked_add(JPEG_EXIF_SCRATCH_BYTES)
        .and_then(|value| value.checked_add(CODEC_READER_BUFFER_BYTES as u64))
        .and_then(|value| value.checked_add(row_scratch))
        .and_then(|value| value.checked_add(interleaved_scan_scratch))
        .and_then(|value| value.checked_add(coefficient_scratch))
        .and_then(|value| value.checked_add(header.exif_bytes))
        .ok_or(Error::SizeOverflow)
}

fn jpeg_work_units(header: JpegHeader, plan: RasterPlan, encoded_bytes: u64) -> Result<u64, Error> {
    let scan_work = header
        .scan_block_work
        .checked_mul(64)
        .ok_or(Error::SizeOverflow)?;
    let raster_work = plan.pixel_count.checked_mul(2).ok_or(Error::SizeOverflow)?;
    scan_work
        .checked_add(raster_work)
        .and_then(|value| value.checked_add(encoded_bytes))
        .ok_or(Error::SizeOverflow)
}

fn read_jpeg_marker<F>(
    encoded: &[u8],
    offset: &mut usize,
    cancel_poller: &mut F,
) -> Result<u8, Error>
where
    F: FnMut(usize) -> Result<(), Error>,
{
    if encoded.get(*offset) != Some(&0xff) {
        return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
    }
    while encoded.get(*offset) == Some(&0xff) {
        cancel_poller(*offset)?;
        *offset = offset.checked_add(1).ok_or(Error::SizeOverflow)?;
    }
    let marker = *encoded
        .get(*offset)
        .ok_or(Error::Malformed(MalformedReason::InvalidEncodedData))?;
    *offset = offset.checked_add(1).ok_or(Error::SizeOverflow)?;
    if marker == 0 {
        return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
    }
    Ok(marker)
}

fn scan_until_marker<F>(
    encoded: &[u8],
    offset: &mut usize,
    cancel_poller: &mut F,
) -> Result<(u8, bool), Error>
where
    F: FnMut(usize) -> Result<(), Error>,
{
    let mut has_entropy_data = false;
    loop {
        cancel_poller(*offset)?;
        let byte = *encoded
            .get(*offset)
            .ok_or(Error::Malformed(MalformedReason::InvalidEncodedData))?;
        *offset = offset.checked_add(1).ok_or(Error::SizeOverflow)?;
        if byte != 0xff {
            has_entropy_data = true;
            continue;
        }
        while encoded.get(*offset) == Some(&0xff) {
            cancel_poller(*offset)?;
            *offset = offset.checked_add(1).ok_or(Error::SizeOverflow)?;
        }
        let marker = *encoded
            .get(*offset)
            .ok_or(Error::Malformed(MalformedReason::InvalidEncodedData))?;
        *offset = offset.checked_add(1).ok_or(Error::SizeOverflow)?;
        if marker == 0 {
            has_entropy_data = true;
            continue;
        }
        if (0xd0..=0xd7).contains(&marker) {
            continue;
        }
        return Ok((marker, has_entropy_data));
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct ExifMetadata {
    // None means the TIFF had no Orientation tag; decoder headers default to identity.
    orientation: Option<Orientation>,
    source_profile: Option<SourceProfile>,
}

fn invalid_exif_data() -> Error {
    Error::Malformed(MalformedReason::InvalidEncodedData)
}

fn parse_tiff_metadata(tiff: &[u8]) -> Result<ExifMetadata, Error> {
    let mut metadata = ExifMetadata::default();
    if tiff.len() < 8 {
        return Err(invalid_exif_data());
    }
    let little_endian = match &tiff[..2] {
        b"II" => true,
        b"MM" => false,
        _ => return Err(invalid_exif_data()),
    };
    if read_tiff_u16(&tiff[2..4], little_endian) != 42 {
        return Err(invalid_exif_data());
    }
    let ifd0_offset = usize::try_from(read_tiff_u32(&tiff[4..8], little_endian))
        .map_err(|_| invalid_exif_data())?;
    let Some((entries_start, entry_count)) = tiff_ifd_entries(tiff, ifd0_offset, little_endian)
    else {
        return Err(invalid_exif_data());
    };
    let mut exif_ifd_offset = None;
    for index in 0..entry_count {
        let entry_start = index
            .checked_mul(12)
            .and_then(|offset| entries_start.checked_add(offset))
            .ok_or_else(invalid_exif_data)?;
        let entry_end = entry_start.checked_add(12).ok_or_else(invalid_exif_data)?;
        let entry = tiff
            .get(entry_start..entry_end)
            .ok_or_else(invalid_exif_data)?;
        let tag = read_tiff_u16(&entry[0..2], little_endian);
        let value_type = read_tiff_u16(&entry[2..4], little_endian);
        let value_count = read_tiff_u32(&entry[4..8], little_endian);
        if tag == 0x0112 {
            if value_type != 3 || value_count != 1 || metadata.orientation.is_some() {
                return Err(invalid_exif_data());
            }
            let value = u8::try_from(read_tiff_u16(&entry[8..10], little_endian))
                .map_err(|_| invalid_exif_data())?;
            metadata.orientation =
                Some(Orientation::from_exif(value).ok_or_else(invalid_exif_data)?);
        } else if tag == 0x8769 {
            if value_type != 4 || value_count != 1 || exif_ifd_offset.is_some() {
                return Err(invalid_exif_data());
            }
            exif_ifd_offset = Some(
                usize::try_from(read_tiff_u32(&entry[8..12], little_endian))
                    .map_err(|_| invalid_exif_data())?,
            );
        }
    }
    let Some(exif_ifd_offset) = exif_ifd_offset else {
        return Ok(metadata);
    };
    let Some((entries_start, entry_count)) = tiff_ifd_entries(tiff, exif_ifd_offset, little_endian)
    else {
        return Err(invalid_exif_data());
    };
    for index in 0..entry_count {
        let entry_start = index
            .checked_mul(12)
            .and_then(|offset| entries_start.checked_add(offset))
            .ok_or_else(invalid_exif_data)?;
        let entry_end = entry_start.checked_add(12).ok_or_else(invalid_exif_data)?;
        let entry = tiff
            .get(entry_start..entry_end)
            .ok_or_else(invalid_exif_data)?;
        if read_tiff_u16(&entry[0..2], little_endian) != 0xa001 {
            continue;
        }
        let value_type = read_tiff_u16(&entry[2..4], little_endian);
        let value_count = read_tiff_u32(&entry[4..8], little_endian);
        if value_type != 3 || value_count != 1 || metadata.source_profile.is_some() {
            return Err(invalid_exif_data());
        }
        metadata.source_profile = Some(match read_tiff_u16(&entry[8..10], little_endian) {
            1 => SourceProfile::Srgb,
            0xffff => SourceProfile::Uncalibrated,
            value => SourceProfile::Other(value),
        });
    }
    Ok(metadata)
}

fn tiff_ifd_entries(tiff: &[u8], ifd_offset: usize, little_endian: bool) -> Option<(usize, usize)> {
    let count_end = ifd_offset.checked_add(2)?;
    let entry_count = usize::from(read_tiff_u16(
        tiff.get(ifd_offset..count_end)?,
        little_endian,
    ));
    let entries_end = count_end.checked_add(entry_count.checked_mul(12)?)?;
    tiff.get(count_end..entries_end)?;
    Some((count_end, entry_count))
}

fn read_tiff_u16(bytes: &[u8], little_endian: bool) -> u16 {
    let value = [bytes[0], bytes[1]];
    if little_endian {
        u16::from_le_bytes(value)
    } else {
        u16::from_be_bytes(value)
    }
}

fn read_tiff_u32(bytes: &[u8], little_endian: bool) -> u32 {
    let value = [bytes[0], bytes[1], bytes[2], bytes[3]];
    if little_endian {
        u32::from_le_bytes(value)
    } else {
        u32::from_be_bytes(value)
    }
}

fn orientation_swaps_axes(orientation: Orientation) -> bool {
    matches!(
        orientation,
        Orientation::Rotate90
            | Orientation::Rotate270
            | Orientation::Rotate90FlipH
            | Orientation::Rotate270FlipH
    )
}

fn normalize_pixels<F>(
    source: &[u8],
    output: &mut [u8],
    plan: RasterPlan,
    source_big_endian: bool,
    normalization_cancel_poller: &mut F,
) -> Result<(), Error>
where
    F: FnMut() -> Result<(), Error>,
{
    let source_width = usize::try_from(plan.source_width).map_err(|_| Error::SizeOverflow)?;
    let source_height = usize::try_from(plan.source_height).map_err(|_| Error::SizeOverflow)?;
    let output_width = usize::try_from(plan.output_width).map_err(|_| Error::SizeOverflow)?;
    let output_channels = plan.layout.output_channels();
    for y in 0..source_height {
        normalization_cancel_poller()?;
        for x in 0..source_width {
            if x > 0 && x.is_multiple_of(NORMALIZATION_CANCEL_INTERVAL_PIXELS) {
                normalization_cancel_poller()?;
            }
            let source_offset = y
                .checked_mul(plan.source_row_stride)
                .and_then(|offset| {
                    offset.checked_add(x.checked_mul(plan.layout.bytes_per_pixel())?)
                })
                .ok_or(Error::SizeOverflow)?;
            let rgba = read_pixel(source, source_offset, plan.layout, source_big_endian)?;
            let (output_x, output_y) = orient_coordinate(
                u32::try_from(x).map_err(|_| Error::SizeOverflow)?,
                u32::try_from(y).map_err(|_| Error::SizeOverflow)?,
                plan,
            );
            let output_offset = usize::try_from(output_y)
                .map_err(|_| Error::SizeOverflow)?
                .checked_mul(output_width)
                .and_then(|index| index.checked_add(usize::try_from(output_x).ok()?))
                .and_then(|index| index.checked_mul(output_channels))
                .ok_or(Error::SizeOverflow)?;
            let end = output_offset
                .checked_add(output_channels)
                .ok_or(Error::SizeOverflow)?;
            let pixel = output
                .get_mut(output_offset..end)
                .ok_or(Error::Malformed(MalformedReason::InvalidEncodedData))?;
            pixel[0] = rgba[0];
            pixel[1] = rgba[1];
            pixel[2] = rgba[2];
            if output_channels == 4 {
                pixel[3] = rgba[3];
            }
        }
    }
    Ok(())
}

fn orient_coordinate(x: u32, y: u32, plan: RasterPlan) -> (u32, u32) {
    let right = plan.source_width - 1 - x;
    let bottom = plan.source_height - 1 - y;
    match plan.orientation {
        Orientation::NoTransforms => (x, y),
        Orientation::FlipHorizontal => (right, y),
        Orientation::Rotate180 => (right, bottom),
        Orientation::FlipVertical => (x, bottom),
        Orientation::Rotate90 => (bottom, x),
        Orientation::Rotate270 => (y, right),
        Orientation::Rotate90FlipH => (y, x),
        Orientation::Rotate270FlipH => (bottom, right),
    }
}

fn read_pixel(
    source: &[u8],
    offset: usize,
    layout: SampleLayout,
    source_big_endian: bool,
) -> Result<[u8; 4], Error> {
    let end = offset
        .checked_add(layout.bytes_per_pixel())
        .ok_or(Error::SizeOverflow)?;
    let sample = source
        .get(offset..end)
        .ok_or(Error::Malformed(MalformedReason::InvalidEncodedData))?;
    let gray = || sample_8_or_16(sample, layout.is_sixteen_bit(), 0, source_big_endian);
    let alpha = || {
        let channel = if layout.is_rgb() { 3 } else { 1 };
        sample_8_or_16(sample, layout.is_sixteen_bit(), channel, source_big_endian)
    };
    if layout.is_rgb() {
        Ok([
            sample_8_or_16(sample, layout.is_sixteen_bit(), 0, source_big_endian)?,
            sample_8_or_16(sample, layout.is_sixteen_bit(), 1, source_big_endian)?,
            sample_8_or_16(sample, layout.is_sixteen_bit(), 2, source_big_endian)?,
            if layout.has_alpha() { alpha()? } else { 255 },
        ])
    } else {
        let gray = gray()?;
        Ok([
            gray,
            gray,
            gray,
            if layout.has_alpha() { alpha()? } else { 255 },
        ])
    }
}

fn sample_8_or_16(
    sample: &[u8],
    sixteen_bit: bool,
    channel: usize,
    source_big_endian: bool,
) -> Result<u8, Error> {
    if sixteen_bit {
        let offset = channel.checked_mul(2).ok_or(Error::SizeOverflow)?;
        let bytes = sample
            .get(offset..offset + 2)
            .ok_or(Error::Malformed(MalformedReason::InvalidEncodedData))?;
        let value = if source_big_endian {
            u16::from_be_bytes([bytes[0], bytes[1]])
        } else {
            u16::from_ne_bytes([bytes[0], bytes[1]])
        };
        Ok(((u32::from(value) + 128) / 257) as u8)
    } else {
        sample
            .get(channel)
            .copied()
            .ok_or(Error::Malformed(MalformedReason::InvalidEncodedData))
    }
}

struct SnapshotReader<'a> {
    bytes: &'a [u8],
    position: usize,
    cancel: &'a CancellationToken,
}

impl<'a> SnapshotReader<'a> {
    fn new(bytes: &'a [u8], cancel: &'a CancellationToken) -> Self {
        Self {
            bytes,
            position: 0,
            cancel,
        }
    }
}

impl Read for SnapshotReader<'_> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if self.cancel.is_cancelled() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "decode cancelled",
            ));
        }
        if output.is_empty() || self.position == self.bytes.len() {
            return Ok(0);
        }
        let count = output.len().min(self.bytes.len() - self.position);
        let end = self.position.checked_add(count).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "snapshot position overflow")
        })?;
        output[..count].copy_from_slice(&self.bytes[self.position..end]);
        self.position = end;
        Ok(count)
    }
}

impl Seek for SnapshotReader<'_> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        if self.cancel.is_cancelled() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "decode cancelled",
            ));
        }
        let base = match position {
            SeekFrom::Start(_) => 0_i128,
            SeekFrom::Current(_) => i128::try_from(self.position).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidInput, "snapshot position overflow")
            })?,
            SeekFrom::End(_) => i128::try_from(self.bytes.len()).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidInput, "snapshot length overflow")
            })?,
        };
        let delta = match position {
            SeekFrom::Start(value) => i128::from(value),
            SeekFrom::Current(value) | SeekFrom::End(value) => i128::from(value),
        };
        let target = if matches!(position, SeekFrom::Start(_)) {
            delta
        } else {
            base.checked_add(delta).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "snapshot seek overflow")
            })?
        };
        let target = usize::try_from(target)
            .ok()
            .filter(|target| *target <= self.bytes.len())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek outside snapshot"))?;
        self.position = target;
        u64::try_from(target)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "snapshot position overflow"))
    }
}

fn inspect_extent(
    input: &mut dyn ReadSeek,
    max_encoded_bytes: u64,
    cancel: &CancellationToken,
) -> Result<(u64, u64), Error> {
    let start = input
        .stream_position()
        .map_err(|error| map_io_error(error, cancel))?;
    let end = input
        .seek(SeekFrom::End(0))
        .map_err(|error| map_io_error(error, cancel))?;
    let length = end
        .checked_sub(start)
        .ok_or(Error::Malformed(MalformedReason::InvalidEncodedData))?;
    input
        .seek(SeekFrom::Start(start))
        .map_err(|error| map_io_error(error, cancel))?;
    if length > max_encoded_bytes {
        return Err(Error::BudgetExceeded(BudgetKind::EncodedBytes));
    }
    Ok((start, length))
}

fn read_prefix(
    input: &mut dyn ReadSeek,
    start: u64,
    encoded_len: u64,
    prefix: &mut [u8; INPUT_PREFIX_BYTES],
    cancel: &CancellationToken,
) -> Result<usize, Error> {
    input
        .seek(SeekFrom::Start(start))
        .map_err(|error| map_io_error(error, cancel))?;
    let wanted = usize::try_from(encoded_len.min(INPUT_PREFIX_BYTES as u64))
        .map_err(|_| Error::SizeOverflow)?;
    read_exact_cancellable(input, &mut prefix[..wanted], cancel)?;
    Ok(wanted)
}

fn read_snapshot_remainder(
    input: &mut dyn ReadSeek,
    remainder: &mut [u8],
    cancel: &CancellationToken,
) -> Result<(), Error> {
    read_exact_cancellable(input, remainder, cancel)
}

fn read_exact_cancellable(
    input: &mut dyn Read,
    mut output: &mut [u8],
    cancel: &CancellationToken,
) -> Result<(), Error> {
    while !output.is_empty() {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let requested = output.len().min(CODEC_READER_BUFFER_BYTES);
        let count = match input.read(&mut output[..requested]) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted && !cancel.is_cancelled() => {
                continue;
            }
            Err(error) => return Err(map_io_error(error, cancel)),
            Ok(count) => count,
        };
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if count == 0 {
            return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
        }
        let (_, remaining) = output.split_at_mut(count);
        output = remaining;
    }
    Ok(())
}

fn sniff_format(prefix: &[u8]) -> Result<Codec, Error> {
    if prefix.len() >= PNG_SIGNATURE.len() && prefix[..PNG_SIGNATURE.len()] == *PNG_SIGNATURE {
        return Ok(Codec::Png);
    }
    if prefix.starts_with(&[0xff, 0xd8]) {
        return Ok(Codec::Jpeg);
    }
    if prefix.starts_with(b"GIF87a") || prefix.starts_with(b"GIF89a") {
        return Ok(Codec::Gif);
    }
    if prefix.len() >= 12 && prefix[..4] == *b"RIFF" && prefix[8..12] == *b"WEBP" {
        return Ok(Codec::Webp);
    }
    if prefix.is_empty()
        || PNG_SIGNATURE.starts_with(prefix)
        || prefix.starts_with(b"\x89PNG")
        || prefix == [0xff]
    {
        return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
    }
    if is_known_unsupported(prefix) {
        return Err(Error::Unsupported(UnsupportedReason::UnsupportedFormat));
    }
    Err(Error::Unsupported(UnsupportedReason::UnsupportedFormat))
}

fn is_known_unsupported(prefix: &[u8]) -> bool {
    (prefix.len() >= 2 && prefix[..2] == *b"BM")
        || (prefix.len() >= 3 && prefix[..3] == *b"GIF")
        || (prefix.len() >= 4 && (prefix[..4] == *b"II*\0" || prefix[..4] == *b"MM\0*"))
}

struct WebpContainerInfo {
    animated: bool,
}

fn inspect_webp_container(
    encoded: &[u8],
    cancel: &CancellationToken,
) -> Result<WebpContainerInfo, Error> {
    inspect_webp_container_with_poller(encoded, &mut || check_cancel(cancel))
}

fn inspect_webp_container_with_poller(
    encoded: &[u8],
    poll_cancel: &mut impl FnMut() -> Result<(), Error>,
) -> Result<WebpContainerInfo, Error> {
    if encoded.len() < 12
        || encoded[..4] != *b"RIFF"
        || encoded[8..12] != *b"WEBP"
        || usize::try_from(u32::from_le_bytes([
            encoded[4], encoded[5], encoded[6], encoded[7],
        ]))
        .ok()
        .and_then(|size| size.checked_add(8))
            != Some(encoded.len())
    {
        return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
    }

    if encoded.len() == 12 {
        return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
    }

    let mut info = WebpContainerInfo { animated: false };
    let mut saw_vp8x = false;
    let mut canvas = None;
    let mut saw_anim = false;
    let mut saw_frame = false;
    let mut saw_still_image = false;
    let mut saw_alpha = false;
    let mut first_chunk = true;
    let mut offset = 12_usize;
    while offset < encoded.len() {
        poll_cancel()?;
        let header_end = offset
            .checked_add(8)
            .ok_or(Error::Malformed(MalformedReason::InvalidEncodedData))?;
        let header = encoded
            .get(offset..header_end)
            .ok_or(Error::Malformed(MalformedReason::InvalidEncodedData))?;
        let chunk_size = usize::try_from(u32::from_le_bytes([
            header[4], header[5], header[6], header[7],
        ]))
        .map_err(|_| Error::SizeOverflow)?;
        let data_end = header_end
            .checked_add(chunk_size)
            .ok_or(Error::Malformed(MalformedReason::InvalidEncodedData))?;
        let padded_end = data_end
            .checked_add(chunk_size & 1)
            .ok_or(Error::Malformed(MalformedReason::InvalidEncodedData))?;
        let data = encoded
            .get(header_end..data_end)
            .ok_or(Error::Malformed(MalformedReason::InvalidEncodedData))?;
        if padded_end > encoded.len() {
            return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
        }
        if chunk_size & 1 != 0 && encoded[data_end] != 0 {
            return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
        }
        match &header[..4] {
            b"VP8X" => {
                if !first_chunk || saw_vp8x || data.len() != 10 {
                    return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
                }
                saw_vp8x = true;
                let width = u32::from_le_bytes([data[4], data[5], data[6], 0]) + 1;
                let height = u32::from_le_bytes([data[7], data[8], data[9], 0]) + 1;
                if u64::from(width) * u64::from(height) > u64::from(u32::MAX) {
                    return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
                }
                canvas = Some((width, height));
                info.animated = data[0] & 0x02 != 0;
            }
            b"ANIM" => {
                if !saw_vp8x || !info.animated || saw_anim || saw_frame || data.len() != 6 {
                    return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
                }
                saw_anim = true;
            }
            b"ANMF" => {
                let Some(canvas) = canvas else {
                    return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
                };
                if !saw_anim || !valid_webp_frame_data(data, canvas, poll_cancel)? {
                    return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
                }
                saw_frame = true;
            }
            b"ALPH" => {
                if !saw_vp8x || info.animated || saw_still_image || saw_alpha || data.len() < 2 {
                    return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
                }
                saw_alpha = true;
            }
            fourcc @ (b"VP8 " | b"VP8L") => {
                if info.animated
                    || saw_still_image
                    || (saw_alpha && fourcc == b"VP8L")
                    || !valid_webp_image_header(fourcc, data)
                {
                    return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
                }
                if let Some(canvas) = canvas
                    && webp_image_dimensions(fourcc, data) != canvas
                {
                    return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
                }
                saw_still_image = true;
            }
            _ => {}
        }
        first_chunk = false;
        offset = padded_end;
    }
    if info.animated && (!saw_anim || !saw_frame) {
        return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
    }
    if !info.animated && !saw_still_image {
        return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
    }
    if offset != encoded.len() {
        return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
    }
    Ok(info)
}

fn valid_webp_frame_data(
    data: &[u8],
    canvas: (u32, u32),
    poll_cancel: &mut impl FnMut() -> Result<(), Error>,
) -> Result<bool, Error> {
    if data.len() < 24 {
        return Ok(false);
    }
    let u24 = |bytes: &[u8]| u32::from_le_bytes([bytes[0], bytes[1], bytes[2], 0]);
    let x = u24(&data[0..3]) * 2;
    let y = u24(&data[3..6]) * 2;
    let width = u24(&data[6..9]) + 1;
    let height = u24(&data[9..12]) + 1;
    if x + width > canvas.0 || y + height > canvas.1 {
        return Ok(false);
    }
    let chunks = &data[16..];
    let mut offset = 0_usize;
    let mut saw_alpha = false;
    let mut saw_image = false;
    while offset < chunks.len() {
        poll_cancel()?;
        let Some(header_end) = offset.checked_add(8) else {
            return Ok(false);
        };
        let Some(header) = chunks.get(offset..header_end) else {
            return Ok(false);
        };
        let chunk_size = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
        let Some(data_end) = header_end.checked_add(chunk_size) else {
            return Ok(false);
        };
        let Some(padded_end) = data_end.checked_add(chunk_size & 1) else {
            return Ok(false);
        };
        let Some(chunk_data) = chunks.get(header_end..data_end) else {
            return Ok(false);
        };
        if padded_end > chunks.len() || (chunk_size & 1 != 0 && chunks[data_end] != 0) || saw_image
        {
            return Ok(false);
        }
        match &header[..4] {
            b"ALPH" if !saw_alpha && chunk_data.len() >= 2 => saw_alpha = true,
            fourcc @ (b"VP8 " | b"VP8L") => {
                if (saw_alpha && fourcc == b"VP8L")
                    || !valid_webp_image_header(fourcc, chunk_data)
                    || webp_image_dimensions(fourcc, chunk_data) != (width, height)
                {
                    return Ok(false);
                }
                saw_image = true;
            }
            _ => return Ok(false),
        }
        offset = padded_end;
    }
    Ok(saw_image && offset == chunks.len())
}

// Called only after the corresponding image header has been validated.
fn webp_image_dimensions(fourcc: &[u8], data: &[u8]) -> (u32, u32) {
    if fourcc == b"VP8 " {
        (
            u32::from(u16::from_le_bytes([data[6], data[7]]) & 0x3fff),
            u32::from(u16::from_le_bytes([data[8], data[9]]) & 0x3fff),
        )
    } else {
        let bits = u32::from_le_bytes([data[1], data[2], data[3], data[4]]);
        ((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1)
    }
}

// Check only the uncompressed headers. Classification does not validate compressed pixels.
fn valid_webp_image_header(fourcc: &[u8], data: &[u8]) -> bool {
    match fourcc {
        b"VP8 " if data.len() > 10 => {
            let tag = u32::from_le_bytes([data[0], data[1], data[2], 0]);
            let first_partition_size = (tag >> 5) as usize;
            tag & 1 == 0
                && data[3..6] == [0x9d, 0x01, 0x2a]
                && u16::from_le_bytes([data[6], data[7]]) & 0x3fff != 0
                && u16::from_le_bytes([data[8], data[9]]) & 0x3fff != 0
                && first_partition_size != 0
                && first_partition_size <= data.len() - 10
        }
        b"VP8L" if data.len() > 5 => data[0] == 0x2f && data[4] & 0xe0 == 0,
        _ => false,
    }
}

fn zeroed_bytes(len: usize) -> Result<Vec<u8>, Error> {
    if len == 0 {
        return Ok(Vec::new());
    }
    let layout = std::alloc::Layout::array::<u8>(len).map_err(|_| Error::SizeOverflow)?;
    // SAFETY: `layout` is a valid nonzero byte layout. The allocation is initialized to zero and
    // is transferred into a Vec with exactly the same length, capacity, and allocator.
    let pointer = unsafe { std::alloc::alloc_zeroed(layout) };
    if pointer.is_null() {
        return Err(Error::AllocationFailed);
    }
    // SAFETY: `pointer` was allocated with `layout`, every byte is initialized, and the Vec has
    // length/capacity `len`, matching the allocation contract.
    Ok(unsafe { Vec::from_raw_parts(pointer, len, len) })
}

fn check_cancel(cancel: &CancellationToken) -> Result<(), Error> {
    if cancel.is_cancelled() {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}

fn check_cancel_periodically(cancel: &CancellationToken, offset: usize) -> Result<(), Error> {
    if offset & 0x1fff == 0 && cancel.is_cancelled() {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}

fn map_png_error(error: png::DecodingError, cancel: &CancellationToken) -> Error {
    match error {
        png::DecodingError::IoError(error) => map_io_error(error, cancel),
        png::DecodingError::LimitsExceeded => Error::BudgetExceeded(BudgetKind::RasterBytes),
        _ => Error::Malformed(MalformedReason::InvalidEncodedData),
    }
}

fn map_gif_error(error: gif::DecodingError, cancel: &CancellationToken) -> Error {
    if cancel.is_cancelled() {
        return Error::Cancelled;
    }
    match error {
        gif::DecodingError::MemoryLimit => Error::BudgetExceeded(BudgetKind::RasterBytes),
        gif::DecodingError::OutOfMemory => Error::AllocationFailed,
        gif::DecodingError::DecoderNotFound => {
            Error::Unsupported(UnsupportedReason::UnsupportedFormat)
        }
        gif::DecodingError::Io(error) => map_io_error(error, cancel),
        _ => Error::Malformed(MalformedReason::InvalidEncodedData),
    }
}

fn map_jpeg_error(error: DecodeErrors, cancel: &CancellationToken) -> Error {
    match error {
        DecodeErrors::Unsupported(_) => Error::Unsupported(UnsupportedReason::UnsupportedFormat),
        DecodeErrors::LargeDimensions(_) => Error::BudgetExceeded(BudgetKind::WorkUnits),
        DecodeErrors::IoErrors(zune_core::bytestream::ZByteIoError::StdIoError(error)) => {
            map_io_error(error, cancel)
        }
        _ => Error::Malformed(MalformedReason::InvalidEncodedData),
    }
}

fn map_io_error(error: io::Error, cancel: &CancellationToken) -> Error {
    if error.kind() == io::ErrorKind::Interrupted && cancel.is_cancelled() {
        return Error::Cancelled;
    }
    match error.kind() {
        io::ErrorKind::PermissionDenied => Error::PermissionDenied,
        io::ErrorKind::OutOfMemory => Error::AllocationFailed,
        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted => Error::TemporarilyUnavailable,
        _ => Error::Malformed(MalformedReason::InvalidEncodedData),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webp_many_small_chunks_poll_without_offset_alignment() {
        let mut bytes = b"RIFF\0\0\0\0WEBP".to_vec();
        for _ in 0..4096 {
            bytes.extend_from_slice(b"JUNK\0\0\0\0");
        }
        bytes.extend_from_slice(b"VP8 \x01\0\0\0\0\0");
        let size = (bytes.len() - 8) as u32;
        bytes[4..8].copy_from_slice(&size.to_le_bytes());

        let cancel = CancellationToken::new();
        let mut polls = 0;
        let result = inspect_webp_container_with_poller(&bytes, &mut || {
            polls += 1;
            if polls == 100 {
                cancel.cancel();
            }
            check_cancel(&cancel)
        });
        assert!(matches!(result, Err(Error::Cancelled)));
        assert_eq!(polls, 100);
    }

    #[test]
    fn webp_frame_scan_polls_between_nested_chunks() {
        let mut frame = vec![0; 16];
        frame.extend_from_slice(b"ALPH\x02\0\0\0\0\xff");
        frame.extend_from_slice(b"VP8 \x0c\0\0\0\x30\0\0\x9d\x01\x2a\x01\0\x01\0\0\0");

        let cancel = CancellationToken::new();
        let mut polls = 0;
        let result = valid_webp_frame_data(&frame, (1, 1), &mut || {
            polls += 1;
            if polls == 2 {
                cancel.cancel();
            }
            check_cancel(&cancel)
        });
        assert!(matches!(result, Err(Error::Cancelled)));
        assert_eq!(polls, 2);
        assert!(matches!(
            valid_webp_frame_data(&frame, (1, 1), &mut || Ok(())),
            Ok(true)
        ));
    }

    #[test]
    fn png_crc_matches_the_png_reference_vector() {
        assert_eq!(
            png_crc32(b"IHDR", &CancellationToken::new()).unwrap(),
            0xa8a1_ae0a
        );
    }
}

#[cfg(test)]
mod codec_cancellation_tests {
    use std::{cell::Cell, io::Cursor};

    use super::*;

    const WIDTH: u32 = 256;
    const HEIGHT: u32 = 256;
    const TEST_INPUT_CHUNK_BYTES: usize = CODEC_READER_BUFFER_BYTES;

    // The same rights-cleared, 9x8 Adam7 fixture as the PNG integration matrix.
    const ADAM7_RGBA_PNG: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x09, 0x00, 0x00, 0x00, 0x08, 0x08, 0x06, 0x00, 0x00, 0x01, 0x5c,
        0xca, 0xe5, 0x23, 0x00, 0x00, 0x01, 0x2c, 0x49, 0x44, 0x41, 0x54, 0x78, 0xda, 0x0d, 0xc7,
        0x4b, 0x44, 0x84, 0x51, 0x18, 0x06, 0xe0, 0x97, 0x52, 0x52, 0xca, 0x3f, 0x44, 0x51, 0xe2,
        0x54, 0xa4, 0x21, 0xa6, 0x3f, 0x52, 0x8b, 0x34, 0x1c, 0x4a, 0x74, 0x21, 0x5f, 0xad, 0x26,
        0x51, 0x1d, 0x52, 0x44, 0x17, 0x87, 0x8a, 0x34, 0xc4, 0x24, 0x52, 0x44, 0x25, 0x26, 0xd1,
        0x85, 0x8f, 0x49, 0x54, 0x9b, 0x2e, 0xa4, 0x21, 0xba, 0x90, 0x66, 0xd5, 0x50, 0x26, 0x91,
        0x22, 0x26, 0x2d, 0x6a, 0x55, 0xbe, 0x7a, 0x76, 0x0f, 0xf0, 0xef, 0x2d, 0x2f, 0x04, 0x8c,
        0x66, 0x69, 0xa0, 0x60, 0x52, 0x63, 0xe1, 0x3f, 0xa9, 0x4b, 0x37, 0x40, 0x6d, 0x9a, 0xe2,
        0x5d, 0x8f, 0x61, 0x74, 0x04, 0x0d, 0x5f, 0xcd, 0x2b, 0x46, 0x76, 0x9d, 0x42, 0xa3, 0x06,
        0x07, 0x9b, 0x0c, 0x4e, 0xda, 0x34, 0x7f, 0x77, 0x30, 0x50, 0x7e, 0x64, 0xd0, 0x7b, 0xa6,
        0x39, 0x7c, 0xa1, 0x70, 0x7f, 0x03, 0xf6, 0xc4, 0x92, 0x40, 0x61, 0x8a, 0x43, 0x9d, 0x19,
        0xae, 0x2c, 0xe6, 0x10, 0x5d, 0xe7, 0x5a, 0x81, 0xd7, 0xef, 0x52, 0x5f, 0x83, 0x23, 0xeb,
        0xcd, 0x96, 0xe2, 0xed, 0x24, 0xa8, 0x99, 0x22, 0x1a, 0x99, 0xb1, 0x12, 0x99, 0x73, 0xe8,
        0x75, 0xd1, 0x15, 0x34, 0x9c, 0x5a, 0x9a, 0x8e, 0x92, 0x1c, 0x5f, 0xba, 0xf4, 0x75, 0xeb,
        0x08, 0xd2, 0x8b, 0x1c, 0x2e, 0x51, 0x10, 0x7f, 0xa9, 0x8b, 0xae, 0x32, 0x45, 0x13, 0x5e,
        0xe2, 0x95, 0x0a, 0x2d, 0x87, 0x3e, 0x8b, 0x58, 0x95, 0xa1, 0x8f, 0xea, 0x55, 0x46, 0x6e,
        0xc0, 0xe5, 0xca, 0x6e, 0x25, 0xad, 0x3d, 0x0e, 0x06, 0x0d, 0x68, 0xb6, 0xdf, 0xf2, 0xf6,
        0xa0, 0x91, 0xe8, 0x10, 0xe1, 0x69, 0x58, 0xd3, 0xef, 0xd8, 0x31, 0xa3, 0x78, 0x8d, 0xb8,
        0x3e, 0xac, 0x25, 0xb0, 0x61, 0x31, 0xbe, 0x69, 0x68, 0x79, 0xc7, 0xe1, 0x03, 0x86, 0xdc,
        0x45, 0x5c, 0x24, 0xf7, 0x14, 0x65, 0xee, 0x3f, 0x32, 0x7c, 0x71, 0xcb, 0x2d, 0x0f, 0x46,
        0x06, 0x12, 0x84, 0xd0, 0xb3, 0xa6, 0xad, 0x17, 0x97, 0xcf, 0xdf, 0x94, 0x24, 0xde, 0x1d,
        0xfc, 0x24, 0x41, 0xf9, 0x9f, 0xc2, 0x7f, 0xec, 0x2e, 0x7c, 0xed, 0x4b, 0x2e, 0x5f, 0xcd,
        0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];

    struct CancelAfterCodecInput<'a> {
        input: Cursor<&'a [u8]>,
        cancellation: &'a CancellationToken,
        cancel_at: u64,
        largest_request: usize,
        furthest_read: u64,
        interrupted_reads: usize,
    }
    impl<'a> CancelAfterCodecInput<'a> {
        fn new(bytes: &'a [u8], cancellation: &'a CancellationToken, cancel_at: u64) -> Self {
            Self {
                input: Cursor::new(bytes),
                cancellation,
                cancel_at,
                largest_request: 0,
                furthest_read: 0,
                interrupted_reads: 0,
            }
        }

        fn interrupted(&mut self) -> io::Error {
            self.interrupted_reads += 1;
            io::Error::new(io::ErrorKind::Interrupted, "test cancellation")
        }
    }

    impl Read for CancelAfterCodecInput<'_> {
        fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
            if output.is_empty() {
                return Ok(0);
            }
            self.largest_request = self.largest_request.max(output.len());
            if self.cancellation.is_cancelled() {
                return Err(self.interrupted());
            }
            let position = self.input.position();
            if position >= self.cancel_at {
                self.cancellation.cancel();
                return Err(self.interrupted());
            }
            let until_cancel = usize::try_from(self.cancel_at - position).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidInput, "test input offset overflow")
            })?;
            let read_limit = output.len().min(TEST_INPUT_CHUNK_BYTES).min(until_cancel);
            let count = self.input.read(&mut output[..read_limit])?;
            self.furthest_read = self.furthest_read.max(self.input.position());
            if self.input.position() >= self.cancel_at {
                self.cancellation.cancel();
            }
            Ok(count)
        }
    }

    impl Seek for CancelAfterCodecInput<'_> {
        fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
            if self.cancellation.is_cancelled() {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "test cancellation",
                ));
            }
            self.input.seek(position)
        }
    }

    fn limits() -> DecodeLimits {
        DecodeLimits::new(
            Budget::new(8 << 20, 8 << 20, 32 << 20),
            DecodeResources::new(1, 32 << 20),
            1024,
            1024,
            1 << 20,
            8 << 20,
        )
    }

    fn assert_cancelled_before_eof(
        result: Result<super::DecodedFrame, Error>,
        cancellation: &CancellationToken,
        source: &CancelAfterCodecInput<'_>,
        resources: &DecodeResources,
        encoded_len: usize,
    ) {
        assert!(matches!(result, Err(Error::Cancelled)));
        assert!(cancellation.is_cancelled());
        assert!(source.furthest_read >= source.cancel_at);
        assert!(source.furthest_read < u64::try_from(encoded_len).unwrap());
        assert!(source.interrupted_reads > 0);
        assert_eq!(resources.cpu_bytes_in_use(), 0);
        assert_eq!(resources.active_decodes(), 0);
    }

    fn deterministic_bytes(len: usize, seed: u32) -> Vec<u8> {
        let mut state = seed;
        let mut bytes = Vec::with_capacity(len);
        for _ in 0..len {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            bytes.push(state.to_be_bytes()[0]);
        }
        bytes
    }

    fn random_rgb_png(width: u32, height: u32) -> Vec<u8> {
        let sample_count = usize::try_from(width.checked_mul(height).unwrap()).unwrap() * 3;
        let samples = deterministic_bytes(sample_count, 0x2c1b_3c6d);
        let mut bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut bytes, width, height);
            encoder.set_color(png::ColorType::Rgb);
            encoder.set_depth(png::BitDepth::Eight);
            encoder
                .write_header()
                .unwrap()
                .write_image_data(&samples)
                .unwrap();
        }
        bytes
    }

    fn grayscale_png(width: u32, height: u32) -> Vec<u8> {
        let sample_count = usize::try_from(width.checked_mul(height).unwrap()).unwrap();
        let samples = deterministic_bytes(sample_count, 0x1319_8a2e);
        let mut bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut bytes, width, height);
            encoder.set_color(png::ColorType::Grayscale);
            encoder.set_depth(png::BitDepth::Eight);
            encoder
                .write_header()
                .unwrap()
                .write_image_data(&samples)
                .unwrap();
        }
        bytes
    }

    fn idat_payload_start(bytes: &[u8]) -> usize {
        let mut offset = PNG_SIGNATURE.len();
        while offset.checked_add(8).is_some_and(|end| end <= bytes.len()) {
            let chunk_len = usize::try_from(u32::from_be_bytes(
                bytes[offset..offset + 4].try_into().unwrap(),
            ))
            .unwrap();
            if &bytes[offset + 4..offset + 8] == b"IDAT" {
                return offset + 8;
            }
            offset = offset + 8 + chunk_len + 4;
        }
        panic!("PNG fixture has no IDAT chunk");
    }

    fn progressive_jpeg(width: u32, height: u32) -> Vec<u8> {
        let sample_count = usize::try_from(width.checked_mul(height).unwrap()).unwrap();
        let samples = deterministic_bytes(sample_count, 0x243f_6a88);
        let mut encoder = mozjpeg::Compress::new(mozjpeg::ColorSpace::JCS_GRAYSCALE);
        encoder.set_size(
            usize::try_from(width).unwrap(),
            usize::try_from(height).unwrap(),
        );
        encoder.set_quality(95.0);
        encoder.set_progressive_mode();
        let mut started = encoder.start_compress(Vec::new()).unwrap();
        started.write_scanlines(&samples).unwrap();
        let bytes = started.finish().unwrap();
        assert!(bytes.windows(2).any(|marker| marker == [0xff, 0xc2]));
        bytes
    }

    fn jpeg_entropy_start(bytes: &[u8]) -> usize {
        let marker = bytes
            .windows(2)
            .position(|pair| pair == b"\xff\xda")
            .expect("JPEG has a Start of Scan marker");
        let segment_length =
            usize::from(u16::from_be_bytes([bytes[marker + 2], bytes[marker + 3]]));
        marker + 2 + segment_length
    }

    #[test]
    fn oversized_jpeg_is_rejected_before_output_allocation() {
        let bytes = include_bytes!("../tests/fixtures/ec010-oversized-budget.jpg");
        assert!(bytes.len() < 32 * 1024);

        let mut decode_limits = limits();
        decode_limits.budget = Budget::new(8 << 20, 1 << 20, 32 << 20);
        let allocation_attempted = Cell::new(None);
        let mut allocate_output = |len| {
            allocation_attempted.set(Some(len));
            Err(Error::AllocationFailed)
        };

        // The public decoder uses this same path with `zeroed_bytes`; this sentinel proves the
        // advertised raster is rejected before that output-allocation seam is reached.
        let cancellation = CancellationToken::new();
        let result = decode_image_with_pollers(
            &mut Cursor::new(bytes.as_slice()),
            &decode_limits,
            &cancellation,
            |_| Ok(()),
            || check_cancel(&cancellation),
            &mut allocate_output,
        );
        assert_eq!(
            result.unwrap_err(),
            Error::BudgetExceeded(BudgetKind::RasterBytes)
        );
        assert_eq!(
            allocation_attempted.get(),
            None,
            "oversized JPEG reached output allocation before budget rejection"
        );
    }

    #[test]
    fn cancellation_during_png_inflate_stops_at_a_bounded_input_refill() {
        let bytes = random_rgb_png(WIDTH, HEIGHT);
        let cancel_at = idat_payload_start(&bytes).checked_add(1024).unwrap();
        assert!(cancel_at < bytes.len());

        let cancellation = CancellationToken::new();
        let limits = limits();
        let mut source =
            CancelAfterCodecInput::new(&bytes, &cancellation, u64::try_from(cancel_at).unwrap());
        let result = decode_png_with_reader(&bytes, &limits, &cancellation, &mut source);

        assert_cancelled_before_eof(
            result,
            &cancellation,
            &source,
            &limits.resources,
            bytes.len(),
        );
    }

    #[test]
    fn cancellation_during_snapshot_copy_uses_bounded_reads_and_releases_reservations() {
        let bytes = random_rgb_png(WIDTH, HEIGHT);
        let cancel_at = INPUT_PREFIX_BYTES + CODEC_READER_BUFFER_BYTES * 2;
        assert!(cancel_at < bytes.len());

        let cancellation = CancellationToken::new();
        let resources = DecodeResources::new(1, 32 << 20);
        let mut decode_limits = limits();
        decode_limits.resources = resources.clone();
        let mut source =
            CancelAfterCodecInput::new(&bytes, &cancellation, u64::try_from(cancel_at).unwrap());
        let result = decode_image(&mut source, &decode_limits, &cancellation);

        assert!(matches!(result, Err(Error::Cancelled)));
        assert!(cancellation.is_cancelled());
        assert_eq!(source.furthest_read, u64::try_from(cancel_at).unwrap());
        assert!(source.furthest_read < u64::try_from(bytes.len()).unwrap());
        assert!(source.largest_request <= CODEC_READER_BUFFER_BYTES);
        assert_eq!(resources.cpu_bytes_in_use(), 0);
        assert_eq!(resources.active_decodes(), 0);
    }

    #[test]
    fn cancellation_inside_wide_png_row_releases_reservations_without_a_frame() {
        let bytes = grayscale_png(1024, 1);
        let cancellation = CancellationToken::new();
        let resources = DecodeResources::new(1, 32 << 20);
        let mut decode_limits = limits();
        decode_limits.resources = resources.clone();
        let mut input = Cursor::new(bytes.as_slice());
        let mut normalization_polls = 0;

        let result = decode_image_with_pollers(
            &mut input,
            &decode_limits,
            &cancellation,
            |_| Ok(()),
            || {
                normalization_polls += 1;
                if normalization_polls == 2 {
                    cancellation.cancel();
                }
                check_cancel(&cancellation)
            },
            zeroed_bytes,
        );

        assert!(matches!(result, Err(Error::Cancelled)));
        assert!(cancellation.is_cancelled());
        assert_eq!(normalization_polls, 2);
        assert_eq!(resources.cpu_bytes_in_use(), 0);
        assert_eq!(resources.active_decodes(), 0);
    }

    #[test]
    fn cancellation_during_adam7_png_inflate_stops_before_end_of_idat() {
        assert_eq!(ADAM7_RGBA_PNG[28], 1, "fixture must use Adam7 interlace");
        let data_start = idat_payload_start(ADAM7_RGBA_PNG);
        let cancel_at = data_start.checked_add(TEST_INPUT_CHUNK_BYTES).unwrap();
        assert!(cancel_at < ADAM7_RGBA_PNG.len());

        let cancellation = CancellationToken::new();
        let limits = limits();
        let mut source = CancelAfterCodecInput::new(
            ADAM7_RGBA_PNG,
            &cancellation,
            u64::try_from(cancel_at).unwrap(),
        );
        let result = decode_png_with_reader(ADAM7_RGBA_PNG, &limits, &cancellation, &mut source);

        assert_cancelled_before_eof(
            result,
            &cancellation,
            &source,
            &limits.resources,
            ADAM7_RGBA_PNG.len(),
        );
    }

    #[test]
    fn cancellation_during_progressive_jpeg_scan_stops_at_a_bounded_input_refill() {
        let bytes = progressive_jpeg(WIDTH, HEIGHT);
        let entropy_start = jpeg_entropy_start(&bytes);
        let cancel_at = entropy_start.checked_add(1024).unwrap();
        assert!(cancel_at < bytes.len());

        let cancellation = CancellationToken::new();
        let limits = limits();
        let mut source =
            CancelAfterCodecInput::new(&bytes, &cancellation, u64::try_from(cancel_at).unwrap());
        let mut poller = |offset| check_cancel_periodically(&cancellation, offset);
        let result = decode_jpeg_with_reader_and_poller(
            &bytes,
            &limits,
            &cancellation,
            &mut source,
            &mut poller,
        );

        assert_cancelled_before_eof(
            result,
            &cancellation,
            &source,
            &limits.resources,
            bytes.len(),
        );
    }

    const JPEG_FILL_RUN_BYTES: usize = 20_000;
    const JPEG_FILL_CANCEL_OFFSET: usize = 16_384;

    fn assert_jpeg_fill_cancellation_releases_reservations(bytes: &[u8]) {
        let mut decode_limits = limits();
        let resources = DecodeResources::new(1, 32 << 20);
        decode_limits.resources = resources.clone();
        let cancellation = CancellationToken::new();
        let last_polled_offset = Cell::new(None);

        let result = decode_image_with_jpeg_poller(
            &mut Cursor::new(bytes),
            &decode_limits,
            &cancellation,
            |offset| {
                last_polled_offset.set(Some(offset));
                if offset >= JPEG_FILL_CANCEL_OFFSET {
                    cancellation.cancel();
                }
                check_cancel_periodically(&cancellation, offset)
            },
        );

        assert!(matches!(result, Err(Error::Cancelled)));
        assert!(cancellation.is_cancelled());
        assert_eq!(
            last_polled_offset.get(),
            Some(JPEG_FILL_CANCEL_OFFSET),
            "cancellation must be observed at the configured poll inside the fill run"
        );
        assert_eq!(resources.cpu_bytes_in_use(), 0);
        assert_eq!(resources.active_decodes(), 0);
    }

    #[test]
    fn cancellation_inside_jpeg_marker_fill_loop_releases_snapshot_reservation() {
        let mut bytes = vec![0xff, 0xd8];
        bytes.resize(bytes.len() + JPEG_FILL_RUN_BYTES, 0xff);
        bytes.push(0xd9);
        assert!(bytes.len() > JPEG_FILL_CANCEL_OFFSET);

        assert_jpeg_fill_cancellation_releases_reservations(&bytes);
    }

    #[test]
    fn cancellation_inside_jpeg_entropy_fill_loop_releases_snapshot_reservation() {
        let jpeg = progressive_jpeg(WIDTH, HEIGHT);
        let entropy_start = jpeg_entropy_start(&jpeg);
        assert!(entropy_start < JPEG_FILL_CANCEL_OFFSET);

        let mut bytes = jpeg[..entropy_start].to_vec();
        bytes.resize(bytes.len() + JPEG_FILL_RUN_BYTES, 0xff);
        bytes.push(0xd9);
        assert!(bytes.len() > JPEG_FILL_CANCEL_OFFSET);

        assert_jpeg_fill_cancellation_releases_reservations(&bytes);
    }

    #[test]
    fn codec_error_mapping_does_not_mask_errors_when_cancelled() {
        let cancellation = CancellationToken::new();
        cancellation.cancel();

        assert!(matches!(
            map_png_error(png::DecodingError::LimitsExceeded, &cancellation),
            Error::BudgetExceeded(BudgetKind::RasterBytes)
        ));
        assert!(matches!(
            map_jpeg_error(DecodeErrors::LargeDimensions(1), &cancellation),
            Error::BudgetExceeded(BudgetKind::WorkUnits)
        ));
        assert_eq!(
            map_jpeg_error(
                DecodeErrors::IoErrors(zune_core::bytestream::ZByteIoError::StdIoError(
                    io::Error::new(io::ErrorKind::PermissionDenied, "not cancellation"),
                )),
                &cancellation,
            ),
            Error::PermissionDenied
        );
        assert_eq!(
            map_jpeg_error(
                DecodeErrors::IoErrors(zune_core::bytestream::ZByteIoError::StdIoError(
                    io::Error::new(io::ErrorKind::Interrupted, "not cancelled"),
                )),
                &CancellationToken::new(),
            ),
            Error::TemporarilyUnavailable
        );
        assert_eq!(
            map_io_error(
                io::Error::new(io::ErrorKind::PermissionDenied, "not cancellation"),
                &cancellation,
            ),
            Error::PermissionDenied
        );
    }
    #[test]
    fn gif_cancellation_between_frames_releases_decode_resources() {
        let palette = [0, 0, 0, 255, 0, 0];
        let mut encoded = Vec::new();
        {
            let mut encoder = gif::Encoder::new(&mut encoded, 1, 1, &palette).unwrap();
            for _ in 0..2 {
                let frame = gif::Frame::from_indexed_pixels(1, 1, vec![1], None);
                encoder.write_frame(&frame).unwrap();
            }
        }

        let resources = DecodeResources::new(1, 1 << 20);
        let limits = DecodeLimits::new(
            Budget::new(1 << 20, 1 << 20, 1 << 20),
            resources.clone(),
            8,
            8,
            1 << 20,
            1 << 20,
        );
        let polls = Cell::new(0);
        let result = decode_gif_snapshot(&encoded, &limits, &CancellationToken::new(), || {
            let poll = polls.get();
            polls.set(poll + 1);
            poll == 1
        });

        assert!(matches!(result, Err(Error::Cancelled)));
        assert_eq!(resources.cpu_bytes_in_use(), 0);
        assert_eq!(resources.active_decodes(), 0);
    }
    #[test]
    fn apng_cancellation_between_frames_releases_decode_resources() {
        let mut encoded = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut encoded, 1, 1);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.set_animated(2, 0).unwrap();
            encoder.validate_sequence(true);
            let mut writer = encoder.write_header().unwrap();
            writer.set_frame_delay(1, 100).unwrap();
            writer.write_image_data(&[255, 0, 0, 255]).unwrap();
            writer.set_frame_delay(1, 100).unwrap();
            writer.write_image_data(&[0, 255, 0, 255]).unwrap();
            writer.finish().unwrap();
        }

        let resources = DecodeResources::new(1, 1 << 20);
        let limits = DecodeLimits::new(
            Budget::new(1 << 20, 1 << 20, 1 << 20),
            resources.clone(),
            8,
            8,
            1 << 20,
            1 << 20,
        );
        let polls = Cell::new(0);
        let result = decode_apng_snapshot(&encoded, &limits, &CancellationToken::new(), || {
            let poll = polls.get();
            polls.set(poll + 1);
            poll == 1
        });

        assert!(matches!(result, Err(Error::Cancelled)));
        assert_eq!(polls.get(), 2, "cancellation is polled before frame two");
        assert_eq!(resources.cpu_bytes_in_use(), 0);
        assert_eq!(resources.active_decodes(), 0);
    }
    fn restore_limits(resources: &DecodeResources) -> DecodeLimits {
        DecodeLimits::new(
            Budget::new(1 << 20, 1 << 20, 1 << 20),
            resources.clone(),
            8,
            8,
            1 << 20,
            1 << 20,
        )
    }

    #[test]
    fn apng_cancellation_during_previous_canvas_restore_releases_resources() {
        let mut encoded = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut encoded, 2, 2);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.set_animated(3, 0).unwrap();
            encoder.validate_sequence(true);
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&[9; 16]).unwrap();
            writer.set_dispose_op(png::DisposeOp::Previous).unwrap();
            writer.set_frame_dimension(1, 1).unwrap();
            writer.set_frame_position(1, 1).unwrap();
            writer.write_image_data(&[255, 0, 0, 255]).unwrap();
            writer.set_dispose_op(png::DisposeOp::None).unwrap();
            writer.set_frame_dimension(1, 1).unwrap();
            writer.set_frame_position(0, 0).unwrap();
            writer.write_image_data(&[0, 255, 0, 255]).unwrap();
            writer.finish().unwrap();
        }

        let resources = DecodeResources::new(1, 1 << 20);
        let cancel = CancellationToken::new();
        let polls = Cell::new(0);
        // The between-frame predicate stays quiet; the token flips just before frame three, so
        // the pending restore of the saved previous canvas observes the cancellation.
        let result = decode_apng_snapshot(&encoded, &restore_limits(&resources), &cancel, || {
            let poll = polls.get();
            polls.set(poll + 1);
            if poll == 2 {
                cancel.cancel();
            }
            false
        });

        assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
        assert_eq!(resources.cpu_bytes_in_use(), 0);
        assert_eq!(resources.active_decodes(), 0);

        let followup = decode_apng_snapshot(
            &encoded,
            &restore_limits(&resources),
            &CancellationToken::new(),
            || false,
        )
        .expect("a valid decode remains possible after cancellation");
        assert_eq!(followup.frames().len(), 3);
        drop(followup);
        assert_eq!(resources.cpu_bytes_in_use(), 0);
    }

    #[test]
    fn gif_cancellation_during_previous_canvas_restore_releases_resources() {
        let palette = [0, 0, 0, 255, 0, 0, 0, 255, 0];
        let mut encoded = Vec::new();
        {
            let mut encoder = gif::Encoder::new(&mut encoded, 2, 2, &palette).unwrap();
            encoder
                .write_frame(&gif::Frame::from_indexed_pixels(2, 2, vec![1; 4], None))
                .unwrap();
            let mut frame = gif::Frame::from_indexed_pixels(1, 1, vec![2], None);
            frame.dispose = gif::DisposalMethod::Previous;
            encoder.write_frame(&frame).unwrap();
            encoder
                .write_frame(&gif::Frame::from_indexed_pixels(1, 1, vec![0], None))
                .unwrap();
        }

        let resources = DecodeResources::new(1, 1 << 20);
        let cancel = CancellationToken::new();
        let polls = Cell::new(0);
        let result = decode_gif_snapshot(&encoded, &restore_limits(&resources), &cancel, || {
            let poll = polls.get();
            polls.set(poll + 1);
            if poll == 2 {
                cancel.cancel();
            }
            false
        });

        assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
        assert_eq!(resources.cpu_bytes_in_use(), 0);
        assert_eq!(resources.active_decodes(), 0);

        let followup = decode_gif_snapshot(
            &encoded,
            &restore_limits(&resources),
            &CancellationToken::new(),
            || false,
        )
        .expect("a valid decode remains possible after cancellation");
        assert_eq!(followup.frames().len(), 3);
    }
    #[test]
    fn apng_16bit_cancellation_after_first_frame_releases_resources() {
        let mut encoded = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut encoded, 1, 1);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Sixteen);
            encoder.set_animated(2, 0).unwrap();
            encoder.validate_sequence(true);
            let mut writer = encoder.write_header().unwrap();
            writer
                .write_image_data(&[0xff, 0xff, 0, 0, 0, 0, 0xff, 0xff])
                .unwrap();
            writer
                .write_image_data(&[0, 0, 0xff, 0xff, 0, 0, 0x80, 0])
                .unwrap();
            writer.finish().unwrap();
        }
        let resources = DecodeResources::new(1, 1 << 20);
        let limits = DecodeLimits::new(
            Budget::new(1 << 20, 1 << 20, 1 << 20),
            resources.clone(),
            8,
            8,
            1 << 20,
            1 << 20,
        );
        let polls = Cell::new(0);
        let result = decode_apng_snapshot(&encoded, &limits, &CancellationToken::new(), || {
            let poll = polls.get();
            polls.set(poll + 1);
            poll == 1
        });
        assert!(matches!(result, Err(Error::Cancelled)));
        assert_eq!(polls.get(), 2);
        assert_eq!(resources.cpu_bytes_in_use(), 0);
        assert_eq!(resources.active_decodes(), 0);
    }
}
