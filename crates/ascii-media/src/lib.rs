//! Bounded media import for validated ASCII clips and PNG/JPEG raster frames.
//!
//! Clip parsing validates the full uncompressed v1 container into complete owned frames. Image
//! input is copied once into a size-bounded snapshot so codec metadata inspection and decoding
//! cannot observe different source bytes. PNGs are checked through IEND and every chunk CRC;
//! JPEG uses strict pure-Rust `zune-jpeg`. WebP is limited to bounded container and image-header
//! classification and is never pixel-decoded until a codec meets the decoder budgets.

mod capabilities;
mod clip;
mod clip_reader;
mod decoded_frame;
mod image;
mod resources;

pub use capabilities::{
    ImageCapabilities, JpegCapabilities, PngCapabilities, WebpCapabilities, image_capabilities,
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
pub use clip_reader::{
    AsciiClip, ClipCell, ClipFrame, ClipFrameError, ClipReadError, ClipReadLimits,
    parse_ascii_clip, parse_ascii_clip_with_limits,
};
pub use decoded_frame::DecodedFrame;
pub use image::{DecodeLimits, ReadSeek, decode_image};
pub use resources::DecodeResources;
