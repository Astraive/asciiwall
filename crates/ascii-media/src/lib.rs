//! Bounded decoding of local image streams into validated owned raster frames.

mod decoded_frame;
mod image;

pub use decoded_frame::DecodedFrame;
pub use image::{DecodeLimits, ReadSeek, decode_image};
