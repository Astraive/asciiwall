//! Responsive per-output grid layout, tier step-down and debounced re-layout (MON-004).
//!
//! A live wallpaper sizes one character grid for each output from the output's physical pixels,
//! its DPI scale and the measured font cell, within the active [`QualityProfile`] caps:
//!
//! - Cells are scaled uniformly, never below `font cell * DPI scale`, so the cell keeps the
//!   font's aspect. A larger cell is used only when the profile's column or cell cap (or the
//!   1024-per-axis / 65 536-cell grid ceiling) requires it.
//! - The grid fills the output exactly: the remainder below one cell is spread over the pitch
//!   (`width / columns`, `height / rows`). The axis with fewer cells is floored first and the
//!   other axis is derived from the font aspect, so the pitch aspect differs from the font
//!   aspect by at most about `1 / (larger cell count)`. Scenes receive the exact pitch aspect, so
//!   geometry is never skewed.
//!
//! [`TierLadder`] steps the profile down (Performance, Balanced, Quiet, Battery) when frames miss
//! their deadline and back up when they are comfortably fast, with hysteresis and an
//! exponential recovery backoff, so it cannot oscillate. [`RelayoutDebouncer`] coalesces bursts
//! of display notifications (resize, DPI, rotation, hotplug, work-area) into one re-layout and
//! never re-lays out for unchanged metrics. All state is fixed-size; nothing here allocates.

use crate::quality::QualityProfile;

/// Largest accepted output edge in physical pixels.
pub const MAX_OUTPUT_EXTENT: u32 = 16_384;
/// Largest grid extent per axis.
pub const MAX_GRID_AXIS: u32 = 1_024;
/// Largest grid cell count.
pub const MAX_GRID_CELLS: u32 = 65_536;
/// Smallest accepted DPI scale, in percent.
pub const MIN_SCALE_PERCENT: u16 = 50;
/// Largest accepted DPI scale, in percent.
pub const MAX_SCALE_PERCENT: u16 = 500;
/// Bytes of one presenter cell record.
pub const CELL_RECORD_BYTES: u64 = 16;
/// Presenter preflight passes per frame (validate, compare, serialize).
pub const PRESENT_PASSES: u64 = 3;

/// Physical safe-area insets in pixels.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct SafeInsets {
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
}

/// One output as presented (rotation already applied to width and height).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct OutputMetrics {
    pub width_px: u32,
    pub height_px: u32,
    /// DPI scale in percent (100 = 96 DPI).
    pub scale_percent: u16,
    pub insets: SafeInsets,
}

impl OutputMetrics {
    /// An output at the given size and scale with no insets.
    #[must_use]
    pub const fn new(width_px: u32, height_px: u32, scale_percent: u16) -> Self {
        Self {
            width_px,
            height_px,
            scale_percent,
            insets: SafeInsets {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            },
        }
    }

    #[must_use]
    pub const fn with_insets(mut self, insets: SafeInsets) -> Self {
        self.insets = insets;
        self
    }

    /// Validates the extents, scale and insets.
    ///
    /// # Errors
    /// See [`LayoutError`].
    pub const fn validate(&self) -> Result<(), LayoutError> {
        if self.width_px == 0 || self.height_px == 0 {
            return Err(LayoutError::EmptyOutput);
        }
        if self.width_px > MAX_OUTPUT_EXTENT || self.height_px > MAX_OUTPUT_EXTENT {
            return Err(LayoutError::OutputTooLarge);
        }
        if self.scale_percent < MIN_SCALE_PERCENT || self.scale_percent > MAX_SCALE_PERCENT {
            return Err(LayoutError::InvalidScale);
        }
        let horizontal = self.insets.left as u64 + self.insets.right as u64;
        let vertical = self.insets.top as u64 + self.insets.bottom as u64;
        if horizontal >= self.width_px as u64 || vertical >= self.height_px as u64 {
            return Err(LayoutError::InvalidInsets);
        }
        Ok(())
    }
}

/// Measured font cell at 100% scale: the advance width and the line height in pixels.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct FontCell {
    pub width_px: u32,
    pub height_px: u32,
}

impl FontCell {
    #[must_use]
    pub const fn new(width_px: u32, height_px: u32) -> Self {
        Self {
            width_px,
            height_px,
        }
    }

    /// Font cell width / height.
    #[must_use]
    pub fn aspect(self) -> f64 {
        f64::from(self.width_px) / f64::from(self.height_px.max(1))
    }
}

/// A rejected layout request; no plan is produced.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum LayoutError {
    EmptyOutput,
    OutputTooLarge,
    InvalidScale,
    InvalidInsets,
    EmptyFontCell,
}

impl std::fmt::Display for LayoutError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::EmptyOutput => "output has no pixels",
            Self::OutputTooLarge => "output exceeds the supported extent",
            Self::InvalidScale => "DPI scale is outside the supported range",
            Self::InvalidInsets => "safe-area insets leave no visible area",
            Self::EmptyFontCell => "font cell is empty",
        })
    }
}

impl std::error::Error for LayoutError {}

/// The grid chosen for one output.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GridPlan {
    pub columns: u32,
    pub rows: u32,
    /// Exact physical horizontal pitch (`width / columns`).
    pub cell_width_px: f64,
    /// Exact physical vertical pitch (`height / rows`).
    pub cell_height_px: f64,
    /// Exact physical pitch aspect (width / height).
    pub cell_aspect: f64,
    /// The profile whose caps bounded this plan.
    pub tier: QualityProfile,
}

impl GridPlan {
    /// Total cells.
    #[must_use]
    pub const fn cells(&self) -> u32 {
        self.columns * self.rows
    }

    /// Presenter frame bytes for one frame (`cells * 16 * 3` preflight passes).
    #[must_use]
    pub const fn frame_bytes(&self) -> u64 {
        self.cells() as u64 * CELL_RECORD_BYTES * PRESENT_PASSES
    }
}

/// Column and cell caps of a profile, after the grid ceilings.
#[must_use]
pub const fn tier_caps(profile: QualityProfile) -> (u32, u32) {
    let caps = profile.caps();
    let columns = match caps.columns {
        Some(columns) if (columns as u32) < MAX_GRID_AXIS => columns as u32,
        _ => MAX_GRID_AXIS,
    };
    let cells = if caps.max_cells < MAX_GRID_CELLS {
        caps.max_cells
    } else {
        MAX_GRID_CELLS
    };
    (columns, cells)
}

/// Frame bytes a profile can need at its cell cap (`max_cells * 16 * 3`).
#[must_use]
pub const fn tier_frame_bytes(profile: QualityProfile) -> u64 {
    tier_caps(profile).1 as u64 * CELL_RECORD_BYTES * PRESENT_PASSES
}

/// Plans the grid for one output. See the module documentation for the rules.
///
/// # Errors
/// See [`LayoutError`].
pub fn plan_grid(
    output: OutputMetrics,
    font: FontCell,
    profile: QualityProfile,
) -> Result<GridPlan, LayoutError> {
    output.validate()?;
    if font.width_px == 0 || font.height_px == 0 {
        return Err(LayoutError::EmptyFontCell);
    }
    let width = f64::from(output.width_px);
    let height = f64::from(output.height_px);
    let font_w = f64::from(font.width_px);
    let font_h = f64::from(font.height_px);
    let aspect = font_w / font_h;
    let (column_cap, cell_cap) = tier_caps(profile);
    let column_cap = f64::from(column_cap);
    let row_cap = f64::from(MAX_GRID_AXIS);
    let cell_cap_f = f64::from(cell_cap);
    // Smallest uniform cell scale that satisfies DPI, column, row and cell caps analytically.
    let mut scale = (f64::from(output.scale_percent) / 100.0)
        .max(width / (font_w * column_cap))
        .max(height / (font_h * row_cap))
        .max((width * height / (font_w * font_h * cell_cap_f)).sqrt());
    // Rounding the derived axis can overshoot a cap by one cell; grow the cell slightly.
    for _ in 0..512 {
        let cell_w = font_w * scale;
        let cell_h = font_h * scale;
        let (columns, rows) = best_counts(width, height, cell_w, cell_h, aspect);
        if columns <= column_cap && rows <= row_cap && columns * rows <= cell_cap_f {
            // Bounded by the caps above, so the casts are exact.
            let columns = columns as u32;
            let rows = rows as u32;
            let cell_width_px = width / f64::from(columns);
            let cell_height_px = height / f64::from(rows);
            return Ok(GridPlan {
                columns,
                rows,
                cell_width_px,
                cell_height_px,
                cell_aspect: cell_width_px / cell_height_px,
                tier: profile,
            });
        }
        scale *= 1.002;
    }
    // Unreachable for validated inputs: a one-by-one grid satisfies every cap.
    Ok(GridPlan {
        columns: 1,
        rows: 1,
        cell_width_px: width,
        cell_height_px: height,
        cell_aspect: width / height,
        tier: profile,
    })
}

/// Chooses `(columns, rows)` for cells of at least `cell_w x cell_h` pixels whose exact pitch
/// aspect is closest to `aspect`. The axis with fewer cells is the primary one: its count is
/// floored and then lowered by up to a small bounded number of steps, each time deriving the
/// other axis from the aspect. Among the candidates the most cells win while the aspect error is
/// at most 1%; otherwise the smallest error wins.
fn best_counts(width: f64, height: f64, cell_w: f64, cell_h: f64, aspect: f64) -> (f64, f64) {
    let columns_primary = width / cell_w <= height / cell_h;
    let primary = if columns_primary {
        (width / cell_w).floor().max(1.0)
    } else {
        (height / cell_h).floor().max(1.0)
    };
    let lowest = (primary - 32.0).max((primary * 0.85).floor()).max(1.0);
    let mut best: Option<(f64, f64, f64)> = None;
    let mut count = primary;
    while count >= lowest {
        let (columns, rows) = if columns_primary {
            (count, derive_count(height, width / count / aspect, cell_h))
        } else {
            (derive_count(width, height / count * aspect, cell_w), count)
        };
        let error = ((width / columns) / (height / rows) / aspect - 1.0).abs();
        let better = match best {
            None => true,
            Some((best_columns, best_rows, best_error)) => {
                let tolerable = error <= 0.01;
                let best_tolerable = best_error <= 0.01;
                (tolerable && !best_tolerable)
                    || (tolerable && best_tolerable && columns * rows > best_columns * best_rows)
                    || (!tolerable && !best_tolerable && error < best_error)
            }
        };
        if better {
            best = Some((columns, rows, error));
        }
        if best.is_some_and(|(_, _, best_error)| best_error <= 0.01) {
            // Lower primary counts only shrink the grid; the first tolerable fit is kept.
            break;
        }
        count -= 1.0;
    }
    best.map_or((1.0, 1.0), |(columns, rows, _)| (columns, rows))
}

/// Count along an axis of `extent` whose pitch is closest to `ideal_pitch`, never a pitch below
/// `min_pitch` (beyond floating-point noise).
fn derive_count(extent: f64, ideal_pitch: f64, min_pitch: f64) -> f64 {
    let mut count = (extent / ideal_pitch).round().max(1.0);
    if count > 1.0 && extent / count < min_pitch * (1.0 - 1e-9) {
        count -= 1.0;
    }
    count
}

/// Adaptive profile order, best first.
pub const TIER_ORDER: [QualityProfile; 4] = [
    QualityProfile::Performance,
    QualityProfile::Balanced,
    QualityProfile::Quiet,
    QualityProfile::Battery,
];

/// Hysteresis of the [`TierLadder`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TierLadderConfig {
    /// Consecutive slow windows before stepping down.
    pub slow_windows: u16,
    /// Consecutive fast windows before stepping up (doubled after each failed recovery).
    pub fast_windows: u16,
    /// Upper bound of the backed-off fast-window requirement.
    pub max_fast_windows: u16,
    /// A window is fast at or below this percent of the deadline.
    pub recover_percent: u8,
    /// Windows after a step up during which a slow streak counts as a failed recovery.
    pub probation_windows: u16,
}

impl TierLadderConfig {
    pub const DEFAULT: Self = Self {
        slow_windows: 3,
        fast_windows: 10,
        max_fast_windows: 640,
        recover_percent: 60,
        probation_windows: 30,
    };
}

impl Default for TierLadderConfig {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Automatic, hysteretic quality-tier step-down and recovery for frame pacing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TierLadder {
    config: TierLadderConfig,
    requested: usize,
    current: usize,
    adaptive: bool,
    slow_streak: u16,
    fast_streak: u16,
    fast_required: u16,
    since_step_up: Option<u16>,
}

impl TierLadder {
    /// Starts at `requested`. A profile outside [`TIER_ORDER`] (Static) is never adapted.
    #[must_use]
    pub fn new(requested: QualityProfile, config: TierLadderConfig) -> Self {
        let position = TIER_ORDER.iter().position(|tier| *tier == requested);
        Self {
            config,
            requested: position.unwrap_or(0),
            current: position.unwrap_or(0),
            adaptive: position.is_some(),
            slow_streak: 0,
            fast_streak: 0,
            fast_required: config.fast_windows.max(1),
            since_step_up: None,
        }
    }

    /// The effective profile.
    #[must_use]
    pub fn current(&self) -> QualityProfile {
        if self.adaptive {
            TIER_ORDER[self.current]
        } else {
            QualityProfile::Static
        }
    }

    /// Fast windows currently required before a step up.
    #[must_use]
    pub const fn fast_windows_required(&self) -> u16 {
        self.fast_required
    }

    /// Records one evaluation window's frame time (for example a p95) against its deadline.
    /// Returns the new profile when it changed.
    pub fn observe(&mut self, frame_ns: u64, deadline_ns: u64) -> Option<QualityProfile> {
        if !self.adaptive || deadline_ns == 0 {
            return None;
        }
        if let Some(windows) = self.since_step_up.as_mut() {
            *windows = windows.saturating_add(1);
            if *windows > self.config.probation_windows {
                self.since_step_up = None;
                // A recovery that held through probation restores the normal requirement.
                self.fast_required = self.config.fast_windows.max(1);
            }
        }
        let fast_limit = u128::from(deadline_ns) * u128::from(self.config.recover_percent) / 100;
        if frame_ns > deadline_ns {
            self.fast_streak = 0;
            self.slow_streak = self.slow_streak.saturating_add(1);
            if self.slow_streak >= self.config.slow_windows.max(1)
                && self.current + 1 < TIER_ORDER.len()
            {
                if self.since_step_up.take().is_some() {
                    self.fast_required = self
                        .fast_required
                        .saturating_mul(2)
                        .min(self.config.max_fast_windows.max(1));
                }
                self.current += 1;
                self.slow_streak = 0;
                return Some(TIER_ORDER[self.current]);
            }
        } else if u128::from(frame_ns) <= fast_limit {
            self.slow_streak = 0;
            self.fast_streak = self.fast_streak.saturating_add(1);
            if self.fast_streak >= self.fast_required && self.current > self.requested {
                self.current -= 1;
                self.fast_streak = 0;
                self.since_step_up = Some(0);
                return Some(TIER_ORDER[self.current]);
            }
        } else {
            // Dead band: hold and reset both streaks.
            self.slow_streak = 0;
            self.fast_streak = 0;
        }
        None
    }
}

/// Kinds of display notification, combinable as a set.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct DisplayChanges(u8);

impl DisplayChanges {
    pub const RESIZE: Self = Self(1);
    pub const DPI: Self = Self(2);
    pub const ROTATION: Self = Self(4);
    pub const HOTPLUG: Self = Self(8);
    pub const WORK_AREA: Self = Self(16);

    #[must_use]
    pub const fn empty() -> Self {
        Self(0)
    }

    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

/// One coalesced re-layout request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Relayout {
    pub metrics: OutputMetrics,
    pub changes: DisplayChanges,
}

/// Coalesces display notifications for one output into debounced re-layouts.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RelayoutDebouncer {
    quiet_ms: u64,
    max_delay_ms: u64,
    applied: Option<OutputMetrics>,
    pending: Option<Pending>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Pending {
    metrics: OutputMetrics,
    changes: DisplayChanges,
    first_ms: u64,
    last_ms: u64,
}

impl RelayoutDebouncer {
    /// Default quiet period.
    pub const QUIET_MS: u64 = 150;
    /// Default maximum delay from the first notification of a burst.
    pub const MAX_DELAY_MS: u64 = 500;

    #[must_use]
    pub const fn new(quiet_ms: u64, max_delay_ms: u64) -> Self {
        Self {
            quiet_ms,
            max_delay_ms,
            applied: None,
            pending: None,
        }
    }

    /// The metrics of the last emitted (or initially applied) layout.
    #[must_use]
    pub const fn applied(&self) -> Option<OutputMetrics> {
        self.applied
    }

    /// Records the layout the host built at startup, without a pending re-layout.
    pub fn set_applied(&mut self, metrics: OutputMetrics) {
        self.applied = Some(metrics);
        self.pending = None;
    }

    /// Whether a notification is waiting for its quiet period.
    #[must_use]
    pub const fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// Records a notification with the output's current metrics at monotonic `now_ms`.
    pub fn notify(&mut self, changes: DisplayChanges, metrics: OutputMetrics, now_ms: u64) {
        self.pending = Some(match self.pending {
            Some(pending) => Pending {
                metrics,
                changes: pending.changes.union(changes),
                first_ms: pending.first_ms,
                last_ms: now_ms.max(pending.last_ms),
            },
            None => Pending {
                metrics,
                changes,
                first_ms: now_ms,
                last_ms: now_ms,
            },
        });
    }

    /// Returns the re-layout to perform now, if the burst settled or hit the maximum delay.
    /// A settled burst whose metrics equal the applied layout is dropped.
    pub fn poll(&mut self, now_ms: u64) -> Option<Relayout> {
        let pending = self.pending?;
        let settled = now_ms.saturating_sub(pending.last_ms) >= self.quiet_ms
            || now_ms.saturating_sub(pending.first_ms) >= self.max_delay_ms;
        if !settled {
            return None;
        }
        self.pending = None;
        if self.applied == Some(pending.metrics) {
            return None;
        }
        self.applied = Some(pending.metrics);
        Some(Relayout {
            metrics: pending.metrics,
            changes: pending.changes,
        })
    }
}

impl Default for RelayoutDebouncer {
    fn default() -> Self {
        Self::new(Self::QUIET_MS, Self::MAX_DELAY_MS)
    }
}
