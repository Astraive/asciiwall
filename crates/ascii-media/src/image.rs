//! Bounded, content-sniffed PNG/JPEG decoding into owned normalized rasters.

use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::panic::{AssertUnwindSafe, catch_unwind};

use ascii_core::{
    AlphaMode, Budget, BudgetKind, CancellationToken, Error, MalformedReason, PixelChannels,
    UnsupportedReason,
};
use image::{ColorType, ImageDecoder, ImageFormat, ImageReader, Limits, metadata::Orientation};

use crate::DecodedFrame;

/// A caller-supplied seekable stream. The decoder never opens paths or URLs.
pub trait ReadSeek: Read + Seek {}

impl<T: Read + Seek + ?Sized> ReadSeek for T {}

/// Per-operation decode and codec limits.
#[derive(Clone, Copy, Debug)]
pub struct DecodeLimits {
    /// Complete shared raster/work ceiling for one decode.
    pub budget: Budget,
    /// Maximum permitted width and height after EXIF orientation.
    pub max_width: u32,
    pub max_height: u32,
    /// Maximum encoded stream bytes accepted from the caller's current position.
    pub max_encoded_bytes: u64,
    /// Maximum codec allocation budget, including native memory and decoded source buffers.
    pub max_decoder_bytes: u64,
}

impl DecodeLimits {
    #[must_use]
    pub const fn new(
        budget: Budget,
        max_width: u32,
        max_height: u32,
        max_encoded_bytes: u64,
        max_decoder_bytes: u64,
    ) -> Self {
        Self {
            budget,
            max_width,
            max_height,
            max_encoded_bytes,
            max_decoder_bytes,
        }
    }
}

struct CancellableReader<'a> {
    inner: &'a mut dyn ReadSeek,
    cancel: &'a CancellationToken,
    base: u64,
    length: u64,
    offset: u64,
    // JPEG lets its progress callback observe cancellation after buffered entropy input.
    check_after_read: bool,
}

impl Read for CancellableReader<'_> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if self.cancel.is_cancelled() {
            return Err(io::Error::new(
                io::ErrorKind::Other,
                "decode cancelled",
            ));
        }
        if output.is_empty() || self.offset == self.length {
            return Ok(0);
        }

        let remaining = self.length - self.offset;
        let allowed = usize::try_from(remaining.min(output.len() as u64))
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "stream extent overflow"))?;
        let count = loop {
            match self.inner.read(&mut output[..allowed]) {
                Err(error)
                    if error.kind() == io::ErrorKind::Interrupted
                        && !self.cancel.is_cancelled() =>
                {
                    continue;
                }
                result => break result?,
            }
        };
        self.offset = self
            .offset
            .checked_add(u64::try_from(count).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidInput, "stream offset overflow")
            })?)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "stream offset overflow"))?;
        if self.check_after_read && self.cancel.is_cancelled() {
            return Err(io::Error::new(
                io::ErrorKind::Other,
                "decode cancelled",
            ));
        }
        Ok(count)
    }
}

impl Seek for CancellableReader<'_> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        if self.cancel.is_cancelled() {
            return Err(io::Error::new(
                io::ErrorKind::Other,
                "decode cancelled",
            ));
        }
        let absolute = self.inner.seek(position)?;
        let offset = absolute
            .checked_sub(self.base)
            .filter(|offset| *offset <= self.length)
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "seek outside input extent")
            })?;
        self.offset = offset;
        Ok(absolute)
    }
}

struct CancellableBufReader<'a> {
    inner: CancellableReader<'a>,
    buffer: [u8; JPEG_READER_BUFFER_BYTES],
    position: usize,
    filled: usize,
}

impl Read for CancellableBufReader<'_> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() {
            return Ok(0);
        }
        let available = self.fill_buf()?;
        if available.is_empty() {
            return Ok(0);
        }
        let count = output.len().min(available.len());
        output[..count].copy_from_slice(&available[..count]);
        self.consume(count);
        Ok(count)
    }
}

impl BufRead for CancellableBufReader<'_> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.position == self.filled {
            self.position = 0;
            self.filled = self.inner.read(&mut self.buffer)?;
        }
        Ok(&self.buffer[self.position..self.filled])
    }

    fn consume(&mut self, amount: usize) {
        self.position = self.position.saturating_add(amount).min(self.filled);
    }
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
    fn from_color_type(color_type: ColorType) -> Result<Self, Error> {
        match color_type {
            ColorType::L8 => Ok(Self::Gray8),
            ColorType::La8 => Ok(Self::GrayAlpha8),
            ColorType::Rgb8 => Ok(Self::Rgb8),
            ColorType::Rgba8 => Ok(Self::Rgba8),
            ColorType::L16 => Ok(Self::Gray16),
            ColorType::La16 => Ok(Self::GrayAlpha16),
            ColorType::Rgb16 => Ok(Self::Rgb16),
            ColorType::Rgba16 => Ok(Self::Rgba16),
            ColorType::Rgb32F | ColorType::Rgba32F => {
                Err(Error::Unsupported(UnsupportedReason::SampleDepth))
            }
            _ => Err(Error::Unsupported(UnsupportedReason::PixelFormat)),
        }
    }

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

    const fn is_16_bit(self) -> bool {
        matches!(
            self,
            Self::Gray16 | Self::GrayAlpha16 | Self::Rgb16 | Self::Rgba16
        )
    }

    const fn is_rgb(self) -> bool {
        matches!(self, Self::Rgb8 | Self::Rgba8 | Self::Rgb16 | Self::Rgba16)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct DecodePlan {
    source_width: u32,
    source_height: u32,
    output_width: u32,
    output_height: u32,
    layout: SampleLayout,
    orientation: Orientation,
    source_bytes: u64,
    output_bytes: u64,
    pixel_count: u64,
}

/// Decodes only PNG/JPEG bytes, applies display orientation once, and normalizes to 8-bit sRGB
/// RGB/RGBA samples. The stream's current position is the beginning of the encoded object.
pub fn decode_image(
    input: &mut dyn ReadSeek,
    limits: &DecodeLimits,
    cancel: &CancellationToken,
) -> Result<DecodedFrame, Error> {
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    if limits.max_width == 0 || limits.max_height == 0 || limits.max_decoder_bytes == 0 {
        return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
    }

    let (start, encoded_len) = inspect_extent(input, limits.max_encoded_bytes, cancel)?;
    if encoded_len == 0 {
        return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
    }
    let format = sniff_format(input, start, encoded_len, cancel)?;
    if format == ImageFormat::Jpeg {
        return decode_jpeg(input, start, encoded_len, limits, cancel);
    }

    let initial_decoder_limit = limits
        .max_decoder_bytes
        .min(limits.budget.max_raster_bytes());
    let mut first_reader = ImageReader::with_format(
        BufReader::new(CancellableReader {
            inner: input,
            cancel,
            base: start,
            length: encoded_len,
            check_after_read: true,
            offset: 0,
        }),
        format,
    );
    first_reader.limits(codec_limits(
        limits.max_width,
        limits.max_height,
        initial_decoder_limit,
    ));
    let mut first_decoder = first_reader
        .into_decoder()
        .map_err(|error| map_image_error(error, cancel))?;
    let plan = inspect_decoder(&mut first_decoder, limits, cancel)?;
    drop(first_decoder);

    let direct_output = plan.orientation == Orientation::NoTransforms
        && matches!(plan.layout, SampleLayout::Rgb8 | SampleLayout::Rgba8);
    let extra_output_bytes = if direct_output { 0 } else { plan.output_bytes };
    let decoder_limit = limits
        .budget
        .max_raster_bytes()
        .checked_sub(extra_output_bytes)
        .ok_or(Error::BudgetExceeded(BudgetKind::RasterBytes))?
        .min(limits.max_decoder_bytes);
    if plan.source_bytes > decoder_limit {
        return Err(Error::BudgetExceeded(BudgetKind::RasterBytes));
    }
    let work = plan
        .pixel_count
        .checked_mul(if direct_output { 1 } else { 2 })
        .ok_or(Error::SizeOverflow)?;
    if work > limits.budget.max_work_units() {
        return Err(Error::BudgetExceeded(BudgetKind::WorkUnits));
    }

    input
        .seek(SeekFrom::Start(start))
        .map_err(|error| map_io_error(error, cancel))?;
    let mut reader = ImageReader::with_format(
        BufReader::new(CancellableReader {
            inner: input,
            cancel,
            base: start,
            length: encoded_len,
            check_after_read: true,
            offset: 0,
        }),
        format,
    );
    reader.limits(codec_limits(
        limits.max_width,
        limits.max_height,
        decoder_limit,
    ));
    let mut decoder = reader
        .into_decoder()
        .map_err(|error| map_image_error(error, cancel))?;
    let second_plan = inspect_decoder(&mut decoder, limits, cancel)?;
    if second_plan != plan {
        return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
    }

    let source_len = usize::try_from(plan.source_bytes).map_err(|_| Error::SizeOverflow)?;
    let mut source = Vec::new();
    source
        .try_reserve_exact(source_len)
        .map_err(|_| Error::AllocationFailed)?;
    source.resize(source_len, 0);
    decoder
        .read_image(&mut source)
        .map_err(|error| map_image_error(error, cancel))?;
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }

    let output_len = usize::try_from(plan.output_bytes).map_err(|_| Error::SizeOverflow)?;
    let output_channels = if plan.layout.has_alpha() { 4 } else { 3 };
    let row_stride = usize::try_from(plan.output_width)
        .map_err(|_| Error::SizeOverflow)?
        .checked_mul(output_channels)
        .ok_or(Error::SizeOverflow)?;
    let pixels = if plan.orientation == Orientation::NoTransforms
        && matches!(plan.layout, SampleLayout::Rgb8 | SampleLayout::Rgba8)
        && source.len() == output_len
    {
        source
    } else {
        let mut output = Vec::new();
        output
            .try_reserve_exact(output_len)
            .map_err(|_| Error::AllocationFailed)?;
        output.resize(output_len, 0);
        normalize_pixels(&source, &mut output, plan, output_channels, cancel)?;
        output
    };

    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    let (channels, alpha) = if plan.layout.has_alpha() {
        (PixelChannels::Rgba, AlphaMode::Straight)
    } else {
        (PixelChannels::Rgb, AlphaMode::Opaque)
    };
    DecodedFrame::new(
        plan.output_width,
        plan.output_height,
        row_stride,
        channels,
        alpha,
        pixels,
        &limits.budget,
        cancel,
    )
}

// IJG documents about 24 KiB of fixed decoder memory plus width-proportional
// strip buffers; these reservations include headroom for unmetered small data.
const JPEG_NATIVE_FIXED_RESERVATION_BYTES: u64 = 40 * 1024;
const JPEG_NATIVE_GRAY_COLUMN_RESERVATION_BYTES: u64 = 32;
const JPEG_NATIVE_RGB_COLUMN_RESERVATION_BYTES: u64 = 160;
// Keep header-stage managed allocations bounded until source dimensions are known.
const JPEG_NATIVE_HEADER_MEMORY_LIMIT_BYTES: u64 = 8 * 1024;

#[derive(Debug)]
struct NativeJpegFailure {
    message_code: i32,
}

#[derive(Debug)]
struct NativeJpegReadFailure(io::Error);

#[repr(C)]
struct JpegSourceManager<'a> {
    iface: mozjpeg_sys::jpeg_source_mgr,
    reader: CancellableBufReader<'a>,
    to_consume: usize,
}

impl<'a> JpegSourceManager<'a> {
    fn new(reader: CancellableBufReader<'a>) -> Self {
        Self {
            iface: mozjpeg_sys::jpeg_source_mgr {
                next_input_byte: std::ptr::null(),
                bytes_in_buffer: 0,
                init_source: Some(Self::init_source),
                fill_input_buffer: Some(Self::fill_input_buffer),
                skip_input_data: Some(Self::skip_input_data),
                resync_to_restart: Some(mozjpeg_sys::jpeg_resync_to_restart),
                term_source: Some(Self::term_source),
            },
            reader,
            to_consume: 0,
        }
    }

    unsafe fn from_cinfo(cinfo: &mut mozjpeg_sys::jpeg_decompress_struct) -> &mut Self {
        // Safety: `cinfo.src` is installed from this stable Box allocation and
        // the Box outlives the native decompressor.
        unsafe { &mut *cinfo.src.cast::<Self>() }
    }

    fn fill_input_buffer_impl(&mut self) -> io::Result<()> {
        self.reader.consume(self.to_consume);
        self.to_consume = 0;
        let bytes = self.reader.fill_buf()?;
        self.to_consume = bytes.len();
        self.iface.next_input_byte = bytes.as_ptr();
        self.iface.bytes_in_buffer = bytes.len();
        if bytes.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated JPEG input",
            ));
        }
        Ok(())
    }

    unsafe extern "C-unwind" fn init_source(
        cinfo: &mut mozjpeg_sys::jpeg_decompress_struct,
    ) {
        let _ = unsafe { Self::from_cinfo(cinfo) };
    }

    unsafe extern "C-unwind" fn fill_input_buffer(
        cinfo: &mut mozjpeg_sys::jpeg_decompress_struct,
    ) -> mozjpeg_sys::boolean {
        let source = unsafe { Self::from_cinfo(cinfo) };
        match source.fill_input_buffer_impl() {
            Ok(()) => 1,
            Err(error) => std::panic::panic_any(NativeJpegReadFailure(error)),
        }
    }

    unsafe extern "C-unwind" fn skip_input_data(
        cinfo: &mut mozjpeg_sys::jpeg_decompress_struct,
        num_bytes: std::os::raw::c_long,
    ) {
        if num_bytes <= 0 {
            return;
        }
        let source = unsafe { Self::from_cinfo(cinfo) };
        let mut remaining = usize::try_from(num_bytes).unwrap_or_else(|_| {
            std::panic::panic_any(NativeJpegReadFailure(io::Error::new(
                io::ErrorKind::InvalidInput,
                "JPEG marker skip overflow",
            )))
        });
        while remaining > 0 {
            let skipped = remaining.min(source.iface.bytes_in_buffer);
            // Safety: the current source slice contains `bytes_in_buffer` bytes.
            unsafe {
                source.iface.next_input_byte = source.iface.next_input_byte.add(skipped);
            }
            source.iface.bytes_in_buffer -= skipped;
            remaining -= skipped;
            if remaining > 0 {
                match source.fill_input_buffer_impl() {
                    Ok(()) => {}
                    Err(error) => std::panic::panic_any(NativeJpegReadFailure(error)),
                }
            }
        }
    }

    unsafe extern "C-unwind" fn term_source(
        cinfo: &mut mozjpeg_sys::jpeg_decompress_struct,
    ) {
        let source = unsafe { Self::from_cinfo(cinfo) };
        let consumed = source
            .to_consume
            .saturating_sub(source.iface.bytes_in_buffer);
        source.to_consume = 0;
        source.reader.consume(consumed);
    }
}

// Keep this value in its allocation after initialization: cinfo holds pointers
// into the error, source-manager, and progress fields below.
struct NativeJpegDecoder<'a> {
    cinfo: mozjpeg_sys::jpeg_decompress_struct,
    error: mozjpeg_sys::jpeg_error_mgr,
    source: JpegSourceManager<'a>,
    progress: mozjpeg_sys::jpeg_progress_mgr,
    created: bool,
}

impl<'a> NativeJpegDecoder<'a> {
    fn new(
        reader: CancellableBufReader<'a>,
        cancel: &CancellationToken,
    ) -> Result<Box<Self>, Error> {
        let pointer = unsafe {
            std::alloc::alloc(std::alloc::Layout::new::<Self>()).cast::<Self>()
        };
        let pointer = std::ptr::NonNull::new(pointer).ok_or(Error::AllocationFailed)?;
        // Safety: the allocation has the layout and alignment of `Self`; its
        // fields are initialized before the stable Box is exposed.
        unsafe {
            pointer.as_ptr().write(Self {
                cinfo: std::mem::zeroed(),
                error: std::mem::zeroed(),
                source: JpegSourceManager::new(reader),
                progress: std::mem::zeroed(),
                created: false,
            });
        }
        // Safety: `pointer` was allocated with the global allocator using
        // `Layout::new::<Self>()`, matching `Box`'s deallocation contract.
        let mut decoder = unsafe { Box::from_raw(pointer.as_ptr()) };
        unsafe {
            decoder.cinfo.common.err = mozjpeg_sys::jpeg_std_error(&mut decoder.error);
            decoder.error.error_exit = Some(native_jpeg_error_exit);
            mozjpeg_sys::jpeg_create_decompress(&mut decoder.cinfo);
            decoder.created = true;
            decoder.cinfo.src = &mut decoder.source.iface;
            decoder.cinfo.common.client_data =
                (cancel as *const CancellationToken).cast_mut().cast();
            decoder.progress.progress_monitor = Some(jpeg_cancellation_progress);
            decoder.cinfo.common.progress = &mut decoder.progress;
        }
        Ok(decoder)
    }

    fn set_memory_limit(&mut self, bytes: u64) -> Result<(), Error> {
        let bytes = std::os::raw::c_long::try_from(bytes).unwrap_or(std::os::raw::c_long::MAX);
        if bytes <= 0 || self.cinfo.common.mem.is_null() {
            return Err(Error::BudgetExceeded(BudgetKind::RasterBytes));
        }
        // `max_memory_to_use` limits libjpeg's tracked virtual-array storage;
        // separate reservations cover unmetered fixed and scanline allocations.
        unsafe {
            (*self.cinfo.common.mem).max_memory_to_use = bytes;
            (*self.cinfo.common.mem).max_alloc_chunk = bytes;
        }
        Ok(())
    }
}

impl Drop for NativeJpegDecoder<'_> {
    fn drop(&mut self) {
        if self.created {
            // Safety: `jpeg_create_decompress` succeeded and this is the sole
            // owner of the native decompressor.
            unsafe { mozjpeg_sys::jpeg_destroy_decompress(&mut self.cinfo) };
        }
    }
}

unsafe extern "C-unwind" fn native_jpeg_error_exit(cinfo: &mut mozjpeg_sys::jpeg_common_struct) {
    let message_code = if cinfo.err.is_null() {
        -1
    } else {
        // Safety: libjpeg owns the error manager for the active decoder.
        unsafe { (*cinfo.err).msg_code }
    };
    std::panic::panic_any(NativeJpegFailure { message_code });
}

unsafe extern "C-unwind" fn jpeg_cancellation_progress(
    cinfo: &mut mozjpeg_sys::jpeg_common_struct,
) {
    if cinfo.client_data.is_null() {
        return;
    }
    // Safety: `client_data` is the live cancellation token installed by
    // `NativeJpegDecoder::new`.
    let cancel = unsafe { &*cinfo.client_data.cast::<CancellationToken>() };
    if cancel.is_cancelled() {
        std::panic::panic_any(NativeJpegFailure { message_code: -2 });
    }
}

fn map_native_jpeg_panic(
    payload: Box<dyn std::any::Any + Send>,
    cancel: &CancellationToken,
) -> Error {
    if cancel.is_cancelled() {
        return Error::Cancelled;
    }
    match payload.downcast::<NativeJpegReadFailure>() {
        Ok(read_failure) => map_io_error(read_failure.0, cancel),
        Err(payload) => match payload.downcast::<NativeJpegFailure>() {
            Ok(failure)
                if failure.message_code == mozjpeg_sys::JERR_OUT_OF_MEMORY
                    || failure.message_code == mozjpeg_sys::JERR_NO_BACKING_STORE
                    || failure.message_code == mozjpeg_sys::JERR_BAD_ALLOC_CHUNK =>
            {
                Error::BudgetExceeded(BudgetKind::RasterBytes)
            }
            _ => Error::Malformed(MalformedReason::InvalidEncodedData),
        },
    }
}


// JPEG input is streamed through this bounded staging buffer, not copied wholesale.
const JPEG_READER_BUFFER_BYTES: usize = 8 * 1024;

fn decode_jpeg(
    input: &mut dyn ReadSeek,
    start: u64,
    encoded_len: u64,
    limits: &DecodeLimits,
    cancel: &CancellationToken,
) -> Result<DecodedFrame, Error> {
    let reader_buffer_bytes =
        u64::try_from(JPEG_READER_BUFFER_BYTES).map_err(|_| Error::SizeOverflow)?;
    let reserved_reader_bytes = reader_buffer_bytes
        .checked_mul(2)
        .ok_or(Error::SizeOverflow)?;
    let minimum_decoder_bytes = reserved_reader_bytes
        .checked_add(JPEG_NATIVE_FIXED_RESERVATION_BYTES)
        .and_then(|bytes| bytes.checked_add(JPEG_NATIVE_HEADER_MEMORY_LIMIT_BYTES))
        .ok_or(Error::SizeOverflow)?;
    if minimum_decoder_bytes > limits.max_decoder_bytes
        || reserved_reader_bytes > limits.budget.max_raster_bytes()
    {
        return Err(Error::BudgetExceeded(BudgetKind::RasterBytes));
    }

    input
        .seek(SeekFrom::Start(start))
        .map_err(|error| map_io_error(error, cancel))?;
    let (orientation, has_icc_profile) =
        inspect_jpeg_metadata(input, start, encoded_len, cancel)?;
    if has_icc_profile {
        return Err(Error::Unsupported(UnsupportedReason::ColorDescription));
    }
    input
        .seek(SeekFrom::Start(start))
        .map_err(|error| map_io_error(error, cancel))?;

    let result = catch_unwind(AssertUnwindSafe(|| {
        decode_jpeg_inner(
            input,
            start,
            encoded_len,
            reserved_reader_bytes,
            orientation,
            limits,
            cancel,
        )
    }));
    match result {
        Ok(result) => result,
        Err(payload) => Err(map_native_jpeg_panic(payload, cancel)),
    }
}

fn inspect_jpeg_metadata(
    input: &mut dyn ReadSeek,
    start: u64,
    encoded_len: u64,
    cancel: &CancellationToken,
) -> Result<(Orientation, bool), Error> {
    let mut reader = CancellableReader {
        inner: input,
        cancel,
        base: start,
        check_after_read: true,
        length: encoded_len,
        offset: 0,
    };
    let mut signature = [0; 2];
    reader
        .read_exact(&mut signature)
        .map_err(|error| map_io_error(error, cancel))?;
    if signature != [0xff, 0xd8] {
        return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
    }

    let mut orientation = Orientation::NoTransforms;
    let mut icc_chunk_count = 0usize;
    let mut icc_num_markers = None;
    let mut icc_sequences = [false; 256];
    let mut icc_sequence_valid = true;
    loop {
        let marker = next_jpeg_marker(&mut reader, cancel)?;
        if marker == 0xda {
            break;
        }
        if marker == 0xd9 {
            return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
        }
        if marker == 0xd8 || marker == 0x01 || (0xd0..=0xd7).contains(&marker) {
            continue;
        }

        let mut segment_length = [0; 2];
        reader
            .read_exact(&mut segment_length)
            .map_err(|error| map_io_error(error, cancel))?;
        let segment_length = u64::from(u16::from_be_bytes(segment_length));
        if segment_length < 2 {
            return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
        }
        let payload_len = segment_length - 2;
        let payload_start = reader.offset;
        if marker == 0xe1 {
            let (is_exif, exif_orientation) =
                parse_jpeg_exif_orientation(&mut reader, payload_start, payload_len, cancel)?;
            if is_exif {
                orientation = exif_orientation.unwrap_or(Orientation::NoTransforms);
            }
        } else if marker == 0xe2 && payload_len > 14 {
            let mut icc_header = [0; 14];
            reader
                .read_exact(&mut icc_header)
                .map_err(|error| map_io_error(error, cancel))?;
            if icc_header[..12] == *b"ICC_PROFILE\0" {
                icc_chunk_count = icc_chunk_count
                    .checked_add(1)
                    .ok_or(Error::SizeOverflow)?;
                let sequence = icc_header[12];
                let num_markers = icc_header[13];
                if icc_num_markers.is_some_and(|expected| expected != num_markers) {
                    icc_sequence_valid = false;
                }
                icc_num_markers = Some(num_markers);
                if sequence == 0 || icc_sequences[usize::from(sequence)] {
                    icc_sequence_valid = false;
                } else {
                    icc_sequences[usize::from(sequence)] = true;
                }
            }
        }
        let payload_end = payload_start
            .checked_add(payload_len)
            .ok_or(Error::SizeOverflow)?;
        seek_jpeg_relative(&mut reader, payload_end, cancel)?;
    }

    let has_icc_profile = icc_chunk_count > 0
        && icc_num_markers.is_some_and(|expected| {
            expected != 0
                && usize::from(expected) == icc_chunk_count
                && (1..=usize::from(expected)).all(|sequence| icc_sequences[sequence])
        })
        && icc_sequence_valid;
    Ok((orientation, has_icc_profile))
}

fn next_jpeg_marker(
    reader: &mut CancellableReader<'_>,
    cancel: &CancellationToken,
) -> Result<u8, Error> {
    loop {
        let byte = read_jpeg_byte(reader, cancel)?;
        if byte != 0xff {
            continue;
        }
        loop {
            let marker = read_jpeg_byte(reader, cancel)?;
            if marker == 0xff || marker == 0 {
                continue;
            }
            return Ok(marker);
        }
    }
}

fn read_jpeg_byte(
    reader: &mut CancellableReader<'_>,
    cancel: &CancellationToken,
) -> Result<u8, Error> {
    let mut byte = [0];
    reader
        .read_exact(&mut byte)
        .map_err(|error| map_io_error(error, cancel))?;
    Ok(byte[0])
}

fn parse_jpeg_exif_orientation(
    reader: &mut CancellableReader<'_>,
    payload_start: u64,
    payload_len: u64,
    cancel: &CancellationToken,
) -> Result<(bool, Option<Orientation>), Error> {
    if payload_len <= 6 {
        return Ok((false, None));
    }
    seek_jpeg_relative(reader, payload_start, cancel)?;
    let mut exif_prefix = [0; 6];
    reader
        .read_exact(&mut exif_prefix)
        .map_err(|error| map_io_error(error, cancel))?;
    if exif_prefix != *b"Exif\0\0" {
        return Ok((false, None));
    }

    let tiff_start = payload_start.checked_add(6).ok_or(Error::SizeOverflow)?;
    let tiff_len = payload_len - 6;
    let orientation = parse_tiff_orientation(reader, tiff_start, tiff_len, cancel)?;
    Ok((true, orientation))
}

fn parse_tiff_orientation(
    reader: &mut CancellableReader<'_>,
    tiff_start: u64,
    tiff_len: u64,
    cancel: &CancellationToken,
) -> Result<Option<Orientation>, Error> {
    if tiff_len < 8 {
        return Ok(None);
    }
    seek_jpeg_relative(reader, tiff_start, cancel)?;
    let mut header = [0; 8];
    reader
        .read_exact(&mut header)
        .map_err(|error| map_io_error(error, cancel))?;
    let little_endian = match &header[..2] {
        b"II" => true,
        b"MM" => false,
        _ => return Ok(None),
    };
    if read_tiff_u16(&header[2..4], little_endian) != 42 {
        return Ok(None);
    }

    let ifd_offset = u64::from(read_tiff_u32(&header[4..8], little_endian));
    if ifd_offset.checked_add(2).is_none_or(|end| end > tiff_len) {
        return Ok(None);
    }
    let ifd_start = tiff_start
        .checked_add(ifd_offset)
        .ok_or(Error::SizeOverflow)?;
    seek_jpeg_relative(reader, ifd_start, cancel)?;
    let mut entry_count_bytes = [0; 2];
    reader
        .read_exact(&mut entry_count_bytes)
        .map_err(|error| map_io_error(error, cancel))?;
    let entry_count = u64::from(read_tiff_u16(&entry_count_bytes, little_endian));
    let entries_start = ifd_offset.checked_add(2).ok_or(Error::SizeOverflow)?;

    for index in 0..entry_count {
        let entry_offset = entries_start
            .checked_add(index.checked_mul(12).ok_or(Error::SizeOverflow)?)
            .ok_or(Error::SizeOverflow)?;
        if entry_offset
            .checked_add(12)
            .is_none_or(|end| end > tiff_len)
        {
            return Ok(None);
        }
        let entry_start = tiff_start
            .checked_add(entry_offset)
            .ok_or(Error::SizeOverflow)?;
        seek_jpeg_relative(reader, entry_start, cancel)?;
        let mut entry = [0; 12];
        reader
            .read_exact(&mut entry)
            .map_err(|error| map_io_error(error, cancel))?;
        let tag = read_tiff_u16(&entry[0..2], little_endian);
        let value_type = read_tiff_u16(&entry[2..4], little_endian);
        let count = read_tiff_u32(&entry[4..8], little_endian);
        if tag == 0x0112 && value_type == 3 && count == 1 {
            let value = read_tiff_u16(&entry[8..10], little_endian);
            return Ok(Orientation::from_exif(
                u8::try_from(value).unwrap_or(u8::MAX),
            ));
        }
    }
    Ok(None)
}

fn read_tiff_u16(bytes: &[u8], little_endian: bool) -> u16 {
    let bytes = [bytes[0], bytes[1]];
    if little_endian {
        u16::from_le_bytes(bytes)
    } else {
        u16::from_be_bytes(bytes)
    }
}

fn read_tiff_u32(bytes: &[u8], little_endian: bool) -> u32 {
    let bytes = [bytes[0], bytes[1], bytes[2], bytes[3]];
    if little_endian {
        u32::from_le_bytes(bytes)
    } else {
        u32::from_be_bytes(bytes)
    }
}

fn seek_jpeg_relative(
    reader: &mut CancellableReader<'_>,
    offset: u64,
    cancel: &CancellationToken,
) -> Result<(), Error> {
    let absolute = reader.base.checked_add(offset).ok_or(Error::SizeOverflow)?;
    reader
        .seek(SeekFrom::Start(absolute))
        .map_err(|error| map_io_error(error, cancel))?;
    Ok(())
}

fn decode_jpeg_inner(
    input: &mut dyn ReadSeek,
    start: u64,
    encoded_len: u64,
    reserved_decoder_bytes: u64,
    orientation: Orientation,
    limits: &DecodeLimits,
    cancel: &CancellationToken,
) -> Result<DecodedFrame, Error> {
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    let reader = CancellableBufReader {
        inner: CancellableReader {
            inner: input,
            cancel,
            base: start,
            check_after_read: false,
            length: encoded_len,
            offset: 0,
        },
        buffer: [0; JPEG_READER_BUFFER_BYTES],
        position: 0,
        filled: 0,
    };
    let mut decoder = NativeJpegDecoder::new(reader, cancel)?;
    let header_native_limit = limits
        .max_decoder_bytes
        .checked_sub(reserved_decoder_bytes)
        .and_then(|remaining| remaining.checked_sub(JPEG_NATIVE_FIXED_RESERVATION_BYTES))
        .map(|remaining| remaining.min(JPEG_NATIVE_HEADER_MEMORY_LIMIT_BYTES))
        .ok_or(Error::BudgetExceeded(BudgetKind::RasterBytes))?;
    decoder.set_memory_limit(header_native_limit)?;

    let header_status = unsafe { mozjpeg_sys::jpeg_read_header(&mut decoder.cinfo, 1) };
    if header_status != 1 {
        return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
    }

    let source_width =
        u32::try_from(decoder.cinfo.image_width).map_err(|_| Error::SizeOverflow)?;
    let source_height =
        u32::try_from(decoder.cinfo.image_height).map_err(|_| Error::SizeOverflow)?;
    if source_width == 0 || source_height == 0 {
        return Err(Error::Malformed(MalformedReason::EmptyDimensions));
    }
    let layout = if decoder.cinfo.jpeg_color_space == mozjpeg_sys::J_COLOR_SPACE::JCS_GRAYSCALE {
        SampleLayout::Gray8
    } else {
        SampleLayout::Rgb8
    };
    let (output_width, output_height) = if orientation_swaps_axes(orientation) {
        (source_height, source_width)
    } else {
        (source_width, source_height)
    };
    if output_width > limits.max_width || output_height > limits.max_height {
        return Err(Error::BudgetExceeded(BudgetKind::WorkUnits));
    }

    let pixel_count = u64::from(source_width)
        .checked_mul(u64::from(source_height))
        .ok_or(Error::SizeOverflow)?;
    let source_bytes = pixel_count
        .checked_mul(
            u64::try_from(layout.bytes_per_pixel()).map_err(|_| Error::SizeOverflow)?,
        )
        .ok_or(Error::SizeOverflow)?;
    let output_bytes = u64::from(output_width)
        .checked_mul(u64::from(output_height))
        .and_then(|pixels| pixels.checked_mul(3))
        .ok_or(Error::SizeOverflow)?;
    let plan = DecodePlan {
        source_width,
        source_height,
        output_width,
        output_height,
        layout,
        orientation,
        source_bytes,
        output_bytes,
        pixel_count,
    };

    let direct_output = orientation == Orientation::NoTransforms && layout == SampleLayout::Rgb8;
    let extra_output_bytes = if direct_output { 0 } else { plan.output_bytes };
    let decoder_limit = limits
        .max_decoder_bytes
        .checked_sub(reserved_decoder_bytes)
        .ok_or(Error::BudgetExceeded(BudgetKind::RasterBytes))?
        .min(
            limits
                .budget
                .max_raster_bytes()
                .checked_sub(reserved_decoder_bytes)
                .and_then(|remaining| remaining.checked_sub(extra_output_bytes))
                .ok_or(Error::BudgetExceeded(BudgetKind::RasterBytes))?,
        );
    if plan.source_bytes > decoder_limit {
        return Err(Error::BudgetExceeded(BudgetKind::RasterBytes));
    }
    let work = plan
        .pixel_count
        .checked_mul(if direct_output { 1 } else { 2 })
        .ok_or(Error::SizeOverflow)?;
    if work > limits.budget.max_work_units() {
        return Err(Error::BudgetExceeded(BudgetKind::WorkUnits));
    }

    let column_reservation = u64::from(source_width)
        .checked_mul(match layout {
            SampleLayout::Gray8 => JPEG_NATIVE_GRAY_COLUMN_RESERVATION_BYTES,
            _ => JPEG_NATIVE_RGB_COLUMN_RESERVATION_BYTES,
        })
        .ok_or(Error::SizeOverflow)?;
    let native_reservation = JPEG_NATIVE_FIXED_RESERVATION_BYTES
        .checked_add(column_reservation)
        .ok_or(Error::SizeOverflow)?;
    let native_memory_limit = limits
        .max_decoder_bytes
        .checked_sub(reserved_decoder_bytes)
        .and_then(|remaining| remaining.checked_sub(plan.source_bytes))
        .and_then(|remaining| remaining.checked_sub(native_reservation))
        .ok_or(Error::BudgetExceeded(BudgetKind::RasterBytes))?;
    if native_memory_limit < JPEG_NATIVE_HEADER_MEMORY_LIMIT_BYTES {
        return Err(Error::BudgetExceeded(BudgetKind::RasterBytes));
    }
    decoder.set_memory_limit(native_memory_limit)?;

    let source_len = usize::try_from(plan.source_bytes).map_err(|_| Error::SizeOverflow)?;
    let mut source = Vec::new();
    source
        .try_reserve_exact(source_len)
        .map_err(|_| Error::AllocationFailed)?;
    source.resize(source_len, 0);

    decoder.cinfo.out_color_space = match layout {
        SampleLayout::Gray8 => mozjpeg_sys::J_COLOR_SPACE::JCS_GRAYSCALE,
        _ => mozjpeg_sys::J_COLOR_SPACE::JCS_RGB,
    };
    if unsafe { mozjpeg_sys::jpeg_start_decompress(&mut decoder.cinfo) } == 0 {
        return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
    }
    if decoder.cinfo.output_width != source_width
        || decoder.cinfo.output_height != source_height
        || decoder.cinfo.output_components
            != i32::try_from(layout.bytes_per_pixel()).map_err(|_| Error::SizeOverflow)?
    {
        return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
    }

    let row_stride = usize::try_from(source_width)
        .map_err(|_| Error::SizeOverflow)?
        .checked_mul(layout.bytes_per_pixel())
        .ok_or(Error::SizeOverflow)?;
    // One scanline is the smallest bounded decode checkpoint; the native progress
    // callback also checks cancellation during progressive input passes.
    for row in 0..usize::try_from(source_height).map_err(|_| Error::SizeOverflow)? {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let row_start = row.checked_mul(row_stride).ok_or(Error::SizeOverflow)?;
        let row_end = row_start
            .checked_add(row_stride)
            .filter(|end| *end <= source.len())
            .ok_or(Error::SizeOverflow)?;
        let mut row_pointer = source[row_start..row_end].as_mut_ptr();
        let row_pointers = &mut row_pointer as *mut mozjpeg_sys::JSAMPROW_MUT;
        let rows_read = unsafe {
            mozjpeg_sys::jpeg_read_scanlines(&mut decoder.cinfo, row_pointers, 1)
        };
        if rows_read != 1 {
            return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
        }
    }
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    if unsafe { mozjpeg_sys::jpeg_finish_decompress(&mut decoder.cinfo) } == 0 {
        return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
    }
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }

    let output_len = usize::try_from(plan.output_bytes).map_err(|_| Error::SizeOverflow)?;
    let row_stride = usize::try_from(plan.output_width)
        .map_err(|_| Error::SizeOverflow)?
        .checked_mul(3)
        .ok_or(Error::SizeOverflow)?;
    let pixels = if direct_output && source.len() == output_len {
        source
    } else {
        let mut output = Vec::new();
        output
            .try_reserve_exact(output_len)
            .map_err(|_| Error::AllocationFailed)?;
        output.resize(output_len, 0);
        normalize_pixels(&source, &mut output, plan, 3, cancel)?;
        output
    };
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    DecodedFrame::new(
        plan.output_width,
        plan.output_height,
        row_stride,
        PixelChannels::Rgb,
        AlphaMode::Opaque,
        pixels,
        &limits.budget,
        cancel,
    )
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

fn sniff_format(
    input: &mut dyn ReadSeek,
    start: u64,
    encoded_len: u64,
    cancel: &CancellationToken,
) -> Result<ImageFormat, Error> {
    input
        .seek(SeekFrom::Start(start))
        .map_err(|error| map_io_error(error, cancel))?;
    let mut signature = [0u8; 12];
    let inspect_len = usize::try_from(encoded_len.min(signature.len() as u64))
        .map_err(|_| Error::SizeOverflow)?;
    let mut count = 0usize;
    while count < inspect_len {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let read = match input.read(&mut signature[count..inspect_len]) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted && !cancel.is_cancelled() => {
                continue;
            }
            Err(error) => return Err(map_io_error(error, cancel)),
            Ok(read) => read,
        };
        if read == 0 {
            break;
        }
        count += read;
    }
    input
        .seek(SeekFrom::Start(start))
        .map_err(|error| map_io_error(error, cancel))?;

    if count >= 8 && signature[..8] == *b"\x89PNG\r\n\x1a\n" {
        return Ok(ImageFormat::Png);
    }
    if count >= 2 && signature[..2] == [0xff, 0xd8] {
        return Ok(ImageFormat::Jpeg);
    }
    if is_known_unsupported(&signature[..count]) {
        return Err(Error::Unsupported(UnsupportedReason::UnsupportedFormat));
    }
    if count < 8
        || b"\x89PNG\r\n\x1a\n".starts_with(&signature[..count])
        || signature[..count].starts_with(b"\x89PNG")
    {
        return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
    }
    Err(Error::Unsupported(UnsupportedReason::UnsupportedFormat))
}

fn is_known_unsupported(signature: &[u8]) -> bool {
    (signature.len() >= 2 && signature[..2] == *b"BM")
        || (signature.len() >= 3 && signature[..3] == *b"GIF")
        || (signature.len() >= 4 && (signature[..4] == *b"II*\0" || signature[..4] == *b"MM\0*"))
        || (signature.len() >= 12 && signature[..4] == *b"RIFF" && signature[8..12] == *b"WEBP")
}

fn codec_limits(max_width: u32, max_height: u32, max_alloc: u64) -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(max_width);
    limits.max_image_height = Some(max_height);
    limits.max_alloc = Some(max_alloc);
    limits
}

fn inspect_decoder<D: ImageDecoder>(
    decoder: &mut D,
    limits: &DecodeLimits,
    cancel: &CancellationToken,
) -> Result<DecodePlan, Error> {
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    if decoder
        .icc_profile()
        .map_err(|error| map_image_error(error, cancel))?
        .is_some()
    {
        return Err(Error::Unsupported(UnsupportedReason::ColorDescription));
    }
    let (source_width, source_height) = decoder.dimensions();
    if source_width == 0 || source_height == 0 {
        return Err(Error::Malformed(MalformedReason::EmptyDimensions));
    }
    let orientation = decoder
        .orientation()
        .map_err(|error| map_image_error(error, cancel))?;
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    let (output_width, output_height) = if orientation_swaps_axes(orientation) {
        (source_height, source_width)
    } else {
        (source_width, source_height)
    };
    if output_width > limits.max_width || output_height > limits.max_height {
        return Err(Error::BudgetExceeded(BudgetKind::WorkUnits));
    }

    let layout = SampleLayout::from_color_type(decoder.color_type())?;
    let pixel_count = u64::from(source_width)
        .checked_mul(u64::from(source_height))
        .ok_or(Error::SizeOverflow)?;
    let source_bytes = pixel_count
        .checked_mul(u64::try_from(layout.bytes_per_pixel()).map_err(|_| Error::SizeOverflow)?)
        .ok_or(Error::SizeOverflow)?;
    if decoder.total_bytes() != source_bytes {
        return Err(Error::Malformed(MalformedReason::InvalidEncodedData));
    }
    let output_channels = if layout.has_alpha() { 4u64 } else { 3u64 };
    let output_bytes = u64::from(output_width)
        .checked_mul(u64::from(output_height))
        .and_then(|pixels| pixels.checked_mul(output_channels))
        .ok_or(Error::SizeOverflow)?;
    Ok(DecodePlan {
        source_width,
        source_height,
        output_width,
        output_height,
        layout,
        orientation,
        source_bytes,
        output_bytes,
        pixel_count,
    })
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

fn normalize_pixels(
    source: &[u8],
    output: &mut [u8],
    plan: DecodePlan,
    output_channels: usize,
    cancel: &CancellationToken,
) -> Result<(), Error> {
    let source_bytes_per_pixel = plan.layout.bytes_per_pixel();
    let source_width = usize::try_from(plan.source_width).map_err(|_| Error::SizeOverflow)?;
    let source_height = usize::try_from(plan.source_height).map_err(|_| Error::SizeOverflow)?;
    let output_width = usize::try_from(plan.output_width).map_err(|_| Error::SizeOverflow)?;
    for y in 0..source_height {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        for x in 0..source_width {
            let source_offset = y
                .checked_mul(source_width)
                .and_then(|index| index.checked_add(x))
                .and_then(|index| index.checked_mul(source_bytes_per_pixel))
                .ok_or(Error::SizeOverflow)?;
            let rgba = read_pixel(source, source_offset, plan.layout)?;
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

fn orient_coordinate(x: u32, y: u32, plan: DecodePlan) -> (u32, u32) {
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

fn read_pixel(source: &[u8], offset: usize, layout: SampleLayout) -> Result<[u8; 4], Error> {
    let end = offset
        .checked_add(layout.bytes_per_pixel())
        .ok_or(Error::SizeOverflow)?;
    let sample = source
        .get(offset..end)
        .ok_or(Error::Malformed(MalformedReason::InvalidEncodedData))?;
    let gray = || sample_8_or_16(sample, layout.is_16_bit(), 0);
    let alpha = || {
        let index = if layout.is_rgb() { 3 } else { 1 };
        sample_8_or_16(sample, layout.is_16_bit(), index)
    };
    if layout.is_rgb() {
        Ok([
            sample_8_or_16(sample, layout.is_16_bit(), 0)?,
            sample_8_or_16(sample, layout.is_16_bit(), 1)?,
            sample_8_or_16(sample, layout.is_16_bit(), 2)?,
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

fn sample_8_or_16(sample: &[u8], sixteen_bit: bool, channel: usize) -> Result<u8, Error> {
    if sixteen_bit {
        let offset = channel.checked_mul(2).ok_or(Error::SizeOverflow)?;
        let bytes = sample
            .get(offset..offset + 2)
            .ok_or(Error::Malformed(MalformedReason::InvalidEncodedData))?;
        let value = u16::from_ne_bytes([bytes[0], bytes[1]]);
        Ok(((u32::from(value) + 128) / 257) as u8)
    } else {
        sample
            .get(channel)
            .copied()
            .ok_or(Error::Malformed(MalformedReason::InvalidEncodedData))
    }
}

fn map_image_error(error: image::ImageError, cancel: &CancellationToken) -> Error {
    if cancel.is_cancelled() {
        return Error::Cancelled;
    }
    match error {
        image::ImageError::Limits(error) => match error.kind() {
            image::error::LimitErrorKind::DimensionError => {
                Error::BudgetExceeded(BudgetKind::WorkUnits)
            }
            image::error::LimitErrorKind::InsufficientMemory => {
                Error::BudgetExceeded(BudgetKind::RasterBytes)
            }
            image::error::LimitErrorKind::Unsupported { .. } => {
                Error::Unsupported(UnsupportedReason::UnsupportedFormat)
            }
            _ => Error::BudgetExceeded(BudgetKind::RasterBytes),
        },
        image::ImageError::Unsupported(error) => match error.kind() {
            image::error::UnsupportedErrorKind::Color(_) => {
                Error::Unsupported(UnsupportedReason::PixelFormat)
            }
            image::error::UnsupportedErrorKind::ColorLayout(_) => {
                Error::Unsupported(UnsupportedReason::PixelFormat)
            }
            image::error::UnsupportedErrorKind::ColorspaceCicp(_) => {
                Error::Unsupported(UnsupportedReason::ColorDescription)
            }
            image::error::UnsupportedErrorKind::Format(_)
            | image::error::UnsupportedErrorKind::GenericFeature(_) => {
                Error::Unsupported(UnsupportedReason::UnsupportedFormat)
            }
            _ => Error::Unsupported(UnsupportedReason::UnsupportedFormat),
        },
        image::ImageError::IoError(error) => map_io_error(error, cancel),
        image::ImageError::Decoding(_) | image::ImageError::Parameter(_) => {
            Error::Malformed(MalformedReason::InvalidEncodedData)
        }
        image::ImageError::Encoding(_) => Error::Malformed(MalformedReason::InvalidEncodedData),
    }
}

fn map_io_error(error: io::Error, cancel: &CancellationToken) -> Error {
    if cancel.is_cancelled() {
        Error::Cancelled
    } else {
        match error.kind() {
            io::ErrorKind::PermissionDenied => Error::PermissionDenied,
            io::ErrorKind::OutOfMemory => Error::AllocationFailed,
            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted => Error::TemporarilyUnavailable,
            _ => Error::Malformed(MalformedReason::InvalidEncodedData),
        }
    }
}
