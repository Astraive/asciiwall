//! Fitted display-resolution samples and the bounded artistic-adjustment stage.
//!
//! When non-identity [`AdjustmentSettings`] are configured, conversion runs in explicit stages:
//!
//! 1. the source is normalized (orientation, transfer decoding, alpha) exactly as without
//!    adjustments;
//! 2. the shared [`FitTransform`](crate::FitTransform) resamples it onto a cell-aligned lattice
//!    (the *fitted raster*) with the configured box/nearest filter, letterbox pixels taking the
//!    configured background;
//! 3. exposure, contrast, artistic gamma, saturation, and bounded edge emphasis run over the
//!    fitted content rectangle only, so letterboxes stay the exact background;
//! 4. the matcher quantizes the adjusted lattice with an exact cell-aligned box integration.
//!
//! The lattice is the least common multiple of every sample grid the matcher reads per cell: one
//! luminance sample, the optional retained patch, and the cell-sized color patch used by color
//! fitting and structural/contour reconstruction. Each matcher sample therefore averages whole
//! fitted pixels and no second resampling error is introduced. Identity settings skip every stage
//! here, so the default path stays bit-for-bit unchanged.

use std::mem::size_of;
use std::vec::Vec;

use ascii_core::{Budget, BudgetKind, CancellationToken, Error, GridSize, MalformedReason};

use crate::adjustments::{
    AdjustmentError, AdjustmentIdentity, AdjustmentSettings, apply_adjustments,
};
use crate::color::{LinearRgb, NormalizedRaster, NormalizedRasterResources};
use crate::density::{ConversionSettings, GridSizing};
use crate::sampling::{CropRect, FitMode, PatchDimensions, SamplingOptions, SamplingPlan};

/// Largest lattice extent per cell axis. Larger least common multiples are rejected before any
/// allocation because they would multiply fitted storage without improving the matcher input.
pub(crate) const MAX_FITTED_LATTICE: u32 = 256;

/// Cell-aligned linear-light samples after fit/resampling and before adjustments.
#[derive(Debug)]
pub(crate) struct FittedRaster {
    grid: GridSize,
    lattice_x: u32,
    lattice_y: u32,
    width: u32,
    height: u32,
    pixels: Vec<LinearRgb>,
    coverage_x: Vec<f64>,
    coverage_y: Vec<f64>,
    background: LinearRgb,
}

impl FittedRaster {
    pub(crate) const fn grid(&self) -> GridSize {
        self.grid
    }

    pub(crate) const fn lattice(&self) -> (u32, u32) {
        (self.lattice_x, self.lattice_y)
    }

    pub(crate) fn retained_bytes(&self) -> Result<u64, Error> {
        fitted_bytes(self.width, self.height)
    }

    #[cfg(test)]
    pub(crate) fn pixels(&self) -> &[LinearRgb] {
        &self.pixels
    }
}

fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let next = a % b;
        a = b;
        b = next;
    }
    a
}

fn lcm(a: u32, b: u32) -> Result<u32, Error> {
    let (a, b) = (u64::from(a), u64::from(b));
    let value = (a / gcd(a, b)).checked_mul(b).ok_or(Error::SizeOverflow)?;
    u32::try_from(value).map_err(|_| Error::SizeOverflow)
}

/// Returns the per-cell fitted lattice for a matcher that reads one luminance sample, an optional
/// retained patch, and (when `cell_color` is set) a cell-sized color patch.
pub(crate) fn fitted_lattice(
    cell_width: u32,
    cell_height: u32,
    patch: Option<PatchDimensions>,
    cell_color: bool,
) -> Result<(u32, u32), Error> {
    if cell_width == 0 || cell_height == 0 {
        return Err(Error::Malformed(MalformedReason::EmptyDimensions));
    }
    let mut lattice = (1, 1);
    if let Some(patch) = patch {
        lattice = (
            lcm(lattice.0, patch.width())?,
            lcm(lattice.1, patch.height())?,
        );
    }
    if cell_color {
        lattice = (lcm(lattice.0, cell_width)?, lcm(lattice.1, cell_height)?);
    }
    if lattice.0 > MAX_FITTED_LATTICE || lattice.1 > MAX_FITTED_LATTICE {
        return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
    }
    Ok(lattice)
}

fn fitted_bytes(width: u32, height: u32) -> Result<u64, Error> {
    let pixels = u64::from(width)
        .checked_mul(u64::from(height))
        .ok_or(Error::SizeOverflow)?;
    let pixel_bytes = pixels
        .checked_mul(u64::try_from(size_of::<LinearRgb>()).map_err(|_| Error::SizeOverflow)?)
        .ok_or(Error::SizeOverflow)?;
    let coverage_bytes = u64::from(width)
        .checked_add(u64::from(height))
        .and_then(|count| count.checked_mul(u64::try_from(size_of::<f64>()).ok()?))
        .ok_or(Error::SizeOverflow)?;
    pixel_bytes
        .checked_add(coverage_bytes)
        .ok_or(Error::SizeOverflow)
}

/// Returns `(width, height, retained bytes, work units)` of the fitted stage for `plan`.
pub(crate) fn fitted_cost(
    plan: SamplingPlan,
    grid: GridSize,
    cell_width: u32,
    cell_height: u32,
    lattice: (u32, u32),
) -> Result<(u32, u32, u64, u64), Error> {
    let width = grid
        .columns()
        .checked_mul(lattice.0)
        .ok_or(Error::SizeOverflow)?;
    let height = grid
        .rows()
        .checked_mul(lattice.1)
        .ok_or(Error::SizeOverflow)?;
    let bytes = fitted_bytes(width, height)?;
    let taps = plan.lattice_taps(cell_width, cell_height, lattice.0, lattice.1)?;
    let work = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|samples| samples.checked_mul(taps))
        .ok_or(Error::SizeOverflow)?;
    Ok((width, height, bytes, work))
}

/// Resamples `normalized` onto the cell-aligned lattice using the published transform and filter.
///
/// `budget` must describe only what remains for this stage: its raster ceiling covers the fitted
/// samples and coverage vectors, and its work ceiling covers the conservative tap bound.
#[allow(clippy::too_many_arguments)]
pub(crate) fn fit_raster(
    normalized: &NormalizedRaster,
    plan: SamplingPlan,
    grid: GridSize,
    cell_width: u32,
    cell_height: u32,
    lattice: (u32, u32),
    background: LinearRgb,
    budget: &Budget,
    cancellation: &CancellationToken,
) -> Result<FittedRaster, Error> {
    if cancellation.is_cancelled() {
        return Err(Error::Cancelled);
    }
    let (width, height, bytes, work) = fitted_cost(plan, grid, cell_width, cell_height, lattice)?;
    if bytes > budget.max_raster_bytes() {
        return Err(Error::BudgetExceeded(BudgetKind::RasterBytes));
    }
    if work > budget.max_work_units() {
        return Err(Error::BudgetExceeded(BudgetKind::WorkUnits));
    }
    let count =
        usize::try_from(u64::from(width) * u64::from(height)).map_err(|_| Error::SizeOverflow)?;
    let mut pixels = Vec::new();
    pixels
        .try_reserve_exact(count)
        .map_err(|_| Error::AllocationFailed)?;
    pixels.resize(count, background);
    let coverage_x = axis_coverage(
        width,
        lattice.0,
        cell_width,
        plan.transform().display_rect().x(),
        plan.transform().display_rect().right(),
    )?;
    let coverage_y = axis_coverage(
        height,
        lattice.1,
        cell_height,
        plan.transform().display_rect().y(),
        plan.transform().display_rect().bottom(),
    )?;
    let row_stride = usize::try_from(width).map_err(|_| Error::SizeOverflow)?;
    let mut taps = 0_u64;
    for row in 0..grid.rows() {
        for column in 0..grid.columns() {
            let origin_x = usize::try_from(column * lattice.0).map_err(|_| Error::SizeOverflow)?;
            let origin_y = usize::try_from(row * lattice.1).map_err(|_| Error::SizeOverflow)?;
            plan.sample_color_lattice(
                normalized,
                column,
                row,
                cell_width,
                cell_height,
                lattice.0,
                lattice.1,
                background,
                cancellation,
                &mut taps,
                |x, y, color| {
                    let index = (origin_y + y as usize) * row_stride + origin_x + x as usize;
                    pixels[index] = color;
                },
            )?;
        }
    }
    if cancellation.is_cancelled() {
        return Err(Error::Cancelled);
    }
    Ok(FittedRaster {
        grid,
        lattice_x: lattice.0,
        lattice_y: lattice.1,
        width,
        height,
        pixels,
        coverage_x,
        coverage_y,
        background,
    })
}

/// Fraction of each fitted pixel column/row inside the published display content rectangle.
fn axis_coverage(
    extent: u32,
    lattice: u32,
    cell_extent: u32,
    content_start: f64,
    content_end: f64,
) -> Result<Vec<f64>, Error> {
    let count = usize::try_from(extent).map_err(|_| Error::SizeOverflow)?;
    let mut coverage = Vec::new();
    coverage
        .try_reserve_exact(count)
        .map_err(|_| Error::AllocationFailed)?;
    let pitch = f64::from(cell_extent) / f64::from(lattice);
    for index in 0..extent {
        let start = f64::from(index) * pitch;
        let end = f64::from(index + 1) * pitch;
        let overlap = (end.min(content_end) - start.max(content_start)).max(0.0);
        coverage.push((overlap / pitch).clamp(0.0, 1.0));
    }
    Ok(coverage)
}

/// Work units charged by [`adjust_fitted`] for a fitted raster: adjustment kernel work over the
/// content rectangle plus one unit per output pixel.
pub(crate) fn adjustment_cost(
    fitted: &FittedRaster,
    settings: AdjustmentSettings,
) -> Result<(u64, u64), Error> {
    let (content_width, content_height) = content_extent(fitted);
    let content = u64::from(content_width) * u64::from(content_height);
    let kernel = if settings.edge.is_some_and(|edge| edge.gain != 0.0) {
        9
    } else {
        1
    };
    let work = content
        .checked_mul(kernel)
        .and_then(|work| work.checked_add(u64::from(fitted.width) * u64::from(fitted.height)))
        .ok_or(Error::SizeOverflow)?;
    // Unmixed content input, adjusted content output, and the opaque normalized result.
    let content_bytes = content
        .checked_mul(2 * u64::try_from(size_of::<LinearRgb>()).map_err(|_| Error::SizeOverflow)?)
        .ok_or(Error::SizeOverflow)?;
    let output_bytes = u64::from(fitted.width)
        .checked_mul(u64::from(fitted.height))
        .and_then(|pixels| {
            pixels.checked_mul(u64::try_from(size_of::<crate::LinearPremultipliedRgba>()).ok()?)
        })
        .ok_or(Error::SizeOverflow)?;
    let bytes = content_bytes
        .checked_add(output_bytes)
        .ok_or(Error::SizeOverflow)?;
    Ok((bytes, work))
}

fn content_range(coverage: &[f64]) -> (usize, usize) {
    let first = coverage.iter().position(|value| *value > 0.0);
    let last = coverage.iter().rposition(|value| *value > 0.0);
    match (first, last) {
        (Some(first), Some(last)) => (first, last + 1),
        _ => (0, 0),
    }
}

fn content_extent(fitted: &FittedRaster) -> (u32, u32) {
    let (x0, x1) = content_range(&fitted.coverage_x);
    let (y0, y1) = content_range(&fitted.coverage_y);
    (
        u32::try_from(x1 - x0).unwrap_or(u32::MAX),
        u32::try_from(y1 - y0).unwrap_or(u32::MAX),
    )
}

/// Applies validated non-identity adjustments to the fitted content and returns the opaque
/// adjusted lattice as a normalized raster for the matcher.
///
/// Pixels are unmixed from the background by their exact geometric content coverage, adjusted,
/// and re-mixed, so letterbox pixels remain the background and partially covered edge pixels keep
/// their coverage. Edge emphasis replicates samples at the content boundary.
pub(crate) fn adjust_fitted(
    fitted: &FittedRaster,
    settings: AdjustmentSettings,
    budget: &Budget,
    cancellation: &CancellationToken,
    resources: &NormalizedRasterResources,
) -> Result<NormalizedRaster, Error> {
    let settings = settings.validate().map_err(adjustment_core_error)?;
    let (bytes, work) = adjustment_cost(fitted, settings)?;
    if bytes > budget.max_raster_bytes() {
        return Err(Error::BudgetExceeded(BudgetKind::RasterBytes));
    }
    if work > budget.max_work_units() {
        return Err(Error::BudgetExceeded(BudgetKind::WorkUnits));
    }
    let (x0, x1) = content_range(&fitted.coverage_x);
    let (y0, y1) = content_range(&fitted.coverage_y);
    let row_stride = usize::try_from(fitted.width).map_err(|_| Error::SizeOverflow)?;
    let content_width = x1 - x0;
    let content_height = y1 - y0;
    let adjusted = if content_width == 0 || content_height == 0 {
        Vec::new()
    } else {
        let mut content = Vec::new();
        content
            .try_reserve_exact(content_width * content_height)
            .map_err(|_| Error::AllocationFailed)?;
        let background = fitted.background;
        for y in y0..y1 {
            if cancellation.is_cancelled() {
                return Err(Error::Cancelled);
            }
            for x in x0..x1 {
                let coverage = fitted.coverage_x[x] * fitted.coverage_y[y];
                let mixed = fitted.pixels[y * row_stride + x];
                content.push(unmix(mixed, background, coverage)?);
            }
        }
        let content_bytes = u64::try_from(content.len() * size_of::<LinearRgb>())
            .map_err(|_| Error::SizeOverflow)?;
        let adjustment_budget = Budget::new(
            budget.max_frame_bytes(),
            content_bytes.saturating_mul(2),
            budget.max_work_units(),
        );
        apply_adjustments(
            &content,
            content_width,
            content_height,
            settings,
            &adjustment_budget,
            cancellation,
        )
        .map_err(adjustment_core_error)?
    };
    let background = fitted.background;
    NormalizedRaster::from_opaque_linear(
        fitted.width,
        fitted.height,
        resources,
        cancellation,
        |index| {
            let x = index % row_stride;
            let y = index / row_stride;
            if x < x0 || x >= x1 || y < y0 || y >= y1 {
                return Ok(fitted.pixels[index]);
            }
            let coverage = fitted.coverage_x[x] * fitted.coverage_y[y];
            let content = adjusted[(y - y0) * content_width + (x - x0)];
            mix(content, background, coverage)
        },
    )
}

fn unmix(mixed: LinearRgb, background: LinearRgb, coverage: f64) -> Result<LinearRgb, Error> {
    if coverage >= 1.0 {
        return Ok(mixed);
    }
    let unmix_channel =
        |value: f64, back: f64| ((value - back * (1.0 - coverage)) / coverage).clamp(0.0, 1.0);
    LinearRgb::new(
        unmix_channel(mixed.red(), background.red()),
        unmix_channel(mixed.green(), background.green()),
        unmix_channel(mixed.blue(), background.blue()),
    )
    .map_err(|_| Error::Malformed(MalformedReason::InvalidConfiguration))
}

fn mix(content: LinearRgb, background: LinearRgb, coverage: f64) -> Result<LinearRgb, Error> {
    if coverage >= 1.0 {
        return Ok(content);
    }
    let mix_channel =
        |value: f64, back: f64| (value * coverage + back * (1.0 - coverage)).clamp(0.0, 1.0);
    LinearRgb::new(
        mix_channel(content.red(), background.red()),
        mix_channel(content.green(), background.green()),
        mix_channel(content.blue(), background.blue()),
    )
    .map_err(|_| Error::Malformed(MalformedReason::InvalidConfiguration))
}

pub(crate) fn adjustment_core_error(error: AdjustmentError) -> Error {
    match error {
        AdjustmentError::InvalidSettings | AdjustmentError::InvalidSample => {
            Error::Malformed(MalformedReason::InvalidConfiguration)
        }
        AdjustmentError::SizeOverflow => Error::SizeOverflow,
        AdjustmentError::Operation(error) => error,
    }
}

/// Settings for the matcher pass over an adjusted lattice: a fixed surface of exactly `grid`
/// cells, an exact full-raster crop, box integration, the original patch policy, and no
/// adjustments.
pub(crate) fn adjusted_pass_settings<'a>(
    settings: ConversionSettings<'a>,
    grid: GridSize,
    cell_width: u32,
    cell_height: u32,
) -> Result<ConversionSettings<'a>, Error> {
    let width = grid
        .columns()
        .checked_mul(cell_width)
        .ok_or(Error::SizeOverflow)?;
    let height = grid
        .rows()
        .checked_mul(cell_height)
        .ok_or(Error::SizeOverflow)?;
    let full = CropRect::new(0.0, 0.0, 1.0, 1.0)?;
    Ok(settings
        .with_sizing(GridSizing::fixed_pixel_surface(width, height))
        .with_sampling(SamplingOptions::new(
            FitMode::CustomCrop(full),
            crate::SamplingFilter::Box,
            settings.sampling().patch(),
        ))
        .without_adjustments())
}

/// Identity reported by a conversion whose adjustments ran in the pipeline.
pub(crate) fn adjustment_identity_of(
    settings: Option<AdjustmentSettings>,
) -> Result<Option<AdjustmentIdentity>, Error> {
    settings
        .map(|settings| settings.identity().map_err(adjustment_core_error))
        .transpose()
}
