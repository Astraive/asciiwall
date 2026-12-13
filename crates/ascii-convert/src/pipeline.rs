//! Stage-separated conversion cache for previews, slider edits, and repeated wallpaper renders.
//!
//! [`ConversionPipeline`] owns one entry per stage and keys each on exactly the inputs that stage
//! reads:
//!
//! | Stage | Key | Recomputed when |
//! |---|---|---|
//! | decode + normalize | [`SourceKey`] | the source content changes |
//! | fitted lattice | source, [`SamplingIdentity`], lattice, background | fit/crop/filter/patch/grid/font geometry changes |
//! | adjusted lattice | fitted key, [`AdjustmentIdentity`] | exposure/contrast/gamma/saturation/edge changes |
//! | matched cells | source, sampling, adjustment and matcher identities | glyphs, colors, palette, dither, matcher mode or options change |
//! | post-render tint | none (applied per request) | never cached; never invalidates another stage |
//!
//! The decoder is a caller closure that runs only on a source-stage miss, so a tint, gamma, or
//! matcher change can never decode. A stage miss drops every downstream entry before computing.
//! Normalized and adjusted rasters are reserved through the shared
//! [`NormalizedRasterResources`]; the fitted lattice and matched cells are charged to this
//! pipeline's own retained-byte ceiling, which also covers the normalized and adjusted bytes.
//! Every stage computation runs under the caller's per-operation [`Budget`] and cancellation
//! token; a failed or cancelled stage publishes nothing and leaves upstream entries intact.

use core::mem::size_of;

use ascii_core::{
    AsciiCell, AsciiFrame, Budget, BudgetKind, CancellationToken, Error, FrameMetadata, GridSize,
    MalformedReason, RasterFrameView,
};
use sha2::{Digest, Sha256};

use crate::adjustments::AdjustmentIdentity;
use crate::color::{
    ColorNormalizationWarning, LinearRgb, NormalizedRaster, NormalizedRasterResources,
};
use crate::color_fit::ColorFitStrategy;
use crate::contour::{ContourOptions, convert_contour_source};
use crate::density::{
    ConversionSettings, DensityConversionError, convert_density_source, convert_structural_source,
    prepare_density_sampling,
};
use crate::dither::cache_identity;
use crate::fitted::{
    FittedRaster, adjust_fitted, adjusted_pass_settings, adjustment_core_error, fit_raster,
    fitted_cost, fitted_lattice,
};
use crate::font::GlyphTable;
use crate::sampling::{
    ConversionSource, FitTransform, GridMapping, PatchDimensions, SamplingIdentity,
};

/// Version of the matcher-identity derivation used for matched-cell cache keys.
pub const PIPELINE_CACHE_VERSION: u32 = 1;

/// Caller-chosen identity of decoded source content.
///
/// Derive it from content (for example [`SourceKey::from_content`] over the encoded file bytes)
/// or from a stable media identity plus frame position. Equal keys must mean equal decoded pixels:
/// the pipeline reuses the normalized raster without calling the decoder again.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct SourceKey([u8; 32]);

impl SourceKey {
    /// Wraps caller-computed identity bytes.
    #[must_use]
    pub const fn new(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Hashes encoded source bytes into a content identity.
    #[must_use]
    pub fn from_content(bytes: &[u8]) -> Self {
        let mut digest = Sha256::new();
        digest.update(b"asciiwall-source-key\0");
        digest.update(bytes);
        Self(digest.finalize().into())
    }

    /// Returns the identity bytes.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

/// Matcher selected for a pipeline request.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MatcherMode {
    /// Coverage-density matching (optionally color fit and dithered, per settings).
    Density,
    /// Bounded structural shortlist plus reconstruction reranking.
    Structural,
    /// Explicit contour mode: oriented edges with configured texture suppression.
    Contour(ContourOptions),
}

/// Display-space tint applied to output cell colors after matching.
///
/// Each sRGB8 channel of every foreground and background color moves toward `color` by
/// `strength` with round-half-up. The tint never changes glyph selection and is never cached, so
/// changing it cannot trigger decoding, normalization, fitting, adjustment, or matching.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PostRenderTint {
    color: [u8; 3],
    strength: f64,
}

impl PostRenderTint {
    /// Validates a finite strength in `[0, 1]`.
    pub fn new(color: [u8; 3], strength: f64) -> Result<Self, Error> {
        if !strength.is_finite() || !(0.0..=1.0).contains(&strength) {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        Ok(Self { color, strength })
    }

    /// Returns the target sRGB8 color.
    #[must_use]
    pub const fn color(self) -> [u8; 3] {
        self.color
    }

    /// Returns the blend strength.
    #[must_use]
    pub const fn strength(self) -> f64 {
        self.strength
    }

    fn apply(self, color: [u8; 4]) -> [u8; 4] {
        let blend = |value: u8, target: u8| {
            let mixed = f64::from(value) + (f64::from(target) - f64::from(value)) * self.strength;
            (mixed + 0.5).floor().clamp(0.0, 255.0) as u8
        };
        [
            blend(color[0], self.color[0]),
            blend(color[1], self.color[1]),
            blend(color[2], self.color[2]),
            color[3],
        ]
    }
}

/// A decoded raster produced by a caller decoder on a source-stage miss.
pub trait DecodedRaster {
    /// Returns a borrowed view of the decoded pixels.
    fn view(&self) -> RasterFrameView<'_>;
}

impl DecodedRaster for RasterFrameView<'_> {
    fn view(&self) -> RasterFrameView<'_> {
        *self
    }
}

/// One stage-separated conversion request.
#[derive(Clone, Copy, Debug)]
pub struct PipelineRequest<'a> {
    source: SourceKey,
    settings: ConversionSettings<'a>,
    matcher: MatcherMode,
    tint: Option<PostRenderTint>,
}

impl<'a> PipelineRequest<'a> {
    /// Creates a request; the settings' metadata, cancellation, and budgets apply to this call.
    #[must_use]
    pub const fn new(
        source: SourceKey,
        settings: ConversionSettings<'a>,
        matcher: MatcherMode,
    ) -> Self {
        Self {
            source,
            settings,
            matcher,
            tint: None,
        }
    }

    /// Adds a post-render tint.
    #[must_use]
    pub const fn with_tint(mut self, tint: PostRenderTint) -> Self {
        self.tint = Some(tint);
        self
    }
}

/// Which stages a request recomputed; `false` means the cached entry was reused.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct StageReport {
    /// The decoder ran and the source was normalized.
    pub decoded: bool,
    /// The fitted lattice was resampled from the normalized source.
    pub fitted: bool,
    /// Artistic adjustments were applied to the fitted lattice.
    pub adjusted: bool,
    /// The matcher ran.
    pub matched: bool,
    /// A post-render tint was applied to the output copy.
    pub tinted: bool,
}

/// Cumulative stage executions since construction.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PipelineStats {
    /// Decoder invocations (each followed by one normalization).
    pub decodes: u64,
    /// Fitted-lattice resamplings.
    pub fits: u64,
    /// Adjustment passes.
    pub adjustments: u64,
    /// Matcher runs.
    pub matches: u64,
    /// Tinted outputs.
    pub tints: u64,
    /// Requests answered entirely from the matched-cell cache.
    pub matched_hits: u64,
}

/// A converted frame plus the geometry and identities that produced it.
#[derive(Debug, PartialEq)]
pub struct PipelineOutput {
    frame: AsciiFrame,
    grid_mapping: GridMapping,
    sampling_identity: SamplingIdentity,
    adjustment_identity: Option<AdjustmentIdentity>,
    matcher_identity: [u8; 32],
    normalization_warning: Option<ColorNormalizationWarning>,
    stages: StageReport,
}

impl PipelineOutput {
    /// Returns the output frame with the request's metadata and tint.
    #[must_use]
    pub const fn frame(&self) -> &AsciiFrame {
        &self.frame
    }

    /// Consumes the output and returns its frame.
    #[must_use]
    pub fn into_frame(self) -> AsciiFrame {
        self.frame
    }

    /// Returns the preview/pointer mapping of the original fit.
    #[must_use]
    pub const fn grid_mapping(&self) -> GridMapping {
        self.grid_mapping
    }

    /// Returns the published source/display transform.
    #[must_use]
    pub const fn transform(&self) -> FitTransform {
        self.grid_mapping.transform()
    }

    /// Returns the sampling identity component of the cache key.
    #[must_use]
    pub const fn sampling_identity(&self) -> SamplingIdentity {
        self.sampling_identity
    }

    /// Returns the adjustment identity, when non-identity adjustments ran.
    #[must_use]
    pub const fn adjustment_identity(&self) -> Option<AdjustmentIdentity> {
        self.adjustment_identity
    }

    /// Returns the matcher identity component of the cache key.
    #[must_use]
    pub const fn matcher_identity(&self) -> &[u8; 32] {
        &self.matcher_identity
    }

    /// Returns any unknown-metadata normalization warning of the cached source.
    #[must_use]
    pub const fn normalization_warning(&self) -> Option<ColorNormalizationWarning> {
        self.normalization_warning
    }

    /// Returns which stages this request recomputed.
    #[must_use]
    pub const fn stages(&self) -> StageReport {
        self.stages
    }
}

/// A pipeline failure: the caller decoder's error, or a conversion-stage error.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PipelineError<E> {
    /// The caller decoder failed; no stage was replaced.
    Decode(E),
    /// Normalization, sampling, adjustment, matching, or a budget/cancellation check failed.
    Conversion(DensityConversionError),
}

impl<E> From<DensityConversionError> for PipelineError<E> {
    fn from(error: DensityConversionError) -> Self {
        Self::Conversion(error)
    }
}

impl<E> From<Error> for PipelineError<E> {
    fn from(error: Error) -> Self {
        Self::Conversion(DensityConversionError::Core(error))
    }
}

#[derive(Debug)]
struct NormalizedEntry {
    key: SourceKey,
    raster: NormalizedRaster,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct FittedKey {
    source: SourceKey,
    sampling: SamplingIdentity,
    lattice: (u32, u32),
    background: [u64; 3],
}

#[derive(Debug)]
struct FittedEntry {
    key: FittedKey,
    raster: FittedRaster,
    bytes: u64,
}

#[derive(Debug)]
struct AdjustedEntry {
    key: (FittedKey, AdjustmentIdentity),
    raster: NormalizedRaster,
}

#[derive(Debug)]
struct MatchedEntry {
    key: [u8; 32],
    size: GridSize,
    cells: Vec<AsciiCell>,
}

/// Single-owner, stage-separated conversion cache. See the module documentation for keys.
#[derive(Debug)]
pub struct ConversionPipeline {
    resources: NormalizedRasterResources,
    max_retained_bytes: u64,
    normalized: Option<NormalizedEntry>,
    fitted: Option<FittedEntry>,
    adjusted: Option<AdjustedEntry>,
    matched: Option<MatchedEntry>,
    stats: PipelineStats,
}

impl ConversionPipeline {
    /// Creates an empty pipeline whose retained stage bytes may not exceed `max_retained_bytes`.
    #[must_use]
    pub fn new(resources: NormalizedRasterResources, max_retained_bytes: u64) -> Self {
        Self {
            resources,
            max_retained_bytes,
            normalized: None,
            fitted: None,
            adjusted: None,
            matched: None,
            stats: PipelineStats::default(),
        }
    }

    /// Returns cumulative stage executions.
    #[must_use]
    pub const fn stats(&self) -> PipelineStats {
        self.stats
    }

    /// Returns retained bytes across every cached stage.
    #[must_use]
    pub fn retained_bytes(&self) -> u64 {
        let normalized = self
            .normalized
            .as_ref()
            .map_or(0, |entry| normalized_bytes(&entry.raster));
        let fitted = self.fitted.as_ref().map_or(0, |entry| entry.bytes);
        let adjusted = self
            .adjusted
            .as_ref()
            .map_or(0, |entry| normalized_bytes(&entry.raster));
        let matched = self
            .matched
            .as_ref()
            .map_or(0, |entry| cell_bytes(entry.cells.len()));
        normalized
            .saturating_add(fitted)
            .saturating_add(adjusted)
            .saturating_add(matched)
    }

    /// Drops every cached stage, releasing all reservations.
    pub fn clear(&mut self) {
        self.matched = None;
        self.adjusted = None;
        self.fitted = None;
        self.normalized = None;
    }

    /// Converts `request`, reusing every stage whose key is unchanged.
    ///
    /// `decode` runs only when the source stage misses; its raster is normalized and dropped
    /// immediately, so decoded bytes are never retained. On any error the failing stage and its
    /// downstream entries are absent, upstream entries remain reusable, and no frame is returned.
    pub fn convert<D, E>(
        &mut self,
        request: &PipelineRequest<'_>,
        glyphs: &GlyphTable,
        budget: &Budget,
        decode: impl FnOnce(&CancellationToken) -> Result<D, E>,
    ) -> Result<PipelineOutput, PipelineError<E>>
    where
        D: DecodedRaster,
    {
        let settings = request.settings;
        let cancellation = settings.cancellation();
        if cancellation.is_cancelled() {
            return Err(Error::Cancelled.into());
        }
        let mut stages = StageReport::default();

        if self
            .normalized
            .as_ref()
            .is_none_or(|entry| entry.key != request.source)
        {
            self.clear();
            let decoded = decode(cancellation).map_err(PipelineError::Decode)?;
            let raster = crate::color::normalize_raster(
                decoded.view(),
                budget,
                cancellation,
                &self.resources,
            )
            .map_err(DensityConversionError::ColorNormalization)?;
            drop(decoded);
            if normalized_bytes(&raster) > self.max_retained_bytes {
                return Err(Error::BudgetExceeded(BudgetKind::RasterBytes).into());
            }
            self.normalized = Some(NormalizedEntry {
                key: request.source,
                raster,
            });
            self.stats.decodes += 1;
            stages.decoded = true;
        }
        let normalized = &self
            .normalized
            .as_ref()
            .ok_or(Error::Malformed(MalformedReason::InvalidConfiguration))?
            .raster;
        let normalization_warning = normalized.warning();

        let geometry = settings.without_adjustments();
        let (plan, _, _, _) = prepare_density_sampling(
            &ConversionSource::Normalized(normalized),
            glyphs,
            geometry,
            budget,
        )?;
        let grid = plan.preflight().grid_size();
        let sampling_identity = plan.identity();
        let grid_mapping = GridMapping::new(
            plan.transform(),
            grid,
            glyphs.cell_width(),
            glyphs.cell_height(),
        )?;
        let adjustment_identity = settings
            .adjustments()
            .map(|adjustments| adjustments.identity().map_err(adjustment_core_error))
            .transpose()?;
        let matcher_identity = matcher_identity(glyphs, &settings, request.matcher)?;
        let match_key = match_key(
            request.source,
            sampling_identity,
            adjustment_identity,
            &matcher_identity,
        );

        if self
            .matched
            .as_ref()
            .is_none_or(|entry| entry.key != match_key)
        {
            self.matched = None;
            let (size, cells) = if let Some(adjustments) = settings.adjustments() {
                let (patch, cell_color) =
                    matcher_lattice_needs(glyphs, &settings, request.matcher)?;
                let lattice =
                    fitted_lattice(glyphs.cell_width(), glyphs.cell_height(), patch, cell_color)?;
                let background = settings.background();
                let fitted_key = FittedKey {
                    source: request.source,
                    sampling: sampling_identity,
                    lattice,
                    background: [
                        background.red().to_bits(),
                        background.green().to_bits(),
                        background.blue().to_bits(),
                    ],
                };
                if self
                    .fitted
                    .as_ref()
                    .is_none_or(|entry| entry.key != fitted_key)
                {
                    self.adjusted = None;
                    self.fitted = None;
                    let (_, _, bytes, _) = fitted_cost(
                        plan,
                        grid,
                        glyphs.cell_width(),
                        glyphs.cell_height(),
                        lattice,
                    )?;
                    let retained = normalized_bytes(normalized)
                        .checked_add(bytes)
                        .ok_or(Error::SizeOverflow)?;
                    if retained > self.max_retained_bytes {
                        return Err(Error::BudgetExceeded(BudgetKind::RasterBytes).into());
                    }
                    let raster = fit_raster(
                        normalized,
                        plan,
                        grid,
                        glyphs.cell_width(),
                        glyphs.cell_height(),
                        lattice,
                        background,
                        budget,
                        cancellation,
                    )?;
                    self.fitted = Some(FittedEntry {
                        key: fitted_key,
                        raster,
                        bytes,
                    });
                    self.stats.fits += 1;
                    stages.fitted = true;
                }
                let adjustment_identity = adjustment_identity
                    .ok_or(Error::Malformed(MalformedReason::InvalidConfiguration))?;
                let fitted = self
                    .fitted
                    .as_ref()
                    .ok_or(Error::Malformed(MalformedReason::InvalidConfiguration))?;
                if self
                    .adjusted
                    .as_ref()
                    .is_none_or(|entry| entry.key != (fitted_key, adjustment_identity))
                {
                    self.adjusted = None;
                    let raster = adjust_fitted(
                        &fitted.raster,
                        adjustments,
                        budget,
                        cancellation,
                        &self.resources,
                    )?;
                    let retained = normalized_bytes(normalized)
                        .checked_add(fitted.bytes)
                        .and_then(|bytes| bytes.checked_add(normalized_bytes(&raster)))
                        .ok_or(Error::SizeOverflow)?;
                    if retained > self.max_retained_bytes {
                        return Err(Error::BudgetExceeded(BudgetKind::RasterBytes).into());
                    }
                    self.adjusted = Some(AdjustedEntry {
                        key: (fitted_key, adjustment_identity),
                        raster,
                    });
                    self.stats.adjustments += 1;
                    stages.adjusted = true;
                }
                let adjusted = &self
                    .adjusted
                    .as_ref()
                    .ok_or(Error::Malformed(MalformedReason::InvalidConfiguration))?
                    .raster;
                let pass = adjusted_pass_settings(
                    settings,
                    grid,
                    glyphs.cell_width(),
                    glyphs.cell_height(),
                )?;
                run_matcher(
                    ConversionSource::Normalized(adjusted),
                    glyphs,
                    &pass,
                    request.matcher,
                    budget,
                    &self.resources,
                )?
            } else {
                run_matcher(
                    ConversionSource::Normalized(normalized),
                    glyphs,
                    &settings,
                    request.matcher,
                    budget,
                    &self.resources,
                )?
            };
            if size != grid {
                return Err(Error::Malformed(MalformedReason::InvalidConfiguration).into());
            }
            if self
                .retained_bytes()
                .saturating_add(cell_bytes(cells.len()))
                > self.max_retained_bytes
            {
                return Err(Error::BudgetExceeded(BudgetKind::RasterBytes).into());
            }
            self.matched = Some(MatchedEntry {
                key: match_key,
                size,
                cells,
            });
            self.stats.matches += 1;
            stages.matched = true;
        } else {
            self.stats.matched_hits += 1;
        }

        let matched = self
            .matched
            .as_ref()
            .ok_or(Error::Malformed(MalformedReason::InvalidConfiguration))?;
        let frame = publish_frame(
            matched,
            settings.metadata(),
            request.tint,
            glyphs,
            budget,
            cancellation,
        )?;
        if request.tint.is_some() {
            self.stats.tints += 1;
            stages.tinted = true;
        }
        Ok(PipelineOutput {
            frame,
            grid_mapping,
            sampling_identity,
            adjustment_identity,
            matcher_identity,
            normalization_warning,
            stages,
        })
    }
}

fn normalized_bytes(raster: &NormalizedRaster) -> u64 {
    u64::from(raster.width())
        .saturating_mul(u64::from(raster.height()))
        .saturating_mul(size_of::<crate::LinearPremultipliedRgba>() as u64)
}

fn cell_bytes(cells: usize) -> u64 {
    (cells as u64).saturating_mul(size_of::<AsciiCell>() as u64)
}

fn matcher_lattice_needs(
    glyphs: &GlyphTable,
    settings: &ConversionSettings<'_>,
    matcher: MatcherMode,
) -> Result<(Option<PatchDimensions>, bool), Error> {
    Ok(match matcher {
        MatcherMode::Density => (settings.sampling().patch(), settings.color_fit().is_some()),
        MatcherMode::Structural | MatcherMode::Contour(_) => (
            Some(PatchDimensions::new(
                glyphs.cell_width(),
                glyphs.cell_height(),
            )?),
            true,
        ),
    })
}

fn run_matcher(
    source: ConversionSource<'_>,
    glyphs: &GlyphTable,
    settings: &ConversionSettings<'_>,
    matcher: MatcherMode,
    budget: &Budget,
    resources: &NormalizedRasterResources,
) -> Result<(GridSize, Vec<AsciiCell>), DensityConversionError> {
    let frame = match matcher {
        MatcherMode::Density => {
            convert_density_source(source, glyphs, settings, budget, resources)?.into_frame()
        }
        MatcherMode::Structural => {
            convert_structural_source(source, glyphs, settings, None, budget)?
        }
        MatcherMode::Contour(options) => {
            convert_contour_source(source, glyphs, settings, options, budget)?.into_frame()
        }
    };
    let size = frame.size();
    let mut cells = Vec::new();
    cells
        .try_reserve_exact(frame.cells().len())
        .map_err(|_| Error::AllocationFailed)?;
    cells.extend_from_slice(frame.cells());
    Ok((size, cells))
}

fn publish_frame(
    matched: &MatchedEntry,
    metadata: FrameMetadata,
    tint: Option<PostRenderTint>,
    glyphs: &GlyphTable,
    budget: &Budget,
    cancellation: &CancellationToken,
) -> Result<AsciiFrame, Error> {
    let mut cells = Vec::new();
    cells
        .try_reserve_exact(matched.cells.len())
        .map_err(|_| Error::AllocationFailed)?;
    for (index, cell) in matched.cells.iter().enumerate() {
        if index.is_multiple_of(1024) && cancellation.is_cancelled() {
            return Err(Error::Cancelled);
        }
        cells.push(match tint {
            Some(tint) => AsciiCell::new(
                cell.glyph(),
                tint.apply(cell.fg_srgba8()),
                tint.apply(cell.bg_srgba8()),
            ),
            None => *cell,
        });
    }
    let glyph_count = u32::try_from(glyphs.glyphs().len()).map_err(|_| Error::SizeOverflow)?;
    AsciiFrame::try_new(
        matched.size,
        metadata,
        cells,
        glyph_count,
        budget,
        cancellation,
    )
}

fn match_key(
    source: SourceKey,
    sampling: SamplingIdentity,
    adjustment: Option<AdjustmentIdentity>,
    matcher: &[u8; 32],
) -> [u8; 32] {
    let mut digest = Sha256::new();
    digest.update(b"asciiwall-pipeline-match-key\0");
    digest.update(PIPELINE_CACHE_VERSION.to_le_bytes());
    digest.update(source.as_bytes());
    digest.update(sampling.as_bytes());
    match adjustment {
        Some(identity) => {
            digest.update([1]);
            digest.update(identity.as_bytes());
        }
        None => digest.update([0]),
    }
    digest.update(matcher);
    digest.finalize().into()
}

fn update_color(digest: &mut Sha256, color: LinearRgb) {
    for channel in [color.red(), color.green(), color.blue()] {
        digest.update(channel.to_bits().to_le_bytes());
    }
}

/// Identity of every matching input outside sampling and adjustments.
fn matcher_identity(
    glyphs: &GlyphTable,
    settings: &ConversionSettings<'_>,
    matcher: MatcherMode,
) -> Result<[u8; 32], Error> {
    let mut digest = Sha256::new();
    digest.update(b"asciiwall-pipeline-matcher\0");
    digest.update(PIPELINE_CACHE_VERSION.to_le_bytes());
    digest.update(glyphs.fingerprint());
    update_color(&mut digest, settings.foreground());
    update_color(&mut digest, settings.background());
    digest.update(cache_identity(settings.dither()).as_bytes());
    let weights = settings.reconstruction_weights();
    for weight in [
        weights.reconstruction(),
        weights.descriptor(),
        weights.tone(),
        weights.temporal(),
    ] {
        digest.update(weight.to_bits().to_le_bytes());
    }
    match settings.color_fit() {
        Some((palette, strategy)) => {
            digest.update([1]);
            digest.update(palette.cache_identity());
            match strategy {
                ColorFitStrategy::FixedBackground(color) => {
                    digest.update([0]);
                    update_color(&mut digest, color);
                }
                ColorFitStrategy::TwoColorLeastSquares => digest.update([1]),
            }
        }
        None => digest.update([0]),
    }
    match matcher {
        MatcherMode::Density => digest.update([0]),
        MatcherMode::Structural => digest.update([1]),
        MatcherMode::Contour(options) => {
            digest.update([2]);
            digest.update(
                u64::try_from(options.max_candidates())
                    .map_err(|_| Error::SizeOverflow)?
                    .to_le_bytes(),
            );
            for value in [
                options.contrast_threshold(),
                options.edge_threshold(),
                options.tone_weight(),
                options.contour_weight(),
                options.shape_weight(),
            ] {
                digest.update(value.to_bits().to_le_bytes());
            }
        }
    }
    Ok(digest.finalize().into())
}
