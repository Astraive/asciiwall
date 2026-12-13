//! First-party bounded character-frame effect operators.

mod glyph_color;
pub mod trails;

pub use glyph_color::{
    GLYPH_COLOR_BYTES_PER_CELL, GLYPH_COLOR_DESCRIPTOR, GLYPH_COLOR_PRESETS, GlyphColorConfig,
    GlyphColorDescriptor, GlyphColorPresetDescriptor, apply_glyph_color,
};
