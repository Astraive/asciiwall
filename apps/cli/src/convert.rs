//! Shared headless density and structural conversion stages; decoding, font selection, terminal export, and publication stay at the caller boundary.

use std::num::NonZeroU32;

use ascii_convert::{
    AdjustmentSettings, ColorFitError, ColorFitStrategy, ContourOptions, ConversionSettings,
    DensityConversion, DensityConversionError, GlyphTable, GridSizing, LinearRgb,
    NormalizedRasterResources, Palette, PaletteDefinition, PaletteDistanceSpace, PaletteError,
    convert_contour, convert_density_detailed, convert_structural,
};
use ascii_core::{
    AsciiFrame, Budget, CancellationToken, Error, FrameMetadata, GlyphTableId, MalformedReason,
    RasterFrameView,
};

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

/// Converts a decoded raster with the shared bounded structural candidate matcher.
///
/// `colors` selects fixed monochrome colors; `None` requests the engine's original-color fit.
pub fn structural_density(
    input: RasterFrameView<'_>,
    glyphs: &GlyphTable,
    columns: NonZeroU32,
    colors: Option<(LinearRgb, LinearRgb)>,
    budget: &Budget,
    cancellation: &CancellationToken,
) -> Result<AsciiFrame, Error> {
    let metadata = FrameMetadata::new(GlyphTableId::new(*glyphs.fingerprint()), 0, 0, 0, 0);
    let sizing = GridSizing::columns(columns.get());
    let palette = if colors.is_none() {
        Some(
            Palette::new(
                PaletteDefinition::Original,
                PaletteDistanceSpace::LinearRgb,
                budget,
                cancellation,
            )
            .map_err(|error| match error {
                PaletteError::Core(error) => error,
                PaletteError::InvalidDefinition => {
                    Error::Malformed(MalformedReason::InvalidConfiguration)
                }
            })?,
        )
    } else {
        None
    };
    let (foreground, background) = colors.unwrap_or((LinearRgb::WHITE, LinearRgb::BLACK));
    let settings = ConversionSettings::new(sizing, metadata, cancellation, foreground, background)?;
    let settings = if let Some(palette) = palette.as_ref() {
        settings.with_color_fit(palette, ColorFitStrategy::TwoColorLeastSquares)
    } else {
        settings
    };
    convert_structural(input, glyphs, &settings, None, budget)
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

/// Matcher selected by the CLI; every mode runs in the shared engine.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum EngineMatcher {
    /// Coverage-density matching.
    Density,
    /// Bounded structural shortlist plus reconstruction reranking.
    Structural,
    /// Explicit contour mode with configured texture suppression (fixed colors only).
    Contour(ContourOptions),
}

/// Converts a decoded raster with any matcher plus validated artistic adjustments.
///
/// `colors` selects fixed monochrome colors; `None` requests the engine's original-color fit
/// (rejected for contour, which never fits palette colors). Identity adjustments are a no-op.
#[allow(clippy::too_many_arguments)]
pub fn engine_frame(
    input: RasterFrameView<'_>,
    glyphs: &GlyphTable,
    columns: NonZeroU32,
    matcher: EngineMatcher,
    colors: Option<(LinearRgb, LinearRgb)>,
    adjustments: AdjustmentSettings,
    budget: &Budget,
    resources: &NormalizedRasterResources,
    cancellation: &CancellationToken,
) -> Result<AsciiFrame, DensityConversionError> {
    let metadata = FrameMetadata::new(GlyphTableId::new(*glyphs.fingerprint()), 0, 0, 0, 0);
    let palette = if colors.is_none() {
        if matches!(matcher, EngineMatcher::Contour(_)) {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration).into());
        }
        Some(
            Palette::new(
                PaletteDefinition::Original,
                PaletteDistanceSpace::LinearRgb,
                budget,
                cancellation,
            )
            .map_err(|error| DensityConversionError::from(ColorFitError::from(error)))?,
        )
    } else {
        None
    };
    let (foreground, background) = colors.unwrap_or((LinearRgb::WHITE, LinearRgb::BLACK));
    let settings = ConversionSettings::new(
        GridSizing::columns(columns.get()),
        metadata,
        cancellation,
        foreground,
        background,
    )?
    .with_adjustments(adjustments)
    .map_err(|_| Error::Malformed(MalformedReason::InvalidConfiguration))?;
    let settings = match palette.as_ref() {
        Some(palette) => settings.with_color_fit(palette, ColorFitStrategy::TwoColorLeastSquares),
        None => settings,
    };
    match matcher {
        EngineMatcher::Density => {
            convert_density_detailed(input, glyphs, &settings, budget, resources)
                .map(DensityConversion::into_frame)
        }
        EngineMatcher::Structural => {
            Ok(convert_structural(input, glyphs, &settings, None, budget)?)
        }
        EngineMatcher::Contour(options) => {
            Ok(convert_contour(input, glyphs, &settings, options, budget)?.into_frame())
        }
    }
}
