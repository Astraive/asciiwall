//! Bounded, deterministic CPU density matching over a shared fitted raster transform.
//!
//! Column sizing preserves source aspect after correcting for glyph-cell geometry and rounds
//! positive half rows upward. Fixed pixel surfaces use floor division; right and bottom leftovers
//! remain outside the output grid. Sampling uses the shared box/nearest policy after orientation,
//! transfer, and alpha normalization and before any artistic adjustment.

use core::fmt;

use ascii_core::{
    AsciiCell, AsciiFrame, Budget, BudgetKind, CancellationToken, Error, FrameMetadata,
    GlyphTableId, GridBudget, GridSize, MalformedReason, RasterFrameView, UnsupportedReason,
    validate_grid_budget,
};

use crate::adjustments::{AdjustmentError, AdjustmentIdentity, AdjustmentSettings};
use crate::color::{
    ColorNormalizationError, ColorNormalizationWarning, LinearRgb, NormalizedRaster,
    NormalizedRasterResources, OutputEncoding, encode_output,
};
use crate::color_fit::{ColorFitError, ColorFitStrategy, estimate_color_fit_work, fit_color_patch};
use crate::dither::{DitherCacheIdentity, DitherMode, DitherState, cache_identity, estimate_work};
use crate::fitted::{
    adjust_fitted, adjusted_pass_settings, adjustment_cost, fit_raster, fitted_cost, fitted_lattice,
};
use crate::font::GlyphTable;
use crate::palette::{Palette, PaletteError, PaletteKind};
#[cfg(test)]
use crate::sampling::SampleCancellationPoll;
use crate::sampling::{
    ConversionSource, FitMode, FitTransform, GridMapping, PatchDimensions, QualityPatches,
    SamplingError, SamplingIdentity, SamplingOptions, SamplingPlan, SamplingPreflight,
    prepare_sampling,
};
use crate::structural::{
    MAX_STRUCTURAL_CANDIDATES, ReconstructionInput, ReconstructionWeights, ShortlistOptions,
    StructuralDescriptor, StructuralScratch, StructuralWeights, rerank_candidates,
    shortlist_grid_work_bound,
};
use crate::temporal::TemporalPass;
const CANCELLATION_CELL_INTERVAL: usize = 32;
const CANCELLATION_GLYPH_INTERVAL: usize = 64;

/// How an output cell grid is sized before density matching.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GridSizing {
    /// Preserve the complete input raster's aspect at the requested number of columns.
    Columns(u32),
    /// Bound the grid to a pixel surface; leftover pixels at the right and bottom are unused.
    FixedPixelSurface { width: u32, height: u32 },
}

impl GridSizing {
    /// Creates a column-count sizing request. A zero count is rejected by
    /// [`ConversionSettings::new`] and [`Self::resolve`].
    #[must_use]
    pub const fn columns(columns: u32) -> Self {
        Self::Columns(columns)
    }

    /// Creates a fixed pixel-surface sizing request. Zero dimensions are rejected by
    /// [`ConversionSettings::new`] and [`Self::resolve`].
    #[must_use]
    pub const fn fixed_pixel_surface(width: u32, height: u32) -> Self {
        Self::FixedPixelSurface { width, height }
    }

    /// Returns the requested column count for column sizing, if applicable.
    #[must_use]
    pub const fn column_count(self) -> Option<u32> {
        match self {
            Self::Columns(columns) => Some(columns),
            Self::FixedPixelSurface { .. } => None,
        }
    }

    /// Returns the fixed pixel-surface dimensions for fixed-surface sizing, if applicable.
    #[must_use]
    pub const fn pixel_surface(self) -> Option<(u32, u32)> {
        match self {
            Self::Columns(_) => None,
            Self::FixedPixelSurface { width, height } => Some((width, height)),
        }
    }

    /// Resolves the output grid using raster dimensions and measured glyph-cell dimensions.
    ///
    /// Column mode computes
    /// `round(columns * source_height / source_width * cell_width / cell_height)` using exact
    /// integer arithmetic and nearest-integer rounding, with half rows rounded upward. A rounded
    /// zero-row grid is rejected rather than silently expanded. Fixed-surface mode floors each
    /// surface dimension by the corresponding cell dimension.
    pub fn resolve(
        self,
        source_width: u32,
        source_height: u32,
        cell_width: u32,
        cell_height: u32,
    ) -> Result<GridSize, Error> {
        if source_width == 0 || source_height == 0 || cell_width == 0 || cell_height == 0 {
            return Err(Error::Malformed(MalformedReason::EmptyDimensions));
        }

        let size = match self {
            Self::Columns(columns) => {
                if columns == 0 {
                    return Err(Error::Malformed(MalformedReason::EmptyDimensions));
                }
                let numerator = u128::from(columns)
                    .checked_mul(u128::from(source_height))
                    .and_then(|value| value.checked_mul(u128::from(cell_width)))
                    .ok_or(Error::SizeOverflow)?;
                let denominator = u128::from(source_width)
                    .checked_mul(u128::from(cell_height))
                    .ok_or(Error::SizeOverflow)?;
                let whole_rows = numerator / denominator;
                let remainder = numerator % denominator;
                let half_up_threshold = denominator / 2 + denominator % 2;
                let rounded_rows = whole_rows
                    .checked_add(if remainder >= half_up_threshold { 1 } else { 0 })
                    .ok_or(Error::SizeOverflow)?;
                let rows = u32::try_from(rounded_rows).map_err(|_| Error::SizeOverflow)?;
                GridSize::new(columns, rows)
            }
            Self::FixedPixelSurface { width, height } => {
                GridSize::new(width / cell_width, height / cell_height)
            }
        };

        if size.is_empty() {
            return Err(Error::Malformed(MalformedReason::EmptyDimensions));
        }
        Ok(size)
    }
    pub(crate) fn resolve_for_sampling(
        self,
        source_width: u32,
        source_height: u32,
        cell_width: u32,
        cell_height: u32,
        sampling: SamplingOptions,
    ) -> Result<GridSize, Error> {
        let (Self::Columns(columns), FitMode::CustomCrop(crop)) = (self, sampling.fit()) else {
            return self.resolve(source_width, source_height, cell_width, cell_height);
        };
        if source_width == 0
            || source_height == 0
            || cell_width == 0
            || cell_height == 0
            || columns == 0
        {
            return Err(Error::Malformed(MalformedReason::EmptyDimensions));
        }
        let rows = f64::from(columns)
            * f64::from(source_height)
            * (crop.bottom() - crop.top())
            * f64::from(cell_width)
            / (f64::from(source_width) * (crop.right() - crop.left()) * f64::from(cell_height));
        if !rows.is_finite() {
            return Err(Error::SizeOverflow);
        }
        let rounded_rows = rows.round();
        if rounded_rows > f64::from(u32::MAX) {
            return Err(Error::SizeOverflow);
        }
        let rows = u32::try_from(rounded_rows as u64).map_err(|_| Error::SizeOverflow)?;
        let size = GridSize::new(columns, rows);
        if size.is_empty() {
            return Err(Error::Malformed(MalformedReason::EmptyDimensions));
        }
        Ok(size)
    }

    /// Returns right and bottom leftover pixels for a fixed surface, if cell dimensions are valid.
    #[must_use]
    pub const fn fixed_surface_leftovers(
        self,
        cell_width: u32,
        cell_height: u32,
    ) -> Option<(u32, u32)> {
        match self {
            Self::Columns(_) => None,
            Self::FixedPixelSurface { width, height } if cell_width != 0 && cell_height != 0 => {
                Some((width % cell_width, height % cell_height))
            }
            Self::FixedPixelSurface { .. } => None,
        }
    }

    fn is_nonempty(self) -> bool {
        match self {
            Self::Columns(columns) => columns != 0,
            Self::FixedPixelSurface { width, height } => width != 0 && height != 0,
        }
    }
}

/// Validated identity, sizing, sampling, reconstruction, dither, cancellation, and luminance-polarity
/// settings.
#[derive(Clone, Copy, Debug)]
pub struct ConversionSettings<'a> {
    sizing: GridSizing,
    metadata: FrameMetadata,
    cancellation: &'a CancellationToken,
    foreground: LinearRgb,
    background: LinearRgb,
    color_fit: Option<(&'a Palette, ColorFitStrategy)>,
    sampling: SamplingOptions,
    reconstruction_weights: ReconstructionWeights,
    dither: DitherMode,
    adjustments: Option<AdjustmentSettings>,
}

impl<'a> ConversionSettings<'a> {
    /// Creates settings after validating nonempty sizing and foreground/background colors that
    /// remain distinguishable after sRGB8 encoding.
    pub fn new(
        sizing: GridSizing,
        metadata: FrameMetadata,
        cancellation: &'a CancellationToken,
        foreground: LinearRgb,
        background: LinearRgb,
    ) -> Result<Self, Error> {
        let foreground_srgb8 = encode_output(foreground, OutputEncoding::Srgb8).channels();
        let background_srgb8 = encode_output(background, OutputEncoding::Srgb8).channels();
        if !sizing.is_nonempty()
            || foreground.luminance().value() == background.luminance().value()
            || foreground_srgb8 == background_srgb8
        {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }

        Ok(Self {
            sizing,
            metadata,
            cancellation,
            foreground,
            background,
            color_fit: None,
            sampling: SamplingOptions::default(),
            dither: DitherMode::Off,
            reconstruction_weights: ReconstructionWeights::new(0.70, 0.20, 0.05, 0.05)?,
            adjustments: None,
        })
    }

    /// Applies validated artistic adjustments between fit/resampling and quantization.
    ///
    /// Settings are validated before any work. Identity settings (and a zero edge gain) are stored
    /// as `None`, so the conversion stays bit-for-bit identical to a conversion without them.
    /// Non-identity settings run the staged fitted-raster path documented in
    /// `docs/engine/color-and-image-processing.md`.
    pub fn with_adjustments(
        mut self,
        adjustments: AdjustmentSettings,
    ) -> Result<Self, AdjustmentError> {
        let adjustments = adjustments.validate()?;
        self.adjustments = (!adjustments.is_identity()).then_some(adjustments);
        Ok(self)
    }

    /// Returns the configured non-identity artistic adjustments, if any.
    #[must_use]
    pub const fn adjustments(self) -> Option<AdjustmentSettings> {
        self.adjustments
    }

    pub(crate) const fn without_adjustments(mut self) -> Self {
        self.adjustments = None;
        self
    }

    pub(crate) const fn with_sizing(mut self, sizing: GridSizing) -> Self {
        self.sizing = sizing;
        self
    }

    pub(crate) const fn color_fit(self) -> Option<(&'a Palette, ColorFitStrategy)> {
        self.color_fit
    }

    /// Enables candidate-specific reconstruction against this validated palette.
    ///
    /// Each glyph candidate is fit and scored with its own palette-resolved foreground/background
    /// colors; the selected explicit colors are written directly into output cells.
    #[must_use]
    pub const fn with_color_fit(
        mut self,
        palette: &'a Palette,
        strategy: ColorFitStrategy,
    ) -> Self {
        self.color_fit = Some((palette, strategy));
        self
    }

    /// Selects the shared fit, filter, and optional retained patch policy.
    #[must_use]
    pub const fn with_sampling(mut self, sampling: SamplingOptions) -> Self {
        self.sampling = sampling;
        self
    }

    pub(crate) const fn color_fit_enabled(self) -> bool {
        self.color_fit.is_some()
    }

    /// Selects the finite weighted objective used when reranking structural candidates.
    #[must_use]
    pub const fn with_reconstruction_weights(mut self, weights: ReconstructionWeights) -> Self {
        self.reconstruction_weights = weights;
        self
    }

    /// Returns the reconstruction weights used for structural candidate matching.
    #[must_use]
    pub const fn reconstruction_weights(self) -> ReconstructionWeights {
        self.reconstruction_weights
    }

    /// Selects deterministic density-coverage quantization. Dithering is not applied to
    /// candidate-specific color fitting or structural reranking; such combinations are rejected.
    #[must_use]
    pub const fn with_dither(mut self, dither: DitherMode) -> Self {
        self.dither = dither;
        self
    }

    /// Returns the configured density-coverage quantization policy.
    #[must_use]
    pub const fn dither(self) -> DitherMode {
        self.dither
    }

    /// Returns the fit, filter, and optional retained patch policy.
    #[must_use]
    pub const fn sampling(self) -> SamplingOptions {
        self.sampling
    }

    /// Returns the configured grid-sizing policy.
    #[must_use]
    pub const fn sizing(self) -> GridSizing {
        self.sizing
    }

    /// Returns the exact caller-supplied source metadata.
    #[must_use]
    pub const fn metadata(self) -> FrameMetadata {
        self.metadata
    }

    /// Returns the cancellation token shared with this operation.
    #[must_use]
    pub const fn cancellation(self) -> &'a CancellationToken {
        self.cancellation
    }

    /// Returns the opaque linear-light foreground color.
    #[must_use]
    pub const fn foreground(self) -> LinearRgb {
        self.foreground
    }

    /// Returns the opaque linear-light background color.
    #[must_use]
    pub const fn background(self) -> LinearRgb {
        self.background
    }

    pub(crate) fn palette_storage_bytes(&self) -> Result<u64, Error> {
        self.color_fit
            .map_or(Ok(0), |(palette, _)| palette.retained_storage_bytes())
    }
}

/// A density conversion failure, retaining the original core or color-normalization error.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DensityConversionError {
    /// Grid, budget, allocation, cancellation, identity, or frame validation failed.
    Core(Error),
    /// Raster normalization failed; nested raster, HDR, and invalid-sample distinctions remain
    /// available in the original normalization error.
    ColorNormalization(ColorNormalizationError),
    /// Candidate-specific palette validation, fit, or budget failure.
    ColorFit(ColorFitError),
}

impl fmt::Display for DensityConversionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Core(error) => write!(formatter, "density conversion failed: {error}"),
            Self::ColorNormalization(error) => {
                write!(
                    formatter,
                    "density conversion color normalization failed: {error}"
                )
            }
            Self::ColorFit(error) => {
                write!(formatter, "density conversion color fit failed: {error}")
            }
        }
    }
}

impl std::error::Error for DensityConversionError {}

impl From<Error> for DensityConversionError {
    fn from(error: Error) -> Self {
        Self::Core(error)
    }
}

impl From<ColorNormalizationError> for DensityConversionError {
    fn from(error: ColorNormalizationError) -> Self {
        Self::ColorNormalization(error)
    }
}
impl From<ColorFitError> for DensityConversionError {
    fn from(error: ColorFitError) -> Self {
        Self::ColorFit(error)
    }
}

impl From<SamplingError> for DensityConversionError {
    fn from(error: SamplingError) -> Self {
        match error {
            SamplingError::Core(error) => Self::Core(error),
            SamplingError::ColorNormalization(error) => Self::ColorNormalization(error),
        }
    }
}

impl DensityConversionError {
    pub(crate) fn into_core(self) -> Error {
        match self {
            Self::Core(error)
            | Self::ColorNormalization(ColorNormalizationError::Raster(error)) => error,
            Self::ColorNormalization(ColorNormalizationError::UnsupportedColor(_)) => {
                Error::Unsupported(UnsupportedReason::ColorDescription)
            }
            Self::ColorNormalization(ColorNormalizationError::InvalidSample(_)) => {
                Error::Malformed(MalformedReason::InvalidConfiguration)
            }
            Self::ColorFit(ColorFitError::Core(error))
            | Self::ColorFit(ColorFitError::Palette(PaletteError::Core(error))) => error,
            Self::ColorFit(ColorFitError::InvalidPatch)
            | Self::ColorFit(ColorFitError::Palette(PaletteError::InvalidDefinition)) => {
                Error::Malformed(MalformedReason::InvalidConfiguration)
            }
        }
    }
}
/// The complete result of one density conversion.
///
/// The transform is the exact mapping used to produce `frame`; optional quality patches contain
/// row-major per-cell linear-luminance samples and finite-difference descriptors.
#[derive(Debug, PartialEq)]
pub struct DensityConversion {
    frame: AsciiFrame,
    transform: FitTransform,
    patches: Option<QualityPatches>,
    sampling_identity: SamplingIdentity,
    dither_cache_identity: DitherCacheIdentity,
    normalization_warning: Option<ColorNormalizationWarning>,
    palette_kind: Option<PaletteKind>,
    palette_cache_identity: Option<[u8; 32]>,
    color_fit_strategy: Option<ColorFitStrategy>,
    terminal_appearance_notice: Option<&'static str>,
    adjustment_identity: Option<AdjustmentIdentity>,
    grid_mapping: GridMapping,
}

impl DensityConversion {
    /// Returns the preview/pointer mapping bound to this frame's grid and sampling transform.
    #[must_use]
    pub const fn grid_mapping(&self) -> GridMapping {
        self.grid_mapping
    }

    /// Returns the identity of the artistic adjustments applied before quantization, if any.
    #[must_use]
    pub const fn adjustment_identity(&self) -> Option<AdjustmentIdentity> {
        self.adjustment_identity
    }

    /// Returns the converted ASCII frame with the caller's original metadata.
    #[must_use]
    pub const fn frame(&self) -> &AsciiFrame {
        &self.frame
    }

    /// Returns the shared source/display transform used for sampling this frame.
    #[must_use]
    pub const fn transform(&self) -> FitTransform {
        self.transform
    }

    /// Returns optional bounded quality patches in output-cell row-major order.
    #[must_use]
    pub const fn patches(&self) -> Option<&QualityPatches> {
        self.patches.as_ref()
    }

    /// Returns the stable identity of the resolved sampling geometry and policy.
    #[must_use]
    pub const fn sampling_identity(&self) -> SamplingIdentity {
        self.sampling_identity
    }

    /// Returns the stable cache identity of mode, kernel/pattern, and ordered phase seed.
    #[must_use]
    pub const fn dither_cache_identity(&self) -> DitherCacheIdentity {
        self.dither_cache_identity
    }

    /// Returns any warning emitted when unknown input color metadata was assumed to be sRGB.
    #[must_use]
    pub const fn normalization_warning(&self) -> Option<ColorNormalizationWarning> {
        self.normalization_warning
    }

    /// Returns the palette mode used for fitting, if enabled.
    #[must_use]
    pub const fn palette_kind(&self) -> Option<PaletteKind> {
        self.palette_kind
    }

    /// Returns the stable identity of the palette contents and matching semantics.
    #[must_use]
    pub const fn palette_cache_identity(&self) -> Option<[u8; 32]> {
        self.palette_cache_identity
    }

    /// Returns the candidate-specific color-fitting strategy, if enabled.
    #[must_use]
    pub const fn color_fit_strategy(&self) -> Option<ColorFitStrategy> {
        self.color_fit_strategy
    }

    /// Returns the ANSI terminal-appearance caveat for ANSI palette output.
    #[must_use]
    pub const fn terminal_appearance_notice(&self) -> Option<&'static str> {
        self.terminal_appearance_notice
    }

    /// Consumes the result and returns its converted frame.
    #[must_use]
    pub fn into_frame(self) -> AsciiFrame {
        self.frame
    }

    pub(crate) fn into_contour_parts(
        self,
    ) -> (AsciiFrame, Option<QualityPatches>, SamplingIdentity) {
        (self.frame, self.patches, self.sampling_identity)
    }
}

/// Converts a raster into the caller-owned ASCII frame without desktop or GPU dependencies.
///
/// Use [`convert_density_detailed`] when the caller also needs the exact sampling transform,
/// retained quality patches, a normalization warning, or a more specific color-normalization failure.
/// Pass a shared [`NormalizedRasterResources`] owner to cap normalized output retained by concurrent
/// conversions; the per-operation [`Budget`] remains a separate ceiling.
pub fn convert_density(
    input: RasterFrameView<'_>,
    glyphs: &GlyphTable,
    settings: &ConversionSettings<'_>,
    budget: &Budget,
    resources: &NormalizedRasterResources,
) -> Result<AsciiFrame, Error> {
    convert_density_detailed(input, glyphs, settings, budget, resources)
        .map(DensityConversion::into_frame)
        .map_err(DensityConversionError::into_core)
}

/// Preflights density sampling for a conversion cache lookup without reading raster pixels,
/// reserving normalized-raster resources, or allocating output.
///
/// This performs the same early validation as [`convert_density_detailed`]: cancellation, glyph
/// table identity, raster metadata and row-stride arithmetic, grid and fit geometry, and the
/// per-operation frame-byte, aggregate raster-byte, and work budgets. Success does not validate
/// backing length or sample contents, acquire shared resources, or guarantee conversion can
/// complete. The result supplies only the sampling component of a cache key.
pub fn preflight_sampling(
    input: RasterFrameView<'_>,
    glyphs: &GlyphTable,
    settings: &ConversionSettings<'_>,
    budget: &Budget,
) -> Result<SamplingPreflight, DensityConversionError> {
    let (sampling, _, _, _) =
        prepare_density_sampling(&ConversionSource::View(input), glyphs, *settings, budget)?;
    Ok(*sampling.preflight())
}

/// Converts a raster by shortlist screening followed by explicit glyph-mask reconstruction.
///
/// Sampling, normalization, patch storage, candidate shortlist, and output allocation share the
/// same `Budget` and cancellation token. With palette fitting enabled, each shortlisted glyph is
/// fit and scored with its own resolved foreground/background colors before reranking.
pub fn convert_structural(
    input: RasterFrameView<'_>,
    glyphs: &GlyphTable,
    settings: &ConversionSettings<'_>,
    previous: Option<&AsciiFrame>,
    budget: &Budget,
) -> Result<AsciiFrame, Error> {
    convert_structural_source(
        ConversionSource::View(input),
        glyphs,
        settings,
        previous,
        budget,
    )
}

pub(crate) fn convert_structural_source(
    input: ConversionSource<'_>,
    glyphs: &GlyphTable,
    settings: &ConversionSettings<'_>,
    previous: Option<&AsciiFrame>,
    budget: &Budget,
) -> Result<AsciiFrame, Error> {
    convert_structural_impl(input, glyphs, settings, previous, None, budget)
}

/// Structural conversion that also records, per cell, the independent winner, the retained
/// previous glyph scored under the current frame, and a local motion estimate. The returned frame
/// holds the independent winners; the temporal stabilizer selects the published glyphs.
pub(crate) fn convert_structural_temporal(
    input: ConversionSource<'_>,
    glyphs: &GlyphTable,
    settings: &ConversionSettings<'_>,
    pass: &mut TemporalPass<'_>,
    budget: &Budget,
) -> Result<AsciiFrame, Error> {
    convert_structural_impl(input, glyphs, settings, None, Some(pass), budget)
}

fn convert_structural_impl(
    input: ConversionSource<'_>,
    glyphs: &GlyphTable,
    settings: &ConversionSettings<'_>,
    previous: Option<&AsciiFrame>,
    mut temporal: Option<&mut TemporalPass<'_>>,
    budget: &Budget,
) -> Result<AsciiFrame, Error> {
    let settings = *settings;
    if settings.dither != DitherMode::Off {
        return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
    }
    if let Some(adjustments) = settings.adjustments {
        let resources = NormalizedRasterResources::new(budget.max_raster_bytes());
        let adjusted = prepare_adjusted_source(
            input,
            glyphs,
            settings,
            adjustments,
            None,
            true,
            budget,
            &resources,
        )
        .map_err(DensityConversionError::into_core)?;
        let grid = adjusted.plan.preflight().grid_size();
        let pass =
            adjusted_pass_settings(settings, grid, glyphs.cell_width(), glyphs.cell_height())?;
        return convert_structural_impl(
            ConversionSource::Normalized(&adjusted.raster),
            glyphs,
            &pass,
            previous,
            temporal,
            &adjusted.remaining,
        );
    }
    if settings.cancellation.is_cancelled() {
        return Err(Error::Cancelled);
    }
    if settings.metadata.glyph_table_id() != GlyphTableId::new(*glyphs.fingerprint()) {
        return Err(Error::Malformed(MalformedReason::GlyphTableMismatch));
    }
    if glyphs.glyphs().is_empty() {
        return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
    }
    if let Some(previous) = previous
        && previous.metadata().glyph_table_id() != settings.metadata.glyph_table_id()
    {
        return Err(Error::Malformed(MalformedReason::GlyphTableMismatch));
    }

    let patch_dimensions = PatchDimensions::new(glyphs.cell_width(), glyphs.cell_height())?;
    let sampling = SamplingOptions::new(
        settings.sampling.fit(),
        settings.sampling.filter(),
        Some(patch_dimensions),
    );
    let mut structural_settings = settings.with_sampling(sampling);
    structural_settings.color_fit = None;
    let resources = NormalizedRasterResources::new(budget.max_raster_bytes());
    let bytes_per_pixel = input
        .preflight()
        .map_err(|error| DensityConversionError::from(error).into_core())?;
    let size = settings.sizing.resolve_for_sampling(
        input.width(),
        input.height(),
        glyphs.cell_width(),
        glyphs.cell_height(),
        sampling,
    )?;
    let grid_budget = validate_grid_budget(size, budget, settings.cancellation)?;
    let cell_count = grid_budget.cell_count_usize();
    if previous.is_some_and(|frame| frame.size() != size) {
        return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
    }
    let candidate_count = glyphs.glyphs().len().min(64).min(MAX_STRUCTURAL_CANDIDATES);
    let glyph_count = u32::try_from(glyphs.glyphs().len()).map_err(|_| Error::SizeOverflow)?;
    let shortlist_options =
        ShortlistOptions::new(candidate_count, StructuralWeights::new(0.34, 0.33, 0.33)?)?;
    let foreground_luminance = settings.foreground.luminance().value();
    let background_luminance = settings.background.luminance().value();
    let sample_count =
        usize::try_from(patch_dimensions.sample_count()).map_err(|_| Error::SizeOverflow)?;
    let sample_count_u64 = u64::try_from(sample_count).map_err(|_| Error::SizeOverflow)?;
    let fit_work_per_candidate = settings
        .color_fit
        .map(|(palette, strategy)| estimate_color_fit_work(sample_count, palette, strategy))
        .transpose()
        .map_err(|error| DensityConversionError::ColorFit(error).into_core())?
        .unwrap_or(0);
    if fit_work_per_candidate > crate::color_fit::MAX_COLOR_FIT_WORK_UNITS {
        return Err(
            DensityConversionError::ColorFit(ColorFitError::Core(Error::BudgetExceeded(
                BudgetKind::WorkUnits,
            )))
            .into_core(),
        );
    }
    let palette_storage_bytes = settings
        .color_fit
        .map(|(palette, _)| palette.retained_storage_bytes())
        .transpose()?
        .unwrap_or(0);
    let rerank_work = sample_count_u64
        .checked_mul(4)
        .and_then(|work| work.checked_add(fit_work_per_candidate))
        .and_then(|work| work.checked_mul(u64::try_from(candidate_count).ok()?))
        .and_then(|work| work.checked_mul(grid_budget.cell_count()))
        .ok_or(Error::SizeOverflow)?;
    let shortlist_work = shortlist_grid_work_bound(
        glyphs.glyphs().len(),
        candidate_count,
        patch_dimensions,
        grid_budget.cell_count(),
    )?;
    let structural_matching_work = rerank_work
        .checked_add(shortlist_work)
        .ok_or(Error::SizeOverflow)?;
    let scratch_minimum_bytes =
        StructuralScratch::candidate_storage_minimum_bytes(candidate_count)?;
    let mut scratch = StructuralScratch::default();
    let structural_sampling = prepare_sampling(
        &input,
        bytes_per_pixel,
        size,
        glyphs.cell_width(),
        glyphs.cell_height(),
        sampling,
        structural_matching_work,
        grid_budget.work_units(),
        sample_count_u64,
        palette_storage_bytes,
        scratch_minimum_bytes,
        || scratch.reserve_candidate_storage(candidate_count, budget, settings.cancellation),
        budget,
    )
    .map_err(|error| DensityConversionError::from(error).into_core())?;
    // Reserve all structural-phase work before giving density matching only the remainder.
    let density_work_limit = budget
        .max_work_units()
        .checked_sub(structural_sampling.work_units())
        .ok_or(Error::BudgetExceeded(BudgetKind::WorkUnits))?;
    let density_budget = Budget::new(
        budget.max_frame_bytes(),
        budget.max_raster_bytes(),
        density_work_limit,
    );
    // Normalize once; the density pass and the color-patch pass share the same raster.
    let normalized = input
        .normalize(budget, settings.cancellation, &resources)
        .map_err(|error| DensityConversionError::ColorNormalization(error).into_core())?;
    let conversion = convert_density_detailed_impl(
        ConversionSource::Normalized(&normalized),
        glyphs,
        &structural_settings,
        &density_budget,
        &resources,
        #[cfg(test)]
        None,
    )
    .map_err(DensityConversionError::into_core)?;
    let DensityConversion {
        frame,
        patches,
        sampling_identity,
        ..
    } = conversion;
    if frame.size() != size {
        return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
    }
    drop(frame);
    let patches = patches.ok_or(Error::Malformed(MalformedReason::InvalidConfiguration))?;
    let mut color_samples = Vec::new();
    color_samples
        .try_reserve_exact(sample_count)
        .map_err(|_| Error::AllocationFailed)?;
    if color_samples.capacity() != sample_count {
        return Err(Error::BudgetExceeded(BudgetKind::RasterBytes));
    }
    let mut cells = reserve_output_cells(cell_count, settings.cancellation)?;
    if let Some(pass) = temporal.as_deref_mut() {
        pass.begin(cell_count, budget, settings.cancellation)?;
    }
    for cell_index in 0..cell_count {
        if cell_index.is_multiple_of(CANCELLATION_CELL_INTERVAL)
            && settings.cancellation.is_cancelled()
        {
            return Err(Error::Cancelled);
        }
        let samples = patches
            .luminance_for_cell(cell_index)
            .ok_or(Error::Malformed(MalformedReason::InvalidConfiguration))?;
        let descriptor = StructuralDescriptor::from_luminance(
            samples,
            patch_dimensions,
            foreground_luminance,
            background_luminance,
            budget,
            settings.cancellation,
        )?;
        let shortlist = scratch.shortlist(
            &descriptor,
            glyphs,
            sampling_identity,
            shortlist_options,
            budget,
            settings.cancellation,
        )?;
        let columns = usize::try_from(size.columns()).map_err(|_| Error::SizeOverflow)?;
        let column = u32::try_from(cell_index % columns).map_err(|_| Error::SizeOverflow)?;
        let row = u32::try_from(cell_index / columns).map_err(|_| Error::SizeOverflow)?;
        structural_sampling.sample_color_patch(
            &normalized,
            column,
            row,
            glyphs.cell_width(),
            glyphs.cell_height(),
            settings.background,
            settings.cancellation,
            &mut color_samples,
        )?;
        let previous_glyph = if temporal.is_some() {
            // Hysteresis replaces the per-cell glyph-change penalty in temporal conversion.
            None
        } else {
            previous
                .and_then(|frame| frame.cells().get(cell_index))
                .map(|cell| cell.glyph())
        };
        let selected = rerank_candidates(
            ReconstructionInput {
                samples,
                color_samples: &color_samples,
                dimensions: patch_dimensions,
                descriptor: &descriptor,
                glyphs,
                candidates: shortlist.candidates(),
                foreground: settings.foreground,
                background: settings.background,
                foreground_luminance,
                background_luminance,
                color_fit: settings.color_fit,
                previous_glyph,
                weights: settings.reconstruction_weights,
            },
            budget,
            settings.cancellation,
        )
        .map_err(|error| DensityConversionError::ColorFit(error).into_core())?;
        let winner = AsciiCell::new(
            selected.candidate.table_position(),
            output_color(selected.foreground),
            output_color(selected.background),
        );
        if let Some(pass) = temporal.as_deref_mut() {
            let retained = match pass.previous_glyph(cell_index) {
                Some(glyph) if glyph != winner.glyph() => {
                    let candidate = scratch.score_glyph(glyphs, glyph)?;
                    let rescored = rerank_candidates(
                        ReconstructionInput {
                            samples,
                            color_samples: &color_samples,
                            dimensions: patch_dimensions,
                            descriptor: &descriptor,
                            glyphs,
                            candidates: core::slice::from_ref(&candidate),
                            foreground: settings.foreground,
                            background: settings.background,
                            foreground_luminance,
                            background_luminance,
                            color_fit: settings.color_fit,
                            previous_glyph: None,
                            weights: settings.reconstruction_weights,
                        },
                        budget,
                        settings.cancellation,
                    )
                    .map_err(|error| DensityConversionError::ColorFit(error).into_core())?;
                    Some((
                        AsciiCell::new(
                            glyph,
                            output_color(rescored.foreground),
                            output_color(rescored.background),
                        ),
                        rescored.score,
                    ))
                }
                Some(_) => Some((winner, selected.score)),
                None => None,
            };
            let descriptor = patches
                .descriptor(cell_index)
                .ok_or(Error::Malformed(MalformedReason::InvalidConfiguration))?;
            pass.record(cell_index, winner, selected.score, retained, descriptor)?;
        }
        cells.push(winner);
    }
    AsciiFrame::try_new(
        size,
        settings.metadata,
        cells,
        glyph_count,
        budget,
        settings.cancellation,
    )
}

pub(crate) fn prepare_density_sampling(
    input: &ConversionSource<'_>,
    glyphs: &GlyphTable,
    settings: ConversionSettings<'_>,
    budget: &Budget,
) -> Result<(SamplingPlan, GridBudget, u32, u64), DensityConversionError> {
    if settings.cancellation.is_cancelled() {
        return Err(Error::Cancelled.into());
    }
    if settings.metadata.glyph_table_id() != GlyphTableId::new(*glyphs.fingerprint()) {
        return Err(Error::Malformed(MalformedReason::GlyphTableMismatch).into());
    }
    let glyph_records = glyphs.glyphs();
    if glyph_records.is_empty() {
        return Err(Error::Malformed(MalformedReason::InvalidConfiguration).into());
    }
    let glyph_count = u32::try_from(glyph_records.len()).map_err(|_| Error::SizeOverflow)?;
    let crop_derived_sizing = matches!(
        (settings.sizing, settings.sampling.fit()),
        (GridSizing::Columns(_), FitMode::CustomCrop(_))
    );
    let preflight_bytes_per_pixel = if crop_derived_sizing {
        if input.width() == 0 || input.height() == 0 {
            return Err(Error::Malformed(MalformedReason::EmptyDimensions).into());
        }
        Some(input.preflight()?)
    } else {
        None
    };
    let size = settings.sizing.resolve_for_sampling(
        input.width(),
        input.height(),
        glyphs.cell_width(),
        glyphs.cell_height(),
        settings.sampling,
    )?;
    let grid_budget = validate_grid_budget(size, budget, settings.cancellation)?;
    let glyph_count_u64 = u64::try_from(glyph_records.len()).map_err(|_| Error::SizeOverflow)?;
    let (mut matching_work, color_samples_per_cell, palette_storage_bytes) =
        if let Some((palette, strategy)) = settings.color_fit {
            let sample_count = u64::from(glyphs.cell_width())
                .checked_mul(u64::from(glyphs.cell_height()))
                .ok_or(Error::SizeOverflow)?;
            let sample_count_usize =
                usize::try_from(sample_count).map_err(|_| Error::SizeOverflow)?;
            if sample_count_usize > crate::color_fit::MAX_COLOR_FIT_SAMPLES {
                return Err(ColorFitError::InvalidPatch.into());
            }
            let fit_work = estimate_color_fit_work(sample_count_usize, palette, strategy)?;
            if fit_work > crate::color_fit::MAX_COLOR_FIT_WORK_UNITS {
                return Err(
                    ColorFitError::Core(Error::BudgetExceeded(BudgetKind::WorkUnits)).into(),
                );
            }
            let total_fit_work = fit_work
                .checked_mul(glyph_count_u64)
                .and_then(|work| work.checked_mul(grid_budget.cell_count()))
                .ok_or(Error::SizeOverflow)?;
            (
                total_fit_work,
                sample_count,
                palette.retained_storage_bytes()?,
            )
        } else {
            (
                grid_budget
                    .cell_count()
                    .checked_mul(glyph_count_u64)
                    .ok_or(Error::SizeOverflow)?,
                0,
                0,
            )
        };
    let dither_work = estimate_work(
        settings.dither,
        usize::try_from(size.columns()).map_err(|_| Error::SizeOverflow)?,
        usize::try_from(size.rows()).map_err(|_| Error::SizeOverflow)?,
    )?;
    if dither_work > crate::dither::MAX_DITHER_WORK_UNITS {
        return Err(Error::BudgetExceeded(BudgetKind::WorkUnits).into());
    }
    matching_work = matching_work
        .checked_add(dither_work)
        .ok_or(Error::SizeOverflow)?;
    let dither_scratch_bytes = if matches!(settings.dither, DitherMode::ErrorDiffusion { .. }) {
        u64::from(size.columns())
            .checked_add(2)
            .and_then(|width| {
                width.checked_mul(2 * u64::try_from(core::mem::size_of::<f64>()).ok()?)
            })
            .ok_or(Error::SizeOverflow)?
    } else {
        0
    };
    let frame_validation_work = grid_budget.work_units();
    let bytes_per_pixel = match preflight_bytes_per_pixel {
        Some(bytes_per_pixel) => bytes_per_pixel,
        None => input.preflight()?,
    };
    let sampling = prepare_sampling(
        input,
        bytes_per_pixel,
        size,
        glyphs.cell_width(),
        glyphs.cell_height(),
        settings.sampling,
        matching_work,
        frame_validation_work,
        color_samples_per_cell,
        palette_storage_bytes,
        dither_scratch_bytes,
        || Ok(dither_scratch_bytes),
        budget,
    )?;
    Ok((sampling, grid_budget, glyph_count, color_samples_per_cell))
}

/// Converts a raster into a bounded frame plus the shared geometry and optional quality patches.
///
/// Raster orientation, transfer decoding, and alpha normalization precede sampling. In the default
/// mode, linear-light cell luminance selects a glyph and the configured colors are retained. With
/// color fitting enabled, the converter samples one cell-sized linear-RGB patch, fits each glyph
/// mask against its own resolved foreground/background pair, and emits the winning colors directly.
/// The detailed result carries palette identity and the ANSI appearance caveat.
///
/// `budget` caps per-operation peak bytes and work; its raster-byte ceiling includes the borrowed
/// input extent, normalized output, quality/color sample buffers, and retained palette data.
/// `resources` separately caps normalized output retained by concurrent operations, with each
/// reservation released when its temporary normalized raster drops. Candidate fitting, sampling,
/// and frame validation work is checked before allocations. Fixed-surface pixels not covered by
/// the floor-sized grid remain explicit right/bottom leftovers outside the returned transform.
pub fn convert_density_detailed(
    input: RasterFrameView<'_>,
    glyphs: &GlyphTable,
    settings: &ConversionSettings<'_>,
    budget: &Budget,
    resources: &NormalizedRasterResources,
) -> Result<DensityConversion, DensityConversionError> {
    convert_density_detailed_impl(
        ConversionSource::View(input),
        glyphs,
        settings,
        budget,
        resources,
        #[cfg(test)]
        None,
    )
}

pub(crate) fn convert_density_source(
    input: ConversionSource<'_>,
    glyphs: &GlyphTable,
    settings: &ConversionSettings<'_>,
    budget: &Budget,
    resources: &NormalizedRasterResources,
) -> Result<DensityConversion, DensityConversionError> {
    convert_density_detailed_impl(
        input,
        glyphs,
        settings,
        budget,
        resources,
        #[cfg(test)]
        None,
    )
}

/// Immutable per-conversion state shared by every cell (and every worker) of a density pass.
#[derive(Clone, Copy)]
pub(crate) struct DensityCellContext<'a> {
    sampling: SamplingPlan,
    normalized: &'a NormalizedRaster,
    glyphs: &'a GlyphTable,
    settings: ConversionSettings<'a>,
    budget: &'a Budget,
    foreground_luminance: f64,
    background_luminance: f64,
    foreground: [u8; 4],
    background: [u8; 4],
}

impl<'a> DensityCellContext<'a> {
    pub(crate) fn new(
        sampling: SamplingPlan,
        normalized: &'a NormalizedRaster,
        glyphs: &'a GlyphTable,
        settings: ConversionSettings<'a>,
        budget: &'a Budget,
    ) -> Self {
        Self {
            sampling,
            normalized,
            glyphs,
            settings,
            budget,
            foreground_luminance: settings.foreground.luminance().value(),
            background_luminance: settings.background.luminance().value(),
            foreground: output_color(settings.foreground),
            background: output_color(settings.background),
        }
    }

    /// Samples and matches one cell. Every cell depends only on immutable inputs except for
    /// error-diffusion state in `dither`, which callers must visit in row-major order.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn cell(
        &self,
        row: u32,
        column: u32,
        patch_output: Option<&mut [f32]>,
        color_samples: Option<&mut Vec<LinearRgb>>,
        dither: &mut DitherState,
        #[cfg(test)] sample_cancel_poll: Option<&SampleCancellationPoll<'_>>,
    ) -> Result<(AsciiCell, Option<crate::sampling::PatchDescriptors>), DensityConversionError>
    {
        let settings = self.settings;
        let glyphs = self.glyphs;
        let (target_luminance, descriptors) =
            if settings.color_fit.is_some() && patch_output.is_none() {
                (0.0, None)
            } else {
                self.sampling.sample_cell(
                    self.normalized,
                    column,
                    row,
                    glyphs.cell_width(),
                    glyphs.cell_height(),
                    settings.background,
                    settings.cancellation,
                    patch_output,
                    #[cfg(test)]
                    sample_cancel_poll,
                )?
            };
        let glyph_records = glyphs.glyphs();
        if let Some((palette, strategy)) = settings.color_fit {
            let samples =
                color_samples.ok_or(Error::Malformed(MalformedReason::InvalidConfiguration))?;
            self.sampling.sample_color_patch(
                self.normalized,
                column,
                row,
                glyphs.cell_width(),
                glyphs.cell_height(),
                settings.background,
                settings.cancellation,
                samples,
            )?;
            let mut best: Option<(usize, f64, u16, u32, crate::color_fit::ColorFit)> = None;
            for (table_position, glyph) in glyph_records.iter().enumerate() {
                if table_position.is_multiple_of(CANCELLATION_GLYPH_INTERVAL)
                    && settings.cancellation.is_cancelled()
                {
                    return Err(Error::Cancelled.into());
                }
                let fit = fit_color_patch(
                    samples,
                    glyph.mask(),
                    palette,
                    strategy,
                    self.budget,
                    settings.cancellation,
                )?;
                let score = fit.mean_squared_error();
                let glyph_key = (glyph.glyph_index(), glyph.character() as u32);
                let replace = match best {
                    None => true,
                    Some((_, best_score, best_glyph_index, best_scalar, _)) => {
                        score < best_score
                            || (score == best_score && glyph_key < (best_glyph_index, best_scalar))
                    }
                };
                if replace {
                    best = Some((
                        table_position,
                        score,
                        glyph.glyph_index(),
                        glyph.character() as u32,
                        fit,
                    ));
                }
            }
            let (table_position, _, _, _, fit) =
                best.ok_or(Error::Malformed(MalformedReason::InvalidConfiguration))?;
            let glyph = u32::try_from(table_position).map_err(|_| Error::SizeOverflow)?;
            return Ok((
                AsciiCell::new(
                    glyph,
                    output_color(fit.foreground().color()),
                    output_color(fit.background().color()),
                ),
                descriptors,
            ));
        }
        let row = usize::try_from(row).map_err(|_| Error::SizeOverflow)?;
        let column = usize::try_from(column).map_err(|_| Error::SizeOverflow)?;
        let luminance_span = self.foreground_luminance - self.background_luminance;
        let target_coverage =
            ((target_luminance - self.background_luminance) / luminance_span).clamp(0.0, 1.0);
        let target_coverage = dither.adjusted(row, column, target_coverage)?;
        let glyph = if let Some(threshold) = dither.ordered_threshold(row, column) {
            ordered_glyph(glyph_records.iter(), target_coverage, threshold, || {
                settings.cancellation.is_cancelled()
            })?
        } else {
            best_glyph(glyph_records.iter(), target_coverage, || {
                settings.cancellation.is_cancelled()
            })?
        };
        let selected_coverage = glyph_records
            .get(usize::try_from(glyph).map_err(|_| Error::SizeOverflow)?)
            .ok_or(Error::Malformed(MalformedReason::InvalidConfiguration))?
            .mean_coverage();
        dither.record(
            row,
            column,
            target_coverage,
            f64::from(selected_coverage),
            settings.cancellation,
        )?;
        Ok((
            AsciiCell::new(glyph, self.foreground, self.background),
            descriptors,
        ))
    }
}

fn convert_density_detailed_impl(
    input: ConversionSource<'_>,
    glyphs: &GlyphTable,
    settings: &ConversionSettings<'_>,
    budget: &Budget,
    resources: &NormalizedRasterResources,
    #[cfg(test)] sample_cancel_poll: Option<&SampleCancellationPoll<'_>>,
) -> Result<DensityConversion, DensityConversionError> {
    let settings = *settings;
    if settings.color_fit.is_some() && settings.dither != DitherMode::Off {
        return Err(Error::Malformed(MalformedReason::InvalidConfiguration).into());
    }
    if let Some(adjustments) = settings.adjustments {
        let adjusted = prepare_adjusted_source(
            input,
            glyphs,
            settings,
            adjustments,
            settings.sampling.patch(),
            settings.color_fit.is_some(),
            budget,
            resources,
        )?;
        let grid = adjusted.plan.preflight().grid_size();
        let pass =
            adjusted_pass_settings(settings, grid, glyphs.cell_width(), glyphs.cell_height())?;
        let mut conversion = convert_density_detailed_impl(
            ConversionSource::Normalized(&adjusted.raster),
            glyphs,
            &pass,
            &adjusted.remaining,
            resources,
            #[cfg(test)]
            sample_cancel_poll,
        )?;
        if conversion.frame.size() != grid {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration).into());
        }
        conversion.transform = adjusted.plan.transform();
        conversion.sampling_identity = adjusted.plan.identity();
        conversion.adjustment_identity = Some(adjusted.identity);
        conversion.grid_mapping = GridMapping::new(
            adjusted.plan.transform(),
            grid,
            glyphs.cell_width(),
            glyphs.cell_height(),
        )?;
        conversion.normalization_warning = adjusted.warning;
        return Ok(conversion);
    }
    let (sampling, grid_budget, glyph_count, color_samples_per_cell) =
        prepare_density_sampling(&input, glyphs, settings, budget)?;
    let size = sampling.preflight().grid_size();
    let mut dither = DitherState::new(
        settings.dither,
        usize::try_from(size.columns()).map_err(|_| Error::SizeOverflow)?,
        usize::try_from(size.rows()).map_err(|_| Error::SizeOverflow)?,
        budget,
        settings.cancellation,
    )?;

    let normalized = input.normalize(budget, settings.cancellation, resources)?;
    let normalization_warning = normalized.warning();
    let mut patches =
        sampling.allocate_patches(grid_budget.cell_count_usize(), settings.cancellation)?;
    let mut color_samples = if settings.color_fit.is_some() {
        if settings.cancellation.is_cancelled() {
            return Err(Error::Cancelled.into());
        }
        let sample_count =
            usize::try_from(color_samples_per_cell).map_err(|_| Error::SizeOverflow)?;
        let mut samples = Vec::new();
        samples
            .try_reserve_exact(sample_count)
            .map_err(|_| Error::AllocationFailed)?;
        if samples.capacity() != sample_count {
            return Err(Error::BudgetExceeded(BudgetKind::RasterBytes).into());
        }
        Some(samples)
    } else {
        None
    };
    let context = DensityCellContext::new(sampling, &normalized, glyphs, settings, budget);
    let mut cells = reserve_output_cells(grid_budget.cell_count_usize(), settings.cancellation)?;

    for row in 0..size.rows() {
        for column in 0..size.columns() {
            let index = cells.len();
            if index.is_multiple_of(CANCELLATION_CELL_INTERVAL)
                && settings.cancellation.is_cancelled()
            {
                return Err(Error::Cancelled.into());
            }
            let patch_output = match patches.as_mut() {
                Some(patches) => Some(patches.luminance_for_cell_mut(index)?),
                None => None,
            };
            let (cell, descriptor) = context.cell(
                row,
                column,
                patch_output,
                color_samples.as_mut(),
                &mut dither,
                #[cfg(test)]
                sample_cancel_poll,
            )?;
            if let (Some(patches), Some(descriptor)) = (patches.as_mut(), descriptor) {
                patches.push_descriptor(descriptor);
            }
            cells.push(cell);
        }
    }

    if settings.cancellation.is_cancelled() {
        return Err(Error::Cancelled.into());
    }
    finish_density_conversion(
        cells,
        patches,
        sampling,
        glyphs,
        settings,
        glyph_count,
        normalization_warning,
        budget,
    )
}

/// Validates completed cells into a frame and attaches the conversion's identities.
#[allow(clippy::too_many_arguments)]
pub(crate) fn finish_density_conversion(
    cells: Vec<AsciiCell>,
    patches: Option<QualityPatches>,
    sampling: SamplingPlan,
    glyphs: &GlyphTable,
    settings: ConversionSettings<'_>,
    glyph_count: u32,
    normalization_warning: Option<ColorNormalizationWarning>,
    budget: &Budget,
) -> Result<DensityConversion, DensityConversionError> {
    let size = sampling.preflight().grid_size();
    let frame = AsciiFrame::try_new(
        size,
        settings.metadata,
        cells,
        glyph_count,
        budget,
        settings.cancellation,
    )?;
    let palette_kind = settings.color_fit.map(|(palette, _)| palette.kind());
    let palette_cache_identity = settings
        .color_fit
        .map(|(palette, _)| *palette.cache_identity());
    let color_fit_strategy = settings.color_fit.map(|(_, strategy)| strategy);
    let terminal_appearance_notice = settings
        .color_fit
        .and_then(|(palette, _)| palette.terminal_appearance_notice());
    Ok(DensityConversion {
        frame,
        transform: sampling.transform(),
        patches,
        sampling_identity: sampling.identity(),
        dither_cache_identity: cache_identity(settings.dither),
        normalization_warning,
        palette_kind,
        palette_cache_identity,
        color_fit_strategy,
        terminal_appearance_notice,
        adjustment_identity: None,
        grid_mapping: GridMapping::new(
            sampling.transform(),
            size,
            glyphs.cell_width(),
            glyphs.cell_height(),
        )?,
    })
}

/// An adjusted, cell-aligned lattice plus the outer geometry it was fitted with.
pub(crate) struct AdjustedSource {
    pub(crate) raster: NormalizedRaster,
    pub(crate) plan: SamplingPlan,
    pub(crate) identity: AdjustmentIdentity,
    pub(crate) warning: Option<ColorNormalizationWarning>,
    pub(crate) remaining: Budget,
}

/// Normalizes, fits, and adjusts `input` for a matcher that reads `patch` and, when `cell_color`
/// is set, cell-sized color patches. The returned budget is what remains for matching.
#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare_adjusted_source(
    input: ConversionSource<'_>,
    glyphs: &GlyphTable,
    settings: ConversionSettings<'_>,
    adjustments: AdjustmentSettings,
    patch: Option<PatchDimensions>,
    cell_color: bool,
    budget: &Budget,
    resources: &NormalizedRasterResources,
) -> Result<AdjustedSource, DensityConversionError> {
    let identity = adjustments
        .identity()
        .map_err(crate::fitted::adjustment_core_error)?;
    let geometry = settings.without_adjustments();
    let (plan, _, _, _) = prepare_density_sampling(&input, glyphs, geometry, budget)?;
    let grid = plan.preflight().grid_size();
    let lattice = fitted_lattice(glyphs.cell_width(), glyphs.cell_height(), patch, cell_color)?;
    let (resident, normalization_work) = input.resident_cost()?;
    let normalized = input.normalize(budget, settings.cancellation, resources)?;
    let warning = normalized.warning();
    let fit_budget = Budget::new(
        budget.max_frame_bytes(),
        budget.max_raster_bytes().saturating_sub(resident),
        budget.max_work_units().saturating_sub(normalization_work),
    );
    let fitted = fit_raster(
        &normalized,
        plan,
        grid,
        glyphs.cell_width(),
        glyphs.cell_height(),
        lattice,
        settings.background,
        &fit_budget,
        settings.cancellation,
    )?;
    drop(normalized);
    let (_, _, fitted_bytes, fit_work) = fitted_cost(
        plan,
        grid,
        glyphs.cell_width(),
        glyphs.cell_height(),
        lattice,
    )?;
    let used_work = normalization_work
        .checked_add(fit_work)
        .ok_or(Error::SizeOverflow)?;
    let adjust_budget = Budget::new(
        budget.max_frame_bytes(),
        budget.max_raster_bytes().saturating_sub(fitted_bytes),
        budget.max_work_units().saturating_sub(used_work),
    );
    let raster = adjust_fitted(
        &fitted,
        adjustments,
        &adjust_budget,
        settings.cancellation,
        resources,
    )?;
    let (_, adjust_work) = adjustment_cost(&fitted, adjustments)?;
    drop(fitted);
    let used_work = used_work
        .checked_add(adjust_work)
        .ok_or(Error::SizeOverflow)?;
    let remaining = Budget::new(
        budget.max_frame_bytes(),
        budget.max_raster_bytes(),
        budget
            .max_work_units()
            .checked_sub(used_work)
            .ok_or(Error::BudgetExceeded(BudgetKind::WorkUnits))?,
    );
    Ok(AdjustedSource {
        raster,
        plan,
        identity,
        warning,
        remaining,
    })
}

fn reserve_output_cells(
    cell_count: usize,
    cancellation: &CancellationToken,
) -> Result<Vec<AsciiCell>, Error> {
    if cancellation.is_cancelled() {
        return Err(Error::Cancelled);
    }

    let mut cells = Vec::new();
    cells
        .try_reserve_exact(cell_count)
        .map_err(|_| Error::AllocationFailed)?;
    Ok(cells)
}

fn output_color(color: LinearRgb) -> [u8; 4] {
    let channels = encode_output(color, OutputEncoding::Srgb8).channels();
    [channels[0], channels[1], channels[2], u8::MAX]
}

/// Selects the nearest measured glyph coverage using the same tie-breaking as raster conversion.
/// `target_coverage` must be finite and in the inclusive range 0..=1.
/// The returned index addresses `glyphs.glyphs()`. Work is linear in the repertoire size.
pub fn match_coverage(glyphs: &GlyphTable, target_coverage: f64) -> Result<u32, Error> {
    if !target_coverage.is_finite() || !(0.0..=1.0).contains(&target_coverage) {
        return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
    }
    best_glyph(glyphs.glyphs().iter(), target_coverage, || false)
}

fn best_glyph<'a>(
    glyphs: impl Iterator<Item = &'a crate::font::GlyphRecord>,
    target_coverage: f64,
    mut is_cancelled: impl FnMut() -> bool,
) -> Result<u32, Error> {
    let mut best: Option<(usize, f64, u16, u32)> = None;
    for (table_position, glyph) in glyphs.enumerate() {
        if table_position.is_multiple_of(CANCELLATION_GLYPH_INTERVAL) && is_cancelled() {
            return Err(Error::Cancelled);
        }
        let coverage = f64::from(glyph.mean_coverage());
        if !coverage.is_finite() || !(0.0..=1.0).contains(&coverage) {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        let distance = (coverage - target_coverage).abs();
        let key = (glyph.glyph_index(), glyph.character() as u32);
        let replace = match best {
            None => true,
            Some((_, best_distance, best_glyph_index, best_scalar)) => {
                distance < best_distance
                    || (distance == best_distance && key < (best_glyph_index, best_scalar))
            }
        };
        if replace {
            best = Some((
                table_position,
                distance,
                glyph.glyph_index(),
                glyph.character() as u32,
            ));
        }
    }
    let (table_position, _, _, _) =
        best.ok_or(Error::Malformed(MalformedReason::InvalidConfiguration))?;
    u32::try_from(table_position).map_err(|_| Error::SizeOverflow)
}

fn ordered_glyph<'a>(
    glyphs: impl Iterator<Item = &'a crate::font::GlyphRecord>,
    target: f64,
    threshold: f64,
    mut is_cancelled: impl FnMut() -> bool,
) -> Result<u32, Error> {
    type Candidate = (usize, f64, u16, u32);
    let mut lower: Option<Candidate> = None;
    let mut upper: Option<Candidate> = None;
    for (position, glyph) in glyphs.enumerate() {
        if position.is_multiple_of(CANCELLATION_GLYPH_INTERVAL) && is_cancelled() {
            return Err(Error::Cancelled);
        }
        let coverage = f64::from(glyph.mean_coverage());
        if !coverage.is_finite() || !(0.0..=1.0).contains(&coverage) {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        let key = (glyph.glyph_index(), glyph.character() as u32);
        let candidate = (position, coverage, key.0, key.1);
        if coverage <= target
            && lower.is_none_or(|(_, value, glyph, scalar)| {
                coverage > value || (coverage == value && key < (glyph, scalar))
            })
        {
            lower = Some(candidate);
        }
        if coverage >= target
            && upper.is_none_or(|(_, value, glyph, scalar)| {
                coverage < value || (coverage == value && key < (glyph, scalar))
            })
        {
            upper = Some(candidate);
        }
    }
    let selected = match (lower, upper) {
        (Some(low), Some(high)) => {
            if target - low.1 > threshold * (high.1 - low.1) {
                high
            } else {
                low
            }
        }
        (Some(candidate), None) | (None, Some(candidate)) => candidate,
        (None, None) => return Err(Error::Malformed(MalformedReason::InvalidConfiguration)),
    };
    u32::try_from(selected.0).map_err(|_| Error::SizeOverflow)
}

#[cfg(test)]
mod tests {
    use std::mem::size_of;
    use std::sync::mpsc;
    use std::time::Duration;

    use super::{
        CANCELLATION_GLYPH_INTERVAL, ConversionSettings, DensityConversionError, GridSizing,
        best_glyph, convert_density_detailed_impl, convert_structural, reserve_output_cells,
    };
    use crate::color::{LinearPremultipliedRgba, LinearRgb, NormalizedRasterResources};
    use crate::font::{GlyphConfig, GlyphRepertoire, build_glyph_table};
    use crate::sampling::{
        CropRect, FitMode, PatchDescriptors, PatchDimensions, QualityPatches, SamplingFilter,
        SamplingOptions,
    };
    use crate::structural::StructuralScratch;
    use ascii_core::{
        AlphaMode, Budget, BudgetKind, CancellationToken, ColorDescription, ColorPrimaries, Error,
        FrameMetadata, GlyphTableId, PixelFormat, RasterFrameView, RasterOrientation,
        TransferFunction,
    };

    #[allow(dead_code)]
    mod synthetic_font {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/support/synthetic_font.rs"
        ));
    }

    #[test]
    fn crop_sizing_rounds_values_just_below_half_down() {
        let sizing = GridSizing::columns(1);
        let options = |bottom| {
            SamplingOptions::new(
                FitMode::CustomCrop(CropRect::new(0.0, 0.0, 1.0, bottom).unwrap()),
                SamplingFilter::Box,
                None,
            )
        };
        let below_half = f64::from_bits(0.5_f64.to_bits() - 1);
        assert!(
            sizing
                .resolve_for_sampling(1, 1, 1, 1, options(below_half))
                .is_err()
        );
        assert_eq!(
            sizing
                .resolve_for_sampling(1, 1, 1, 1, options(0.5))
                .unwrap()
                .rows(),
            1
        );
    }

    #[test]
    fn structural_raster_budget_includes_actual_shortlist_capacity() {
        let cancellation = CancellationToken::new();
        let table = build_glyph_table(
            &synthetic_font::synthetic_font(false),
            &GlyphRepertoire::new("BA").unwrap(),
            &GlyphConfig::new(8.0, 8, 12, 9).unwrap(),
            &Budget::new(1_000_000, 2_000_000, 2_000_000),
            &cancellation,
        )
        .unwrap();
        let settings = ConversionSettings::new(
            GridSizing::fixed_pixel_surface(8, 12),
            FrameMetadata::new(GlyphTableId::new(*table.fingerprint()), 3, 1, 0, 1),
            &cancellation,
            LinearRgb::WHITE,
            LinearRgb::BLACK,
        )
        .unwrap();
        let pixels = vec![128; 8 * 12];
        let raster = RasterFrameView::new(
            8,
            12,
            8,
            PixelFormat::gray8(),
            ColorDescription::srgb(AlphaMode::Opaque),
            RasterOrientation::TopDown,
            &pixels,
        );
        let candidate_count = table.glyphs().len().min(64);
        let scratch_bytes = {
            let mut scratch = StructuralScratch::default();
            scratch
                .reserve_candidate_storage(
                    candidate_count,
                    &Budget::new(1_000_000, 2_000_000, 2_000_000),
                    &cancellation,
                )
                .unwrap()
        };
        let sample_count = 8_u64 * 12;
        let normalized_bytes =
            sample_count * u64::try_from(size_of::<LinearPremultipliedRgba>()).unwrap();
        let patch_bytes = sample_count * u64::try_from(size_of::<f32>()).unwrap()
            + u64::try_from(size_of::<PatchDescriptors>()).unwrap()
            + u64::try_from(size_of::<QualityPatches>()).unwrap();
        let color_bytes = sample_count * u64::try_from(size_of::<LinearRgb>()).unwrap()
            + u64::try_from(size_of::<Vec<LinearRgb>>()).unwrap();
        let exact_raster_bytes = 96 + normalized_bytes + patch_bytes + color_bytes + scratch_bytes;
        let exact_budget = Budget::new(1_000_000, exact_raster_bytes, 2_000_000);

        assert!(convert_structural(raster, &table, &settings, None, &exact_budget).is_ok());
        let one_under = Budget::new(1_000_000, exact_raster_bytes - 1, 2_000_000);
        assert_eq!(
            convert_structural(raster, &table, &settings, None, &one_under).err(),
            Some(Error::BudgetExceeded(BudgetKind::RasterBytes))
        );
    }

    #[test]
    fn cancellation_interrupts_a_large_glyph_scan() {
        let font = synthetic_font::synthetic_font(false);
        let table = build_glyph_table(
            &font,
            &GlyphRepertoire::new("BA ").unwrap(),
            &GlyphConfig::new(8.0, 8, 12, 9).unwrap(),
            &Budget::new(1_000_000, 2_000_000, 2_000_000),
            &CancellationToken::new(),
        )
        .unwrap();
        let glyphs = table
            .glyphs()
            .iter()
            .cycle()
            .take(CANCELLATION_GLYPH_INTERVAL * 4);
        let mut cancellation_checks = 0;

        let result = best_glyph(glyphs, 0.5, || {
            cancellation_checks += 1;
            cancellation_checks == 2
        });

        assert_eq!(result, Err(Error::Cancelled));
        assert_eq!(cancellation_checks, 2);
    }

    #[test]
    fn output_cell_reservation_checks_cancellation_before_impossible_reserve() {
        let cancellation = CancellationToken::new();
        cancellation.cancel();

        assert_eq!(
            reserve_output_cells(usize::MAX, &cancellation).err(),
            Some(Error::Cancelled)
        );
    }
    #[test]
    fn in_flight_quality_patch_cancellation_releases_raster_reservation() {
        const TIMEOUT: Duration = Duration::from_secs(5);

        let cancellation = CancellationToken::new();
        let table = build_glyph_table(
            &synthetic_font::synthetic_font(false),
            &GlyphRepertoire::new("BA ").unwrap(),
            &GlyphConfig::new(8.0, 8, 12, 9).unwrap(),
            &Budget::new(1_000_000, 2_000_000, 2_000_000),
            &cancellation,
        )
        .unwrap();
        let settings = ConversionSettings::new(
            GridSizing::fixed_pixel_surface(8, 12),
            FrameMetadata::new(GlyphTableId::new(*table.fingerprint()), 1, 0, 0, 1),
            &cancellation,
            LinearRgb::WHITE,
            LinearRgb::BLACK,
        )
        .unwrap()
        .with_sampling(SamplingOptions::new(
            FitMode::Contain,
            SamplingFilter::Box,
            Some(PatchDimensions::new(64, 64).unwrap()),
        ));
        let pixels = [u8::MAX; 6];
        let raster = RasterFrameView::new(
            2,
            3,
            2,
            PixelFormat::gray8(),
            ColorDescription::new(
                ColorPrimaries::Srgb,
                TransferFunction::Linear,
                AlphaMode::Opaque,
            ),
            RasterOrientation::TopDown,
            &pixels,
        );
        let resources = NormalizedRasterResources::new(u64::MAX);
        let cancellation_ref = &cancellation;
        let resources_ref = &resources;
        let (sampling_started_tx, sampling_started_rx) = mpsc::sync_channel(0);
        let (cancelled_tx, cancelled_rx) = mpsc::sync_channel(0);

        let result = std::thread::scope(|scope| {
            scope.spawn(move || {
                sampling_started_rx
                    .recv_timeout(TIMEOUT)
                    .expect("sampling reaches the synchronized cancellation point");
                assert!(resources_ref.retained_bytes_in_use() > 0);
                cancellation_ref.cancel();
                cancelled_tx
                    .send(())
                    .expect("conversion is waiting for cancellation");
            });

            let sample_cancel_poll = |index: usize, output: &[f32]| {
                if index == 256 {
                    assert!(resources.retained_bytes_in_use() > 0);
                    assert_eq!(output.len(), 4096);
                    assert!(output[..index].iter().all(|value| *value > 0.0));
                    assert_eq!(output[index], 0.0);
                    sampling_started_tx
                        .send(())
                        .expect("cancellation thread is ready");
                    cancelled_rx
                        .recv_timeout(TIMEOUT)
                        .expect("cancellation thread cancels without blocking indefinitely");
                    true
                } else {
                    false
                }
            };

            convert_density_detailed_impl(
                crate::sampling::ConversionSource::View(raster),
                &table,
                &settings,
                &Budget::new(64_000_000, 128_000_000, u64::MAX),
                &resources,
                Some(&sample_cancel_poll),
            )
        });

        assert!(matches!(
            result,
            Err(DensityConversionError::Core(Error::Cancelled))
        ));
        assert_eq!(resources.retained_bytes_in_use(), 0);
    }
}
