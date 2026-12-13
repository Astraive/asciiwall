//! Shared wallpaper and editor-preview render planning (RND-005).
//!
//! Wallpaper and preview derive their frames from the same [`RenderKey`]: scene seed, step
//! (time), grid, font identity, settings fingerprint, sampling mode and glyph fit. A final
//! preview uses exactly the saved settings and therefore the wallpaper's key. A responsive
//! preview may use a smaller grid or lower frame-rate cap, which it discloses through
//! [`PreviewDisclosure`]. Planning reads the saved settings by shared reference and returns a
//! new plan, so a preview can never mutate the saved quality.

use ascii_core::{Error, GridSize, MalformedReason};

use crate::presenter::FrameRate;
use crate::renderer::AtlasSamplingMode;

/// The quality tier a plan renders at.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum RenderQuality {
    /// The saved settings, exactly as the wallpaper renders them.
    Final,
    /// A disclosed responsive reduction of grid and/or frame rate.
    Reduced,
}

/// Saved final-quality visual settings shared by wallpaper and preview.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct VisualSettings {
    grid: GridSize,
    seed: u32,
    font_identity: [u8; 32],
    settings_fingerprint: [u8; 32],
    sampling: AtlasSamplingMode,
    preserve_glyph_aspect: bool,
    max_fps: FrameRate,
}

impl VisualSettings {
    /// Validates a non-empty grid. Sampling defaults to integer loads without glyph fit.
    pub fn new(
        grid: GridSize,
        seed: u32,
        font_identity: [u8; 32],
        settings_fingerprint: [u8; 32],
        max_fps: FrameRate,
    ) -> Result<Self, Error> {
        if grid.columns() == 0 || grid.rows() == 0 {
            return Err(Error::Malformed(MalformedReason::EmptyDimensions));
        }
        Ok(Self {
            grid,
            seed,
            font_identity,
            settings_fingerprint,
            sampling: AtlasSamplingMode::IntegerTextureLoad,
            preserve_glyph_aspect: false,
            max_fps,
        })
    }

    #[must_use]
    pub const fn with_sampling(mut self, sampling: AtlasSamplingMode) -> Self {
        self.sampling = sampling;
        self
    }

    #[must_use]
    pub const fn with_preserved_glyph_aspect(mut self, preserve: bool) -> Self {
        self.preserve_glyph_aspect = preserve;
        self
    }

    #[must_use]
    pub const fn grid(&self) -> GridSize {
        self.grid
    }

    #[must_use]
    pub const fn seed(&self) -> u32 {
        self.seed
    }

    #[must_use]
    pub const fn font_identity(&self) -> [u8; 32] {
        self.font_identity
    }

    #[must_use]
    pub const fn settings_fingerprint(&self) -> [u8; 32] {
        self.settings_fingerprint
    }

    #[must_use]
    pub const fn sampling(&self) -> AtlasSamplingMode {
        self.sampling
    }

    #[must_use]
    pub const fn preserve_glyph_aspect(&self) -> bool {
        self.preserve_glyph_aspect
    }

    #[must_use]
    pub const fn max_fps(&self) -> FrameRate {
        self.max_fps
    }
}

/// Limits for a responsive (reduced) preview.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ReducedPreviewLimits {
    max_cells: u64,
    max_fps: FrameRate,
}

impl ReducedPreviewLimits {
    /// Requires room for at least one cell.
    pub fn new(max_cells: u64, max_fps: FrameRate) -> Result<Self, Error> {
        if max_cells == 0 {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        Ok(Self { max_cells, max_fps })
    }

    #[must_use]
    pub const fn max_cells(&self) -> u64 {
        self.max_cells
    }

    #[must_use]
    pub const fn max_fps(&self) -> FrameRate {
        self.max_fps
    }
}

/// How an editor preview should render.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PreviewMode {
    /// Responsive preview, reduced only when the saved settings exceed the limits.
    Responsive(ReducedPreviewLimits),
    /// Explicit final-quality preview using the saved settings unchanged.
    Final,
}

/// Who consumes a plan.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RenderPurpose {
    Wallpaper,
    Preview,
}

/// What a preview must show the user about its effective quality.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct PreviewDisclosure {
    saved_grid: GridSize,
    effective_grid: GridSize,
    saved_fps: FrameRate,
    effective_fps: FrameRate,
    quality: RenderQuality,
}

impl PreviewDisclosure {
    #[must_use]
    pub const fn saved_grid(&self) -> GridSize {
        self.saved_grid
    }

    #[must_use]
    pub const fn effective_grid(&self) -> GridSize {
        self.effective_grid
    }

    #[must_use]
    pub const fn saved_fps(&self) -> FrameRate {
        self.saved_fps
    }

    #[must_use]
    pub const fn effective_fps(&self) -> FrameRate {
        self.effective_fps
    }

    #[must_use]
    pub const fn quality(&self) -> RenderQuality {
        self.quality
    }

    /// Whether the preview differs from final quality and must say so.
    #[must_use]
    pub const fn is_reduced(&self) -> bool {
        matches!(self.quality, RenderQuality::Reduced)
    }
}

/// Exact semantic inputs that determine a frame's cells. Equal keys produce identical cells
/// from the shared engine; the frame-rate cap affects pacing only and is not part of the key.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct RenderKey {
    pub grid: GridSize,
    pub seed: u32,
    pub step_index: u64,
    pub font_identity: [u8; 32],
    pub settings_fingerprint: [u8; 32],
    pub sampling: AtlasSamplingMode,
    pub preserve_glyph_aspect: bool,
}

/// A resolved render plan for one consumer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RenderPlan {
    purpose: RenderPurpose,
    effective: VisualSettings,
    quality: RenderQuality,
    disclosure: Option<PreviewDisclosure>,
}

impl RenderPlan {
    /// The wallpaper always renders the saved settings at final quality.
    #[must_use]
    pub const fn wallpaper(saved: &VisualSettings) -> Self {
        Self {
            purpose: RenderPurpose::Wallpaper,
            effective: *saved,
            quality: RenderQuality::Final,
            disclosure: None,
        }
    }

    /// Plans an editor preview. The saved settings are only read.
    #[must_use]
    pub fn preview(saved: &VisualSettings, mode: PreviewMode) -> Self {
        let mut effective = *saved;
        if let PreviewMode::Responsive(limits) = mode {
            effective.grid = reduced_grid(saved.grid, limits.max_cells);
            effective.max_fps = saved.max_fps.min(limits.max_fps);
        }
        let quality = if effective == *saved {
            RenderQuality::Final
        } else {
            RenderQuality::Reduced
        };
        Self {
            purpose: RenderPurpose::Preview,
            effective,
            quality,
            disclosure: Some(PreviewDisclosure {
                saved_grid: saved.grid,
                effective_grid: effective.grid,
                saved_fps: saved.max_fps,
                effective_fps: effective.max_fps,
                quality,
            }),
        }
    }

    #[must_use]
    pub const fn purpose(&self) -> RenderPurpose {
        self.purpose
    }

    /// Settings this plan actually renders with.
    #[must_use]
    pub const fn effective(&self) -> VisualSettings {
        self.effective
    }

    #[must_use]
    pub const fn quality(&self) -> RenderQuality {
        self.quality
    }

    /// Present for previews; `None` for the wallpaper.
    #[must_use]
    pub const fn disclosure(&self) -> Option<PreviewDisclosure> {
        self.disclosure
    }

    /// The semantic key for the frame at `step_index`.
    #[must_use]
    pub const fn render_key(&self, step_index: u64) -> RenderKey {
        RenderKey {
            grid: self.effective.grid,
            seed: self.effective.seed,
            step_index,
            font_identity: self.effective.font_identity,
            settings_fingerprint: self.effective.settings_fingerprint,
            sampling: self.effective.sampling,
            preserve_glyph_aspect: self.effective.preserve_glyph_aspect,
        }
    }
}

/// Largest grid with the saved aspect ratio (within one cell) that fits `max_cells`.
fn reduced_grid(saved: GridSize, max_cells: u64) -> GridSize {
    let columns = u64::from(saved.columns());
    let rows = u64::from(saved.rows());
    let cells = columns * rows;
    if cells <= max_cells {
        return saved;
    }
    #[allow(clippy::cast_precision_loss)]
    let ratio = (max_cells as f64 / cells as f64).sqrt();
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    let scale = |extent: u64| ((extent as f64 * ratio).floor() as u64).clamp(1, extent);
    // Flooring keeps the product within budget unless an extent was clamped up to one cell;
    // these bounded corrections then keep both extents positive and the product in budget.
    let mut reduced_rows = scale(rows).min(max_cells);
    let reduced_columns = scale(columns).min(max_cells / reduced_rows).max(1);
    reduced_rows = reduced_rows.min(max_cells / reduced_columns).max(1);
    // Both values are clamped to the saved u32 extents.
    GridSize::new(
        u32::try_from(reduced_columns).unwrap_or(saved.columns()),
        u32::try_from(reduced_rows).unwrap_or(saved.rows()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reduced_grid_fits_budget_and_keeps_aspect() {
        let saved = GridSize::new(240, 68);
        let reduced = reduced_grid(saved, 4_000);
        assert!(reduced.cell_count() <= 4_000);
        assert_eq!(reduced, GridSize::new(118, 33));
        assert_eq!(reduced_grid(saved, 1), GridSize::new(1, 1));
        assert_eq!(reduced_grid(saved, 240 * 68), saved);
        assert_eq!(
            reduced_grid(GridSize::new(u32::MAX, 1), 10),
            GridSize::new(10, 1)
        );
        assert_eq!(
            reduced_grid(GridSize::new(1, u32::MAX), 10),
            GridSize::new(1, 10)
        );
    }
}
