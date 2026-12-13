//! Stable cell geometry for pixel-snapped and fractional display scaling.
//!
//! The presenter stretches a character grid uniformly across its render target, so the target
//! extent fully determines where each cell lands. [`CellGeometry`] chooses that extent once from
//! the grid, the glyph table's logical cell size and a [`ScaleFactor`], using exact integer
//! arithmetic. Geometry is a pure value: it carries no per-frame state, so the same inputs give
//! the same pixel ownership on every frame, and a scale change produces exactly one new value.
//!
//! - [`PlacementPolicy::PixelSnapped`] rounds the scaled cell size to whole pixels once, so every
//!   cell has the same integer size and every cell edge lies on a pixel boundary.
//! - [`PlacementPolicy::Fractional`] rounds only the total grid extent. Cells keep an exact
//!   fractional pitch of `extent / count`, and a pixel belongs to the cell containing its center.
//!
//! In both policies every pixel belongs to exactly one cell and every cell owns at least one
//! pixel in each axis, so neighboring cells never overlap or leave gaps. Geometry never depends on
//! cell contents: glyphs are glyph-table indices, never parsed text or terminal escapes.

use std::ops::Range;

use ascii_core::GridSize;

/// Smallest accepted display scale, in percent.
pub const MIN_SCALE_PERCENT: u16 = 50;
/// Largest accepted display scale, in percent.
pub const MAX_SCALE_PERCENT: u16 = 500;
/// Largest accepted target extent in either axis, in physical pixels.
pub const MAX_TARGET_EXTENT: u32 = 16_384;

/// A display scale factor in whole percent, such as `125` for 125% scaling.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ScaleFactor(u16);

impl ScaleFactor {
    /// 100% scaling.
    pub const UNITY: Self = Self(100);

    /// Accepts scales in `MIN_SCALE_PERCENT..=MAX_SCALE_PERCENT`.
    ///
    /// # Errors
    ///
    /// Returns [`LayoutError::InvalidScale`] outside the accepted range.
    pub const fn from_percent(percent: u16) -> Result<Self, LayoutError> {
        if percent < MIN_SCALE_PERCENT || percent > MAX_SCALE_PERCENT {
            return Err(LayoutError::InvalidScale);
        }
        Ok(Self(percent))
    }

    /// Returns the scale in percent.
    #[must_use]
    pub const fn percent(self) -> u16 {
        self.0
    }

    /// Scales a logical length, rounding half away from zero, in exact integer arithmetic.
    const fn scale(self, logical: u128) -> u128 {
        (logical * self.0 as u128 + 50) / 100
    }
}

/// How cell edges are placed on the physical pixel grid.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum PlacementPolicy {
    /// Every cell has the same whole-pixel size; edges lie on pixel boundaries.
    PixelSnapped,
    /// Cells keep an exact fractional pitch; pixels belong to the cell containing their center.
    Fractional,
}

/// A rejected geometry request. No geometry is produced.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum LayoutError {
    /// The scale lies outside `MIN_SCALE_PERCENT..=MAX_SCALE_PERCENT`.
    InvalidScale,
    /// The grid has no columns or no rows.
    EmptyGrid,
    /// The logical cell width or height is zero.
    EmptyCell,
    /// The scaled target would exceed [`MAX_TARGET_EXTENT`] in some axis.
    ExtentTooLarge,
}

impl std::fmt::Display for LayoutError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InvalidScale => "display scale is outside the supported range",
            Self::EmptyGrid => "grid has no columns or rows",
            Self::EmptyCell => "logical cell size is empty",
            Self::ExtentTooLarge => "scaled target extent exceeds the supported maximum",
        })
    }
}

impl std::error::Error for LayoutError {}

/// One axis: `count` cells spread uniformly over `extent` physical pixels.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct Axis {
    count: u32,
    extent: u32,
}

impl Axis {
    fn new(
        count: u32,
        logical: u32,
        scale: ScaleFactor,
        policy: PlacementPolicy,
    ) -> Result<Self, LayoutError> {
        // u128 keeps u32 x u32 x percent products exact.
        let count_wide = u128::from(count);
        let extent = match policy {
            PlacementPolicy::PixelSnapped => scale.scale(u128::from(logical)).max(1) * count_wide,
            // At least one pixel per cell, so every cell owns a pixel center.
            PlacementPolicy::Fractional => scale
                .scale(u128::from(logical) * count_wide)
                .max(count_wide),
        };
        if extent > u128::from(MAX_TARGET_EXTENT) {
            return Err(LayoutError::ExtentTooLarge);
        }
        Ok(Self {
            count,
            // Bounded by MAX_TARGET_EXTENT above.
            extent: extent as u32,
        })
    }

    /// Cell owning pixel `pixel`: `floor((pixel + 0.5) * count / extent)`, exactly.
    fn cell_of(self, pixel: u32) -> Option<u32> {
        if pixel >= self.extent {
            return None;
        }
        let numerator = (2 * u64::from(pixel) + 1) * u64::from(self.count);
        // Less than count because pixel < extent.
        Some((numerator / (2 * u64::from(self.extent))) as u32)
    }

    /// First pixel whose center lies at or after the leading edge of `cell`.
    fn first_pixel(self, cell: u32) -> u32 {
        // Smallest p with (2p + 1) * count >= 2 * cell * extent.
        let target = 2 * u64::from(cell) * u64::from(self.extent);
        let count = u64::from(self.count);
        let p = target.div_ceil(count).saturating_sub(1).div_ceil(2);
        // Bounded by extent because cell <= count.
        p as u32
    }

    fn pixels(self, cell: u32) -> Option<Range<u32>> {
        (cell < self.count).then(|| self.first_pixel(cell)..self.first_pixel(cell + 1))
    }

    fn edge(self, cell: u32) -> f64 {
        f64::from(cell) * f64::from(self.extent) / f64::from(self.count)
    }
}

/// Physical placement of a character grid, fixed for one grid, cell size, scale and policy.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct CellGeometry {
    columns: Axis,
    rows: Axis,
    scale: ScaleFactor,
    policy: PlacementPolicy,
}

impl CellGeometry {
    /// Places `grid` cells of `cell_width` x `cell_height` logical pixels at `scale`.
    ///
    /// # Errors
    ///
    /// Rejects empty grids or cells and extents above [`MAX_TARGET_EXTENT`].
    pub fn new(
        grid: GridSize,
        cell_width: u32,
        cell_height: u32,
        scale: ScaleFactor,
        policy: PlacementPolicy,
    ) -> Result<Self, LayoutError> {
        if grid.columns() == 0 || grid.rows() == 0 {
            return Err(LayoutError::EmptyGrid);
        }
        if cell_width == 0 || cell_height == 0 {
            return Err(LayoutError::EmptyCell);
        }
        Ok(Self {
            columns: Axis::new(grid.columns(), cell_width, scale, policy)?,
            rows: Axis::new(grid.rows(), cell_height, scale, policy)?,
            scale,
            policy,
        })
    }

    /// The grid this geometry places.
    #[must_use]
    pub const fn grid(&self) -> GridSize {
        GridSize::new(self.columns.count, self.rows.count)
    }

    /// The scale this geometry was built for.
    #[must_use]
    pub const fn scale(&self) -> ScaleFactor {
        self.scale
    }

    /// The placement policy this geometry was built for.
    #[must_use]
    pub const fn policy(&self) -> PlacementPolicy {
        self.policy
    }

    /// Physical target `(width, height)` that hosts size the render target or viewport to.
    #[must_use]
    pub const fn extent(&self) -> (u32, u32) {
        (self.columns.extent, self.rows.extent)
    }

    /// Whole-pixel cell size for [`PlacementPolicy::PixelSnapped`]; `None` for fractional.
    #[must_use]
    pub const fn snapped_cell_size(&self) -> Option<(u32, u32)> {
        match self.policy {
            PlacementPolicy::PixelSnapped => Some((
                self.columns.extent / self.columns.count,
                self.rows.extent / self.rows.count,
            )),
            PlacementPolicy::Fractional => None,
        }
    }

    /// Exact physical x position of the leading edge of `column` (`column == columns` gives the
    /// trailing edge of the grid).
    #[must_use]
    pub fn column_edge(&self, column: u32) -> f64 {
        self.columns.edge(column.min(self.columns.count))
    }

    /// Exact physical y position of the leading edge of `row`.
    #[must_use]
    pub fn row_edge(&self, row: u32) -> f64 {
        self.rows.edge(row.min(self.rows.count))
    }

    /// Physical pixel columns owned by `column`; `None` outside the grid.
    #[must_use]
    pub fn column_pixels(&self, column: u32) -> Option<Range<u32>> {
        self.columns.pixels(column)
    }

    /// Physical pixel rows owned by `row`; `None` outside the grid.
    #[must_use]
    pub fn row_pixels(&self, row: u32) -> Option<Range<u32>> {
        self.rows.pixels(row)
    }

    /// The `(column, row)` cell owning physical pixel `(x, y)`; `None` outside the extent.
    #[must_use]
    pub fn cell_at_pixel(&self, x: u32, y: u32) -> Option<(u32, u32)> {
        Some((self.columns.cell_of(x)?, self.rows.cell_of(y)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn geometry(columns: u32, width: u32, percent: u16, policy: PlacementPolicy) -> CellGeometry {
        CellGeometry::new(
            GridSize::new(columns, 1),
            width,
            1,
            ScaleFactor::from_percent(percent).unwrap(),
            policy,
        )
        .unwrap()
    }

    #[test]
    fn pixel_spans_partition_the_extent_and_match_ownership() {
        for policy in [PlacementPolicy::PixelSnapped, PlacementPolicy::Fractional] {
            for percent in [50, 100, 110, 125, 133, 150, 175, 200, 250, 500] {
                for columns in [1, 2, 3, 5, 7, 80] {
                    for width in [1, 7, 8, 9, 13] {
                        let geometry = geometry(columns, width, percent, policy);
                        let (extent, _) = geometry.extent();
                        let mut next = 0;
                        for column in 0..columns {
                            let span = geometry.column_pixels(column).unwrap();
                            assert_eq!(span.start, next);
                            assert!(span.end > span.start, "every cell owns a pixel");
                            for x in span.clone() {
                                assert_eq!(geometry.cell_at_pixel(x, 0), Some((column, 0)));
                                let center = f64::from(x) + 0.5;
                                assert!(center >= geometry.column_edge(column) - 1e-9);
                                assert!(center < geometry.column_edge(column + 1) + 1e-9);
                            }
                            next = span.end;
                        }
                        assert_eq!(next, extent);
                        assert_eq!(geometry.cell_at_pixel(extent, 0), None);
                        assert_eq!(geometry.column_pixels(columns), None);
                    }
                }
            }
        }
    }

    #[test]
    fn snapped_cells_are_uniform_whole_pixels() {
        let snapped = geometry(5, 9, 150, PlacementPolicy::PixelSnapped);
        assert_eq!(snapped.snapped_cell_size(), Some((14, 2)));
        assert_eq!(snapped.extent().0, 70);
        for column in 0..5 {
            assert_eq!(
                snapped.column_pixels(column),
                Some(column * 14..(column + 1) * 14)
            );
        }
        let fractional = geometry(5, 9, 150, PlacementPolicy::Fractional);
        assert_eq!(fractional.snapped_cell_size(), None);
        assert_eq!(fractional.extent().0, 68);
    }

    #[test]
    fn invalid_requests_are_rejected() {
        assert_eq!(
            ScaleFactor::from_percent(49),
            Err(LayoutError::InvalidScale)
        );
        assert_eq!(
            ScaleFactor::from_percent(501),
            Err(LayoutError::InvalidScale)
        );
        let scale = ScaleFactor::UNITY;
        let policy = PlacementPolicy::Fractional;
        assert_eq!(
            CellGeometry::new(GridSize::new(0, 1), 8, 8, scale, policy),
            Err(LayoutError::EmptyGrid)
        );
        assert_eq!(
            CellGeometry::new(GridSize::new(1, 1), 0, 8, scale, policy),
            Err(LayoutError::EmptyCell)
        );
        assert_eq!(
            CellGeometry::new(GridSize::new(u32::MAX, 1), u32::MAX, 1, scale, policy),
            Err(LayoutError::ExtentTooLarge)
        );
        assert_eq!(
            CellGeometry::new(GridSize::new(16_385, 1), 1, 1, scale, policy),
            Err(LayoutError::ExtentTooLarge)
        );
    }
}
