//! Bounded video export of deterministic rendered frames through a supported encoder mode.
//!
//! The pipeline validates the requested mode against the build's real encoder capabilities
//! and the container's ability to carry the exact frame rate before rendering anything, renders
//! one RGBA frame at a time into a reserved readback buffer, converts it to the encoder's input
//! layout (8-bit 4:2:0 or packed RGB8), and feeds the encoder with rational timestamps (one tick
//! per frame in a `fps_denominator / fps_numerator` second time base). Encoder backpressure is
//! honored by draining packets before re-offering a frame, in-flight frames and packets are
//! charged to a [`ByteLedger`], and end-of-stream drains every delayed packet. The finished
//! target is reopened and checked before a receipt exists, including the decoded picture digests
//! against the encoder's reconstruction digests when the encoder knows them; any failure aborts
//! the target and releases every reservation, so no successful result is reported for a partial
//! video.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};

use ascii_core::CancellationToken;
use ascii_media::{
    EncodeFrame, EncodeTimeBase, EncodedPacket, EncoderFailure, FrameEncoder, ReceiveOutcome,
    SendOutcome, VideoEncodeCapabilityError, VideoEncodeMode, VideoEncoderCapabilities,
    VideoPixelFormat,
};

/// Cancellation signal polled by [`export_video`].
pub trait CancelSignal {
    /// Whether the export must stop.
    fn is_cancelled(&self) -> bool;
}

impl CancelSignal for AtomicBool {
    fn is_cancelled(&self) -> bool {
        self.load(Ordering::Relaxed)
    }
}

impl CancelSignal for CancellationToken {
    fn is_cancelled(&self) -> bool {
        CancellationToken::is_cancelled(self)
    }
}

/// Notice retained with every video export.
pub const VIDEO_EXPORT_NOTICE: &str = "Video export renders the baked font and character density at the exported \
     resolution and frame rate; it is a lossy visual copy, not the live wallpaper, and audio is \
     omitted unless an explicit supported audio mode was chosen.";

/// Largest accepted frame edge in pixels.
pub const MAX_VIDEO_EXPORT_EXTENT: u32 = 16_384;

/// Byte ledger shared by readback, conversion and packet storage.
#[derive(Debug)]
pub struct ByteLedger {
    limit: u64,
    reserved: Cell<u64>,
    peak: Cell<u64>,
}

/// A held reservation; dropping it releases the bytes.
#[derive(Debug)]
pub struct Reservation<'a> {
    ledger: &'a ByteLedger,
    bytes: u64,
}

impl ByteLedger {
    /// Creates a ledger that denies reservations beyond `limit` bytes.
    #[must_use]
    pub const fn new(limit: u64) -> Self {
        Self {
            limit,
            reserved: Cell::new(0),
            peak: Cell::new(0),
        }
    }

    /// Bytes currently reserved.
    #[must_use]
    pub fn reserved(&self) -> u64 {
        self.reserved.get()
    }

    /// Highest simultaneous reservation observed.
    #[must_use]
    pub fn peak(&self) -> u64 {
        self.peak.get()
    }

    fn reserve(&self, bytes: u64) -> Result<Reservation<'_>, VideoExportError> {
        let next = self
            .reserved
            .get()
            .checked_add(bytes)
            .filter(|next| *next <= self.limit)
            .ok_or(VideoExportError::BudgetDenied {
                requested: bytes,
                available: self.limit.saturating_sub(self.reserved.get()),
            })?;
        self.reserved.set(next);
        self.peak.set(self.peak.get().max(next));
        Ok(Reservation {
            ledger: self,
            bytes,
        })
    }
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        let ledger = self.ledger;
        ledger.reserved.set(ledger.reserved.get() - self.bytes);
    }
}

/// Source of deterministic rendered frames (for example VID-012 bake output).
pub trait VideoFrameSource {
    /// Total frames to encode.
    fn frame_count(&self) -> u64;
    /// Renders frame `index` as tightly packed RGBA8 into `out` (`width * height * 4` bytes).
    fn render_rgba(&mut self, index: u64, out: &mut [u8]) -> Result<(), String>;
}

/// Destination for encoded packets; the commit to the final path belongs to VID-014.
pub trait VideoTarget {
    /// Appends one packet in decode order.
    fn write_packet(&mut self, packet: &EncodedPacket) -> io::Result<()>;
    /// Flushes and finalizes the container.
    fn finalize(&mut self) -> io::Result<()>;
    /// Reopens the finalized output and reports what a decoder sees.
    fn reopen(&mut self) -> Result<VideoProbe, String>;
    /// Discards everything written; called on every failure path.
    fn abort(&mut self);
}

/// What reopening the finalized video reports.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VideoProbe {
    /// Decoded width in pixels.
    pub width: u32,
    /// Decoded height in pixels.
    pub height: u32,
    /// Container time base.
    pub time_base: EncodeTimeBase,
    /// Frames in the container.
    pub frame_count: u64,
    /// Timestamp of the last frame.
    pub last_pts: u64,
    /// Timestamps of frames that were decoded as samples.
    pub decoded_sample_pts: Vec<u64>,
    /// SHA-256 of decoded sample pictures as packed RGB8, keyed by timestamp, when the target's
    /// reader can produce them. Each is compared with the encoder's reconstruction digest.
    pub decoded_sample_rgb_sha256: Vec<(u64, [u8; 32])>,
}

/// Limits on in-flight work.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VideoExportBudget {
    /// Maximum frames sent to the encoder whose packets have not yet been received.
    pub max_in_flight_frames: u32,
    /// Maximum size of one encoded packet.
    pub max_packet_bytes: u64,
}

/// A video export request.
#[derive(Clone, Debug)]
pub struct VideoExportRequest {
    /// Requested encoder mode.
    pub mode: VideoEncodeMode,
    /// Frame width in pixels (even).
    pub width: u32,
    /// Frame height in pixels (even).
    pub height: u32,
    /// Frame rate numerator (for example 30000).
    pub fps_numerator: u32,
    /// Frame rate denominator (for example 1001).
    pub fps_denominator: u32,
    /// Exact build and codec settings, retained in the receipt.
    pub build_settings: String,
    /// Baked-font and density statement, retained in the receipt.
    pub font_density_note: String,
    /// Work limits.
    pub budget: VideoExportBudget,
}

/// Why a video export did not produce a video.
#[derive(Debug)]
pub enum VideoExportError {
    /// The caller canceled the export.
    Canceled,
    /// The requested mode is not offered by this build.
    Capability(VideoEncodeCapabilityError),
    /// The frame geometry or pixel format cannot be converted for the encoder.
    InvalidPixelFormat(&'static str),
    /// A reservation was denied.
    BudgetDenied {
        /// Bytes requested.
        requested: u64,
        /// Bytes still available.
        available: u64,
    },
    /// More frames were in flight than the budget allows.
    InFlightLimit(u32),
    /// The frame source failed.
    Source(String),
    /// The encoder failed or broke its contract.
    Encoder(EncoderFailure),
    /// Writing, finalizing or reopening the output failed (for example disk full).
    Target(String),
    /// The reopened video did not match the request.
    Validation(String),
}

impl core::fmt::Display for VideoExportError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Canceled => formatter.write_str("video export was canceled"),
            Self::Capability(error) => write!(formatter, "unsupported video mode: {error}"),
            Self::InvalidPixelFormat(why) => write!(formatter, "invalid pixel format: {why}"),
            Self::BudgetDenied {
                requested,
                available,
            } => write!(
                formatter,
                "video export memory budget denied {requested} bytes ({available} available)"
            ),
            Self::InFlightLimit(limit) => {
                write!(formatter, "encoder held more than {limit} frames in flight")
            }
            Self::Source(why) => write!(formatter, "frame rendering failed: {why}"),
            Self::Encoder(error) => error.fmt(formatter),
            Self::Target(why) => write!(formatter, "video output failed: {why}"),
            Self::Validation(why) => write!(formatter, "finalized video failed validation: {why}"),
        }
    }
}

impl std::error::Error for VideoExportError {}

/// Proof that a video was encoded, finalized, reopened and verified.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VideoExportReceipt {
    /// Frames encoded.
    pub frames: u64,
    /// Frame width.
    pub width: u32,
    /// Frame height.
    pub height: u32,
    /// Mode used.
    pub mode: VideoEncodeMode,
    /// Time base of every timestamp.
    pub time_base: EncodeTimeBase,
    /// Exact audio behavior statement.
    pub audio_behavior: &'static str,
    /// Build and codec settings.
    pub build_settings: String,
    /// Baked-font and density note.
    pub font_density_note: String,
    /// Standing notice.
    pub notice: &'static str,
    /// Highest simultaneous reserved bytes.
    pub peak_reserved_bytes: u64,
    /// Decoded pictures whose digest matched the encoder's reconstruction digest.
    pub verified_picture_digests: u64,
}

/// Encodes `source` into `target`, opening the encoder only after the mode is proven supported.
pub fn export_video<S, E, T, C>(
    request: &VideoExportRequest,
    capabilities: &VideoEncoderCapabilities<'_>,
    open_encoder: impl FnOnce(&VideoEncodeMode, u32, u32) -> Result<E, EncoderFailure>,
    source: &mut S,
    target: &mut T,
    ledger: &ByteLedger,
    cancel: &C,
) -> Result<VideoExportReceipt, VideoExportError>
where
    S: VideoFrameSource,
    E: FrameEncoder,
    T: VideoTarget,
    C: CancelSignal + ?Sized,
{
    validate_request(request, source.frame_count())?;
    capabilities
        .check(&request.mode)
        .map_err(VideoExportError::Capability)?;
    capabilities
        .check_frame_rate(
            request.mode.container,
            request.fps_numerator,
            request.fps_denominator,
        )
        .map_err(VideoExportError::Capability)?;
    let mut encoder = open_encoder(&request.mode, request.width, request.height)
        .map_err(VideoExportError::Encoder)?;
    let expected_base = EncodeTimeBase {
        numerator: request.fps_denominator,
        denominator: request.fps_numerator,
    };
    if encoder.time_base() != expected_base {
        return Err(VideoExportError::Encoder(EncoderFailure(
            "encoder time base does not match the requested frame rate".to_owned(),
        )));
    }
    let result = run(
        request,
        &mut encoder,
        source,
        target,
        ledger,
        cancel,
        expected_base,
    );
    if result.is_err() {
        target.abort();
    }
    result
}

fn validate_request(request: &VideoExportRequest, frames: u64) -> Result<(), VideoExportError> {
    let within = |extent: u32| extent != 0 && extent <= MAX_VIDEO_EXPORT_EXTENT;
    match request.mode.pixel_format {
        VideoPixelFormat::Yuv420P8 => {
            if !(within(request.width)
                && within(request.height)
                && request.width.is_multiple_of(2)
                && request.height.is_multiple_of(2))
            {
                return Err(VideoExportError::InvalidPixelFormat(
                    "4:2:0 needs even, non-zero dimensions within the export limit",
                ));
            }
        }
        VideoPixelFormat::Rgb8 => {
            if !within(request.width) || !within(request.height) {
                return Err(VideoExportError::InvalidPixelFormat(
                    "RGB frames need non-zero dimensions within the export limit",
                ));
            }
        }
        _ => {
            return Err(VideoExportError::InvalidPixelFormat(
                "only 8-bit planar 4:2:0 or packed RGB8 frames can be produced",
            ));
        }
    }
    if request.fps_numerator == 0 || request.fps_denominator == 0 || frames == 0 {
        return Err(VideoExportError::InvalidPixelFormat(
            "frame rate and frame count must be non-zero",
        ));
    }
    if request.budget.max_in_flight_frames == 0 {
        return Err(VideoExportError::InFlightLimit(0));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run<'a, S: VideoFrameSource, E: FrameEncoder, T: VideoTarget, C: CancelSignal + ?Sized>(
    request: &VideoExportRequest,
    encoder: &mut E,
    source: &mut S,
    target: &mut T,
    ledger: &'a ByteLedger,
    cancel: &C,
    time_base: EncodeTimeBase,
) -> Result<VideoExportReceipt, VideoExportError> {
    let (width, height) = (request.width, request.height);
    let format = request.mode.pixel_format;
    let pixels = u64::from(width) * u64::from(height);
    let frames = source.frame_count();
    let converted_bytes = match format {
        VideoPixelFormat::Rgb8 => pixels * 3,
        _ => pixels * 3 / 2,
    };
    let _readback = ledger.reserve(pixels * 4)?;
    let _digests = ledger.reserve(frames.saturating_mul(32))?;
    let mut rgba = vec![0_u8; (pixels * 4) as usize];
    let mut pending: BTreeMap<u64, Reservation<'a>> = BTreeMap::new();
    let mut state = Drain {
        budget: request.budget,
        reconstructions: BTreeMap::new(),
    };

    for index in 0..frames {
        check_cancel(cancel)?;
        source
            .render_rgba(index, &mut rgba)
            .map_err(VideoExportError::Source)?;
        let reservation = ledger.reserve(converted_bytes)?;
        let data = match format {
            VideoPixelFormat::Rgb8 => rgba_to_rgb(&rgba),
            _ => rgba_to_yuv420(&rgba, width, height),
        };
        let mut frame = Some(EncodeFrame {
            pts: index,
            duration: 1,
            width,
            height,
            format,
            data,
        });
        while let Some(offered) = frame.take() {
            match encoder
                .send_frame(offered)
                .map_err(VideoExportError::Encoder)?
            {
                SendOutcome::Accepted => {}
                SendOutcome::Full(returned) => {
                    frame = Some(returned);
                    check_cancel(cancel)?;
                    if !state.drain_one(encoder, target, ledger, &mut pending)? {
                        return Err(VideoExportError::Encoder(EncoderFailure(
                            "encoder refused input but produced no packet".to_owned(),
                        )));
                    }
                }
            }
        }
        pending.insert(index, reservation);
        while state.drain_one(encoder, target, ledger, &mut pending)? {}
        if pending.len() > request.budget.max_in_flight_frames as usize {
            return Err(VideoExportError::InFlightLimit(
                request.budget.max_in_flight_frames,
            ));
        }
    }

    encoder.finish_input().map_err(VideoExportError::Encoder)?;
    loop {
        check_cancel(cancel)?;
        match encoder
            .receive_packet()
            .map_err(VideoExportError::Encoder)?
        {
            ReceiveOutcome::Packet(packet) => state.accept(packet, target, ledger, &mut pending)?,
            ReceiveOutcome::Finished => break,
            ReceiveOutcome::NeedInput => {
                return Err(VideoExportError::Encoder(EncoderFailure(
                    "encoder stalled while draining after end of input".to_owned(),
                )));
            }
        }
    }
    if !pending.is_empty() {
        return Err(VideoExportError::Encoder(EncoderFailure(format!(
            "encoder omitted {} delayed frame(s)",
            pending.len()
        ))));
    }
    check_cancel(cancel)?;
    target
        .finalize()
        .map_err(|error| VideoExportError::Target(error.to_string()))?;
    let probe = target.reopen().map_err(VideoExportError::Target)?;
    validate_probe(&probe, request, time_base, frames)?;
    let verified_picture_digests = verify_pictures(&probe, &state.reconstructions)?;
    Ok(VideoExportReceipt {
        frames,
        width,
        height,
        mode: request.mode,
        time_base,
        audio_behavior: request.mode.audio.describe(),
        build_settings: request.build_settings.clone(),
        font_density_note: request.font_density_note.clone(),
        notice: VIDEO_EXPORT_NOTICE,
        peak_reserved_bytes: ledger.peak(),
        verified_picture_digests,
    })
}

/// Compares decoded picture digests with the encoder's reconstruction digests. When the encoder
/// reported reconstructions, every decoded sample must have one and match it, and at least one
/// sample must have been digested.
fn verify_pictures(
    probe: &VideoProbe,
    reconstructions: &BTreeMap<u64, [u8; 32]>,
) -> Result<u64, VideoExportError> {
    if reconstructions.is_empty() {
        return Ok(0);
    }
    if probe.decoded_sample_rgb_sha256.is_empty() {
        return Err(VideoExportError::Validation(
            "the reopened video produced no decoded picture digests".to_owned(),
        ));
    }
    for (pts, digest) in &probe.decoded_sample_rgb_sha256 {
        if reconstructions.get(pts) != Some(digest) {
            return Err(VideoExportError::Validation(format!(
                "decoded picture {pts} differs from what the encoder coded"
            )));
        }
    }
    Ok(probe.decoded_sample_rgb_sha256.len() as u64)
}

struct Drain {
    budget: VideoExportBudget,
    reconstructions: BTreeMap<u64, [u8; 32]>,
}

impl Drain {
    /// Receives at most one packet; returns whether one was handled.
    fn drain_one<'a, E: FrameEncoder, T: VideoTarget>(
        &mut self,
        encoder: &mut E,
        target: &mut T,
        ledger: &'a ByteLedger,
        pending: &mut BTreeMap<u64, Reservation<'a>>,
    ) -> Result<bool, VideoExportError> {
        match encoder
            .receive_packet()
            .map_err(VideoExportError::Encoder)?
        {
            ReceiveOutcome::Packet(packet) => {
                self.accept(packet, target, ledger, pending)?;
                Ok(true)
            }
            ReceiveOutcome::NeedInput => Ok(false),
            ReceiveOutcome::Finished => Err(VideoExportError::Encoder(EncoderFailure(
                "encoder finished before end of input".to_owned(),
            ))),
        }
    }

    fn accept<'a, T: VideoTarget>(
        &mut self,
        packet: EncodedPacket,
        target: &mut T,
        ledger: &'a ByteLedger,
        pending: &mut BTreeMap<u64, Reservation<'a>>,
    ) -> Result<(), VideoExportError> {
        let size = packet.data.len() as u64;
        if size > self.budget.max_packet_bytes {
            return Err(VideoExportError::BudgetDenied {
                requested: size,
                available: self.budget.max_packet_bytes,
            });
        }
        let _packet_bytes = ledger.reserve(size)?;
        if pending.remove(&packet.pts).is_none() {
            return Err(VideoExportError::Encoder(EncoderFailure(format!(
                "encoder returned unexpected or duplicate timestamp {}",
                packet.pts
            ))));
        }
        if packet.duration != 1 {
            return Err(VideoExportError::Encoder(EncoderFailure(
                "encoder changed a frame duration".to_owned(),
            )));
        }
        if let Some(digest) = packet.reconstruction_sha256 {
            self.reconstructions.insert(packet.pts, digest);
        }
        target
            .write_packet(&packet)
            .map_err(|error| VideoExportError::Target(error.to_string()))?;
        Ok(())
    }
}

fn check_cancel<C: CancelSignal + ?Sized>(cancel: &C) -> Result<(), VideoExportError> {
    if cancel.is_cancelled() {
        Err(VideoExportError::Canceled)
    } else {
        Ok(())
    }
}

fn validate_probe(
    probe: &VideoProbe,
    request: &VideoExportRequest,
    time_base: EncodeTimeBase,
    frames: u64,
) -> Result<(), VideoExportError> {
    let fail = |why: &str| Err(VideoExportError::Validation(why.to_owned()));
    if (probe.width, probe.height) != (request.width, request.height) {
        return fail("dimensions differ from the request");
    }
    if probe.time_base != time_base {
        return fail("time base differs from the request");
    }
    if probe.frame_count != frames {
        return fail("frame count differs from the request");
    }
    if probe.last_pts != frames - 1 {
        return fail("timeline end differs from the request");
    }
    if probe.decoded_sample_pts.is_empty()
        || probe.decoded_sample_pts.iter().any(|pts| *pts >= frames)
    {
        return fail("no valid sampled frame could be decoded");
    }
    Ok(())
}

/// Drops the alpha channel of tightly packed RGBA8. Rendered frames store premultiplied alpha,
/// so this composites any translucent pixel over black.
fn rgba_to_rgb(rgba: &[u8]) -> Vec<u8> {
    rgba.as_chunks::<4>()
        .0
        .iter()
        .flat_map(|pixel| [pixel[0], pixel[1], pixel[2]])
        .collect()
}

/// Converts tightly packed RGBA8 (treated as opaque) to BT.709 limited-range planar 4:2:0.
fn rgba_to_yuv420(rgba: &[u8], width: u32, height: u32) -> Vec<u8> {
    let (width, height) = (width as usize, height as usize);
    let luma_len = width * height;
    let chroma_len = luma_len / 4;
    let mut out = vec![0_u8; luma_len + 2 * chroma_len];
    let pixel = |x: usize, y: usize| {
        let at = (y * width + x) * 4;
        (
            i32::from(rgba[at]),
            i32::from(rgba[at + 1]),
            i32::from(rgba[at + 2]),
        )
    };
    for y in 0..height {
        for x in 0..width {
            let (r, g, b) = pixel(x, y);
            out[y * width + x] = (((47 * r + 157 * g + 16 * b + 128) >> 8) + 16) as u8;
        }
    }
    for y in 0..height / 2 {
        for x in 0..width / 2 {
            let (mut r, mut g, mut b) = (0, 0, 0);
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let (pr, pg, pb) = pixel(2 * x + dx, 2 * y + dy);
                r += pr;
                g += pg;
                b += pb;
            }
            let (r, g, b) = ((r + 2) / 4, (g + 2) / 4, (b + 2) / 4);
            let at = y * (width / 2) + x;
            out[luma_len + at] = (((-26 * r - 87 * g + 112 * b + 128) >> 8) + 128) as u8;
            out[luma_len + chroma_len + at] =
                (((112 * r - 102 * g - 10 * b + 128) >> 8) + 128) as u8;
        }
    }
    out
}
