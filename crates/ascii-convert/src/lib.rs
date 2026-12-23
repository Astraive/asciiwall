//! Bounded font rasterization and immutable glyph-table primitives.

mod font;
mod font_preflight;
mod glyphs;
mod repertoire;

pub use font::{GlyphConfig, GlyphPreview, GlyphRecord, GlyphTable, build_glyph_table};
pub use repertoire::{
    GlyphRejection, GlyphRejectionReason, GlyphTableError, is_supported_single_cell_glyph,
    validate_supported_single_cell_glyph,
};
pub use glyphs::{Centroid, EdgeOrientation, GlyphBounds, GlyphMetrics};
