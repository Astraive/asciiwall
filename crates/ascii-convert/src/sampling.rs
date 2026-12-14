//! Shared CPU geometry and box sampling for density conversion.
//!
//! Orientation, sample format, transfer function, and alpha are normalized first by the color
//! normalizer. The resulting top-down linear-premultiplied raster is then fitted here, before any
//! artistic adjustment. Coordinates describe pixel edges. `Contain` preserves the complete source
//! in a centered display rectangle and treats letterbox pixels as the configured background;
//! `Cover` preserves aspect and crops the centered source rectangle; `CustomCrop` maps the exact
//! normalized crop rectangle to the display rectangle (independently on each axis). The returned
//! transform is the same affine mapping used for box/nearest sampling and preview/pointer mapping.
//!
//! `Box` integrates source pixel-square overlap weights over the inverse-mapped destination cell
//! or subcell rectangle. Regions outside a contain rectangle contribute background. `Nearest`
//! samples the source pixel containing the inverse-mapped sample center (`floor` on each axis;
//! exact source right/bottom edges select the last pixel). Both policies are deterministic.

use std::mem::size_of;
use std::vec::Vec;

use ascii_core::{
    Budget, BudgetKind, CancellationToken, Error, GridSize, MalformedReason, RasterFrameView,
};
use sha2::{Digest, Sha256};

use crate::color::{
    ColorNormalizationError, LinearPremultipliedRgba, LinearRgb, NormalizedRaster,
    resolve_raster_metadata,
};

const MAX_EXACT_F64_INTEGER: u64 = 1_u64 << 53;

// Bound centering error independently of content extent to avoid visible margin skew.
const MAX_CENTERING_ERROR_PIXELS: f64 = 0.125;

const MAX_PATCH_DIMENSION: u32 = 64;
const MAX_PATCH_PIXELS: u64 = 4096;
const SAMPLER_CANCEL_INTERVAL: u64 = 256;
const PATCH_INITIALIZATION_CANCEL_INTERVAL: usize = 256;
#[cfg(test)]
pub(crate) type SampleCancellationPoll<'a> = dyn Fn(usize, &[f32]) -> bool + 'a;

/// A pixel-edge rectangle in source or destination coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SamplingRect {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

impl SamplingRect {
    /// Creates a finite, positive-area rectangle.
    pub fn new(x: f64, y: f64, width: f64, height: f64) -> Result<Self, Error> {
        if !x.is_finite()
            || !y.is_finite()
            || !width.is_finite()
            || !height.is_finite()
            || width <= 0.0
            || height <= 0.0
        {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        let x = if x == 0.0 { 0.0 } else { x };
        let y = if y == 0.0 { 0.0 } else { y };
        let right = x + width;
        let bottom = y + height;
        if !right.is_finite() || !bottom.is_finite() {
            return Err(Error::SizeOverflow);
        }
        Ok(Self {
            x,
            y,
            width,
            height,
        })
    }

    /// Returns the left pixel-edge coordinate.
    #[must_use]
    pub const fn x(self) -> f64 {
        self.x
    }

    /// Returns the top pixel-edge coordinate.
    #[must_use]
    pub const fn y(self) -> f64 {
        self.y
    }

    /// Returns the horizontal extent.
    #[must_use]
    pub const fn width(self) -> f64 {
        self.width
    }

    /// Returns the vertical extent.
    #[must_use]
    pub const fn height(self) -> f64 {
        self.height
    }

    fn edges_preserve_extent_within_f64_rounding(self) -> bool {
        let right = self.right();
        let bottom = self.bottom();
        let width_error = ((right - self.x) - self.width).abs();
        let height_error = ((bottom - self.y) - self.height).abs();
        let width_tolerance = edge_rounding_tolerance(self.x, right, self.width);
        let height_tolerance = edge_rounding_tolerance(self.y, bottom, self.height);
        width_error <= width_tolerance && height_error <= height_tolerance
    }

    pub(crate) fn right(self) -> f64 {
        self.x + self.width
    }

    pub(crate) fn bottom(self) -> f64 {
        self.y + self.height
    }
}

fn centered_offset(container_extent: f64, content_extent: f64) -> Result<f64, Error> {
    let offset = ((container_extent - content_extent).max(0.0)) * 0.5;
    let end = offset + content_extent;
    let trailing_margin = (container_extent - end).max(0.0);
    let local_precision = 8.0 * f64::EPSILON * offset.abs().max(end.abs()).max(content_extent);
    let centering_tolerance = local_precision.min(MAX_CENTERING_ERROR_PIXELS);
    if (offset - trailing_margin).abs() > centering_tolerance {
        return Err(Error::SizeOverflow);
    }
    Ok(offset)
}

// Account for precision at the coordinate origin, but cap tolerance at a safe fraction of extent.

fn edge_rounding_tolerance(start: f64, end: f64, extent: f64) -> f64 {
    const MAX_EXTENT_FRACTION: f64 = 0.125;
    let local_precision = 8.0 * f64::EPSILON * start.abs().max(end.abs()).max(extent);
    local_precision.min(extent * MAX_EXTENT_FRACTION)
}

/// A normalized source crop, expressed as left/top/right/bottom fractions in `[0, 1]`.
///
/// The right and bottom edges are exclusive for pixel-area integration. The crop is mapped
/// exactly to the destination rectangle by `FitMode::CustomCrop`; callers wanting aspect-preserving
/// center crop should use `FitMode::Cover` instead.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CropRect {
    left: f64,
    top: f64,
    right: f64,
    bottom: f64,
}

impl CropRect {
    /// Validates normalized left, top, right, and bottom crop edges.
    pub fn new(left: f64, top: f64, right: f64, bottom: f64) -> Result<Self, Error> {
        if !left.is_finite()
            || !top.is_finite()
            || !right.is_finite()
            || !bottom.is_finite()
            || left < 0.0
            || top < 0.0
            || right > 1.0
            || bottom > 1.0
            || left >= right
            || top >= bottom
        {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        let left = if left == 0.0 { 0.0 } else { left };
        let top = if top == 0.0 { 0.0 } else { top };
        let right = if right == 0.0 { 0.0 } else { right };
        let bottom = if bottom == 0.0 { 0.0 } else { bottom };
        Ok(Self {
            left,
            top,
            right,
            bottom,
        })
    }

    /// Returns the normalized left edge.
    #[must_use]
    pub const fn left(self) -> f64 {
        self.left
    }

    /// Returns the normalized top edge.
    #[must_use]
    pub const fn top(self) -> f64 {
        self.top
    }

    /// Returns the normalized right edge.
    #[must_use]
    pub const fn right(self) -> f64 {
        self.right
    }

    /// Returns the normalized bottom edge.
    #[must_use]
    pub const fn bottom(self) -> f64 {
        self.bottom
    }
}

/// The source-to-display fitting policy.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FitMode {
    /// Preserve the whole source and center it in the destination; uncovered pixels are background.
    Contain,
    /// Preserve aspect and center-crop the source until it fills the destination.
    Cover,
    /// Map this exact normalized crop to the entire destination, allowing nonuniform scale.
    CustomCrop(CropRect),
}

/// Sampling policy for each destination footprint.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SamplingFilter {
    /// Deterministic weighted box integration over pixel-square overlap areas.
    Box,
    /// One source pixel at the inverse-mapped sample center (floor inclusion policy).
    Nearest,
}

/// Validated dimensions for retained per-cell luminance patches.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PatchDimensions {
    width: u32,
    height: u32,
}

impl PatchDimensions {
    /// Creates a nonempty patch no larger than 64×64 samples (4096 samples per cell).
    pub fn new(width: u32, height: u32) -> Result<Self, Error> {
        let count = u64::from(width)
            .checked_mul(u64::from(height))
            .ok_or(Error::SizeOverflow)?;
        if width == 0
            || height == 0
            || width > MAX_PATCH_DIMENSION
            || height > MAX_PATCH_DIMENSION
            || count > MAX_PATCH_PIXELS
        {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        Ok(Self { width, height })
    }

    /// Returns the horizontal patch sample count.
    #[must_use]
    pub const fn width(self) -> u32 {
        self.width
    }

    /// Returns the vertical patch sample count.
    #[must_use]
    pub const fn height(self) -> u32 {
        self.height
    }

    /// Returns the patch sample count.
    #[must_use]
    pub const fn sample_count(self) -> u64 {
        self.width as u64 * self.height as u64
    }
}

/// Geometry and filter options shared by conversion, preview, and pointer mapping.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SamplingOptions {
    fit: FitMode,
    filter: SamplingFilter,
    patch: Option<PatchDimensions>,
}

impl SamplingOptions {
    /// Creates sampling options. Dimensions in an optional patch must come from
    /// [`PatchDimensions::new`].
    #[must_use]
    pub const fn new(fit: FitMode, filter: SamplingFilter, patch: Option<PatchDimensions>) -> Self {
        Self { fit, filter, patch }
    }

    /// Returns the fit/crop policy.
    #[must_use]
    pub const fn fit(self) -> FitMode {
        self.fit
    }

    /// Returns the selected source sampling filter.
    #[must_use]
    pub const fn filter(self) -> SamplingFilter {
        self.filter
    }

    /// Returns the optional retained quality-patch dimensions.
    #[must_use]
    pub const fn patch(self) -> Option<PatchDimensions> {
        self.patch
    }
}

impl Default for SamplingOptions {
    fn default() -> Self {
        Self::new(FitMode::Contain, SamplingFilter::Box, None)
    }
}

/// One invertible axis-aligned source/display mapping for fitting, preview, and pointer input.
///
/// Mapping uses pixel-edge coordinates. Points on either rectangle's boundary are accepted;
/// points in contain letterboxes or outside a cover/custom source crop are rejected with `None`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FitTransform {
    source_width: u32,
    source_height: u32,
    display_width: u64,
    display_height: u64,
    source_rect: SamplingRect,
    display_rect: SamplingRect,
}

impl FitTransform {
    /// Builds the transform from source and destination pixel-edge extents.
    /// Returns `SizeOverflow` when edge extents or contain letterbox margins cannot be represented
    /// within bounded local f64 rounding error.
    pub fn new(
        source_width: u32,
        source_height: u32,
        display_width: u64,
        display_height: u64,
        fit: FitMode,
    ) -> Result<Self, Error> {
        if source_width == 0 || source_height == 0 || display_width == 0 || display_height == 0 {
            return Err(Error::Malformed(MalformedReason::EmptyDimensions));
        }
        if display_width > MAX_EXACT_F64_INTEGER || display_height > MAX_EXACT_F64_INTEGER {
            return Err(Error::SizeOverflow);
        }

        let sw = f64::from(source_width);
        let sh = f64::from(source_height);
        let dw = display_width as f64;
        let dh = display_height as f64;
        let (source_rect, display_rect) = match fit {
            FitMode::Contain => {
                let scale = (dw / sw).min(dh / sh);
                if !scale.is_finite() || scale <= 0.0 {
                    return Err(Error::SizeOverflow);
                }
                let content_width = (sw * scale).min(dw);
                let content_height = (sh * scale).min(dh);
                let display_x = centered_offset(dw, content_width)?;
                let display_y = centered_offset(dh, content_height)?;
                (
                    SamplingRect::new(0.0, 0.0, sw, sh)?,
                    SamplingRect::new(display_x, display_y, content_width, content_height)?,
                )
            }
            FitMode::Cover => {
                let scale = (dw / sw).max(dh / sh);
                if !scale.is_finite() || scale <= 0.0 {
                    return Err(Error::SizeOverflow);
                }
                let crop_width = (dw / scale).min(sw);
                let crop_height = (dh / scale).min(sh);
                (
                    SamplingRect::new(
                        ((sw - crop_width).max(0.0)) * 0.5,
                        ((sh - crop_height).max(0.0)) * 0.5,
                        crop_width,
                        crop_height,
                    )?,
                    SamplingRect::new(0.0, 0.0, dw, dh)?,
                )
            }
            FitMode::CustomCrop(crop) => {
                let x = crop.left * sw;
                let y = crop.top * sh;
                let width = (crop.right - crop.left) * sw;
                let height = (crop.bottom - crop.top) * sh;
                (
                    SamplingRect::new(x, y, width, height)?,
                    SamplingRect::new(0.0, 0.0, dw, dh)?,
                )
            }
        };

        if !source_rect.edges_preserve_extent_within_f64_rounding()
            || !display_rect.edges_preserve_extent_within_f64_rounding()
        {
            return Err(Error::SizeOverflow);
        }
        Ok(Self {
            source_width,
            source_height,
            display_width,
            display_height,
            source_rect,
            display_rect,
        })
    }

    /// Returns the source dimensions in pixels.
    #[must_use]
    pub const fn source_dimensions(self) -> (u32, u32) {
        (self.source_width, self.source_height)
    }

    /// Returns the destination surface dimensions in pixels.
    #[must_use]
    pub const fn display_dimensions(self) -> (u64, u64) {
        (self.display_width, self.display_height)
    }

    /// Returns the source content rectangle used by the transform.
    #[must_use]
    pub const fn source_rect(self) -> SamplingRect {
        self.source_rect
    }

    /// Returns the display content rectangle; contain letterboxes are outside this rectangle.
    #[must_use]
    pub const fn display_rect(self) -> SamplingRect {
        self.display_rect
    }

    /// Maps a display point to source coordinates, rejecting letterbox and out-of-content points.
    #[must_use]
    pub fn map_display_to_source(self, x: f64, y: f64) -> Option<(f64, f64)> {
        if !x.is_finite()
            || !y.is_finite()
            || x < self.display_rect.x
            || y < self.display_rect.y
            || x > self.display_rect.right()
            || y > self.display_rect.bottom()
        {
            return None;
        }
        let source_x = (self.source_rect.x
            + (x - self.display_rect.x) * self.source_rect.width / self.display_rect.width)
            .clamp(self.source_rect.x, self.source_rect.right());
        let source_y = (self.source_rect.y
            + (y - self.display_rect.y) * self.source_rect.height / self.display_rect.height)
            .clamp(self.source_rect.y, self.source_rect.bottom());
        Some((source_x, source_y))
    }

    /// Maps a source point to display coordinates, rejecting pixels outside a cover/custom crop.
    #[must_use]
    pub fn map_source_to_display(self, x: f64, y: f64) -> Option<(f64, f64)> {
        if !x.is_finite()
            || !y.is_finite()
            || x < self.source_rect.x
            || y < self.source_rect.y
            || x > self.source_rect.right()
            || y > self.source_rect.bottom()
        {
            return None;
        }
        let display_x = (self.display_rect.x
            + (x - self.source_rect.x) * self.display_rect.width / self.source_rect.width)
            .clamp(self.display_rect.x, self.display_rect.right());
        let display_y = (self.display_rect.y
            + (y - self.source_rect.y) * self.display_rect.height / self.source_rect.height)
            .clamp(self.display_rect.y, self.display_rect.bottom());
        Some((display_x, display_y))
    }

    fn source_point_for_display(self, x: f64, y: f64) -> (f64, f64) {
        (
            self.source_rect.x
                + (x - self.display_rect.x) * self.source_rect.width / self.display_rect.width,
            self.source_rect.y
                + (y - self.display_rect.y) * self.source_rect.height / self.display_rect.height,
        )
    }
}

/// What a display-surface point addresses under a published [`GridMapping`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PointerTarget {
    /// The point lies on source content inside `column`/`row`; `source_x`/`source_y` are
    /// pixel-edge source coordinates from the same transform used for sampling.
    Content {
        /// Zero-based grid column.
        column: u32,
        /// Zero-based grid row.
        row: u32,
        /// Source x coordinate in pixel-edge units.
        source_x: f64,
        /// Source y coordinate in pixel-edge units.
        source_y: f64,
    },
    /// The point lies inside the grid but in a contain letterbox: no source pixel is addressed.
    Letterbox {
        /// Zero-based grid column.
        column: u32,
        /// Zero-based grid row.
        row: u32,
    },
    /// The point is outside the cell grid, including fixed-surface right/bottom leftovers.
    Outside,
}

/// Preview and pointer mapping between a converted cell grid and its source raster.
///
/// It wraps the exact [`FitTransform`] used for sampling, so a preview highlight and a pointer hit
/// can never disagree with conversion. Cells own their display area with half-open intervals
/// (`[x0, x1)`); the grid's outer right/bottom edge is outside. Letterboxed points and points
/// beyond a cover/custom crop are rejected explicitly rather than clamped.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GridMapping {
    transform: FitTransform,
    grid: GridSize,
    cell_width: u32,
    cell_height: u32,
}

impl GridMapping {
    /// Binds a transform to the grid it was sampled for. The transform's display surface must be
    /// exactly `grid` cells of `cell_width` by `cell_height` pixels.
    pub fn new(
        transform: FitTransform,
        grid: GridSize,
        cell_width: u32,
        cell_height: u32,
    ) -> Result<Self, Error> {
        if grid.is_empty() || cell_width == 0 || cell_height == 0 {
            return Err(Error::Malformed(MalformedReason::EmptyDimensions));
        }
        let width = u64::from(grid.columns())
            .checked_mul(u64::from(cell_width))
            .ok_or(Error::SizeOverflow)?;
        let height = u64::from(grid.rows())
            .checked_mul(u64::from(cell_height))
            .ok_or(Error::SizeOverflow)?;
        if transform.display_dimensions() != (width, height) {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        Ok(Self {
            transform,
            grid,
            cell_width,
            cell_height,
        })
    }

    /// Returns the shared sampling transform.
    #[must_use]
    pub const fn transform(self) -> FitTransform {
        self.transform
    }

    /// Returns the converted grid size.
    #[must_use]
    pub const fn grid(self) -> GridSize {
        self.grid
    }

    /// Returns the cell size in display pixels.
    #[must_use]
    pub const fn cell_size(self) -> (u32, u32) {
        (self.cell_width, self.cell_height)
    }

    /// Classifies a display-surface point and maps content points to source coordinates.
    #[must_use]
    pub fn locate(self, x: f64, y: f64) -> PointerTarget {
        let Some((column, row)) = self.cell_at(x, y) else {
            return PointerTarget::Outside;
        };
        match self.transform.map_display_to_source(x, y) {
            Some((source_x, source_y)) => PointerTarget::Content {
                column,
                row,
                source_x,
                source_y,
            },
            None => PointerTarget::Letterbox { column, row },
        }
    }

    /// Returns the source rectangle whose pixels contribute to a cell, clipped to the published
    /// source content; `None` for cells outside the grid or entirely inside a letterbox.
    #[must_use]
    pub fn cell_source_rect(self, column: u32, row: u32) -> Option<SamplingRect> {
        if column >= self.grid.columns() || row >= self.grid.rows() {
            return None;
        }
        let display = self.transform.display_rect;
        let x0 = (f64::from(column) * f64::from(self.cell_width)).max(display.x);
        let y0 = (f64::from(row) * f64::from(self.cell_height)).max(display.y);
        let x1 = (f64::from(column + 1) * f64::from(self.cell_width)).min(display.right());
        let y1 = (f64::from(row + 1) * f64::from(self.cell_height)).min(display.bottom());
        if x1 <= x0 || y1 <= y0 {
            return None;
        }
        let (source_x0, source_y0) = self.transform.map_display_to_source(x0, y0)?;
        let (source_x1, source_y1) = self.transform.map_display_to_source(x1, y1)?;
        SamplingRect::new(
            source_x0,
            source_y0,
            source_x1 - source_x0,
            source_y1 - source_y0,
        )
        .ok()
    }

    /// Maps a source point to the cell that samples it, rejecting points outside a cover/custom
    /// crop. Points on the source content's outer right/bottom edge map to the last content cell.
    #[must_use]
    pub fn source_to_cell(self, x: f64, y: f64) -> Option<(u32, u32)> {
        let (display_x, display_y) = self.transform.map_source_to_display(x, y)?;
        let max_x = f64::from(self.grid.columns()) * f64::from(self.cell_width);
        let max_y = f64::from(self.grid.rows()) * f64::from(self.cell_height);
        // Closed outer content edges belong to the last cell on that axis.
        let column = cell_index(display_x.min(max_x), self.cell_width, self.grid.columns())?;
        let row = cell_index(display_y.min(max_y), self.cell_height, self.grid.rows())?;
        Some((column, row))
    }

    fn cell_at(self, x: f64, y: f64) -> Option<(u32, u32)> {
        if !x.is_finite() || !y.is_finite() || x < 0.0 || y < 0.0 {
            return None;
        }
        let column = (x / f64::from(self.cell_width)).floor();
        let row = (y / f64::from(self.cell_height)).floor();
        if column >= f64::from(self.grid.columns()) || row >= f64::from(self.grid.rows()) {
            return None;
        }
        Some((column as u32, row as u32))
    }
}

fn cell_index(coordinate: f64, cell_extent: u32, count: u32) -> Option<u32> {
    if !coordinate.is_finite() || coordinate < 0.0 {
        return None;
    }
    let index = (coordinate / f64::from(cell_extent)).floor();
    let last = f64::from(count.checked_sub(1)?);
    Some(index.min(last) as u32)
}

/// Stable SHA-256 identity of the resolved crop, grid geometry, filter, and patch dimensions.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct SamplingIdentity([u8; 32]);

impl SamplingIdentity {
    /// Returns the digest bytes in canonical SHA-256 order.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}
/// Resolved grid, transform, and sampling identity, without a converted frame.
///
/// The identity describes only sampling. It is one component of a conversion cache key,
/// not a substitute for source content, font, palette, or pipeline identities.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SamplingPreflight {
    grid_size: GridSize,
    transform: FitTransform,
    identity: SamplingIdentity,
}

impl SamplingPreflight {
    /// Returns the resolved output cell grid.
    #[must_use]
    pub const fn grid_size(&self) -> GridSize {
        self.grid_size
    }

    /// Returns the exact source/display mapping used by density sampling.
    #[must_use]
    pub const fn transform(&self) -> FitTransform {
        self.transform
    }

    /// Returns the stable identity of the resolved sampling geometry and policy.
    #[must_use]
    pub const fn sampling_identity(&self) -> SamplingIdentity {
        self.identity
    }
}

/// Per-cell luminance and mean absolute horizontal/vertical finite-difference descriptors.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PatchDescriptors {
    mean_luminance: f32,
    mean_absolute_dx: f32,
    mean_absolute_dy: f32,
}

impl PatchDescriptors {
    /// Returns the arithmetic mean linear-light luminance of the patch.
    #[must_use]
    pub const fn mean_luminance(self) -> f32 {
        self.mean_luminance
    }

    /// Returns mean absolute adjacent-sample difference along patch rows.
    #[must_use]
    pub const fn mean_absolute_dx(self) -> f32 {
        self.mean_absolute_dx
    }

    /// Returns mean absolute adjacent-sample difference along patch columns.
    #[must_use]
    pub const fn mean_absolute_dy(self) -> f32 {
        self.mean_absolute_dy
    }
}

/// Bounded contiguous quality patches retained in row-major output-cell order.
#[derive(Debug, PartialEq)]
pub struct QualityPatches {
    dimensions: PatchDimensions,
    luminance: Vec<f32>,
    descriptors: Vec<PatchDescriptors>,
}

impl QualityPatches {
    // Include both backing allocations and the inline owner, as in sampling preflight.
    pub(crate) fn retained_storage_bytes(&self) -> Result<u64, Error> {
        Self::storage_bytes(
            u64::try_from(self.luminance.capacity()).map_err(|_| Error::SizeOverflow)?,
            u64::try_from(self.descriptors.capacity()).map_err(|_| Error::SizeOverflow)?,
        )
    }

    fn storage_bytes(value_count: u64, descriptor_count: u64) -> Result<u64, Error> {
        let values = value_count
            .checked_mul(size_of::<f32>() as u64)
            .ok_or(Error::SizeOverflow)?;
        let descriptors = descriptor_count
            .checked_mul(size_of::<PatchDescriptors>() as u64)
            .ok_or(Error::SizeOverflow)?;
        let _values_layout = isize::try_from(values).map_err(|_| Error::SizeOverflow)?;
        let _descriptors_layout = isize::try_from(descriptors).map_err(|_| Error::SizeOverflow)?;
        values
            .checked_add(descriptors)
            .and_then(|bytes| bytes.checked_add(size_of::<Self>() as u64))
            .ok_or(Error::SizeOverflow)
    }

    /// Returns the common patch dimensions.
    #[must_use]
    pub const fn dimensions(&self) -> PatchDimensions {
        self.dimensions
    }

    /// Returns the number of output cells with a retained patch.
    #[must_use]
    pub fn cell_count(&self) -> usize {
        self.descriptors.len()
    }

    /// Returns one cell's row-major patch values, or `None` for an invalid cell index.
    #[must_use]
    pub fn luminance_for_cell(&self, cell_index: usize) -> Option<&[f32]> {
        if cell_index >= self.descriptors.len() {
            return None;
        }
        let patch_len = usize::try_from(self.dimensions.sample_count()).ok()?;
        let start = cell_index.checked_mul(patch_len)?;
        self.luminance.get(start..start.checked_add(patch_len)?)
    }

    /// Returns all cell descriptors in row-major output-cell order.
    #[must_use]
    pub fn descriptors(&self) -> &[PatchDescriptors] {
        &self.descriptors
    }

    /// Returns one cell descriptor, or `None` for an invalid cell index.
    #[must_use]
    pub fn descriptor(&self, cell_index: usize) -> Option<PatchDescriptors> {
        self.descriptors.get(cell_index).copied()
    }

    fn allocate(
        dimensions: PatchDimensions,
        cell_count: usize,
        patch_value_count: usize,
        cancellation: &CancellationToken,
    ) -> Result<Self, Error> {
        if cancellation.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let mut luminance = Vec::new();
        luminance
            .try_reserve_exact(patch_value_count)
            .map_err(|_| Error::AllocationFailed)?;
        if luminance.capacity() != patch_value_count {
            return Err(Error::BudgetExceeded(BudgetKind::RasterBytes));
        }
        if cancellation.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let mut descriptors = Vec::new();
        descriptors
            .try_reserve_exact(cell_count)
            .map_err(|_| Error::AllocationFailed)?;
        if descriptors.capacity() != cell_count {
            return Err(Error::BudgetExceeded(BudgetKind::RasterBytes));
        }
        for index in 0..patch_value_count {
            if index.is_multiple_of(PATCH_INITIALIZATION_CANCEL_INTERVAL)
                && cancellation.is_cancelled()
            {
                return Err(Error::Cancelled);
            }
            luminance.push(0.0);
        }
        if cancellation.is_cancelled() {
            return Err(Error::Cancelled);
        }
        Ok(Self {
            dimensions,
            luminance,
            descriptors,
        })
    }

    pub(crate) fn luminance_for_cell_mut(
        &mut self,
        cell_index: usize,
    ) -> Result<&mut [f32], Error> {
        let patch_len =
            usize::try_from(self.dimensions.sample_count()).map_err(|_| Error::SizeOverflow)?;
        let start = cell_index
            .checked_mul(patch_len)
            .ok_or(Error::SizeOverflow)?;
        let end = start.checked_add(patch_len).ok_or(Error::SizeOverflow)?;
        self.luminance
            .get_mut(start..end)
            .ok_or(Error::Malformed(MalformedReason::InvalidConfiguration))
    }

    pub(crate) fn push_descriptor(&mut self, descriptor: PatchDescriptors) {
        self.descriptors.push(descriptor);
    }
    /// Sizes descriptor storage to `cell_count` within its preallocated capacity and returns the
    /// patch value count per cell plus mutable luminance and descriptor slices, so disjoint row
    /// tiles can be written concurrently in row-major order.
    pub(crate) fn tile_storage_mut(
        &mut self,
        cell_count: usize,
    ) -> Result<(usize, &mut [f32], &mut [PatchDescriptors]), Error> {
        let patch_len =
            usize::try_from(self.dimensions.sample_count()).map_err(|_| Error::SizeOverflow)?;
        if self.descriptors.capacity() < cell_count
            || self.luminance.len()
                != cell_count
                    .checked_mul(patch_len)
                    .ok_or(Error::SizeOverflow)?
        {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        self.descriptors.clear();
        self.descriptors.resize(
            cell_count,
            PatchDescriptors {
                mean_luminance: 0.0,
                mean_absolute_dx: 0.0,
                mean_absolute_dy: 0.0,
            },
        );
        Ok((patch_len, &mut self.luminance, &mut self.descriptors))
    }

    /// Bytes owned by a patch store of `cell_count` cells with `dimensions`.
    pub(crate) fn planned_bytes(
        dimensions: PatchDimensions,
        cell_count: usize,
    ) -> Result<u64, Error> {
        let patch_len = dimensions.sample_count();
        let cells = u64::try_from(cell_count).map_err(|_| Error::SizeOverflow)?;
        Self::storage_bytes(
            cells.checked_mul(patch_len).ok_or(Error::SizeOverflow)?,
            cells,
        )
    }
}

/// Internal, fully preflighted geometry and sampling identity for one conversion.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SamplingPlan {
    transform: FitTransform,
    options: SamplingOptions,
    identity: SamplingIdentity,
    preflight: SamplingPreflight,
    work_units: u64,
}

impl SamplingPlan {
    pub(crate) const fn transform(self) -> FitTransform {
        self.transform
    }

    pub(crate) const fn identity(self) -> SamplingIdentity {
        self.identity
    }

    pub(crate) const fn work_units(self) -> u64 {
        self.work_units
    }

    pub(crate) const fn preflight(&self) -> &SamplingPreflight {
        &self.preflight
    }

    pub(crate) const fn patch(self) -> Option<PatchDimensions> {
        self.options.patch
    }

    pub(crate) fn allocate_patches(
        self,
        cell_count: usize,
        cancellation: &CancellationToken,
    ) -> Result<Option<QualityPatches>, Error> {
        let Some(dimensions) = self.options.patch else {
            return Ok(None);
        };
        let patch_len =
            usize::try_from(dimensions.sample_count()).map_err(|_| Error::SizeOverflow)?;
        let value_count = cell_count
            .checked_mul(patch_len)
            .ok_or(Error::SizeOverflow)?;
        Ok(Some(QualityPatches::allocate(
            dimensions,
            cell_count,
            value_count,
            cancellation,
        )?))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn sample_color_patch(
        self,
        raster: &NormalizedRaster,
        column: u32,
        row: u32,
        cell_width: u32,
        cell_height: u32,
        background: LinearRgb,
        cancellation: &CancellationToken,
        output: &mut Vec<LinearRgb>,
    ) -> Result<(), Error> {
        if cancellation.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if cell_width == 0 || cell_height == 0 {
            return Err(Error::Malformed(MalformedReason::EmptyDimensions));
        }
        let sample_count = u64::from(cell_width)
            .checked_mul(u64::from(cell_height))
            .and_then(|count| usize::try_from(count).ok())
            .ok_or(Error::SizeOverflow)?;
        if output.capacity() < sample_count {
            return Err(Error::BudgetExceeded(BudgetKind::RasterBytes));
        }
        output.clear();
        let display_x = f64::from(column) * f64::from(cell_width);
        let display_y = f64::from(row) * f64::from(cell_height);
        let display_width = f64::from(cell_width);
        let display_height = f64::from(cell_height);
        let mut work = 0_u64;
        for patch_y in 0..cell_height {
            for patch_x in 0..cell_width {
                let index = u64::from(patch_y)
                    .checked_mul(u64::from(cell_width))
                    .and_then(|start| start.checked_add(u64::from(patch_x)))
                    .ok_or(Error::SizeOverflow)?;
                if index.is_multiple_of(SAMPLER_CANCEL_INTERVAL) && cancellation.is_cancelled() {
                    return Err(Error::Cancelled);
                }
                let x0 = display_x + display_width * f64::from(patch_x) / f64::from(cell_width);
                let x1 = display_x + display_width * f64::from(patch_x + 1) / f64::from(cell_width);
                let y0 = display_y + display_height * f64::from(patch_y) / f64::from(cell_height);
                let y1 =
                    display_y + display_height * f64::from(patch_y + 1) / f64::from(cell_height);
                let mut color = background;
                self.sample_rect(
                    raster,
                    x0,
                    y0,
                    x1,
                    y1,
                    background,
                    cancellation,
                    &mut work,
                    Some(&mut color),
                )?;
                output.push(color);
            }
        }
        Ok(())
    }

    /// Samples a `samples_x` by `samples_y` lattice of composited linear RGB over one cell and
    /// passes each sample to `write` with its lattice coordinates.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn sample_color_lattice(
        self,
        raster: &NormalizedRaster,
        column: u32,
        row: u32,
        cell_width: u32,
        cell_height: u32,
        samples_x: u32,
        samples_y: u32,
        background: LinearRgb,
        cancellation: &CancellationToken,
        work: &mut u64,
        mut write: impl FnMut(u32, u32, LinearRgb),
    ) -> Result<(), Error> {
        if cell_width == 0 || cell_height == 0 || samples_x == 0 || samples_y == 0 {
            return Err(Error::Malformed(MalformedReason::EmptyDimensions));
        }
        let display_x = f64::from(column) * f64::from(cell_width);
        let display_y = f64::from(row) * f64::from(cell_height);
        let width = f64::from(cell_width);
        let height = f64::from(cell_height);
        for lattice_y in 0..samples_y {
            if cancellation.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let y0 = display_y + height * f64::from(lattice_y) / f64::from(samples_y);
            let y1 = display_y + height * f64::from(lattice_y + 1) / f64::from(samples_y);
            for lattice_x in 0..samples_x {
                let x0 = display_x + width * f64::from(lattice_x) / f64::from(samples_x);
                let x1 = display_x + width * f64::from(lattice_x + 1) / f64::from(samples_x);
                let mut color = background;
                self.sample_rect(
                    raster,
                    x0,
                    y0,
                    x1,
                    y1,
                    background,
                    cancellation,
                    work,
                    Some(&mut color),
                )?;
                write(lattice_x, lattice_y, color);
            }
        }
        Ok(())
    }

    /// Returns a conservative per-sample tap bound for one lattice sample of a cell.
    pub(crate) fn lattice_taps(
        self,
        cell_width: u32,
        cell_height: u32,
        samples_x: u32,
        samples_y: u32,
    ) -> Result<u64, Error> {
        match self.options.filter {
            SamplingFilter::Nearest => Ok(1),
            SamplingFilter::Box => {
                let source_rect = self.transform.source_rect;
                let display_rect = self.transform.display_rect;
                let span_x = source_rect.width * f64::from(cell_width)
                    / display_rect.width
                    / f64::from(samples_x);
                let span_y = source_rect.height * f64::from(cell_height)
                    / display_rect.height
                    / f64::from(samples_y);
                conservative_taps(span_x, f64::from(self.transform.source_width))?
                    .checked_mul(conservative_taps(
                        span_y,
                        f64::from(self.transform.source_height),
                    )?)
                    .ok_or(Error::SizeOverflow)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn sample_cell(
        self,
        raster: &NormalizedRaster,
        column: u32,
        row: u32,
        cell_width: u32,
        cell_height: u32,
        background: LinearRgb,
        cancellation: &CancellationToken,
        patch_output: Option<&mut [f32]>,
        #[cfg(test)] sample_cancel_poll: Option<&SampleCancellationPoll<'_>>,
    ) -> Result<(f64, Option<PatchDescriptors>), Error> {
        if cancellation.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let display_x = f64::from(column) * f64::from(cell_width);
        let display_y = f64::from(row) * f64::from(cell_height);
        let display_width = f64::from(cell_width);
        let display_height = f64::from(cell_height);
        if let Some(dimensions) = self.options.patch {
            let patch_len =
                usize::try_from(dimensions.sample_count()).map_err(|_| Error::SizeOverflow)?;
            let output =
                patch_output.ok_or(Error::Malformed(MalformedReason::InvalidConfiguration))?;
            if output.len() != patch_len {
                return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
            }
            let patch_width = dimensions.width as usize;
            let patch_height = dimensions.height as usize;
            let patch_width_f64 = f64::from(dimensions.width);
            let patch_height_f64 = f64::from(dimensions.height);
            let mut total = 0.0;
            let mut work = 0_u64;
            for patch_y in 0..patch_height {
                for patch_x in 0..patch_width {
                    let index = patch_y
                        .checked_mul(patch_width)
                        .and_then(|start| start.checked_add(patch_x))
                        .ok_or(Error::SizeOverflow)?;
                    if (index as u64).is_multiple_of(SAMPLER_CANCEL_INTERVAL) {
                        #[cfg(test)]
                        let injected_cancel =
                            sample_cancel_poll.is_some_and(|poll| poll(index, output));
                        #[cfg(not(test))]
                        let injected_cancel = false;
                        if cancellation.is_cancelled() || injected_cancel {
                            return Err(Error::Cancelled);
                        }
                    }
                    let x0 = display_x + display_width * patch_x as f64 / patch_width_f64;
                    let x1 = display_x + display_width * (patch_x + 1) as f64 / patch_width_f64;
                    let y0 = display_y + display_height * patch_y as f64 / patch_height_f64;
                    let y1 = display_y + display_height * (patch_y + 1) as f64 / patch_height_f64;
                    let value = self.sample_rect(
                        raster,
                        x0,
                        y0,
                        x1,
                        y1,
                        background,
                        cancellation,
                        &mut work,
                        None,
                    )?;
                    output[index] = value as f32;
                    total += value;
                }
            }
            let mean = total / patch_len as f64;
            let descriptors = patch_descriptors(output, dimensions, cancellation)?;
            Ok((mean, Some(descriptors)))
        } else {
            let x0 = display_x;
            let y0 = display_y;
            let x1 = display_x + display_width;
            let y1 = display_y + display_height;
            let mut work = 0_u64;
            let mean = self.sample_rect(
                raster,
                x0,
                y0,
                x1,
                y1,
                background,
                cancellation,
                &mut work,
                None,
            )?;
            Ok((mean, None))
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn sample_rect(
        self,
        raster: &NormalizedRaster,
        display_x0: f64,
        display_y0: f64,
        display_x1: f64,
        display_y1: f64,
        background: LinearRgb,
        cancellation: &CancellationToken,
        work: &mut u64,
        color_output: Option<&mut LinearRgb>,
    ) -> Result<f64, Error> {
        let mut color_output = color_output;
        match self.options.filter {
            SamplingFilter::Nearest => {
                let display_x = (display_x0 + display_x1) * 0.5;
                let display_y = (display_y0 + display_y1) * 0.5;
                let (source_x, source_y) = self
                    .transform
                    .source_point_for_display(display_x, display_y);
                if source_x < self.transform.source_rect.x
                    || source_y < self.transform.source_rect.y
                    || source_x > self.transform.source_rect.right()
                    || source_y > self.transform.source_rect.bottom()
                    || source_x < 0.0
                    || source_y < 0.0
                    || source_x > f64::from(raster.width())
                    || source_y > f64::from(raster.height())
                {
                    if let Some(output) = color_output.as_deref_mut() {
                        *output = background;
                    }
                    return Ok(background.luminance().value());
                }
                let x = if source_x == f64::from(raster.width()) {
                    raster.width() - 1
                } else {
                    source_x.floor() as u32
                };
                let y = if source_y == f64::from(raster.height()) {
                    raster.height() - 1
                } else {
                    source_y.floor() as u32
                };
                let index = pixel_index(x, y, raster.width())?;
                *work = work.checked_add(1).ok_or(Error::SizeOverflow)?;
                if (*work).is_multiple_of(SAMPLER_CANCEL_INTERVAL) && cancellation.is_cancelled() {
                    return Err(Error::Cancelled);
                }
                let pixel = raster.pixels()[index];
                if let Some(output) = color_output.as_deref_mut() {
                    let color = pixel.composite_over(background);
                    *output = color;
                    Ok(color.luminance().value())
                } else {
                    Ok(pixel_luminance(pixel, background))
                }
            }
            SamplingFilter::Box => {
                let source_rect = self.transform.source_rect;
                let display_rect = self.transform.display_rect;
                let source_origin_x = source_rect.x.floor() as u32;
                let source_origin_y = source_rect.y.floor() as u32;
                let source_fraction_x = source_rect.x - f64::from(source_origin_x);
                let source_fraction_y = source_rect.y - f64::from(source_origin_y);
                let source_offset_x0 =
                    (display_x0 - display_rect.x) * source_rect.width / display_rect.width;
                let source_offset_y0 =
                    (display_y0 - display_rect.y) * source_rect.height / display_rect.height;
                // Keep each positive span separate from its fractional start; adding them can
                // round an endpoint back to the start when a patch is narrower than one ulp.
                let span_x = (display_x1 - display_x0) * source_rect.width / display_rect.width;
                let span_y = (display_y1 - display_y0) * source_rect.height / display_rect.height;
                if !source_offset_x0.is_finite()
                    || !source_offset_y0.is_finite()
                    || !span_x.is_finite()
                    || span_x < 0.0
                    || !span_y.is_finite()
                    || span_y < 0.0
                {
                    return Err(Error::SizeOverflow);
                }
                if span_x == 0.0 || span_y == 0.0 {
                    let display_sample = SamplingRect::new(
                        display_x0,
                        display_y0,
                        display_x1 - display_x0,
                        display_y1 - display_y0,
                    )?;
                    return sample_collapsed_box_footprint(
                        raster,
                        self.transform,
                        display_sample,
                        background,
                        cancellation,
                        work,
                        color_output,
                    );
                }
                let raster_x_extent = raster
                    .width()
                    .checked_sub(source_origin_x)
                    .ok_or(Error::SizeOverflow)?;
                let raster_y_extent = raster
                    .height()
                    .checked_sub(source_origin_y)
                    .ok_or(Error::SizeOverflow)?;
                let crop_extent_x = source_rect
                    .width
                    .min(f64::from(raster_x_extent) - source_fraction_x);
                let crop_extent_y = source_rect
                    .height
                    .min(f64::from(raster_y_extent) - source_fraction_y);
                let x_interval = box_axis_interval(
                    source_origin_x,
                    source_fraction_x,
                    source_offset_x0,
                    span_x,
                    crop_extent_x,
                    raster.width(),
                )?;
                let y_interval = box_axis_interval(
                    source_origin_y,
                    source_fraction_y,
                    source_offset_y0,
                    span_y,
                    crop_extent_y,
                    raster.height(),
                )?;
                let mut covered_weight = 0.0;
                let mut weighted_red = 0.0;
                let mut weighted_green = 0.0;
                let mut weighted_blue = 0.0;
                let mut weighted_luminance = 0.0;
                if let (Some(x_interval), Some(y_interval)) = (x_interval, y_interval) {
                    let mut remaining_y = y_interval.clipped_span;
                    for y in y_interval.first_pixel..y_interval.end_pixel {
                        let overlap_y = if y == y_interval.first_pixel {
                            y_interval.first_overlap
                        } else {
                            remaining_y.min(1.0)
                        };
                        remaining_y -= overlap_y;
                        let weight_y = overlap_y / span_y;
                        if weight_y <= 0.0 {
                            continue;
                        }
                        let mut remaining_x = x_interval.clipped_span;
                        for x in x_interval.first_pixel..x_interval.end_pixel {
                            let overlap_x = if x == x_interval.first_pixel {
                                x_interval.first_overlap
                            } else {
                                remaining_x.min(1.0)
                            };
                            remaining_x -= overlap_x;
                            let weight = (overlap_x / span_x) * weight_y;
                            if weight <= 0.0 {
                                continue;
                            }
                            *work = work.checked_add(1).ok_or(Error::SizeOverflow)?;
                            if (*work).is_multiple_of(SAMPLER_CANCEL_INTERVAL)
                                && cancellation.is_cancelled()
                            {
                                return Err(Error::Cancelled);
                            }
                            let index = pixel_index(x, y, raster.width())?;
                            let pixel = raster.pixels()[index];
                            if color_output.is_some() {
                                let color = pixel.composite_over(background);
                                weighted_red += color.red() * weight;
                                weighted_green += color.green() * weight;
                                weighted_blue += color.blue() * weight;
                                weighted_luminance += color.luminance().value() * weight;
                            } else {
                                weighted_luminance += pixel_luminance(pixel, background) * weight;
                            }
                            covered_weight += weight;
                        }
                    }
                }
                let uncovered_weight = (1.0 - covered_weight).max(0.0);
                if let Some(output) = color_output {
                    *output = LinearRgb::new(
                        (weighted_red + background.red() * uncovered_weight).clamp(0.0, 1.0),
                        (weighted_green + background.green() * uncovered_weight).clamp(0.0, 1.0),
                        (weighted_blue + background.blue() * uncovered_weight).clamp(0.0, 1.0),
                    )
                    .map_err(|_| Error::Malformed(MalformedReason::InvalidConfiguration))?;
                }
                Ok(weighted_luminance + background.luminance().value() * uncovered_weight)
            }
        }
    }
}

fn sample_collapsed_box_footprint(
    raster: &NormalizedRaster,
    transform: FitTransform,
    display_sample: SamplingRect,
    background: LinearRgb,
    cancellation: &CancellationToken,
    work: &mut u64,
    color_output: Option<&mut LinearRgb>,
) -> Result<f64, Error> {
    let source_rect = transform.source_rect;
    let display_rect = transform.display_rect;
    let sample_start_x = (display_sample.x - display_rect.x) / display_rect.width;
    let sample_start_y = (display_sample.y - display_rect.y) / display_rect.height;
    let sample_end_x = (display_sample.right() - display_rect.x) / display_rect.width;
    let sample_end_y = (display_sample.bottom() - display_rect.y) / display_rect.height;
    let footprint_width = sample_end_x - sample_start_x;
    let footprint_height = sample_end_y - sample_start_y;
    if !footprint_width.is_finite()
        || !footprint_height.is_finite()
        || footprint_width <= 0.0
        || footprint_height <= 0.0
    {
        return Err(Error::SizeOverflow);
    }
    let covered_fraction_x = ((sample_end_x.min(1.0) - sample_start_x.max(0.0)).max(0.0)
        / footprint_width)
        .clamp(0.0, 1.0);
    let covered_fraction_y = ((sample_end_y.min(1.0) - sample_start_y.max(0.0)).max(0.0)
        / footprint_height)
        .clamp(0.0, 1.0);
    let mut weighted_luminance = 0.0;
    let mut weighted_red = 0.0;
    let mut weighted_green = 0.0;
    let mut weighted_blue = 0.0;
    if covered_fraction_x > 0.0 && covered_fraction_y > 0.0 {
        let ranges = collapsed_box_sample_candidate_ranges(
            source_rect,
            display_rect,
            display_sample,
            raster.width(),
            raster.height(),
        )?;
        for_each_collapsed_box_sample_candidate(
            ranges,
            |y| {
                let weight_y = normalized_pixel_overlap(
                    sample_start_y,
                    sample_end_y,
                    source_rect.y,
                    source_rect.height,
                    f64::from(y),
                );
                Ok((weight_y > 0.0).then_some(weight_y))
            },
            |x, y, weight_y| {
                let weight_x = normalized_pixel_overlap(
                    sample_start_x,
                    sample_end_x,
                    source_rect.x,
                    source_rect.width,
                    f64::from(x),
                );
                let area_weight = weight_x * weight_y;
                if area_weight <= 0.0 {
                    return Ok(());
                }
                charge_sampler_work(work, || cancellation.is_cancelled())?;
                let pixel = raster.pixels()[pixel_index(x, y, raster.width())?];
                weighted_luminance += pixel_luminance(pixel, background) * area_weight;
                if color_output.is_some() {
                    let color = pixel.composite_over(background);
                    weighted_red += color.red() * area_weight;
                    weighted_green += color.green() * area_weight;
                    weighted_blue += color.blue() * area_weight;
                }
                Ok(())
            },
        )?;
    }
    let uncovered_fraction = (1.0 - covered_fraction_x * covered_fraction_y).max(0.0);
    if let Some(output) = color_output {
        *output = LinearRgb::new(
            (weighted_red + background.red() * uncovered_fraction).clamp(0.0, 1.0),
            (weighted_green + background.green() * uncovered_fraction).clamp(0.0, 1.0),
            (weighted_blue + background.blue() * uncovered_fraction).clamp(0.0, 1.0),
        )
        .map_err(|_| Error::Malformed(MalformedReason::InvalidConfiguration))?;
    }
    Ok(weighted_luminance + background.luminance().value() * uncovered_fraction)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct BoxSampleCandidateRanges {
    first_x: u32,
    end_x: u32,
    first_y: u32,
    end_y: u32,
}

fn collapsed_box_sample_candidate_ranges(
    source_rect: SamplingRect,
    display_rect: SamplingRect,
    display_sample: SamplingRect,
    raster_width: u32,
    raster_height: u32,
) -> Result<BoxSampleCandidateRanges, Error> {
    let source_offset_x =
        (display_sample.x - display_rect.x) * source_rect.width / display_rect.width;
    let source_offset_y =
        (display_sample.y - display_rect.y) * source_rect.height / display_rect.height;
    let span_x = display_sample.width * source_rect.width / display_rect.width;
    let span_y = display_sample.height * source_rect.height / display_rect.height;
    let mut ranges = BoxSampleCandidateRanges {
        first_x: source_rect.x.floor().max(0.0) as u32,
        end_x: source_rect.right().ceil().min(f64::from(raster_width)) as u32,
        first_y: source_rect.y.floor().max(0.0) as u32,
        end_y: source_rect.bottom().ceil().min(f64::from(raster_height)) as u32,
    };
    if span_x == 0.0
        && span_y > 0.0
        && let Some(interval) = collapsed_box_sample_axis_interval(
            source_rect.y,
            source_rect.height,
            source_offset_y,
            span_y,
            raster_height,
        )?
    {
        ranges.first_y = ranges.first_y.max(interval.first_pixel);
        ranges.end_y = ranges.end_y.min(interval.end_pixel);
    }
    if span_y == 0.0
        && span_x > 0.0
        && let Some(interval) = collapsed_box_sample_axis_interval(
            source_rect.x,
            source_rect.width,
            source_offset_x,
            span_x,
            raster_width,
        )?
    {
        ranges.first_x = ranges.first_x.max(interval.first_pixel);
        ranges.end_x = ranges.end_x.min(interval.end_pixel);
    }
    Ok(ranges)
}

#[inline]
fn for_each_collapsed_box_sample_candidate(
    ranges: BoxSampleCandidateRanges,
    mut row_weight: impl FnMut(u32) -> Result<Option<f64>, Error>,
    mut visit_pixel: impl FnMut(u32, u32, f64) -> Result<(), Error>,
) -> Result<(), Error> {
    for y in ranges.first_y..ranges.end_y {
        let Some(weight_y) = row_weight(y)? else {
            continue;
        };
        for x in ranges.first_x..ranges.end_x {
            visit_pixel(x, y, weight_y)?;
        }
    }
    Ok(())
}

#[inline]
fn charge_sampler_work(
    work: &mut u64,
    mut is_cancelled: impl FnMut() -> bool,
) -> Result<(), Error> {
    *work = work.checked_add(1).ok_or(Error::SizeOverflow)?;
    if (*work).is_multiple_of(SAMPLER_CANCEL_INTERVAL) && is_cancelled() {
        return Err(Error::Cancelled);
    }
    Ok(())
}

fn collapsed_box_sample_axis_interval(
    source_start: f64,
    source_extent: f64,
    source_offset: f64,
    sample_span: f64,
    raster_extent: u32,
) -> Result<Option<BoxAxisInterval>, Error> {
    let source_origin = source_start.floor() as u32;
    let source_fraction = source_start - f64::from(source_origin);
    let remaining_extent = raster_extent
        .checked_sub(source_origin)
        .ok_or(Error::SizeOverflow)?;
    let crop_extent = source_extent.min(f64::from(remaining_extent) - source_fraction);
    box_axis_interval(
        source_origin,
        source_fraction,
        source_offset,
        sample_span,
        crop_extent,
        raster_extent,
    )
}

fn normalized_pixel_overlap(
    sample_start: f64,
    sample_end: f64,
    source_origin: f64,
    source_extent: f64,
    pixel_start: f64,
) -> f64 {
    let source_end = source_origin + source_extent;
    let pixel_start_fraction =
        normalized_source_boundary_fraction(pixel_start, source_origin, source_end, source_extent);
    let pixel_end_fraction = normalized_source_boundary_fraction(
        pixel_start + 1.0,
        source_origin,
        source_end,
        source_extent,
    );
    let overlap_start = sample_start.max(pixel_start_fraction).max(0.0);
    let overlap_end = sample_end.min(pixel_end_fraction).min(1.0);
    (overlap_end - overlap_start).max(0.0) / (sample_end - sample_start)
}

fn normalized_source_boundary_fraction(
    boundary: f64,
    source_origin: f64,
    source_end: f64,
    source_extent: f64,
) -> f64 {
    if boundary <= source_origin {
        0.0
    } else if boundary >= source_end {
        1.0
    } else {
        (boundary - source_origin) / source_extent
    }
}

// Preserve the rounding residual when deciding which source pixel contains a fractional start.
fn two_sum(left: f64, right: f64) -> (f64, f64) {
    let sum = left + right;
    let right_virtual = sum - left;
    let left_roundoff = left - (sum - right_virtual);
    let right_roundoff = right - right_virtual;
    (sum, left_roundoff + right_roundoff)
}

/// A clipped interval with its first pixel overlap kept separate from its total span.
#[derive(Clone, Copy, Debug)]
struct BoxAxisInterval {
    first_pixel: u32,
    end_pixel: u32,
    first_overlap: f64,
    clipped_span: f64,
}

fn box_axis_interval(
    source_origin: u32,
    source_fraction: f64,
    source_offset: f64,
    span: f64,
    crop_extent: f64,
    raster_extent: u32,
) -> Result<Option<BoxAxisInterval>, Error> {
    if !source_fraction.is_finite()
        || source_fraction < 0.0
        || source_fraction >= 1.0
        || !source_offset.is_finite()
        || !span.is_finite()
        || span <= 0.0
        || !crop_extent.is_finite()
        || crop_extent <= 0.0
        || source_origin > raster_extent
    {
        return Err(Error::SizeOverflow);
    }
    let (clipped_start, clipped_span) = if source_offset < 0.0 {
        let outside_span = -source_offset;
        if span <= outside_span {
            return Ok(None);
        }
        (0.0, (span - outside_span).min(crop_extent))
    } else {
        if source_offset >= crop_extent {
            return Ok(None);
        }
        (source_offset, span.min(crop_extent - source_offset))
    };
    if clipped_span <= 0.0 {
        return Ok(None);
    }

    let offset_integer = clipped_start.floor();
    let offset_fraction = clipped_start - offset_integer;
    let (fraction_sum, fraction_error) = two_sum(source_fraction, offset_fraction);
    let starts_after_edge = fraction_sum > 1.0 || (fraction_sum == 1.0 && fraction_error >= 0.0);
    let (pixel_offset, first_pixel_extent) = if starts_after_edge {
        let (fraction_after_edge, fraction_after_edge_error) = two_sum(fraction_sum, -1.0);
        (
            offset_integer as u64 + 1,
            1.0 - (fraction_after_edge + fraction_after_edge_error + fraction_error),
        )
    } else {
        let (distance_to_edge, distance_error) = two_sum(1.0, -source_fraction);
        let (first_pixel_extent, first_pixel_error) = two_sum(distance_to_edge, -offset_fraction);
        (
            offset_integer as u64,
            first_pixel_extent + first_pixel_error + distance_error,
        )
    };
    let raster_extent = u64::from(raster_extent);
    let first_pixel = u64::from(source_origin)
        .checked_add(pixel_offset)
        .ok_or(Error::SizeOverflow)?;
    if first_pixel >= raster_extent {
        return Err(Error::SizeOverflow);
    }
    let first_overlap = clipped_span.min(first_pixel_extent);
    if !first_overlap.is_finite() || first_overlap <= 0.0 {
        return Err(Error::SizeOverflow);
    }
    let remaining_span = clipped_span - first_overlap;
    let following_pixels = remaining_span.ceil() as u64;
    let end_pixel = first_pixel
        .checked_add(1)
        .and_then(|end| end.checked_add(following_pixels))
        .ok_or(Error::SizeOverflow)?
        .min(raster_extent);
    Ok(Some(BoxAxisInterval {
        first_pixel: first_pixel as u32,
        end_pixel: end_pixel as u32,
        first_overlap,
        clipped_span,
    }))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SamplingError {
    Core(Error),
    ColorNormalization(ColorNormalizationError),
}

impl From<Error> for SamplingError {
    fn from(error: Error) -> Self {
        Self::Core(error)
    }
}

impl From<ColorNormalizationError> for SamplingError {
    fn from(error: ColorNormalizationError) -> Self {
        Self::ColorNormalization(error)
    }
}

/// Validates source orientation, sample format, and metadata before sampling geometry is prepared.
pub(crate) fn preflight_sampling_source(
    source: &RasterFrameView<'_>,
) -> Result<usize, SamplingError> {
    if source.orientation() != ascii_core::RasterOrientation::TopDown {
        return Err(Error::Unsupported(ascii_core::UnsupportedReason::Orientation).into());
    }

    let bytes_per_pixel = match (
        source.format().channels(),
        source.format().sample_depth_bits(),
    ) {
        (ascii_core::PixelChannels::Gray, 8) => 1usize,
        (ascii_core::PixelChannels::Rgb, 8) => 3,
        (ascii_core::PixelChannels::Rgba, 8) => 4,
        (
            ascii_core::PixelChannels::Gray
            | ascii_core::PixelChannels::Rgb
            | ascii_core::PixelChannels::Rgba,
            _,
        ) => {
            return Err(Error::Unsupported(ascii_core::UnsupportedReason::SampleDepth).into());
        }
        (ascii_core::PixelChannels::Other(_), _) => {
            return Err(Error::Unsupported(ascii_core::UnsupportedReason::PixelFormat).into());
        }
    };
    resolve_raster_metadata(source.format().channels(), source.color())?;
    Ok(bytes_per_pixel)
}

/// Raster input for one conversion: a borrowed encoded view that still needs normalization, or a
/// normalized raster retained by a caller-owned stage cache.
///
/// A normalized source charges no normalization work and no borrowed encoded extent; its resident
/// linear-premultiplied bytes still count once toward each operation's raster-byte ceiling because
/// they are live for the whole conversion.
#[derive(Clone, Copy, Debug)]
pub(crate) enum ConversionSource<'a> {
    View(RasterFrameView<'a>),
    Normalized(&'a NormalizedRaster),
}

impl<'a> ConversionSource<'a> {
    pub(crate) fn width(&self) -> u32 {
        match self {
            Self::View(view) => view.width(),
            Self::Normalized(raster) => raster.width(),
        }
    }

    pub(crate) fn height(&self) -> u32 {
        match self {
            Self::View(view) => view.height(),
            Self::Normalized(raster) => raster.height(),
        }
    }

    /// Returns `(resident raster bytes, normalization work)` this source contributes before any
    /// stage-specific storage: the borrowed encoded extent plus its owned normalized output, or
    /// the resident bytes of an already normalized raster (with no normalization work).
    pub(crate) fn resident_cost(&self) -> Result<(u64, u64), Error> {
        let pixels = u64::from(self.width())
            .checked_mul(u64::from(self.height()))
            .ok_or(Error::SizeOverflow)?;
        let normalized = pixels
            .checked_mul(
                u64::try_from(size_of::<LinearPremultipliedRgba>())
                    .map_err(|_| Error::SizeOverflow)?,
            )
            .ok_or(Error::SizeOverflow)?;
        match self {
            Self::View(view) => {
                let passes = if view.color().alpha_mode() == ascii_core::AlphaMode::Premultiplied {
                    2
                } else {
                    1
                };
                let borrowed =
                    u64::try_from(view.pixels().len()).map_err(|_| Error::SizeOverflow)?;
                Ok((
                    normalized
                        .checked_add(borrowed)
                        .ok_or(Error::SizeOverflow)?,
                    pixels.checked_mul(passes).ok_or(Error::SizeOverflow)?,
                ))
            }
            Self::Normalized(_) => Ok((normalized, 0)),
        }
    }

    /// Validates encoded metadata and returns bytes per encoded pixel; normalized rasters are
    /// already validated and report their in-memory pixel size.
    pub(crate) fn preflight(&self) -> Result<usize, SamplingError> {
        match self {
            Self::View(view) => preflight_sampling_source(view),
            Self::Normalized(_) => Ok(size_of::<LinearPremultipliedRgba>()),
        }
    }

    /// Returns the normalized raster, normalizing an encoded view under the operation budget.
    pub(crate) fn normalize(
        self,
        budget: &Budget,
        cancellation: &CancellationToken,
        resources: &crate::color::NormalizedRasterResources,
    ) -> Result<NormalizedHandle<'a>, ColorNormalizationError> {
        match self {
            Self::View(view) => {
                crate::color::normalize_raster(view, budget, cancellation, resources)
                    .map(NormalizedHandle::Owned)
            }
            Self::Normalized(raster) => {
                if cancellation.is_cancelled() {
                    return Err(Error::Cancelled.into());
                }
                Ok(NormalizedHandle::Borrowed(raster))
            }
        }
    }
}

/// A normalized raster that is either owned by this conversion or borrowed from a stage cache.
#[derive(Debug)]
pub(crate) enum NormalizedHandle<'a> {
    Owned(NormalizedRaster),
    Borrowed(&'a NormalizedRaster),
}

impl core::ops::Deref for NormalizedHandle<'_> {
    type Target = NormalizedRaster;

    fn deref(&self) -> &NormalizedRaster {
        match self {
            Self::Owned(raster) => raster,
            Self::Borrowed(raster) => raster,
        }
    }
}

/// Preflights allocation, retained storage, and a conservative pixel-overlap work bound.
#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare_sampling(
    source: &ConversionSource<'_>,
    bytes_per_pixel: usize,
    grid: GridSize,
    cell_width: u32,
    cell_height: u32,
    options: SamplingOptions,
    matching_work: u64,
    frame_validation_work: u64,
    color_samples_per_cell: u64,
    palette_storage_bytes: u64,
    additional_raster_minimum_bytes: u64,
    additional_raster_bytes: impl FnOnce() -> Result<u64, Error>,
    budget: &Budget,
) -> Result<SamplingPlan, SamplingError> {
    let source_width = source.width();
    let source_height = source.height();
    let display_width = u64::from(grid.columns())
        .checked_mul(u64::from(cell_width))
        .ok_or(Error::SizeOverflow)?;
    let display_height = u64::from(grid.rows())
        .checked_mul(u64::from(cell_height))
        .ok_or(Error::SizeOverflow)?;
    let transform = FitTransform::new(
        source_width,
        source_height,
        display_width,
        display_height,
        options.fit,
    )?;
    let cell_count = grid.cell_count();
    let patch_dimensions = options.patch;
    let (samples_per_cell, sample_span_divisor_x, sample_span_divisor_y) = match patch_dimensions {
        Some(patch) => (
            patch.sample_count(),
            u64::from(patch.width),
            u64::from(patch.height),
        ),
        None => (1, 1, 1),
    };
    let sample_count = cell_count
        .checked_mul(samples_per_cell)
        .ok_or(Error::SizeOverflow)?;
    if patch_dimensions.is_some() {
        let _patch_value_capacity =
            usize::try_from(sample_count).map_err(|_| Error::SizeOverflow)?;
        let _descriptor_capacity = usize::try_from(cell_count).map_err(|_| Error::SizeOverflow)?;
    }
    let sample_work = if color_samples_per_cell > 0 && patch_dimensions.is_none() {
        0
    } else {
        match options.filter {
            SamplingFilter::Nearest => sample_count,
            SamplingFilter::Box => {
                let source_rect = transform.source_rect;
                let display_rect = transform.display_rect;
                let span_x = source_rect.width * f64::from(cell_width)
                    / display_rect.width
                    / sample_span_divisor_x as f64;
                let span_y = source_rect.height * f64::from(cell_height)
                    / display_rect.height
                    / sample_span_divisor_y as f64;
                let taps_x = conservative_taps(span_x, f64::from(source_width))?;
                let taps_y = conservative_taps(span_y, f64::from(source_height))?;
                sample_count
                    .checked_mul(taps_x)
                    .and_then(|work| work.checked_mul(taps_y))
                    .ok_or(Error::SizeOverflow)?
            }
        }
    };
    let color_sample_count = cell_count
        .checked_mul(color_samples_per_cell)
        .ok_or(Error::SizeOverflow)?;
    let color_sample_work = if color_samples_per_cell == 0 {
        0
    } else {
        let tap_work = match options.filter {
            SamplingFilter::Nearest => color_sample_count,
            SamplingFilter::Box => {
                let source_rect = transform.source_rect;
                let display_rect = transform.display_rect;
                let taps_x = conservative_taps(
                    source_rect.width / display_rect.width,
                    f64::from(source_width),
                )?;
                let taps_y = conservative_taps(
                    source_rect.height / display_rect.height,
                    f64::from(source_height),
                )?;
                color_sample_count
                    .checked_mul(taps_x)
                    .and_then(|work| work.checked_mul(taps_y))
                    .ok_or(Error::SizeOverflow)?
            }
        };
        tap_work
            .checked_add(color_sample_count)
            .ok_or(Error::SizeOverflow)?
    };
    let descriptor_work = match patch_dimensions {
        Some(_) => sample_count.checked_mul(3).ok_or(Error::SizeOverflow)?,
        None => 0,
    };
    let initialization_work = if patch_dimensions.is_some() {
        sample_count
    } else {
        0
    };
    let source_pixel_count = u64::from(source_width)
        .checked_mul(u64::from(source_height))
        .ok_or(Error::SizeOverflow)?;
    let normalization_passes = match source {
        ConversionSource::View(view)
            if view.color().alpha_mode() == ascii_core::AlphaMode::Premultiplied =>
        {
            2
        }
        ConversionSource::View(_) => 1,
        ConversionSource::Normalized(_) => 0,
    };
    let normalization_work = source_pixel_count
        .checked_mul(normalization_passes)
        .ok_or(Error::SizeOverflow)?;
    let total_work = normalization_work
        .checked_add(matching_work)
        .and_then(|work| work.checked_add(sample_work))
        .and_then(|work| work.checked_add(color_sample_work))
        .and_then(|work| work.checked_add(descriptor_work))
        .and_then(|work| work.checked_add(initialization_work))
        .and_then(|work| work.checked_add(frame_validation_work))
        .ok_or(Error::SizeOverflow)?;
    if total_work > budget.max_work_units() {
        return Err(Error::BudgetExceeded(BudgetKind::WorkUnits).into());
    }

    let normalized_bytes = source_pixel_count
        .checked_mul(
            u64::try_from(size_of::<LinearPremultipliedRgba>()).map_err(|_| Error::SizeOverflow)?,
        )
        .ok_or(Error::SizeOverflow)?;
    let retained_patch_bytes = if patch_dimensions.is_some() {
        QualityPatches::storage_bytes(sample_count, cell_count)?
    } else {
        0
    };
    let color_buffer_bytes = if color_samples_per_cell == 0 {
        0
    } else {
        color_samples_per_cell
            .checked_mul(u64::try_from(size_of::<LinearRgb>()).map_err(|_| Error::SizeOverflow)?)
            .and_then(|bytes| bytes.checked_add(u64::try_from(size_of::<Vec<LinearRgb>>()).ok()?))
            .ok_or(Error::SizeOverflow)?
    };
    let _color_buffer_layout =
        isize::try_from(color_buffer_bytes).map_err(|_| Error::SizeOverflow)?;
    let readable_input_bytes = match source {
        ConversionSource::View(view) => {
            let row_bytes = usize::try_from(view.width())
                .map_err(|_| Error::SizeOverflow)?
                .checked_mul(bytes_per_pixel)
                .ok_or(Error::SizeOverflow)?;
            if view.row_stride() < row_bytes {
                return Err(Error::Malformed(MalformedReason::RowStrideTooSmall).into());
            }
            let readable_extent = usize::try_from(view.height())
                .map_err(|_| Error::SizeOverflow)?
                .checked_sub(1)
                .and_then(|last_row| last_row.checked_mul(view.row_stride()))
                .and_then(|prior_rows| prior_rows.checked_add(row_bytes))
                .ok_or(Error::SizeOverflow)?;
            u64::try_from(readable_extent).map_err(|_| Error::SizeOverflow)?
        }
        // Resident normalized bytes are counted below as the normalized extent.
        ConversionSource::Normalized(_) => 0,
    };
    let base_raster_bytes = readable_input_bytes
        .checked_add(normalized_bytes)
        .and_then(|bytes| bytes.checked_add(retained_patch_bytes))
        .and_then(|bytes| bytes.checked_add(color_buffer_bytes))
        .and_then(|bytes| bytes.checked_add(palette_storage_bytes))
        .ok_or(Error::SizeOverflow)?;
    if base_raster_bytes > budget.max_raster_bytes() {
        return Err(Error::BudgetExceeded(BudgetKind::RasterBytes).into());
    }
    let minimum_raster_bytes = base_raster_bytes
        .checked_add(additional_raster_minimum_bytes)
        .ok_or(Error::SizeOverflow)?;
    if minimum_raster_bytes > budget.max_raster_bytes() {
        return Err(Error::BudgetExceeded(BudgetKind::RasterBytes).into());
    }
    let additional_raster_bytes = additional_raster_bytes()?;
    let whole_raster_bytes = base_raster_bytes
        .checked_add(additional_raster_bytes)
        .ok_or(Error::SizeOverflow)?;
    if whole_raster_bytes > budget.max_raster_bytes() {
        return Err(Error::BudgetExceeded(BudgetKind::RasterBytes).into());
    }

    let identity = sampling_identity(transform, grid, cell_width, cell_height, options);
    let preflight = SamplingPreflight {
        grid_size: grid,
        transform,
        identity,
    };
    Ok(SamplingPlan {
        transform,
        options,
        identity,
        preflight,
        work_units: total_work,
    })
}

fn conservative_taps(span: f64, source_extent: f64) -> Result<u64, Error> {
    if !span.is_finite() || span < 0.0 || !source_extent.is_finite() || source_extent <= 0.0 {
        return Err(Error::SizeOverflow);
    }
    let clipped_span = span.min(source_extent);
    let taps = clipped_span.ceil() as u64 + 1;
    Ok(taps)
}

fn sampling_identity(
    transform: FitTransform,
    grid: GridSize,
    cell_width: u32,
    cell_height: u32,
    options: SamplingOptions,
) -> SamplingIdentity {
    let mut hash = Sha256::new();
    hash.update(b"asciiwall-sampling-identity-v1\0");
    hash.update(transform.source_width.to_le_bytes());
    hash.update(transform.source_height.to_le_bytes());
    hash.update(transform.display_width.to_le_bytes());
    hash.update(transform.display_height.to_le_bytes());
    hash.update(grid.columns().to_le_bytes());
    hash.update(grid.rows().to_le_bytes());
    hash.update(cell_width.to_le_bytes());
    hash.update(cell_height.to_le_bytes());
    match options.fit {
        FitMode::Contain => hash.update([0]),
        FitMode::Cover => hash.update([1]),
        FitMode::CustomCrop(_) => hash.update([2]),
    }
    hash.update(match options.filter {
        SamplingFilter::Box => [0],
        SamplingFilter::Nearest => [1],
    });
    for value in [
        transform.source_rect.x,
        transform.source_rect.y,
        transform.source_rect.width,
        transform.source_rect.height,
        transform.display_rect.x,
        transform.display_rect.y,
        transform.display_rect.width,
        transform.display_rect.height,
    ] {
        hash.update(value.to_bits().to_le_bytes());
    }
    match options.patch {
        Some(patch) => {
            hash.update([1]);
            hash.update(patch.width.to_le_bytes());
            hash.update(patch.height.to_le_bytes());
        }
        None => hash.update([0]),
    }
    SamplingIdentity(hash.finalize().into())
}

fn pixel_index(x: u32, y: u32, width: u32) -> Result<usize, Error> {
    let row = usize::try_from(y).map_err(|_| Error::SizeOverflow)?;
    let width = usize::try_from(width).map_err(|_| Error::SizeOverflow)?;
    let column = usize::try_from(x).map_err(|_| Error::SizeOverflow)?;
    row.checked_mul(width)
        .and_then(|start| start.checked_add(column))
        .ok_or(Error::SizeOverflow)
}

fn pixel_luminance(pixel: LinearPremultipliedRgba, background: LinearRgb) -> f64 {
    pixel.composite_over(background).luminance().value()
}

fn patch_descriptors(
    values: &[f32],
    dimensions: PatchDimensions,
    cancellation: &CancellationToken,
) -> Result<PatchDescriptors, Error> {
    let width = usize::try_from(dimensions.width).map_err(|_| Error::SizeOverflow)?;
    let height = usize::try_from(dimensions.height).map_err(|_| Error::SizeOverflow)?;
    let expected = width.checked_mul(height).ok_or(Error::SizeOverflow)?;
    if values.len() != expected || values.is_empty() {
        return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
    }
    let mut mean = 0.0_f64;
    for (index, value) in values.iter().enumerate() {
        if (index as u64).is_multiple_of(SAMPLER_CANCEL_INTERVAL) && cancellation.is_cancelled() {
            return Err(Error::Cancelled);
        }
        mean += f64::from(*value);
    }
    if cancellation.is_cancelled() {
        return Err(Error::Cancelled);
    }
    let mut derivative_work = 0_u64;
    let mut dx = 0.0_f64;
    let mut dx_count = 0_u64;
    for y in 0..height {
        for x in 0..width.saturating_sub(1) {
            let index = y
                .checked_mul(width)
                .and_then(|start| start.checked_add(x))
                .ok_or(Error::SizeOverflow)?;
            derivative_work = derivative_work.checked_add(1).ok_or(Error::SizeOverflow)?;
            if derivative_work.is_multiple_of(SAMPLER_CANCEL_INTERVAL)
                && cancellation.is_cancelled()
            {
                return Err(Error::Cancelled);
            }
            dx += f64::from((values[index + 1] - values[index]).abs());
            dx_count += 1;
        }
    }
    let mut dy = 0.0_f64;
    let mut dy_count = 0_u64;
    for y in 0..height.saturating_sub(1) {
        for x in 0..width {
            let index = y
                .checked_mul(width)
                .and_then(|start| start.checked_add(x))
                .ok_or(Error::SizeOverflow)?;
            let below = index.checked_add(width).ok_or(Error::SizeOverflow)?;
            derivative_work = derivative_work.checked_add(1).ok_or(Error::SizeOverflow)?;
            if derivative_work.is_multiple_of(SAMPLER_CANCEL_INTERVAL)
                && cancellation.is_cancelled()
            {
                return Err(Error::Cancelled);
            }
            dy += f64::from((values[below] - values[index]).abs());
            dy_count += 1;
        }
    }
    Ok(PatchDescriptors {
        mean_luminance: (mean / expected as f64) as f32,
        mean_absolute_dx: if dx_count == 0 {
            0.0
        } else {
            (dx / dx_count as f64) as f32
        },
        mean_absolute_dy: if dy_count == 0 {
            0.0
        } else {
            (dy / dy_count as f64) as f32
        },
    })
}

#[cfg(test)]
mod tests {
    use super::{
        CropRect, FitMode, FitTransform, PatchDimensions, QualityPatches, SamplingFilter,
        SamplingOptions, prepare_sampling,
    };
    use ascii_core::{
        AlphaMode, Budget, CancellationToken, ColorDescription, Error, GridSize, MalformedReason,
        PixelFormat, RasterFrameView, RasterOrientation,
    };
    use std::cell::Cell;

    #[test]
    fn patch_allocation_observes_preexisting_cancellation() {
        let cancellation = CancellationToken::new();
        cancellation.cancel();
        assert_eq!(
            QualityPatches::allocate(
                PatchDimensions::new(1, 1).expect("one-sample patch is valid"),
                1,
                1,
                &cancellation,
            )
            .err(),
            Some(Error::Cancelled)
        );
    }

    #[test]
    fn invalid_normalized_crop_and_empty_transform_are_rejected() {
        assert_eq!(
            CropRect::new(0.5, 0.0, 0.5, 1.0),
            Err(Error::Malformed(MalformedReason::InvalidConfiguration))
        );
        assert_eq!(
            FitTransform::new(0, 10, 10, 10, FitMode::Contain),
            Err(Error::Malformed(MalformedReason::EmptyDimensions))
        );
    }
    #[test]
    fn rejects_destination_edges_outside_exact_f64_integer_range() {
        let maximum_exact = 1_u64 << 53;
        let valid =
            FitTransform::new(1, 1, maximum_exact, maximum_exact, FitMode::Contain).unwrap();
        assert_eq!(valid.display_dimensions(), (maximum_exact, maximum_exact));
        assert_eq!(
            FitTransform::new(1, 1, maximum_exact + 1, 1, FitMode::Contain),
            Err(Error::SizeOverflow)
        );
        assert_eq!(
            FitTransform::new(1, 1, 1, maximum_exact + 1, FitMode::Contain),
            Err(Error::SizeOverflow)
        );
    }
    #[test]
    fn rejects_contain_transforms_with_unrepresentable_centered_edges() {
        let maximum_exact = 1_u64 << 53;
        assert_eq!(
            FitTransform::new(1, 1, maximum_exact, 1, FitMode::Contain),
            Err(Error::SizeOverflow)
        );
        assert_eq!(
            FitTransform::new(1, 4_000_000_000, maximum_exact, 1, FitMode::Contain),
            Err(Error::SizeOverflow)
        );
    }

    #[test]
    fn rejects_minimum_additional_raster_bytes_before_reserving_storage() {
        let pixels = [0_u8];
        let source = RasterFrameView::new(
            1,
            1,
            1,
            PixelFormat::gray8(),
            ColorDescription::srgb(AlphaMode::Opaque),
            RasterOrientation::TopDown,
            &pixels,
        );
        let reservation_attempted = Cell::new(false);
        let result = prepare_sampling(
            &super::ConversionSource::View(source),
            1,
            GridSize::new(1, 1),
            1,
            1,
            SamplingOptions::new(FitMode::Contain, SamplingFilter::Box, None),
            0,
            0,
            0,
            0,
            1_000_000,
            || {
                reservation_attempted.set(true);
                Ok(1_000_000)
            },
            &Budget::new(1_000_000, 1_000_000, 1_000_000),
        );

        assert!(result.is_err());
        assert!(!reservation_attempted.get());
    }
}
