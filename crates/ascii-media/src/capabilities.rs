//! Build-accurate capabilities for the statically linked image decoder.

/// Image formats and variants reported by this decoder build.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ImageCapabilities {
    /// PNG variants accepted by the still and animation decoders.
    pub png: PngCapabilities,
    /// JPEG variants accepted by the static-image decoder.
    pub jpeg: JpegCapabilities,
    /// GIF variants accepted by this build.
    pub gif: GifCapabilities,
    /// WebP variants accepted by the static-image decoder.
    pub webp: WebpCapabilities,
}

/// Supported PNG decode variants.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PngCapabilities {
    /// Non-animated PNG, including supported indexed, grayscale, RGB/RGBA, and Adam7 inputs.
    pub still: bool,
    /// Whether the supported APNG subset is decoded and composed.
    pub animated: bool,
    /// APNG frames with 8-bit source samples.
    pub apng_8bit: bool,
    /// APNG frames with 16-bit source samples.
    pub apng_16bit: bool,
    /// APNG whose default PNG image is separate from its animation frames.
    pub apng_separate_default_image: bool,
}

/// Supported JPEG decode variants.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct JpegCapabilities {
    /// Baseline sequential JPEG.
    pub baseline: bool,
    /// Progressive JPEG.
    pub progressive: bool,
}

/// Supported GIF decode variants.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GifCapabilities {
    /// Whether a static GIF image can be decoded.
    pub still: bool,
    /// Whether animated GIF frames are composed.
    pub animated: bool,
}

/// Supported WebP decode variants.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WebpCapabilities {
    /// Lossy still WebP.
    pub lossy: bool,
    /// Lossless still WebP.
    pub lossless: bool,
    /// Still WebP with alpha.
    pub alpha: bool,
    /// Animated WebP frame composition.
    pub animated: bool,
}

/// Returns the capabilities of this exact `ascii-media` build.
///
/// APNG supports 8- and 16-bit samples, including a separate default image, and GIF frames
/// are decoded with bounded full-canvas composition. WebP is recognized for safe format and
/// image-header classification, but all pixel decoding remains disabled because no supported
/// decoder meets the scratch and work limits.
#[must_use]
pub const fn image_capabilities() -> ImageCapabilities {
    ImageCapabilities {
        png: PngCapabilities {
            still: true,
            animated: true,
            apng_8bit: true,
            apng_16bit: true,
            apng_separate_default_image: true,
        },
        jpeg: JpegCapabilities {
            baseline: true,
            progressive: true,
        },
        gif: GifCapabilities {
            still: false,
            animated: true,
        },
        webp: WebpCapabilities {
            lossy: false,
            lossless: false,
            alpha: false,
            animated: false,
        },
    }
}

impl ImageCapabilities {
    /// Renders stable, line-oriented text for `doctor`, CLI and UI display.
    ///
    /// Every line states what this build actually decodes; unsupported animation variants are
    /// reported as gated with the reason rather than inferred from still-image support.
    #[must_use]
    pub fn doctor_lines(&self) -> Vec<String> {
        let yes = |value: bool| if value { "supported" } else { "unsupported" };
        let mut lines = vec![
            format!("png still: {}", yes(self.png.still)),
            format!("png animated (apng): {}", yes(self.png.animated)),
            format!("apng 8-bit: {}", yes(self.png.apng_8bit)),
            format!("apng 16-bit: {}", yes(self.png.apng_16bit)),
            format!(
                "apng separate default image: {}",
                yes(self.png.apng_separate_default_image)
            ),
            format!("jpeg baseline: {}", yes(self.jpeg.baseline)),
            format!("jpeg progressive: {}", yes(self.jpeg.progressive)),
            format!("gif still: {}", yes(self.gif.still)),
            format!("gif animated: {}", yes(self.gif.animated)),
            format!("webp lossy: {}", yes(self.webp.lossy)),
            format!("webp lossless: {}", yes(self.webp.lossless)),
            format!("webp alpha: {}", yes(self.webp.alpha)),
            format!("webp animated: {}", yes(self.webp.animated)),
        ];
        if !self.webp.animated {
            lines.push(
                "webp animated gate: pixel decoding disabled (decoder cannot be bounded by the \
                 memory ledger); the container is classified only and no frame is published"
                    .to_owned(),
            );
        }
        if !self.gif.still {
            lines.push(
                "gif still gate: single-image GIF is refused by decode_image; use decode_animation"
                    .to_owned(),
            );
        }
        lines.push(format!(
            "animation timeline: frame floor {} ms, max {} frames, max loop {} s",
            crate::MIN_FRAME_DURATION.as_millis(),
            crate::MAX_ANIMATION_FRAMES,
            crate::MAX_ANIMATION_DURATION.as_secs()
        ));
        lines.push(
            "animation unsupported variants: GIF ICC/XMP-large/plain-text/user-input/reserved \
             disposal and unsupported APNG variants return typed errors"
                .to_owned(),
        );
        lines
    }
}

/// Whether this build contains the restricted FFmpeg video decoder.
const VIDEO_DECODER_BUILT: bool = cfg!(all(
    feature = "video-ffmpeg",
    target_arch = "x86_64",
    target_os = "windows",
    target_env = "msvc"
));

/// Container formats that a video input can be wrapped in.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VideoContainer {
    /// Version-zero IVF.
    Ivf,
    /// ISO base media (MP4/M4V).
    Mp4,
    /// QuickTime MOV.
    Mov,
    /// Matroska (MKV).
    Matroska,
    /// WebM.
    WebM,
    /// AVI.
    Avi,
    /// Animated GIF (GIF89a with the NETSCAPE2.0 loop extension). Export only.
    Gif,
    /// Animated PNG (APNG). Export only.
    Apng,
}

impl VideoContainer {
    /// Every container this API can name.
    pub const ALL: [Self; 8] = [
        Self::Ivf,
        Self::Mp4,
        Self::Mov,
        Self::Matroska,
        Self::WebM,
        Self::Avi,
        Self::Gif,
        Self::Apng,
    ];

    /// Stable lowercase identifier for doctor and diagnostics output.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Ivf => "ivf",
            Self::Mp4 => "mp4",
            Self::Mov => "mov",
            Self::Matroska => "mkv",
            Self::WebM => "webm",
            Self::Avi => "avi",
            Self::Gif => "gif",
            Self::Apng => "apng",
        }
    }
}

/// Video stream codecs that a container can carry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VideoStreamCodec {
    /// VP8.
    Vp8,
    /// VP9.
    Vp9,
    /// H.264/AVC.
    H264,
    /// H.265/HEVC.
    Hevc,
    /// AV1.
    Av1,
    /// GIF LZW-coded indexed images (at most 256 colors per frame).
    GifLzw,
    /// PNG deflate-coded images, as carried by APNG.
    PngDeflate,
    /// Any other codec.
    Other,
}

impl VideoStreamCodec {
    /// Every codec this API can name.
    pub const ALL: [Self; 8] = [
        Self::Vp8,
        Self::Vp9,
        Self::H264,
        Self::Hevc,
        Self::Av1,
        Self::GifLzw,
        Self::PngDeflate,
        Self::Other,
    ];

    /// Stable lowercase identifier for doctor and diagnostics output.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Vp8 => "vp8",
            Self::Vp9 => "vp9",
            Self::H264 => "h264",
            Self::Hevc => "hevc",
            Self::Av1 => "av1",
            Self::GifLzw => "gif-lzw",
            Self::PngDeflate => "png-deflate",
            Self::Other => "other",
        }
    }
}

/// Decoded sample layout of a video stream.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VideoPixelFormat {
    /// 8-bit planar 4:2:0.
    Yuv420P8,
    /// Planar 4:2:0 with more than 8 bits per sample.
    Yuv420HighDepth,
    /// Planar 4:2:2 at any depth.
    Yuv422,
    /// Planar 4:4:4 at any depth.
    Yuv444,
    /// Packed 8-bit RGB, opaque; the input of the shipped animated-image encoders.
    Rgb8,
    /// Any other layout, including RGB and alpha-carrying formats.
    Other,
}

/// Dynamic range declared by the stream.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VideoDynamicRange {
    /// Standard dynamic range (including untagged).
    Sdr,
    /// PQ/HLG or BT.2020 wide-gamut HDR signalling.
    Hdr,
}

/// Facts about one video stream that a caller wants checked against this build.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VideoStreamDescription {
    /// Container holding the stream.
    pub container: VideoContainer,
    /// Codec of the stream.
    pub codec: VideoStreamCodec,
    /// Decoded sample layout.
    pub pixel_format: VideoPixelFormat,
    /// Codec profile number when known (VP9 profile 0-3, VP8 version 0-3).
    pub profile: Option<u8>,
    /// Declared dynamic range.
    pub dynamic_range: VideoDynamicRange,
}

/// One container/codec/pixel-format/profile combination this build can decode.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VideoSupportedCombination {
    /// Container.
    pub container: VideoContainer,
    /// Codec.
    pub codec: VideoStreamCodec,
    /// Decoded sample layout.
    pub pixel_format: VideoPixelFormat,
    /// Highest accepted profile number.
    pub max_profile: u8,
}

/// Why a video stream cannot be decoded by this build, with the recovery to show a user.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VideoCapabilityError {
    /// This build has no video decoder at all.
    DecoderNotBuilt,
    /// The container is not demuxed by this build.
    ContainerUnsupported(VideoContainer),
    /// The container is supported but not with this codec.
    CodecUnsupported {
        /// Container holding the stream.
        container: VideoContainer,
        /// Rejected codec.
        codec: VideoStreamCodec,
    },
    /// The decoded sample layout is not supported for this codec.
    PixelFormatUnsupported(VideoPixelFormat),
    /// The codec profile is not supported (or unknown for a codec that needs it).
    ProfileUnsupported(Option<u8>),
    /// HDR streams are rejected, never tone-mapped.
    HdrUnsupported,
}

impl core::fmt::Display for VideoCapabilityError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::DecoderNotBuilt => formatter.write_str(
                "this build has no video decoder; use a build with the restricted video-ffmpeg worker (Windows x64) or import an image/ASCII clip instead",
            ),
            Self::ContainerUnsupported(container) => write!(
                formatter,
                "the {} container is not supported; re-encode the video as VP8 or VP9 in IVF",
                container.name()
            ),
            Self::CodecUnsupported { container, codec } => write!(
                formatter,
                "the {} container is supported only for VP8/VP9, not {}; re-encode the video as VP8 or VP9",
                container.name(),
                codec.name()
            ),
            Self::PixelFormatUnsupported(_) => formatter.write_str(
                "only 8-bit planar 4:2:0 video is supported; re-encode as 8-bit yuv420p",
            ),
            Self::ProfileUnsupported(_) => formatter.write_str(
                "only VP9 profile 0 and VP8 profiles 0-3 are supported; re-encode with a supported profile",
            ),
            Self::HdrUnsupported => formatter.write_str(
                "HDR video is not supported and is not tone-mapped; provide an SDR version",
            ),
        }
    }
}

impl std::error::Error for VideoCapabilityError {}

/// Exact identity of the video decoder build, retained for redistribution review.
///
/// The FFmpeg strings describe the repository's documented build recipe. They are not queried
/// from a loaded library, and nothing here is a licensing conclusion.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VideoBuildIdentity {
    /// `ascii-media` package version.
    pub crate_version: &'static str,
    /// Whether the `video-ffmpeg` feature was compiled in on a supported target.
    pub decoder_built: bool,
    /// Pinned FFmpeg binding crate, when the decoder is built.
    pub binding: Option<&'static str>,
    /// FFmpeg release the worker package must be built from, when the decoder is built.
    pub ffmpeg_release: Option<&'static str>,
    /// Documented FFmpeg `configure` flags of the supported package, when the decoder is built.
    pub ffmpeg_configuration: Option<&'static str>,
}

/// State of one hardware decode backend.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HardwareBackendState {
    /// Not implemented in this build; decoding is CPU-only.
    NotImplemented,
}

/// Status of one hardware decode backend, reported separately from CPU decoding.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HardwareBackendStatus {
    /// Backend name.
    pub name: &'static str,
    /// Current state.
    pub state: HardwareBackendState,
    /// A backend is enabled only after measured decode-plus-readback evidence exists.
    pub readback_evidence: bool,
}

/// Status of one audio mode. Each mode is a separate capability and permission.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AudioModeStatus {
    /// Whether this build implements the mode.
    pub implemented: bool,
    /// Whether the mode starts without an explicit user selection.
    pub enabled_by_default: bool,
    /// Whether enabling it requires its own explicit user permission.
    pub requires_explicit_permission: bool,
}

/// Audio capabilities; wallpaper audio is muted and nothing starts implicitly.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AudioCapabilities {
    /// Audible playback of the video's audio track.
    pub playback: AudioModeStatus,
    /// Analysis of audio for reactive effects.
    pub analysis: AudioModeStatus,
    /// Microphone or system-audio capture.
    pub capture: AudioModeStatus,
    /// Whether export can include audio. When false, export omits it with a notice.
    pub export_includes_audio: bool,
}

/// Decode, hardware and audio capabilities of this exact `ascii-media` build.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VideoCapabilities {
    /// Build identity for redistribution review.
    pub build: VideoBuildIdentity,
    /// Supported decode combinations; anything not listed is unsupported.
    pub decode: &'static [VideoSupportedCombination],
    /// Stream codecs of the encoders in this build (`encoder::video_encoder_capabilities`).
    pub encoders: &'static [VideoStreamCodec],
    /// Hardware backends, reported separately from CPU decoding.
    pub hardware: &'static [HardwareBackendStatus],
    /// Whether FFmpeg/wgpu zero-copy interop exists (a future optimization, not version one).
    pub zero_copy_interop: bool,
    /// Audio modes.
    pub audio: AudioCapabilities,
}

const DECODE_COMBINATIONS: [VideoSupportedCombination; 2] = [
    VideoSupportedCombination {
        container: VideoContainer::Ivf,
        codec: VideoStreamCodec::Vp8,
        pixel_format: VideoPixelFormat::Yuv420P8,
        max_profile: 3,
    },
    VideoSupportedCombination {
        container: VideoContainer::Ivf,
        codec: VideoStreamCodec::Vp9,
        pixel_format: VideoPixelFormat::Yuv420P8,
        max_profile: 0,
    },
];

const HARDWARE_BACKENDS: [HardwareBackendStatus; 3] = [
    HardwareBackendStatus {
        name: "d3d11va",
        state: HardwareBackendState::NotImplemented,
        readback_evidence: false,
    },
    HardwareBackendStatus {
        name: "dxva2",
        state: HardwareBackendState::NotImplemented,
        readback_evidence: false,
    },
    HardwareBackendStatus {
        name: "cuda-nvdec",
        state: HardwareBackendState::NotImplemented,
        readback_evidence: false,
    },
];

const AUDIO_MODE: AudioModeStatus = AudioModeStatus {
    implemented: false,
    enabled_by_default: false,
    requires_explicit_permission: true,
};

const FFMPEG_CONFIGURATION: &str = "x64 --toolchain=msvc; shared avutil/avcodec/avformat; --disable-all --disable-autodetect --disable-network --disable-protocols --disable-hwaccels --disable-pthreads --disable-w32threads --disable-os2threads --disable-x86asm --enable-demuxer=ivf --enable-decoder=vp8,vp9 --enable-parser=vp9 --enable-bsf=vp9_superframe_split";

/// Returns the video capabilities of this exact `ascii-media` build.
///
/// Container names never imply codec support: only the listed combinations decode, and only when
/// the restricted worker is built in. Decoding is CPU-only; hardware backends are listed as not
/// implemented and cannot be enabled without backend-specific decode-plus-readback evidence.
/// Audio playback, audio analysis and capture are separate, unimplemented, never-default modes.
#[must_use]
pub const fn video_capabilities() -> VideoCapabilities {
    VideoCapabilities {
        build: VideoBuildIdentity {
            crate_version: env!("CARGO_PKG_VERSION"),
            decoder_built: VIDEO_DECODER_BUILT,
            binding: if VIDEO_DECODER_BUILT {
                Some("ffmpeg-sys-next =9.1.1")
            } else {
                None
            },
            ffmpeg_release: if VIDEO_DECODER_BUILT {
                Some("9.1")
            } else {
                None
            },
            ffmpeg_configuration: if VIDEO_DECODER_BUILT {
                Some(FFMPEG_CONFIGURATION)
            } else {
                None
            },
        },
        decode: if VIDEO_DECODER_BUILT {
            &DECODE_COMBINATIONS
        } else {
            &[]
        },
        encoders: &[VideoStreamCodec::GifLzw, VideoStreamCodec::PngDeflate],
        hardware: &HARDWARE_BACKENDS,
        zero_copy_interop: false,
        audio: AudioCapabilities {
            playback: AUDIO_MODE,
            analysis: AUDIO_MODE,
            capture: AUDIO_MODE,
            export_includes_audio: false,
        },
    }
}

/// Checks a described stream against this build's decode capabilities.
///
/// The result matches what `video::VideoDecoder::open` admits for the same stream.
pub fn check_video_stream(stream: &VideoStreamDescription) -> Result<(), VideoCapabilityError> {
    let capabilities = video_capabilities();
    if !capabilities.build.decoder_built {
        return Err(VideoCapabilityError::DecoderNotBuilt);
    }
    if !capabilities
        .decode
        .iter()
        .any(|entry| entry.container == stream.container)
    {
        return Err(VideoCapabilityError::ContainerUnsupported(stream.container));
    }
    let Some(entry) = capabilities
        .decode
        .iter()
        .find(|entry| entry.container == stream.container && entry.codec == stream.codec)
    else {
        return Err(VideoCapabilityError::CodecUnsupported {
            container: stream.container,
            codec: stream.codec,
        });
    };
    if stream.dynamic_range == VideoDynamicRange::Hdr {
        return Err(VideoCapabilityError::HdrUnsupported);
    }
    if stream.pixel_format != entry.pixel_format {
        return Err(VideoCapabilityError::PixelFormatUnsupported(
            stream.pixel_format,
        ));
    }
    match stream.profile {
        Some(profile) if profile <= entry.max_profile => Ok(()),
        other => Err(VideoCapabilityError::ProfileUnsupported(other)),
    }
}

impl VideoCapabilities {
    /// Renders stable, line-oriented text for `doctor`, CLI and UI display.
    #[must_use]
    pub fn doctor_lines(&self) -> Vec<String> {
        let mut lines = vec![
            format!("ascii-media {}", self.build.crate_version),
            format!("video decoder built: {}", self.build.decoder_built),
        ];
        if let (Some(binding), Some(release), Some(configuration)) = (
            self.build.binding,
            self.build.ffmpeg_release,
            self.build.ffmpeg_configuration,
        ) {
            lines.push(format!("ffmpeg binding: {binding}"));
            lines.push(format!(
                "ffmpeg release: {release} (documented recipe, not queried)"
            ));
            lines.push(format!("ffmpeg configuration: {configuration}"));
        }
        for entry in self.decode {
            lines.push(format!(
                "decode: {} {} 8-bit 4:2:0 profile<={}",
                entry.container.name(),
                entry.codec.name(),
                entry.max_profile
            ));
        }
        if self.decode.is_empty() {
            lines.push("decode: none".to_owned());
        }
        lines.extend(crate::encoder::video_encoder_capabilities().doctor_lines());
        lines.push("decode path: CPU (downsampled to analysis size)".to_owned());
        for backend in self.hardware {
            lines.push(format!(
                "hardware {}: not implemented (needs decode+readback evidence)",
                backend.name
            ));
        }
        lines.push(format!(
            "zero-copy ffmpeg/wgpu interop: {}",
            self.zero_copy_interop
        ));
        for (name, mode) in [
            ("playback", self.audio.playback),
            ("analysis", self.audio.analysis),
            ("capture", self.audio.capture),
        ] {
            lines.push(format!(
                "audio {name}: implemented={} default={} explicit-permission={}",
                mode.implemented, mode.enabled_by_default, mode.requires_explicit_permission
            ));
        }
        lines.push(format!(
            "export includes audio: {}",
            self.audio.export_includes_audio
        ));
        lines
    }
}
