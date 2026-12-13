//! First-party bounded character-frame effect operators.

pub(crate) mod composite;
mod glitch;
mod glyph_color;
mod glyph_substitution;
mod scanlines;
pub mod trails;
mod vignette;

pub use composite::{
    COMPOSITE_PRESETS, COMPOSITE_RESET, CompositePresetDescriptor, GLYPH_COVERAGE_THRESHOLD,
    OPACITY_ONE_Q8, composite_cell, composite_frames, opacity_to_q8,
};
pub use glitch::{
    GLITCH_BYTES_PER_CELL, GLITCH_DESCRIPTOR, GLITCH_GLYPHS, GLITCH_PRESETS, GlitchBurst,
    GlitchConfig, GlitchDescriptor, GlitchPresetDescriptor, INTERVAL_MAX_MS, INTERVAL_MIN_MS,
    MAX_AFFECTED_CELLS, MAX_BURST_MS, MAX_DISPLACEMENT_CELLS, active_burst, apply_glitch,
    burst_for_slot, burst_len_ms,
};
pub use glyph_color::{
    GLYPH_COLOR_BYTES_PER_CELL, GLYPH_COLOR_DESCRIPTOR, GLYPH_COLOR_PRESETS, GlyphColorConfig,
    GlyphColorDescriptor, GlyphColorPresetDescriptor, apply_glyph_color,
};
pub use glyph_substitution::{
    GLYPH_SUBSTITUTION_BYTES_PER_CELL, GLYPH_SUBSTITUTION_DESCRIPTOR, GLYPH_SUBSTITUTION_PRESETS,
    GlyphSubstitutionConfig, GlyphSubstitutionDescriptor, GlyphSubstitutionLookup,
    GlyphSubstitutionPresetDescriptor, MAX_REPLACEMENT_GLYPHS, SUBSTITUTION_STEPS_PER_SECOND,
    apply_glyph_substitution, substitution_step,
};
pub use scanlines::{
    SCANLINES_DESCRIPTOR, SCANLINES_MAX_DPI_SCALE_PERCENT, SCANLINES_MAX_STRENGTH,
    SCANLINES_PRESETS, ScanlinesConfig, ScanlinesDescriptor, ScanlinesPresetDescriptor,
    apply_scanlines,
};
pub use vignette::{
    MAX_VIGNETTE_DIMENSION, MAX_VIGNETTE_PIXELS, VIGNETTE_BYTES_PER_PIXEL, VIGNETTE_DESCRIPTOR,
    VIGNETTE_GENTLE_STRENGTH, VIGNETTE_INNER_RADIUS, VIGNETTE_PRESETS, VignetteConfig,
    VignetteDescriptor, VignettePresetDescriptor, apply_vignette, apply_vignette_in_place,
};
