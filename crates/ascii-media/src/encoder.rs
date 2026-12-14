//! Video encoder capability model and encoder contract.
//!
//! Encode support is enumerated from the shipped build, never inferred from container names:
//! only combinations listed by [`video_encoder_capabilities`] can be requested. The shipped build
//! contains two pure-Rust encoders that need no FFmpeg: animated GIF ([`crate::GifFrameEncoder`],
//! LZW, at most 256 colors per frame) and APNG ([`crate::ApngFrameEncoder`], lossless deflate).
//! Neither carries alpha or audio, and no H.264/VP9/AV1 encoder is linked, so those requests
//! return capability errors. The [`FrameEncoder`] trait is the contract every encoder implements;
//! it models rational timestamps, input backpressure and an explicit end-of-stream drain.

use crate::{VideoContainer, VideoPixelFormat, VideoStreamCodec};

/// What happens to source audio when exporting video. Audio is off unless a build lists a mode.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum VideoExportAudio {
    /// Output is visual-only; any source audio is not carried over (the default).
    Off,
    /// Copy the source audio stream unchanged.
    Retain,
    /// Decode and re-encode the source audio.
    Reencode,
    /// Explicitly discard the source audio.
    Drop,
}

impl VideoExportAudio {
    /// Plain statement of the exact resulting behavior, shown before export.
    #[must_use]
    pub const fn describe(self) -> &'static str {
        match self {
            Self::Off => "visual-only: the exported video has no audio track",
            Self::Retain => "the source audio stream is copied unchanged into the export",
            Self::Reencode => "the source audio is re-encoded and included in the export",
            Self::Drop => "the source audio is discarded; the export has no audio track",
        }
    }
}

/// One container/codec/pixel-format/profile combination a build can encode.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VideoEncoderCombination {
    /// Output container.
    pub container: VideoContainer,
    /// Codec.
    pub codec: VideoStreamCodec,
    /// Encoder input sample layout.
    pub pixel_format: VideoPixelFormat,
    /// Highest accepted profile number.
    pub max_profile: u8,
    /// Whether this combination can carry alpha.
    pub alpha: bool,
    /// Whether this combination has a lossless mode.
    pub lossless: bool,
    /// Audio modes valid with this combination, in addition to [`VideoExportAudio::Off`].
    pub audio: &'static [VideoExportAudio],
}

/// Encoders of one exact build.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VideoEncoderCapabilities<'a> {
    /// Supported combinations; anything not listed is unsupported.
    pub combinations: &'a [VideoEncoderCombination],
}

/// Encode combinations compiled into every build of this crate.
const SHIPPED_ENCODERS: &[VideoEncoderCombination] = &[
    VideoEncoderCombination {
        container: VideoContainer::Gif,
        codec: VideoStreamCodec::GifLzw,
        pixel_format: VideoPixelFormat::Rgb8,
        max_profile: 0,
        alpha: false,
        lossless: false,
        audio: &[],
    },
    VideoEncoderCombination {
        container: VideoContainer::Apng,
        codec: VideoStreamCodec::PngDeflate,
        pixel_format: VideoPixelFormat::Rgb8,
        max_profile: 0,
        alpha: false,
        lossless: true,
        audio: &[],
    },
];

/// Returns the encoders of this exact `ascii-media` build: animated GIF and APNG.
#[must_use]
pub const fn video_encoder_capabilities() -> VideoEncoderCapabilities<'static> {
    VideoEncoderCapabilities {
        combinations: SHIPPED_ENCODERS,
    }
}

/// Stable encoder name accepted by the CLI `--encoder` option for a container, if shipped.
#[must_use]
pub const fn encoder_name(container: VideoContainer) -> Option<&'static str> {
    match container {
        VideoContainer::Gif => Some("gif"),
        VideoContainer::Apng => Some("apng"),
        _ => None,
    }
}

/// Requested output mode, validated against capabilities before any frame is rendered.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VideoEncodeMode {
    /// Output container.
    pub container: VideoContainer,
    /// Codec.
    pub codec: VideoStreamCodec,
    /// Encoder input sample layout.
    pub pixel_format: VideoPixelFormat,
    /// Codec profile.
    pub profile: u8,
    /// Whether output must carry alpha.
    pub alpha: bool,
    /// Whether output must be lossless.
    pub lossless: bool,
    /// Audio handling.
    pub audio: VideoExportAudio,
}

/// Why a requested encode mode is not available in this build.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VideoEncodeCapabilityError {
    /// This build has no video encoder at all.
    NoEncoderAvailable,
    /// No encoder writes this container.
    ContainerUnsupported(VideoContainer),
    /// The container is encodable, but not with this codec.
    CodecUnsupported {
        /// Requested container.
        container: VideoContainer,
        /// Rejected codec.
        codec: VideoStreamCodec,
    },
    /// The pixel format is not accepted by the codec's encoder.
    PixelFormatUnsupported(VideoPixelFormat),
    /// The profile is above what the encoder supports.
    ProfileUnsupported(u8),
    /// Alpha output is not supported by this combination.
    AlphaUnsupported,
    /// Lossless output is not supported by this combination.
    LosslessUnsupported,
    /// The audio mode is not supported by this combination.
    AudioModeUnsupported(VideoExportAudio),
    /// The container cannot represent this frame rate's timeline.
    FrameRateUnsupported {
        /// Requested container.
        container: VideoContainer,
        /// Frames per `denominator` seconds.
        numerator: u32,
        /// Seconds per `numerator` frames.
        denominator: u32,
    },
}

impl core::fmt::Display for VideoEncodeCapabilityError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::NoEncoderAvailable => formatter.write_str(
                "this build has no video encoder; export text, ANSI or PNG frames instead",
            ),
            Self::ContainerUnsupported(container) => {
                write!(
                    formatter,
                    "no encoder writes the {} container",
                    container.name()
                )
            }
            Self::CodecUnsupported { container, codec } => write!(
                formatter,
                "the {} container is not encodable with {} in this build",
                container.name(),
                codec.name()
            ),
            Self::PixelFormatUnsupported(_) => {
                formatter.write_str("this pixel format is not supported by the selected encoder")
            }
            Self::ProfileUnsupported(profile) => {
                write!(formatter, "encoder profile {profile} is not supported")
            }
            Self::AlphaUnsupported => {
                formatter.write_str("alpha output is not supported by the selected encoder")
            }
            Self::LosslessUnsupported => {
                formatter.write_str("lossless output is not supported by the selected encoder")
            }
            Self::AudioModeUnsupported(mode) => write!(
                formatter,
                "audio mode is not supported by the selected encoder ({})",
                mode.describe()
            ),
            Self::FrameRateUnsupported {
                container,
                numerator,
                denominator,
            } => match container {
                VideoContainer::Gif => write!(
                    formatter,
                    "GIF stores 10 ms delays and players clamp delays under 20 ms, so \
                     {numerator}/{denominator} fps cannot be exported; use at most 50 fps and \
                     at least one frame per 655 s, or APNG"
                ),
                VideoContainer::Apng => write!(
                    formatter,
                    "APNG frame delays are 16-bit fractions, so {numerator}/{denominator} fps \
                     cannot be represented exactly"
                ),
                other => write!(
                    formatter,
                    "{numerator}/{denominator} fps is not supported by the {} encoder",
                    other.name()
                ),
            },
        }
    }
}

impl std::error::Error for VideoEncodeCapabilityError {}

impl VideoEncoderCapabilities<'_> {
    /// Checks a requested mode, returning the exact capability error when it is not offered.
    pub fn check(&self, mode: &VideoEncodeMode) -> Result<(), VideoEncodeCapabilityError> {
        use VideoEncodeCapabilityError as Error;
        if self.combinations.is_empty() {
            return Err(Error::NoEncoderAvailable);
        }
        let by_container: Vec<_> = self
            .combinations
            .iter()
            .filter(|entry| entry.container == mode.container)
            .collect();
        if by_container.is_empty() {
            return Err(Error::ContainerUnsupported(mode.container));
        }
        let by_codec: Vec<_> = by_container
            .into_iter()
            .filter(|entry| entry.codec == mode.codec)
            .collect();
        if by_codec.is_empty() {
            return Err(Error::CodecUnsupported {
                container: mode.container,
                codec: mode.codec,
            });
        }
        let by_format: Vec<_> = by_codec
            .into_iter()
            .filter(|entry| entry.pixel_format == mode.pixel_format)
            .collect();
        if by_format.is_empty() {
            return Err(Error::PixelFormatUnsupported(mode.pixel_format));
        }
        let by_profile: Vec<_> = by_format
            .into_iter()
            .filter(|entry| mode.profile <= entry.max_profile)
            .collect();
        if by_profile.is_empty() {
            return Err(Error::ProfileUnsupported(mode.profile));
        }
        if mode.alpha && !by_profile.iter().any(|entry| entry.alpha) {
            return Err(Error::AlphaUnsupported);
        }
        if mode.lossless && !by_profile.iter().any(|entry| entry.lossless) {
            return Err(Error::LosslessUnsupported);
        }
        let audio_ok = mode.audio == VideoExportAudio::Off
            || by_profile
                .iter()
                .any(|entry| entry.audio.contains(&mode.audio));
        if audio_ok {
            Ok(())
        } else {
            Err(Error::AudioModeUnsupported(mode.audio))
        }
    }

    /// Checks that the container can carry the exact rational frame rate `numerator /
    /// denominator` (frames per second) before any frame is rendered.
    pub fn check_frame_rate(
        &self,
        container: VideoContainer,
        numerator: u32,
        denominator: u32,
    ) -> Result<(), VideoEncodeCapabilityError> {
        let unsupported = || VideoEncodeCapabilityError::FrameRateUnsupported {
            container,
            numerator,
            denominator,
        };
        if numerator == 0 || denominator == 0 {
            return Err(unsupported());
        }
        if !self
            .combinations
            .iter()
            .any(|entry| entry.container == container)
        {
            return Err(VideoEncodeCapabilityError::ContainerUnsupported(container));
        }
        let rate =
            crate::ExportFrameRate::new(numerator, denominator).map_err(|_| unsupported())?;
        let representable = match container {
            VideoContainer::Gif => rate.gif_representable(),
            VideoContainer::Apng => rate.apng_delay().is_ok(),
            _ => true,
        };
        if representable {
            Ok(())
        } else {
            Err(unsupported())
        }
    }

    /// Stable doctor lines listing exactly the encodable combinations.
    #[must_use]
    pub fn doctor_lines(&self) -> Vec<String> {
        if self.combinations.is_empty() {
            return vec!["encode: none".to_owned()];
        }
        self.combinations
            .iter()
            .map(|entry| {
                format!(
                    "encode: {} {} {} profile<={} alpha={} lossless={}",
                    entry.container.name(),
                    entry.codec.name(),
                    pixel_format_name(entry.pixel_format),
                    entry.max_profile,
                    entry.alpha,
                    entry.lossless
                )
            })
            .collect()
    }
}

/// Stable lowercase pixel-format name for doctor output.
#[must_use]
pub const fn pixel_format_name(format: VideoPixelFormat) -> &'static str {
    match format {
        VideoPixelFormat::Yuv420P8 => "yuv420p",
        VideoPixelFormat::Yuv420HighDepth => "yuv420p-high-depth",
        VideoPixelFormat::Yuv422 => "yuv422",
        VideoPixelFormat::Yuv444 => "yuv444",
        VideoPixelFormat::Rgb8 => "rgb8",
        VideoPixelFormat::Other => "other",
    }
}

pub(crate) const fn gcd(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let next = a % b;
        a = b;
        b = next;
    }
    if a == 0 { 1 } else { a }
}

/// Exact time base: one tick is `numerator / denominator` seconds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EncodeTimeBase {
    /// Seconds numerator.
    pub numerator: u32,
    /// Seconds denominator.
    pub denominator: u32,
}

/// One raw frame handed to an encoder, timed in time-base ticks.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EncodeFrame {
    /// Presentation timestamp in ticks.
    pub pts: u64,
    /// Duration in ticks.
    pub duration: u64,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Layout of `data`: [`VideoPixelFormat::Yuv420P8`] (Y, U, V planes with tight strides) or
    /// [`VideoPixelFormat::Rgb8`] (tightly packed rows of RGB triples).
    pub format: VideoPixelFormat,
    /// Sample bytes in `format`.
    pub data: Vec<u8>,
}

/// One encoded packet; encoders may emit packets late and later than their input order allows.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EncodedPacket {
    /// Presentation timestamp in ticks of the frame this packet carries.
    pub pts: u64,
    /// Duration in ticks.
    pub duration: u64,
    /// Encoded bytes.
    pub data: Vec<u8>,
    /// SHA-256 of the tightly packed RGB8 picture a conforming decoder must reconstruct from this
    /// packet, when the encoder knows it exactly (lossless or deterministic palette coding).
    pub reconstruction_sha256: Option<[u8; 32]>,
}

/// Failure reported by an encoder.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EncoderFailure(pub String);

impl core::fmt::Display for EncoderFailure {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(formatter, "encoder failure: {}", self.0)
    }
}

impl std::error::Error for EncoderFailure {}

/// Result of offering a frame to an encoder.
#[derive(Debug, Eq, PartialEq)]
pub enum SendOutcome {
    /// The encoder took the frame.
    Accepted,
    /// The encoder is full: drain packets, then offer the same frame again.
    Full(EncodeFrame),
}

/// Result of asking an encoder for a packet.
#[derive(Debug, Eq, PartialEq)]
pub enum ReceiveOutcome {
    /// A packet is ready.
    Packet(EncodedPacket),
    /// No packet yet; send more input (or finish).
    NeedInput,
    /// End of stream was signalled and every delayed packet has been returned.
    Finished,
}

/// Contract for a video encoder with delayed output and backpressure.
pub trait FrameEncoder {
    /// Time base all frame and packet timestamps use.
    fn time_base(&self) -> EncodeTimeBase;
    /// Offers a frame; returns it back when the encoder is full.
    fn send_frame(&mut self, frame: EncodeFrame) -> Result<SendOutcome, EncoderFailure>;
    /// Signals end of input so delayed frames can be drained.
    fn finish_input(&mut self) -> Result<(), EncoderFailure>;
    /// Returns the next packet, or why none is available.
    fn receive_packet(&mut self) -> Result<ReceiveOutcome, EncoderFailure>;
}
