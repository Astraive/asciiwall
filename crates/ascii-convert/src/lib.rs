//! Bounded CPU density conversion, font rasterization, immutable glyph-table primitives, shared geometry, color normalization, and alpha compositing.

mod adjustments;
mod builtin_font;
mod color;
mod color_fit;
mod contour;
mod density;
mod dither;
mod fitted;
mod font;
mod font_portability;
mod font_preflight;
mod glyphs;
mod palette;
mod pipeline;

mod sampling;
mod structural;
mod temporal;
mod worker;

pub use adjustments::{
    ADJUSTMENT_ALGORITHM_VERSION, AdjustmentError, AdjustmentIdentity, AdjustmentSettings,
    ArtisticAdjustments, EdgeSettings, adjustment_invalidation, apply_adjustments,
};
pub use builtin_font::{
    BUILTIN_MONO_DESIGN_VERSION, BUILTIN_MONO_FACE, BUILTIN_MONO_LICENSE,
    build_builtin_glyph_table, builtin_mono_covers,
};
pub use color::{
    Alpha, ColorNormalizationError, ColorNormalizationWarning, EncodedOutputColor, EncodedSrgb,
    InvalidColorSample, LinearPremultipliedRgba, LinearRgb, Luminance, NormalizedRaster,
    NormalizedRasterResources, OutputEncoding, SRGB_DECODE_BREAKPOINT, SRGB_ENCODE_BREAKPOINT,
    SRGB_TRANSFER_CONTINUITY_TOLERANCE, UnsupportedColorReason, decode_srgb, encode_output,
    encode_srgb, normalize_raster,
};
pub use color_fit::{
    COLOR_FIT_ALGORITHM_VERSION, ColorFit, ColorFitError, ColorFitStrategy, MAX_COLOR_FIT_SAMPLES,
    MAX_COLOR_FIT_WORK_UNITS, estimate_color_fit_work, fit_color_patch,
};
pub use contour::{ContourConversion, ContourIdentity, ContourOptions, convert_contour};
pub use density::{
    ConversionSettings, DensityConversion, DensityConversionError, GridSizing, convert_density,
    convert_density_detailed, convert_structural, match_coverage, preflight_sampling,
};
pub use dither::{
    DitherCacheIdentity, DitherMode, ErrorDiffusionKernel, MAX_DITHER_WORK_UNITS, OrderedPattern,
};
pub use font::{
    GlyphConfig, GlyphPreview, GlyphPreviewStatus, GlyphRecord, GlyphRepertoire,
    GlyphRepertoirePreset, GlyphTable, MAX_INSPECTED_ENTRIES, RepertoireEntryReport,
    build_glyph_preview, build_glyph_table, inspect_repertoire, is_supported_single_cell_scalar,
    measure_cell_width,
};
pub use font_portability::{
    ExportAlternative, ExportIssue, ExportIssueKind, FontChangeMode, FontChangePlan,
    FontDependency, FontLicense, FontProfile, FontSource, PortableFontReceipt, ReceiptEntry,
    RedistributionPermission, ReplacementRejection, STYLISTIC_REUSE_LABEL, plan_font_change,
    plan_portable_export, validate_replacement,
};
pub use glyphs::{
    Centroid, EdgeOrientation, GlyphBounds, GlyphCellClassification, GlyphMetrics,
    GradientDescriptor,
};
pub use palette::{
    GradientStop, MAX_GRADIENT_STOPS, MAX_PALETTE_COLORS, MAX_PALETTE_PAIR_RESOLUTION_WORK_UNITS,
    MAX_PALETTE_RESOLUTION_WORK_UNITS, PALETTE_ALGORITHM_VERSION, Palette, PaletteColor,
    PaletteColorPair, PaletteDefinition, PaletteDistanceSpace, PaletteError, PaletteKind,
};
pub use pipeline::{
    ConversionPipeline, DecodedRaster, MatcherMode, PIPELINE_CACHE_VERSION, PipelineError,
    PipelineOutput, PipelineRequest, PipelineStats, PostRenderTint, SourceKey, StageReport,
};
pub use sampling::{
    CropRect, FitMode, FitTransform, GridMapping, PatchDescriptors, PatchDimensions, PointerTarget,
    QualityPatches, SamplingFilter, SamplingIdentity, SamplingOptions, SamplingPreflight,
    SamplingRect,
};
pub use structural::{
    MAX_STRUCTURAL_CANDIDATES, ReconstructionWeights, ShortlistOptions, StructuralCandidate,
    StructuralDescriptor, StructuralIdentity, StructuralScratch, StructuralShortlist,
    StructuralWeights,
};
pub use temporal::{
    MAX_TEMPORAL_CELLS, MAX_TEMPORAL_HISTORY_GAP_NS, MAX_TEMPORAL_WORK_UNITS,
    TEMPORAL_HYSTERESIS_RAMP_NS, TemporalCandidate, TemporalFrameContext, TemporalOptions,
    TemporalReset, TemporalScratch, TemporalStructuralConverter, TemporalStructuralFrame,
};
pub use worker::{
    ConversionWorkerPool, GenerationController, MAX_CONVERSION_WORKERS, MAX_TILE_ROWS,
    WorkerConversion, WorkerOptions, convert_density_workers,
};
