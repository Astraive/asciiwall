use std::{
    cell::Cell,
    ffi::{CStr, c_char, c_int, c_void},
    io::{Read, Write},
    ptr, slice,
};

use ascii_core::{ColorPrimaries, Error, TransferFunction, UnsupportedReason};
use av::{
    AVCodecID, AVColorPrimaries, AVColorRange, AVColorSpace, AVColorTransferCharacteristic,
    AVPixelFormat,
};
use ffmpeg_sys_next as av;

use super::{
    INVALID_DATA, RASTER_LIMIT, VideoCodec, VideoColorMatrix, VideoColorRange, VideoFrameMetadata,
    VideoSourceColor, VideoStreamMetadata,
    input::{FILE_HEADER, Record, header_metadata, pixel_count, record},
    native::{
        COPY, END_INPUT, INIT_LEN, NEED_OUTPUT, RECEIVE, REWIND, SEND, encode_error,
        encode_metadata,
    },
    process::{Snapshot, UNAVAILABLE, connect_to_parent, receive_snapshot},
};

const NO_DATA: c_int = av::AVERROR(libc::EAGAIN);
const BAD_DATA: c_int = av::AVERROR_INVALIDDATA;
const DENIED: c_int = av::AVERROR(libc::EACCES);
const IO_BYTES: c_int = 4096;
const UNSUPPORTED: Error = Error::Unsupported(UnsupportedReason::UnsupportedFormat);
const PIXEL_FORMAT: Error = Error::Unsupported(UnsupportedReason::PixelFormat);
const COLOR: Error = Error::Unsupported(UnsupportedReason::ColorDescription);

/// Private process protocol entry point, used only by the packaged companion executable.
///
/// # Safety
/// The worker must be invoked by the trusted packaged launcher, which supplies the
/// private connection and duplicates its published, immutable section into this process.
#[doc(hidden)]
pub unsafe fn run_worker() -> std::process::ExitCode {
    let Some((nonce, parent)) = launch_args() else {
        return std::process::ExitCode::FAILURE;
    };
    let Ok(pipe) = connect_to_parent(nonce, parent) else {
        return std::process::ExitCode::FAILURE;
    };
    // SAFETY: the caller establishes the launcher trust contract and this pipe was
    // checked against its reported PID before accepting a section handle.
    let result = unsafe { receive_snapshot(&pipe) }.and_then(|snapshot| {
        run_session(
            snapshot,
            &pipe,
            &pipe,
            #[cfg(test)]
            None,
        )
    });
    if let Err(error) = result {
        let _ = (&pipe).write_all(&[encode_error(error)]);
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}

fn launch_args() -> Option<(u128, u32)> {
    let mut args = std::env::args_os().skip(1);
    let nonce = u128::from_str_radix(args.next()?.to_str()?, 16).ok()?;
    let parent = args.next()?.to_str()?.parse().ok()?;
    args.next().is_none().then_some((nonce, parent))
}

pub(super) fn run_session(
    snapshot: Snapshot,
    mut input: impl Read,
    mut output: impl Write,
    #[cfg(test)] probe: Option<super::tests::CodecProbe>,
) -> Result<(), Error> {
    let bytes = snapshot.bytes();
    let mut init = [0; INIT_LEN];
    input.read_exact(&mut init).map_err(|_| UNAVAILABLE)?;
    if &init[..4] != b"AV01" {
        return Err(UNAVAILABLE);
    }
    let max_width = u32::from_le_bytes(init[4..8].try_into().map_err(|_| UNAVAILABLE)?);
    let max_height = u32::from_le_bytes(init[8..12].try_into().map_err(|_| UNAVAILABLE)?);
    let metadata = header_metadata(&bytes[..FILE_HEADER], max_width, max_height)?;
    let io = Io {
        snapshot,
        pos: Cell::new(0),
        fault: Cell::new(None),
        metadata,
        max_width,
        max_height,
        #[cfg(test)]
        probe,
    };
    let mut decoder = Decoder::open(&io)?;
    write(&mut output, &[0])?;
    output.flush().map_err(|_| UNAVAILABLE)?;
    let mut command = [0];
    let mut have_frame = false;
    while input.read(&mut command).map_err(|_| UNAVAILABLE)? != 0 {
        match command[0] {
            RECEIVE => {
                let result = decoder.receive()?;
                have_frame = matches!(&result, Received::Frame(_));
                match result {
                    Received::Frame(frame) => {
                        write(&mut output, &[1])?;
                        write(&mut output, &encode_metadata(frame))?;
                    }
                    Received::NeedInput => write(&mut output, &[2])?,
                    Received::Eof => write(&mut output, &[3])?,
                }
            }
            SEND if !have_frame => {
                let mut offset = [0; 8];
                input.read_exact(&mut offset).map_err(|_| UNAVAILABLE)?;
                let offset =
                    usize::try_from(u64::from_le_bytes(offset)).map_err(|_| UNAVAILABLE)?;
                let expected = record(
                    io.snapshot.bytes(),
                    metadata.codec,
                    pixel_count(metadata),
                    offset,
                )?
                .ok_or(INVALID_DATA)?;
                write(
                    &mut output,
                    &[if decoder.send(expected)? {
                        0
                    } else {
                        NEED_OUTPUT
                    }],
                )?;
            }
            COPY if have_frame => {
                decoder.copy_frame(&mut output)?;
                write(&mut output, &[0])?;
                have_frame = false;
            }
            END_INPUT if !have_frame => {
                write(
                    &mut output,
                    &[if decoder.end_input()? { 0 } else { NEED_OUTPUT }],
                )?;
            }
            REWIND => {
                decoder.rewind()?;
                have_frame = false;
                write(&mut output, &[0])?;
            }
            _ => return Err(UNAVAILABLE),
        }
        output.flush().map_err(|_| UNAVAILABLE)?;
    }
    Ok(())
}

fn write(output: &mut impl Write, bytes: &[u8]) -> Result<(), Error> {
    output.write_all(bytes).map_err(|_| UNAVAILABLE)
}

struct Io {
    snapshot: Snapshot,
    pos: Cell<usize>,
    fault: Cell<Option<Error>>,
    metadata: VideoStreamMetadata,
    max_width: u32,
    max_height: u32,
    #[cfg(test)]
    probe: Option<super::tests::CodecProbe>,
}

impl Io {
    fn fail(&self, error: Error) {
        if self.fault.get().is_none() || error == Error::PermissionDenied {
            self.fault.set(Some(error));
        }
    }

    fn dimensions(&self, width: c_int, height: c_int) -> Result<(), Error> {
        if width <= 0 || height <= 0 {
            return Err(INVALID_DATA);
        }
        if width as u32 > self.max_width || height as u32 > self.max_height {
            return Err(RASTER_LIMIT);
        }
        if width as u32 != self.metadata.width || height as u32 != self.metadata.height {
            return Err(UNSUPPORTED);
        }
        Ok(())
    }
}

struct Decoder<'a> {
    io: &'a Io,
    format: *mut av::AVFormatContext,
    avio: *mut av::AVIOContext,
    codec: *mut av::AVCodecContext,
    frame: *mut av::AVFrame,
    packet: *mut av::AVPacket,
    pending_packet: bool,
}

impl Decoder<'_> {
    fn open(io: &Io) -> Result<Decoder<'_>, Error> {
        let mut decoder = Decoder {
            io,
            format: ptr::null_mut(),
            avio: ptr::null_mut(),
            codec: ptr::null_mut(),
            frame: ptr::null_mut(),
            packet: ptr::null_mut(),
            pending_packet: false,
        };
        let opaque = ptr::from_ref(io).cast_mut().cast();
        // SAFETY: every native allocation is either already owned by `decoder` or is freed
        // before returning. `io` outlives FFmpeg contexts and all synchronous callbacks. All
        // fields accessed below are part of the exact linked n9.1 C API.
        unsafe {
            if !restricted_build() {
                return Err(UNAVAILABLE);
            }
            let demuxer = av::av_find_input_format(c"ivf".as_ptr());
            if demuxer.is_null() {
                return Err(UNAVAILABLE);
            }
            let bytes = av::av_malloc(IO_BYTES as usize).cast::<u8>();
            if bytes.is_null() {
                return Err(Error::AllocationFailed);
            }
            decoder.avio = av::avio_alloc_context(
                bytes,
                IO_BYTES,
                0,
                opaque,
                Some(read_packet),
                None,
                Some(seek),
            );
            if decoder.avio.is_null() {
                av::av_free(bytes.cast());
                return Err(Error::AllocationFailed);
            }
            decoder.format = av::avformat_alloc_context();
            if decoder.format.is_null() {
                return Err(Error::AllocationFailed);
            }
            (*decoder.format).pb = decoder.avio;
            (*decoder.format).flags |= (av::AVFMT_FLAG_CUSTOM_IO
                | av::AVFMT_FLAG_NOPARSE
                | av::AVFMT_FLAG_NOFILLIN) as c_int;
            (*decoder.format).opaque = opaque;
            (*decoder.format).io_open = Some(deny_open);
            (*decoder.format).max_streams = 1;
            // No URL string or probing (including avformat_find_stream_info) is used.
            let status =
                av::avformat_open_input(&mut decoder.format, ptr::null(), demuxer, ptr::null_mut());
            decoder.status(status)?;
            if (*decoder.format).nb_streams != 1 || (*decoder.format).streams.is_null() {
                return Err(INVALID_DATA);
            }
            let stream = *(*decoder.format).streams;
            if stream.is_null() || (*stream).codecpar.is_null() {
                return Err(INVALID_DATA);
            }
            let codecpar = (*stream).codecpar;
            io.dimensions((*codecpar).width, (*codecpar).height)?;
            let id = match io.metadata.codec {
                VideoCodec::Vp8 => AVCodecID::AV_CODEC_ID_VP8,
                VideoCodec::Vp9 => AVCodecID::AV_CODEC_ID_VP9,
            };
            if (*codecpar).codec_id != id {
                return Err(INVALID_DATA);
            }
            let codec = av::avcodec_find_decoder(id);
            if codec.is_null() {
                return Err(UNAVAILABLE);
            }
            decoder.codec = av::avcodec_alloc_context3(codec);
            if decoder.codec.is_null() {
                return Err(Error::AllocationFailed);
            }
            decoder.status(av::avcodec_parameters_to_context(decoder.codec, codecpar))?;
            (*decoder.codec).opaque = opaque;
            (*decoder.codec).thread_count = 1;
            (*decoder.codec).thread_type = 0;
            (*decoder.codec).pkt_timebase = (*stream).time_base;
            // ff_get_buffer uses aligned width in its pixel-cap check. Exact width and
            // height are also checked in get_format/get_buffer before CPU frame decoding.
            (*decoder.codec).max_pixels =
                i64::from(io.metadata.width.next_multiple_of(64)) * i64::from(io.metadata.height);
            (*decoder.codec).err_recognition =
                (av::AV_EF_EXPLODE | av::AV_EF_BITSTREAM | av::AV_EF_BUFFER) as c_int;
            (*decoder.codec).error_concealment = 0;
            (*decoder.codec).get_format = Some(get_format);
            (*decoder.codec).get_buffer2 = Some(get_buffer);
            decoder.status(av::avcodec_open2(decoder.codec, codec, ptr::null_mut()))?;
            decoder.frame = av::av_frame_alloc();
            decoder.packet = av::av_packet_alloc();
            if decoder.frame.is_null() || decoder.packet.is_null() {
                return Err(Error::AllocationFailed);
            }
        }
        Ok(decoder)
    }

    fn status(&self, status: c_int) -> Result<(), Error> {
        if let Some(error) = self.io.fault.get() {
            return Err(error);
        }
        match status {
            0.. => Ok(()),
            DENIED | av::AVERROR_PROTOCOL_NOT_FOUND => Err(Error::PermissionDenied),
            x if x == av::AVERROR(libc::ENOMEM) => Err(Error::AllocationFailed),
            av::AVERROR_PATCHWELCOME | av::AVERROR_DECODER_NOT_FOUND => Err(UNSUPPORTED),
            _ => Err(INVALID_DATA),
        }
    }

    fn send(&mut self, record: Record) -> Result<bool, Error> {
        // SAFETY: this decoder exclusively owns open contexts and the reusable packet.
        // A packet returning EAGAIN remains referenced until retried after output is received.
        unsafe {
            if !self.pending_packet {
                av::av_packet_unref(self.packet);
                self.status(av::av_read_frame(self.format, self.packet))?;
                let packet = &*self.packet;
                if packet.stream_index != 0
                    || packet.pos != record.start as i64
                    || packet.size as usize != record.size
                    || packet.pts != record.pts
                    || packet.flags & av::AV_PKT_FLAG_CORRUPT as c_int != 0
                {
                    return Err(INVALID_DATA);
                }
            } else {
                let packet = &*self.packet;
                if packet.pos != record.start as i64
                    || packet.size as usize != record.size
                    || packet.pts != record.pts
                {
                    return Err(INVALID_DATA);
                }
            }
            let status = av::avcodec_send_packet(self.codec, self.packet);
            if status == NO_DATA {
                self.pending_packet = true;
                return Ok(false);
            }
            self.pending_packet = false;
            av::av_packet_unref(self.packet);
            self.status(status)?;
            Ok(true)
        }
    }

    fn receive(&mut self) -> Result<Received, Error> {
        // SAFETY: receive replaces the previous frame's refs, with no borrowed views outstanding.
        let status = unsafe { av::avcodec_receive_frame(self.codec, self.frame) };
        if self.io.fault.get().is_some() {
            self.status(status)?;
        }
        match status {
            NO_DATA => Ok(Received::NeedInput),
            av::AVERROR_EOF => Ok(Received::Eof),
            _ => {
                self.status(status)?;
                // SAFETY: the successful result initialized this frame; only read access follows.
                let frame = unsafe { &*self.frame };
                self.io.dimensions(frame.width, frame.height)?;
                if frame.flags & (av::AV_FRAME_FLAG_CORRUPT | av::AV_FRAME_FLAG_INTERLACED) as c_int
                    != 0
                    || frame.decode_error_flags != 0
                {
                    return Err(INVALID_DATA);
                }
                let source_color = source_color(frame)?;
                Ok(Received::Frame(VideoFrameMetadata {
                    pts: (frame.pts != i64::MIN).then_some(frame.pts),
                    duration: (frame.duration > 0).then_some(frame.duration),
                    time_base: self.io.metadata.time_base,
                    source_orientation: self.io.metadata.orientation,
                    source_color,
                }))
            }
        }
    }

    fn end_input(&mut self) -> Result<bool, Error> {
        if self.pending_packet {
            return Err(INVALID_DATA);
        }
        // SAFETY: EAGAIN requires draining output before retrying the null packet.
        let status = unsafe { av::avcodec_send_packet(self.codec, ptr::null()) };
        if status == NO_DATA {
            return Ok(false);
        }
        self.status(status)?;
        Ok(true)
    }

    fn rewind(&mut self) -> Result<(), Error> {
        // SAFETY: all contexts live, and this is an explicit IVF offset inside the same handle.
        unsafe {
            av::av_frame_unref(self.frame);
            av::av_packet_unref(self.packet);
            self.pending_packet = false;
            av::avcodec_flush_buffers(self.codec);
            self.status(av::avformat_flush(self.format))?;
            if av::avio_seek(self.avio, FILE_HEADER as i64, libc::SEEK_SET) != FILE_HEADER as i64 {
                return Err(self.io.fault.get().unwrap_or(INVALID_DATA));
            }
        }
        Ok(())
    }

    fn copy_frame(&mut self, output: &mut impl Write) -> Result<(), Error> {
        // SAFETY: the worker protocol calls copy only after receive initialized this frame,
        // before unref or another native operation. Frame storage stays alive through the copy.
        copy_frame(unsafe { &*self.frame }, output)
    }
}

fn copy_frame(frame: &av::AVFrame, output: &mut impl Write) -> Result<(), Error> {
    let width = frame.width as usize;
    let height = frame.height as usize;
    let y = plane(frame, 0, width, height)?;
    let u = plane(frame, 1, width.div_ceil(2), height.div_ceil(2))?;
    let v = plane(frame, 2, width.div_ceil(2), height.div_ceil(2))?;
    let color = source_color(frame)?;
    let coefficients = Coefficients::new(color);
    let mut chunk = [0; 3 * 256];
    write(output, &[0])?;
    for row in 0..height {
        let luma = y.row(row);
        let chroma_u = u.row(row / 2);
        let chroma_v = v.row(row / 2);
        for (block, source) in luma.chunks(256).enumerate() {
            for (index, (&sample, rgb)) in source.iter().zip(chunk.chunks_exact_mut(3)).enumerate()
            {
                let col = block * 128 + index / 2;
                coefficients.convert(sample, chroma_u[col], chroma_v[col], rgb);
            }
            write(output, &chunk[..source.len() * 3])?;
        }
    }
    Ok(())
}

impl Drop for Decoder<'_> {
    fn drop(&mut self) {
        // SAFETY: all slots are owned, nullable FFmpeg handles. Custom I/O is not closed by
        // avformat_close_input; free the *current* AVIO buffer, not its original address.
        unsafe {
            av::av_frame_free(&mut self.frame);
            av::av_packet_free(&mut self.packet);
            av::avcodec_free_context(&mut self.codec);
            av::avformat_close_input(&mut self.format);
            if !self.avio.is_null() {
                av::av_freep(ptr::addr_of_mut!((*self.avio).buffer).cast());
                av::avio_context_free(&mut self.avio);
            }
        }
    }
}

enum Received {
    Frame(VideoFrameMetadata),
    NeedInput,
    Eof,
}

unsafe fn restricted_build() -> bool {
    // SAFETY: version/config and component queries borrow only library-owned immutable data.
    unsafe {
        av::av_log_set_level(av::AV_LOG_QUIET);
        if av::avcodec_version() != 0x3f1864
            || av::avformat_version() != 0x3f1064
            || av::avutil_version() != 0x3d1364
        {
            return false;
        }
        let license = av::avutil_license();
        let configuration = av::avformat_configuration();
        if license.is_null()
            || configuration.is_null()
            || CStr::from_ptr(license).to_bytes() != b"LGPL version 2.1 or later"
        {
            return false;
        }
        let configuration = CStr::from_ptr(configuration).to_bytes();
        let uses = |flag: &[u8]| {
            configuration
                .split(u8::is_ascii_whitespace)
                .any(|word| word == flag)
        };
        for required in [
            b"--disable-all".as_slice(),
            b"--disable-autodetect",
            b"--disable-network",
            b"--disable-protocols",
            b"--disable-pthreads",
            b"--disable-w32threads",
            b"--disable-os2threads",
            b"--disable-hwaccels",
            b"--disable-x86asm",
            b"--enable-demuxer=ivf",
        ] {
            if !uses(required) {
                return false;
            }
        }
        // Configure shell-quotes list values containing commas in the reported string.
        if !uses(b"--enable-decoder='vp8,vp9'") && !uses(b"--enable-decoder=vp8,vp9") {
            return false;
        }
        for output in [0, 1] {
            let mut opaque = ptr::null_mut();
            if !av::avio_enum_protocols(&mut opaque, output).is_null() {
                return false;
            }
        }
        true
    }
}

unsafe extern "C" fn deny_open(
    format: *mut av::AVFormatContext,
    _: *mut *mut av::AVIOContext,
    _: *const c_char,
    _: c_int,
    _: *mut *mut av::AVDictionary,
) -> c_int {
    // SAFETY: FFmpeg preserves the caller's opaque pointer even in any nested context.
    let io = unsafe { &*((*format).opaque.cast::<Io>()) };
    io.fail(Error::PermissionDenied);
    DENIED
}

unsafe extern "C" fn read_packet(opaque: *mut c_void, target: *mut u8, size: c_int) -> c_int {
    // SAFETY: this is the live Io pointer provided to avio_alloc_context by Decoder::open.
    let io = unsafe { &*opaque.cast::<Io>() };
    if size <= 0 || target.is_null() {
        return BAD_DATA;
    }
    let bytes = io.snapshot.bytes();
    let start = io.pos.get();
    let Some(source) = bytes.get(start..) else {
        return BAD_DATA;
    };
    let count = source.len().min(size.min(IO_BYTES) as usize);
    if count == 0 {
        return av::AVERROR_EOF;
    }
    // SAFETY: source is an initialized subslice, target is FFmpeg's disjoint writable
    // allocation of at least `size` bytes. No Rust slice of uninitialized buffer is created.
    unsafe { ptr::copy_nonoverlapping(source.as_ptr(), target, count) };
    io.pos.set(start + count);
    count as c_int
}

unsafe extern "C" fn seek(opaque: *mut c_void, at: i64, whence: c_int) -> i64 {
    // SAFETY: the Io pointer lives for every call through this AVIOContext.
    let io = unsafe { &*opaque.cast::<Io>() };
    let len = io.snapshot.bytes().len() as i64;
    let mode = whence & !(av::AVSEEK_FORCE as c_int);
    if mode == av::AVSEEK_SIZE as c_int {
        return len;
    }
    let base = match mode {
        libc::SEEK_SET => 0,
        libc::SEEK_CUR => io.pos.get() as i64,
        libc::SEEK_END => len,
        _ => {
            io.fail(INVALID_DATA);
            return i64::from(BAD_DATA);
        }
    };
    if let Some(next) = base
        .checked_add(at)
        .filter(|&offset| (0..=len).contains(&offset))
    {
        io.pos.set(next as usize);
        next
    } else {
        io.fail(INVALID_DATA);
        i64::from(BAD_DATA)
    }
}

unsafe extern "C" fn get_format(
    context: *mut av::AVCodecContext,
    formats: *const AVPixelFormat,
) -> AVPixelFormat {
    // SAFETY: FFmpeg supplies a live context and a nonempty sentinel-terminated pixel format
    // list; in this reviewed native build VP8/VP9 each supply exactly one CPU format.
    let context = unsafe { &*context };
    let io = unsafe { &*context.opaque.cast::<Io>() };
    if let Err(error) = io.dimensions(context.width, context.height) {
        io.fail(error);
        return AVPixelFormat::AV_PIX_FMT_NONE;
    }
    if unsafe { *formats } != AVPixelFormat::AV_PIX_FMT_YUV420P {
        io.fail(PIXEL_FORMAT);
        return AVPixelFormat::AV_PIX_FMT_NONE;
    }
    AVPixelFormat::AV_PIX_FMT_YUV420P
}

unsafe extern "C" fn get_buffer(
    context: *mut av::AVCodecContext,
    frame: *mut av::AVFrame,
    flags: c_int,
) -> c_int {
    // SAFETY: FFmpeg supplies live context and frame pointers. Drop shared access to them
    // before calling the C API that initializes and mutates their buffer bookkeeping.
    let io = unsafe { &*((*context).opaque.cast::<Io>()) };
    if let Err(error) = unsafe { io.dimensions((*frame).width, (*frame).height) } {
        io.fail(error);
        return BAD_DATA;
    }
    #[cfg(test)]
    if let Some(probe) = &io.probe {
        if let Err(error) = probe.enter() {
            io.fail(error);
            return av::AVERROR(libc::ENOMEM);
        }
    }
    unsafe { av::avcodec_default_get_buffer2(context, frame, flags) }
}

fn source_color(frame: &av::AVFrame) -> Result<VideoSourceColor, Error> {
    if frame.format != AVPixelFormat::AV_PIX_FMT_YUV420P as c_int {
        return Err(PIXEL_FORMAT);
    }
    let matrix = match frame.colorspace {
        AVColorSpace::AVCOL_SPC_UNSPECIFIED => VideoColorMatrix::Unspecified,
        AVColorSpace::AVCOL_SPC_BT470BG => VideoColorMatrix::Bt470Bg,
        AVColorSpace::AVCOL_SPC_SMPTE170M => VideoColorMatrix::Smpte170M,
        AVColorSpace::AVCOL_SPC_BT709 => VideoColorMatrix::Bt709,
        _ => return Err(COLOR),
    };
    let range = match frame.color_range {
        AVColorRange::AVCOL_RANGE_UNSPECIFIED => VideoColorRange::Unspecified,
        AVColorRange::AVCOL_RANGE_MPEG => VideoColorRange::Limited,
        AVColorRange::AVCOL_RANGE_JPEG => VideoColorRange::Full,
        _ => return Err(COLOR),
    };
    let primaries = match frame.color_primaries {
        AVColorPrimaries::AVCOL_PRI_UNSPECIFIED => None,
        AVColorPrimaries::AVCOL_PRI_BT709 => Some(ColorPrimaries::Srgb),
        _ => return Err(COLOR),
    };
    let transfer = match frame.color_trc {
        AVColorTransferCharacteristic::AVCOL_TRC_UNSPECIFIED => None,
        AVColorTransferCharacteristic::AVCOL_TRC_IEC61966_2_1 => Some(TransferFunction::Srgb),
        _ => return Err(COLOR),
    };
    Ok(VideoSourceColor {
        matrix,
        range,
        primaries,
        transfer,
    })
}

struct Plane<'a> {
    start: *const u8,
    stride: usize,
    row_bytes: usize,
    rows: usize,
    _frame: std::marker::PhantomData<&'a av::AVFrame>,
}

impl Plane<'_> {
    fn row(&self, y: usize) -> &[u8] {
        assert!(y < self.rows);
        // SAFETY: the backing was checked while this frame was borrowed; each visible
        // row is initialized by the decoder, unlike any padding between rows.
        unsafe { slice::from_raw_parts(self.start.add(y * self.stride), self.row_bytes) }
    }
}

fn plane(
    frame: &av::AVFrame,
    index: usize,
    row_bytes: usize,
    rows: usize,
) -> Result<Plane<'_>, Error> {
    let stride = usize::try_from(frame.linesize[index]).map_err(|_| INVALID_DATA)?;
    if stride < row_bytes || rows == 0 {
        return Err(INVALID_DATA);
    }
    let required = stride
        .checked_mul(rows - 1)
        .and_then(|n| n.checked_add(row_bytes))
        .ok_or(Error::SizeOverflow)?;
    let start = frame.data[index];
    if start.is_null() || required > isize::MAX as usize {
        return Err(INVALID_DATA);
    }
    let address = start as usize;
    let end = address.checked_add(required).ok_or(Error::SizeOverflow)?;
    let has_backing = frame
        .buf
        .iter()
        .copied()
        .filter(|buffer| !buffer.is_null())
        .any(|buffer| {
            // SAFETY: native frame buffer refs are live until its next unref, and read-only here.
            let buffer = unsafe { &*buffer };
            let base = buffer.data as usize;
            !buffer.data.is_null()
                && base <= address
                && base
                    .checked_add(buffer.size)
                    .is_some_and(|limit| end <= limit)
        });
    if !has_backing {
        return Err(INVALID_DATA);
    }
    Ok(Plane {
        start,
        stride,
        row_bytes,
        rows,
        _frame: std::marker::PhantomData,
    })
}

struct Coefficients {
    yoffset: i32,
    yscale: i32,
    rv: i32,
    gu: i32,
    gv: i32,
    bu: i32,
}

impl Coefficients {
    fn new(color: VideoSourceColor) -> Self {
        // Fixed-point Y'CbCr-to-R'G'B', nearest 1/256, input chroma reconstructed by replication.
        // Unspecified metadata uses limited-range BT.601 and assumes sRGB output primaries/TRC.
        match (color.matrix, color.range) {
            (VideoColorMatrix::Bt709, VideoColorRange::Full) => Self {
                yoffset: 0,
                yscale: 256,
                rv: 403,
                gu: 48,
                gv: 120,
                bu: 475,
            },
            (VideoColorMatrix::Bt709, _) => Self {
                yoffset: 16,
                yscale: 298,
                rv: 459,
                gu: 55,
                gv: 136,
                bu: 541,
            },
            (_, VideoColorRange::Full) => Self {
                yoffset: 0,
                yscale: 256,
                rv: 359,
                gu: 88,
                gv: 183,
                bu: 454,
            },
            _ => Self {
                yoffset: 16,
                yscale: 298,
                rv: 409,
                gu: 100,
                gv: 208,
                bu: 516,
            },
        }
    }

    fn convert(&self, y: u8, cb: u8, cr: u8, rgb: &mut [u8]) {
        let y = (i32::from(y) - self.yoffset) * self.yscale;
        let cb = i32::from(cb) - 128;
        let cr = i32::from(cr) - 128;
        let clamp = |x: i32| ((x + 128) >> 8).clamp(0, 255) as u8;
        rgb[0] = clamp(y + self.rv * cr);
        rgb[1] = clamp(y - self.gu * cb - self.gv * cr);
        rgb[2] = clamp(y + self.bu * cb);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vp9_packet_oracle_matches_consumer_eof_reset_and_cancel() {
        use super::super::{VideoDecodeLimits, VideoDecoder};
        use crate::{DecodeLimits, DecodeResources};
        use ascii_core::{Budget, CancellationToken, Error};
        use std::io::Cursor;

        // Same repository-authored two-pass fixture and provenance as video_decode.rs.
        let bytes = include_bytes!("../../tests/fixtures/vp9_altref_superframes.ivf");
        let metadata = header_metadata(&bytes[..FILE_HEADER], 64, 48).unwrap();
        let mut builder = super::super::process::SnapshotBuilder::new(bytes.len()).unwrap();
        builder.bytes().copy_from_slice(bytes);
        let io = Io {
            snapshot: builder.publish().unwrap(),
            pos: Cell::new(0),
            fault: Cell::new(None),
            metadata,
            max_width: 64,
            max_height: 48,
            probe: None,
        };

        // Drive the actual decoder one packet at a time, independently of Session.
        // Bound every receive loop; neither packet count nor a superframe index is
        // treated as a promise of one display frame per packet.
        fn receive_available(
            decoder: &mut Decoder<'_>,
            frames: &mut Vec<(VideoFrameMetadata, Vec<u8>)>,
            draining: bool,
        ) -> usize {
            let before = frames.len();
            for _ in 0..=96 {
                match decoder.receive().unwrap() {
                    Received::Frame(metadata) => {
                        let mut pixels = Vec::new();
                        decoder.copy_frame(&mut pixels).unwrap();
                        assert_eq!(pixels.first(), Some(&0));
                        frames.push((metadata, pixels[1..].to_vec()));
                    }
                    Received::NeedInput if !draining => return frames.len() - before,
                    Received::Eof if draining => return frames.len() - before,
                    _ => panic!("unexpected native receive state"),
                }
            }
            panic!("native receive exceeded the fixture's frame bound");
        }

        let mut native = Decoder::open(&io).unwrap();
        let mut reference = Vec::new();
        assert_eq!(receive_available(&mut native, &mut reference, false), 0);
        let mut offset = FILE_HEADER;
        let mut packet_outputs = Vec::new();
        while let Some(packet) =
            record(bytes, metadata.codec, pixel_count(metadata), offset).unwrap()
        {
            assert!(packet_outputs.len() < 96);
            assert!(
                native.send(packet).unwrap(),
                "receive-before-send must make progress"
            );
            packet_outputs.push(receive_available(&mut native, &mut reference, false));
            offset = packet.end;
        }
        assert_eq!(packet_outputs.len(), 96);
        assert!(native.end_input().unwrap());
        let tail = receive_available(&mut native, &mut reference, true);
        assert!(matches!(native.receive().unwrap(), Received::Eof));
        assert_eq!(reference.len(), 96);
        assert_eq!(
            reference
                .iter()
                .map(|(frame, _)| frame.pts)
                .collect::<Vec<_>>(),
            (0..96).map(Some).collect::<Vec<_>>()
        );
        eprintln!("native packet output counts: {packet_outputs:?}; EOF tail: {tail}");
        drop(native);
        drop(io);

        let limits = VideoDecodeLimits {
            decode: DecodeLimits::new(
                Budget::new(0, 64 * 1024 * 1024, 10_000_000),
                DecodeResources::new(1, 64 * 1024 * 1024),
                64,
                48,
                bytes.len() as u64,
                32 * 1024 * 1024,
            ),
            max_packet_bytes: 1_333,
            max_packets: 300,
            max_frames: 300,
        };
        let cancel = CancellationToken::new();
        let mut consumer = VideoDecoder::open(&mut Cursor::new(bytes), &limits, &cancel).unwrap();
        let compare = |frame: &crate::DecodedFrame, expected: &(VideoFrameMetadata, Vec<u8>)| {
            assert_eq!(frame.video_metadata().unwrap(), expected.0);
            assert_eq!(frame.pixels(), expected.1.as_slice());
        };
        for expected in &reference {
            compare(&consumer.next_frame(&cancel).unwrap().unwrap(), expected);
        }
        assert!(consumer.next_frame(&cancel).unwrap().is_none());
        assert!(consumer.next_frame(&cancel).unwrap().is_none());

        consumer.reset(&cancel).unwrap();
        for expected in reference.iter().take(40) {
            compare(&consumer.next_frame(&cancel).unwrap().unwrap(), expected);
        }
        consumer.reset(&cancel).unwrap();
        for expected in &reference {
            compare(&consumer.next_frame(&cancel).unwrap().unwrap(), expected);
        }
        assert!(consumer.next_frame(&cancel).unwrap().is_none());

        consumer.reset(&cancel).unwrap();
        let retained = consumer.next_frame(&cancel).unwrap().unwrap();
        compare(&retained, &reference[0]);
        cancel.cancel();
        assert_eq!(consumer.next_frame(&cancel).err(), Some(Error::Cancelled));
        assert_eq!(limits.decode.resources.active_decodes(), 0);
        assert_eq!(
            limits.decode.resources.cpu_bytes_in_use(),
            retained.pixels().len() as u64
        );
        compare(&retained, &reference[0]);
        drop(retained);
        assert_eq!(limits.decode.resources.cpu_bytes_in_use(), 0);
    }

    #[test]
    fn boundary_contract_copies_padded_native_color_planes() {
        struct OwnedFrame(*mut av::AVFrame);
        impl Drop for OwnedFrame {
            fn drop(&mut self) {
                // SAFETY: the frame was allocated by FFmpeg and is freed exactly once.
                unsafe { av::av_frame_free(&mut self.0) };
            }
        }

        // SAFETY: the allocated frame is exclusively owned by this test. FFmpeg allocates
        // the backing buffers; the visible rows and their padding are initialized below.
        unsafe {
            let frame = OwnedFrame(av::av_frame_alloc());
            assert!(!frame.0.is_null());
            (*frame.0).width = 6;
            (*frame.0).height = 4;
            (*frame.0).format = AVPixelFormat::AV_PIX_FMT_YUV420P as c_int;
            (*frame.0).colorspace = AVColorSpace::AVCOL_SPC_BT709;
            (*frame.0).color_range = AVColorRange::AVCOL_RANGE_JPEG;
            assert_eq!(av::av_frame_get_buffer(frame.0, 32), 0);
            let native = &mut *frame.0;
            let y_rows = [[64u8; 6], [96; 6], [128; 6], [160; 6]];
            let u_rows = [[128u8, 160, 128], [128, 128, 160]];
            let v_rows = [[128u8, 128, 160], [160, 128, 128]];
            for (plane_index, rows, row_bytes) in [(0, 4, 6), (1, 2, 3), (2, 2, 3)] {
                let stride = usize::try_from(native.linesize[plane_index]).unwrap();
                assert!(
                    stride > row_bytes,
                    "fixture must actually have padded planes"
                );
                ptr::write_bytes(native.data[plane_index], 255, stride * rows);
            }
            for (index, row) in y_rows.iter().enumerate() {
                ptr::copy_nonoverlapping(
                    row.as_ptr(),
                    native.data[0].add(index * native.linesize[0] as usize),
                    row.len(),
                );
            }
            for (plane_index, rows) in [(1, &u_rows), (2, &v_rows)] {
                for (index, row) in rows.iter().enumerate() {
                    ptr::copy_nonoverlapping(
                        row.as_ptr(),
                        native.data[plane_index].add(index * native.linesize[plane_index] as usize),
                        row.len(),
                    );
                }
            }
            let expected = [
                [[64, 64, 64], [64, 58, 123], [114, 49, 64]],
                [[96, 96, 96], [96, 90, 155], [146, 81, 96]],
                [[178, 113, 128], [128, 128, 128], [128, 122, 187]],
                [[210, 145, 160], [160, 160, 160], [160, 154, 219]],
            ];
            let mut output = Vec::new();
            copy_frame(native, &mut output).unwrap();
            assert_eq!(output[0], 0);
            let pixels = &output[1..];
            assert_eq!(pixels.len(), 6 * 4 * 3);
            for (row_index, groups) in expected.iter().enumerate() {
                for (group_index, rgb) in groups.iter().enumerate() {
                    for pixel in 0..2 {
                        let offset = (row_index * 6 + group_index * 2 + pixel) * 3;
                        assert_eq!(
                            &pixels[offset..offset + 3],
                            rgb,
                            "row {row_index}, group {group_index}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn boundary_contract_native_send_eagain_retains_packet_until_output_is_received() {
        // Reuses the repository-authored rights-cleared 18×10 VP8 keyframe packet.
        const PACKETS: usize = 64;
        let hex = b"b002009d012a12000a003e6d2c9145a422a19804004006c4b480003d900000fefb9cc000";
        let packet = hex
            .chunks_exact(2)
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
            .collect::<Vec<_>>();
        let mut bytes = Vec::from(b"DKIF\0\0\x20\0VP80".as_slice());
        bytes.extend_from_slice(&18u16.to_le_bytes());
        bytes.extend_from_slice(&10u16.to_le_bytes());
        bytes.extend_from_slice(&30u32.to_le_bytes());
        bytes.extend_from_slice(&1u32.to_le_bytes());
        bytes.extend_from_slice(&(PACKETS as u32).to_le_bytes());
        bytes.extend_from_slice(&0u32.to_le_bytes());
        let mut records = Vec::with_capacity(PACKETS);
        let mut offset = FILE_HEADER;
        for pts in 0..PACKETS {
            bytes.extend_from_slice(&(packet.len() as u32).to_le_bytes());
            bytes.extend_from_slice(&(pts as u64).to_le_bytes());
            bytes.extend_from_slice(&packet);
            let end = offset + 12 + packet.len();
            records.push(Record {
                start: offset,
                end,
                size: packet.len(),
                pts: pts as i64,
                work: packet.len() as u64,
            });
            offset = end;
        }
        let metadata = header_metadata(&bytes[..FILE_HEADER], 18, 10).unwrap();
        let mut builder = super::super::process::SnapshotBuilder::new(bytes.len()).unwrap();
        builder.bytes().copy_from_slice(&bytes);
        let io = Io {
            snapshot: builder.publish().unwrap(),
            pos: std::cell::Cell::new(0),
            fault: std::cell::Cell::new(None),
            metadata,
            max_width: 18,
            max_height: 10,
            probe: None,
        };
        let mut decoder = Decoder::open(&io).unwrap();
        let pending = records
            .iter()
            .copied()
            .find(|record| !decoder.send(*record).unwrap())
            .expect("the bounded input sequence must reach native send-side EAGAIN");

        let mut received_pts = Vec::new();
        loop {
            match decoder.receive().unwrap() {
                Received::Frame(metadata) => received_pts.push(metadata.pts),
                Received::NeedInput => break,
                Received::Eof => panic!("decoder reached EOF before input drain"),
            }
        }
        assert!(
            !received_pts.is_empty(),
            "send-side EAGAIN must be resolved by receiving output"
        );
        assert!(
            decoder.send(pending).unwrap(),
            "the identical retained packet is accepted after receive progress"
        );
        let mut retried_pts = Vec::new();
        loop {
            match decoder.receive().unwrap() {
                Received::Frame(metadata) => retried_pts.push(metadata.pts),
                Received::NeedInput => break,
                Received::Eof => panic!("decoder reached EOF before input drain"),
            }
        }
        assert!(
            retried_pts.contains(&Some(pending.pts)),
            "the retried packet must produce its own PTS after acceptance"
        );

        let _reset_pending = records
            .iter()
            .copied()
            .filter(|record| record.start > pending.start)
            .find(|record| !decoder.send(*record).unwrap())
            .expect("the bounded input sequence must reach EAGAIN again before rewind");
        assert!(decoder.pending_packet);
        decoder.rewind().unwrap();
        assert!(!decoder.pending_packet);
        assert!(decoder.send(records[0]).unwrap());
        let mut rewound_pts = Vec::new();
        loop {
            match decoder.receive().unwrap() {
                Received::Frame(metadata) => rewound_pts.push(metadata.pts),
                Received::NeedInput => break,
                Received::Eof => panic!("decoder reached EOF after rewind"),
            }
        }
        assert!(
            rewound_pts.contains(&Some(records[0].pts)),
            "rewind must release the native pending packet and decode from the first record"
        );
    }
}
