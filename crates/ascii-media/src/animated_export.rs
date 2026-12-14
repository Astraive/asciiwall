//! Pure-Rust animated GIF and APNG export (VID-013): exact rational timing, encoders with
//! bounded output queues, container muxers and independent-decoder reopen probes.
//!
//! The encoders implement [`crate::FrameEncoder`] and turn packed RGB8 frames into packets that
//! carry one complete coded picture each: a GIF image block (graphic control extension, image
//! descriptor, local color table and LZW data) or a PNG zlib stream. The muxers write the
//! container around those packets, and the probes reopen a finished file with the `gif` and `png`
//! crates' decoders, which share no code with the encoders, to report dimensions, frame count,
//! timeline exactness and a SHA-256 of every decoded picture.

use std::fmt;

use ascii_core::CancellationToken;

use crate::{EncodeTimeBase, EncoderFailure};

pub use crate::animated_apng::{ApngFrameEncoder, ApngMuxer, probe_apng};
pub use crate::animated_gif::{GifFrameEncoder, GifMuxer, probe_gif};

/// Packets an animated encoder holds before it reports [`crate::SendOutcome::Full`].
pub const DEFAULT_ENCODER_QUEUE: usize = 2;

/// Exact frame rate of an animated export, `numerator / denominator` frames per second, reduced.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ExportFrameRate {
    numerator: u32,
    denominator: u32,
}

impl ExportFrameRate {
    /// Reduces `numerator / denominator`; both must be positive.
    pub fn new(numerator: u32, denominator: u32) -> Result<Self, EncoderFailure> {
        if numerator == 0 || denominator == 0 {
            return Err(EncoderFailure(
                "frame rate numerator and denominator must be positive".to_owned(),
            ));
        }
        let divisor = crate::encoder::gcd(numerator, denominator);
        Ok(Self {
            numerator: numerator / divisor,
            denominator: denominator / divisor,
        })
    }

    /// Frames per `denominator` seconds.
    #[must_use]
    pub const fn numerator(self) -> u32 {
        self.numerator
    }

    /// Seconds per `numerator` frames.
    #[must_use]
    pub const fn denominator(self) -> u32 {
        self.denominator
    }

    /// One tick per frame: `denominator / numerator` seconds.
    #[must_use]
    pub const fn time_base(self) -> EncodeTimeBase {
        EncodeTimeBase {
            numerator: self.denominator,
            denominator: self.numerator,
        }
    }

    /// Start of frame `index` in GIF centiseconds: `round(index * 100 * denominator /
    /// numerator)`, ties rounded up, computed per index so no rounding error accumulates.
    #[must_use]
    pub fn gif_start_cs(self, index: u64) -> u128 {
        let numerator = u128::from(self.numerator);
        (u128::from(index) * 100 * u128::from(self.denominator) * 2 + numerator) / (numerator * 2)
    }

    /// GIF delay of frame `index` in centiseconds: the gap to the next frame's rounded start.
    pub fn gif_delay_cs(self, index: u64) -> Result<u16, EncoderFailure> {
        let next = index
            .checked_add(1)
            .ok_or_else(|| EncoderFailure("frame index overflows".to_owned()))?;
        let delay = self.gif_start_cs(next) - self.gif_start_cs(index);
        u16::try_from(delay)
            .ok()
            .filter(|delay| *delay >= 2)
            .ok_or_else(|| {
                EncoderFailure(format!(
                    "frame {index} needs a {delay} cs GIF delay, outside 2..=65535"
                ))
            })
    }

    /// Whether every cumulatively rounded GIF delay lies in 2..=65535 centiseconds: at most
    /// 50 fps (players clamp shorter delays) and at least one frame per 655.34 s.
    #[must_use]
    pub const fn gif_representable(self) -> bool {
        self.numerator as u64 <= 50 * self.denominator as u64
            && self.denominator as u64 * 100 <= 65_534 * self.numerator as u64
    }

    /// APNG `(delay_num, delay_den)` of every frame: exactly `denominator / numerator` seconds.
    pub fn apng_delay(self) -> Result<(u16, u16), EncoderFailure> {
        match (
            u16::try_from(self.denominator),
            u16::try_from(self.numerator),
        ) {
            (Ok(delay_num), Ok(delay_den)) => Ok((delay_num, delay_den)),
            _ => Err(EncoderFailure(format!(
                "{}/{} fps does not fit APNG's 16-bit delay fraction",
                self.numerator, self.denominator
            ))),
        }
    }
}

/// Bounds applied while reopening an export.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ProbeLimits {
    /// Decoding stops with an error after this many frames.
    pub max_frames: u64,
    /// Largest accepted `width * height * 4` canvas.
    pub max_canvas_bytes: u64,
}

/// What an independent decoder found in a finished animated export.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AnimatedExportProbe {
    /// Canvas width in pixels.
    pub width: u32,
    /// Canvas height in pixels.
    pub height: u32,
    /// Frames actually decoded.
    pub frame_count: u64,
    /// Whether the file loops forever.
    pub loops_forever: bool,
    /// Whether every frame's stored delay equals the exact rational schedule (for GIF: the
    /// cumulatively rounded centisecond schedule) of the expected frame rate.
    pub timeline_exact: bool,
    /// SHA-256 of every decoded picture as tightly packed RGB8, in frame order.
    pub frame_rgb_sha256: Vec<[u8; 32]>,
}

/// Why reopening an animated export failed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AnimatedProbeError {
    /// The decoder rejected the bytes.
    Decode(String),
    /// The file decodes but is not shaped like an export of this build (partial frames,
    /// transparency, wrong color type, frame count disagreeing with the header).
    Structure(String),
    /// A probe limit was exceeded.
    Limit(&'static str),
    /// Cancellation was observed.
    Cancelled,
}

impl fmt::Display for AnimatedProbeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Decode(why) => write!(formatter, "decoder rejected the export: {why}"),
            Self::Structure(why) => write!(formatter, "export structure is invalid: {why}"),
            Self::Limit(what) => write!(formatter, "export exceeds the probe limit: {what}"),
            Self::Cancelled => formatter.write_str("reopen was cancelled"),
        }
    }
}

impl std::error::Error for AnimatedProbeError {}

pub(crate) fn check_cancelled(cancel: &CancellationToken) -> Result<(), AnimatedProbeError> {
    if cancel.is_cancelled() {
        Err(AnimatedProbeError::Cancelled)
    } else {
        Ok(())
    }
}

pub(crate) fn canvas_bytes(
    width: u32,
    height: u32,
    limits: &ProbeLimits,
) -> Result<usize, AnimatedProbeError> {
    let bytes = u64::from(width) * u64::from(height) * 4;
    if width == 0 || height == 0 {
        return Err(AnimatedProbeError::Structure("empty canvas".to_owned()));
    }
    if bytes > limits.max_canvas_bytes {
        return Err(AnimatedProbeError::Limit("canvas bytes"));
    }
    usize::try_from(bytes).map_err(|_| AnimatedProbeError::Limit("canvas bytes"))
}

/// Validates one packed RGB8 encoder input frame.
pub(crate) fn check_rgb_frame(
    frame: &crate::EncodeFrame,
    width: u32,
    height: u32,
) -> Result<(), EncoderFailure> {
    if frame.format != crate::VideoPixelFormat::Rgb8 {
        return Err(EncoderFailure(
            "animated encoders accept only packed RGB8 frames".to_owned(),
        ));
    }
    if (frame.width, frame.height) != (width, height) {
        return Err(EncoderFailure(
            "frame dimensions differ from the encoder".to_owned(),
        ));
    }
    if frame.duration != 1 {
        return Err(EncoderFailure(
            "animated encoders need one tick per frame".to_owned(),
        ));
    }
    let expected = u64::from(width) * u64::from(height) * 3;
    if frame.data.len() as u64 != expected {
        return Err(EncoderFailure(
            "frame byte length does not match RGB8 dimensions".to_owned(),
        ));
    }
    Ok(())
}
