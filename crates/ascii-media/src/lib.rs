//! Bounded media import for validated ASCII clips, PNG/JPEG raster frames, and APNG/GIF animation.
//!
//! Clip parsing validates the full uncompressed v1 container into complete owned frames. Image
//! input is copied once into a size-bounded snapshot so codec metadata inspection and decoding
//! cannot observe different source bytes. PNGs are checked through IEND and every chunk CRC;
//! JPEG uses strict pure-Rust `zune-jpeg`. APNG and GIF subframes are composed into budgeted
//! full-canvas frames on a shared normalized timeline. WebP is limited to bounded container and
//! image-header classification and is never pixel-decoded until a codec meets decoder budgets.
//!
//! Export side: deterministic ASCII clip writing and pure-Rust animated GIF/APNG encoders with
//! independent-decoder reopen probes (no FFmpeg).

mod animated_apng;
mod animated_export;
mod animated_gif;
mod animation;
mod capabilities;
mod clip;
mod clip_codec;
mod clip_reader;
mod clip_writer;
mod confinement;
mod decoded_frame;
mod encoder;
mod image;
mod resources;

pub use animated_export::{
    AnimatedExportProbe, AnimatedProbeError, ApngFrameEncoder, ApngMuxer, DEFAULT_ENCODER_QUEUE,
    ExportFrameRate, GifFrameEncoder, GifMuxer, ProbeLimits, probe_apng, probe_gif,
};
pub use animation::{
    Animation, AnimationFrame, AnimationLoops, MAX_ANIMATION_DURATION, MAX_ANIMATION_FRAMES,
    MIN_FRAME_DURATION,
};
pub use capabilities::{
    AudioCapabilities, AudioModeStatus, GifCapabilities, HardwareBackendState,
    HardwareBackendStatus, ImageCapabilities, JpegCapabilities, PngCapabilities,
    VideoBuildIdentity, VideoCapabilities, VideoCapabilityError, VideoContainer, VideoDynamicRange,
    VideoPixelFormat, VideoStreamCodec, VideoStreamDescription, VideoSupportedCombination,
    WebpCapabilities, check_video_stream, image_capabilities, video_capabilities,
};
#[cfg(all(
    feature = "video-ffmpeg",
    not(all(target_arch = "x86_64", target_os = "windows", target_env = "msvc"))
))]
compile_error!(
    "video-ffmpeg requires x86-64 Windows MSVC and the restricted FFmpeg worker package"
);

#[cfg(all(
    feature = "video-ffmpeg",
    target_arch = "x86_64",
    target_os = "windows",
    target_env = "msvc"
))]
pub mod video;

pub use clip::{ClipGlyphTable, ClipGlyphTableError, MAX_CLIP_GLYPH_COUNT, parse_clip_glyph_table};
pub use clip_codec::{CLIP_FLAG_ZSTD, ClipReadFailure, ClipReader};
pub use clip_reader::{
    AsciiClip, ClipCell, ClipFrame, ClipFrameError, ClipReadError, ClipReadLimits,
    parse_ascii_clip, parse_ascii_clip_with_limits,
};
pub use clip_writer::{
    ClipFrameRate, ClipWriteCodec, ClipWriteError, ClipWriteLimits, ClipWriteReceipt, ClipWriter,
    ClipWriterConfig,
};
pub use confinement::{
    ActivationRefused, CheckOutcome, ConfinementCheck, ConfinementEvidence, EnvironmentWorkarounds,
    IsolationState, MediaOrigin,
};
pub use decoded_frame::DecodedFrame;
pub use encoder::{
    EncodeFrame, EncodeTimeBase, EncodedPacket, EncoderFailure, FrameEncoder, ReceiveOutcome,
    SendOutcome, VideoEncodeCapabilityError, VideoEncodeMode, VideoEncoderCapabilities,
    VideoEncoderCombination, VideoExportAudio, encoder_name, pixel_format_name,
    video_encoder_capabilities,
};
pub use image::{DecodeLimits, ReadSeek, decode_animation, decode_image};
pub use resources::DecodeResources;
