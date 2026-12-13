//! Honest comparisons and the paused-frame developer inspector.
//!
//! A comparison is only meaningful when both sides share the same source, crop/fit, sampling
//! filter, grid, color space, seed and scene time. [`ComparisonBasis`] captures those fields for
//! every [`PreviewFrame`]; comparisons refuse mismatched bases and name the differing fields
//! instead of showing a misleading side-by-side.
//!
//! The inspector reports only derived per-cell statistics (glyph, mean luminance, colors,
//! matcher score). It never returns or formats source pixel payloads, and it reports a matching
//! score only for the matcher that actually produced the cell.

use std::fmt;

use ascii_convert::{DitherMode, FitTransform, GlyphTable, NormalizedRasterResources};
use ascii_core::{Budget, GlyphTableId};

use crate::preview::{
    ComparisonBasis, Matcher, PreviewError, PreviewFidelity, PreviewFrame, PreviewJob,
    PreviewRequest, render_with_matcher,
};

/// A field that differs between two comparison bases.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum BasisField {
    Source,
    ColorSpace,
    Crop,
    Filter,
    Grid,
    Seed,
    Time,
    Sampling,
}

/// Lists every basis field on which `left` and `right` differ.
#[must_use]
pub fn basis_differences(left: &ComparisonBasis, right: &ComparisonBasis) -> Vec<BasisField> {
    let mut fields = Vec::new();
    if left.source_dimensions != right.source_dimensions {
        fields.push(BasisField::Source);
    }
    if left.color != right.color {
        fields.push(BasisField::ColorSpace);
    }
    if left.fit != right.fit {
        fields.push(BasisField::Crop);
    }
    if left.filter != right.filter {
        fields.push(BasisField::Filter);
    }
    if left.grid != right.grid {
        fields.push(BasisField::Grid);
    }
    if left.seed != right.seed {
        fields.push(BasisField::Seed);
    }
    if left.time != right.time {
        fields.push(BasisField::Time);
    }
    if left.sampling_identity != right.sampling_identity && fields.is_empty() {
        fields.push(BasisField::Sampling);
    }
    fields
}

/// A comparison could not be shown honestly.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ComparisonError {
    /// The two sides were produced with different source/crop/grid/color-space/seed/time.
    BasisMismatch(Vec<BasisField>),
    /// Structural matching cannot run with dithering, so density/structural would differ in
    /// more than the matcher.
    DitherIncompatible,
    /// Rendering a side failed.
    Preview(PreviewError),
}

impl fmt::Display for ComparisonError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BasisMismatch(fields) => write!(
                formatter,
                "not an honest comparison: the sides differ in {fields:?}"
            ),
            Self::DitherIncompatible => {
                formatter.write_str("turn dithering off to compare density and structural matching")
            }
            Self::Preview(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for ComparisonError {}

impl From<PreviewError> for ComparisonError {
    fn from(error: PreviewError) -> Self {
        Self::Preview(error)
    }
}

/// Original raster versus its ASCII conversion. The original is drawn through the frame's exact
/// fit transform so cells and source pixels line up.
#[derive(Debug)]
pub struct OriginalAsciiComparison<'a> {
    ascii: &'a PreviewFrame,
}

impl<'a> OriginalAsciiComparison<'a> {
    #[must_use]
    pub const fn new(ascii: &'a PreviewFrame) -> Self {
        Self { ascii }
    }

    #[must_use]
    pub const fn ascii(&self) -> &'a PreviewFrame {
        self.ascii
    }

    /// Mapping the original-raster pane must use; identical to the conversion's sampling.
    #[must_use]
    pub const fn original_transform(&self) -> FitTransform {
        self.ascii.transform()
    }

    #[must_use]
    pub const fn basis(&self) -> &'a ComparisonBasis {
        self.ascii.basis()
    }
}

/// Density versus structural matching of the same source, crop, grid, colors, seed and time.
#[derive(Debug)]
pub struct MatcherComparison {
    density: PreviewFrame,
    structural: PreviewFrame,
}

impl MatcherComparison {
    #[must_use]
    pub const fn density(&self) -> &PreviewFrame {
        &self.density
    }

    #[must_use]
    pub const fn structural(&self) -> &PreviewFrame {
        &self.structural
    }

    /// The shared basis of both sides.
    #[must_use]
    pub const fn basis(&self) -> &ComparisonBasis {
        self.density.basis()
    }
}

/// Renders both matchers from one request. Only the matcher differs between the sides.
pub fn compare_matchers(
    request: &PreviewRequest<'_>,
    fidelity: PreviewFidelity,
    budget: &Budget,
    resources: &NormalizedRasterResources,
) -> Result<MatcherComparison, ComparisonError> {
    if request.plan.dither != DitherMode::Off {
        return Err(ComparisonError::DitherIncompatible);
    }
    let job = PreviewJob::detached(ascii_core::Generation::INITIAL, fidelity);
    let density = render_with_matcher(request, &job, Matcher::Density, budget, resources)?;
    let structural = render_with_matcher(request, &job, Matcher::Structural, budget, resources)?;
    let differences = basis_differences(density.basis(), structural.basis());
    if !differences.is_empty() {
        return Err(ComparisonError::BasisMismatch(differences));
    }
    Ok(MatcherComparison {
        density,
        structural,
    })
}

/// Before/after settings comparison; accepted only on an identical basis.
#[derive(Debug)]
pub struct BeforeAfterComparison {
    before: PreviewFrame,
    after: PreviewFrame,
}

impl BeforeAfterComparison {
    /// Pairs two frames, refusing them if their bases differ.
    pub fn new(before: PreviewFrame, after: PreviewFrame) -> Result<Self, ComparisonError> {
        let differences = basis_differences(before.basis(), after.basis());
        if differences.is_empty() {
            Ok(Self { before, after })
        } else {
            Err(ComparisonError::BasisMismatch(differences))
        }
    }

    #[must_use]
    pub const fn before(&self) -> &PreviewFrame {
        &self.before
    }

    #[must_use]
    pub const fn after(&self) -> &PreviewFrame {
        &self.after
    }

    /// Number of cells whose glyph or colors changed.
    #[must_use]
    pub fn changed_cells(&self) -> usize {
        self.before
            .frame()
            .cells()
            .iter()
            .zip(self.after.frame().cells())
            .filter(|(before, after)| before != after)
            .count()
    }
}

/// A cell's matching score, reported only for the matcher that chose the cell.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MatchScore {
    /// Density matcher objective: `|glyph coverage - target coverage|`, where the target is the
    /// cell's mean linear luminance mapped between background and foreground luminance.
    DensityCoverage {
        target_coverage: f64,
        glyph_coverage: f64,
        error: f64,
    },
    /// The structural matcher chose this cell; the engine does not expose its per-cell score,
    /// so no structural score (and no density score) is claimed.
    StructuralNotExposed,
    /// Dithering perturbed this cell's target; an undithered score would be misleading.
    DitheredNotReported,
    /// Inspector patches were not retained for this frame.
    Unavailable,
}

/// Derived statistics for one inspected cell. Contains no source pixel samples.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CellInspection {
    pub column: u32,
    pub row: u32,
    pub glyph: char,
    pub glyph_slot: u32,
    /// Mean linear luminance of the cell's sampled footprint, if patches were retained.
    pub luminance: Option<f32>,
    pub foreground_srgba8: [u8; 4],
    pub background_srgba8: [u8; 4],
    pub matcher: Matcher,
    pub score: MatchScore,
}

/// The inspector could not describe the requested cell.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InspectError {
    OutOfBounds,
    GlyphTableMismatch,
}

impl fmt::Display for InspectError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::OutOfBounds => "cell is outside the frame",
            Self::GlyphTableMismatch => "glyph table does not match the frame",
        })
    }
}

impl std::error::Error for InspectError {}

/// Inspects one cell of a (paused) preview frame.
pub fn inspect_cell(
    frame: &PreviewFrame,
    glyphs: &GlyphTable,
    column: u32,
    row: u32,
) -> Result<CellInspection, InspectError> {
    if GlyphTableId::new(*glyphs.fingerprint()) != frame.glyph_table_id {
        return Err(InspectError::GlyphTableMismatch);
    }
    let grid = frame.effective_grid();
    if column >= grid.columns() || row >= grid.rows() {
        return Err(InspectError::OutOfBounds);
    }
    let index = usize::try_from(u64::from(row) * u64::from(grid.columns()) + u64::from(column))
        .map_err(|_| InspectError::OutOfBounds)?;
    let cell = *frame
        .frame()
        .cells()
        .get(index)
        .ok_or(InspectError::OutOfBounds)?;
    let record = glyphs
        .glyphs()
        .get(usize::try_from(cell.glyph()).map_err(|_| InspectError::GlyphTableMismatch)?)
        .ok_or(InspectError::GlyphTableMismatch)?;
    let luminance = frame
        .patches()
        .and_then(|patches| patches.descriptor(index))
        .map(ascii_convert::PatchDescriptors::mean_luminance);
    let score = match (frame.matcher(), frame.dither, luminance) {
        (Matcher::Structural, _, _) => MatchScore::StructuralNotExposed,
        (Matcher::Density, DitherMode::Off, Some(luminance)) => {
            let foreground = frame.foreground.luminance().value();
            let background = frame.background.luminance().value();
            let target =
                ((f64::from(luminance) - background) / (foreground - background)).clamp(0.0, 1.0);
            let glyph_coverage = f64::from(record.mean_coverage());
            MatchScore::DensityCoverage {
                target_coverage: target,
                glyph_coverage,
                error: (glyph_coverage - target).abs(),
            }
        }
        (Matcher::Density, DitherMode::Off, None) => MatchScore::Unavailable,
        (Matcher::Density, _, _) => MatchScore::DitheredNotReported,
    };
    Ok(CellInspection {
        column,
        row,
        glyph: record.character(),
        glyph_slot: cell.glyph(),
        luminance,
        foreground_srgba8: cell.fg_srgba8(),
        background_srgba8: cell.bg_srgba8(),
        matcher: frame.matcher(),
        score,
    })
}
