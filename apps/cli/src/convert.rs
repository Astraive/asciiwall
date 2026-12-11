//! Shared headless density stage used by the CLI; decoding, font selection, terminal export, and publication stay at the caller boundary.

use std::num::NonZeroU32;

use ascii_convert::{
    ColorFitError, ColorFitStrategy, ConversionSettings, DensityConversion, DensityConversionError,
    GlyphTable, GridSizing, LinearRgb, NormalizedRasterResources, Palette, PaletteDefinition,
    PaletteDistanceSpace, convert_density_detailed,
};
use ascii_core::{Budget, CancellationToken, FrameMetadata, GlyphTableId, RasterFrameView};

/// Converts a decoded raster through the shared original-color density fit.
///
/// The engine samples and fits each glyph candidate against source colors; the CLI does not
/// introduce a separate color-matching algorithm.
pub fn source_color_density(
    input: RasterFrameView<'_>,
    glyphs: &GlyphTable,
    columns: NonZeroU32,
    budget: &Budget,
    resources: &NormalizedRasterResources,
    cancellation: &CancellationToken,
) -> Result<DensityConversion, DensityConversionError> {
    let metadata = FrameMetadata::new(GlyphTableId::new(*glyphs.fingerprint()), 0, 0, 0, 0);
    let palette = Palette::new(
        PaletteDefinition::Original,
        PaletteDistanceSpace::LinearRgb,
        budget,
        cancellation,
    )
    .map_err(|error| DensityConversionError::from(ColorFitError::from(error)))?;
    let settings = ConversionSettings::new(
        GridSizing::columns(columns.get()),
        metadata,
        cancellation,
        LinearRgb::WHITE,
        LinearRgb::BLACK,
    )?
    .with_color_fit(&palette, ColorFitStrategy::TwoColorLeastSquares);
    convert_density_detailed(input, glyphs, &settings, budget, resources)
}

/// Converts a decoded raster using an already-measured glyph table and the shared density engine.
///
/// The caller owns decoding, font selection/table construction, output encoding, and publication,
/// and supplies the bounded raster-resource owner for normalization.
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
