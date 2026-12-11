//! Bounded CPU density conversion, font rasterization, immutable glyph-table primitives, shared geometry, color normalization, and alpha compositing.

mod color;
mod density;
mod font;
mod font_preflight;
mod glyphs;

mod sampling;
mod structural;

pub use color::{
    Alpha, ColorNormalizationError, ColorNormalizationWarning, EncodedOutputColor, EncodedSrgb,
    InvalidColorSample, LinearPremultipliedRgba, LinearRgb, Luminance, NormalizedRaster,
    NormalizedRasterResources, OutputEncoding, SRGB_DECODE_BREAKPOINT, SRGB_ENCODE_BREAKPOINT,
    SRGB_TRANSFER_CONTINUITY_TOLERANCE, UnsupportedColorReason, decode_srgb, encode_output,
    encode_srgb, normalize_raster,
};
pub use density::{
    ConversionSettings, DensityConversion, DensityConversionError, GridSizing, convert_density,
    convert_density_detailed, preflight_sampling,
};
pub use font::{
    GlyphConfig, GlyphRecord, GlyphRepertoire, GlyphTable, build_glyph_table,
    is_supported_single_cell_scalar,
};
pub use glyphs::{Centroid, EdgeOrientation, GlyphBounds, GlyphMetrics, GradientDescriptor};
pub use sampling::{
    CropRect, FitMode, FitTransform, PatchDescriptors, PatchDimensions, QualityPatches,
    SamplingFilter, SamplingIdentity, SamplingOptions, SamplingPreflight, SamplingRect,
};
pub use structural::{
    MAX_STRUCTURAL_CANDIDATES, ShortlistOptions, StructuralCandidate, StructuralDescriptor,
    StructuralIdentity, StructuralScratch, StructuralShortlist, StructuralWeights,
};
