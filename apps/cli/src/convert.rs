//! Shared headless density stage used by the CLI; decoding, font selection, terminal export, and publication stay at the caller boundary.

use std::num::NonZeroU32;

use ascii_convert::{
    ConversionSettings, DensityConversion, DensityConversionError, GlyphTable, GridSizing,
    LinearRgb, NormalizedRasterResources, convert_density_detailed,
};
use ascii_core::{Budget, CancellationToken, FrameMetadata, GlyphTableId, RasterFrameView};

/// Converts a decoded raster using an already-measured glyph table and the shared density engine.
///
/// The caller owns decoding, font selection/table construction, output encoding, and publication,
/// and supplies the bounded raster-resource owner for normalization.
/// This stage is deliberately monochrome: the shared density engine currently stores a fixed
/// foreground and background in every cell, not sampled source colors.
pub fn monochrome_density(
    input: RasterFrameView<'_>,
    glyphs: &GlyphTable,
    columns: NonZeroU32,
    budget: &Budget,
    resources: &NormalizedRasterResources,
    cancellation: &CancellationToken,
) -> Result<DensityConversion, DensityConversionError> {
    monochrome_density_with_colors(
        input,
        glyphs,
        columns,
        (LinearRgb::WHITE, LinearRgb::BLACK),
        budget,
        resources,
        cancellation,
    )
}

/// Converts a decoded raster using an explicit foreground/background color pair.
pub fn monochrome_density_with_colors(
    input: RasterFrameView<'_>,
    glyphs: &GlyphTable,
    columns: NonZeroU32,
    colors: (LinearRgb, LinearRgb),
    budget: &Budget,
    resources: &NormalizedRasterResources,
    cancellation: &CancellationToken,
) -> Result<DensityConversion, DensityConversionError> {
    let metadata = FrameMetadata::new(GlyphTableId::new(*glyphs.fingerprint()), 0, 0, 0, 0);
    let settings = ConversionSettings::new(
        GridSizing::columns(columns.get()),
        metadata,
        cancellation,
        colors.0,
        colors.1,
    )?;
    convert_density_detailed(input, glyphs, &settings, budget, resources)
}
