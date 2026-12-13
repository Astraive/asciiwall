//! `window-reactions`: bounded, window-aware character-frame effects (FX-005).
//!
//! One first-party operator runs at the character-effect stage (after generators/sources, in
//! graph order) and implements the registry window modes `none`, `avoid`, `wake` and `edge-glow`
//! plus the internal reviewed `open-close-ripple` and `focus-mood` modes. It is a pure function
//! of `(validated config, ordered step inputs, input frame, reduced-motion flag, Budget)`, so
//! wallpaper, preview and deterministic bake produce identical cells. It is not a draft-v1 graph
//! node and adds no v1 parameters beyond `margin_cells`, `strength` and the registry `decay_ms`.
//!
//! The operator never queries or manipulates windows. The host feeds it normalized, generation
//! validated, ephemeral cell-space rectangles (WIN-001 obstacles mapped to the grid) and
//! qualified lifecycle/focus events through [`WindowReactions::step`]; no title or content is
//! accepted or retained. Occlusion and fullscreen arbitration belong to WIN/PWR and are never
//! inferred here.
//!
//! Bounds: at most [`WINDOW_REACTIONS_MAX_WINDOWS`] tracked rectangles, at most
//! [`WINDOW_REACTIONS_MAX_EVENTS_PER_STEP`] lifecycle events per step, at most
//! [`WINDOW_REACTIONS_MAX_RIPPLES`] live ripples, a per-cell force clamp of
//! [`WINDOW_REACTIONS_FORCE_CLAMP`] cells and a per-window work area limited to the rectangle
//! inflated by `margin_cells` and clipped to the grid (a coarse spatial bin, never every cell
//! against every historical window). A resize or move storm only replaces the latest rectangle of
//! a slot; at most one swept region per slot per step is injected into the wake field, so no
//! per-event state accumulates.
//!
//! Distance rule (inflated, rounded-distance approximation): for a cell outside a rectangle with
//! per-axis gaps `a >= b`, the distance is `a + b / 2` (octagonal), and the reaction reaches
//! `d <= margin_cells`.
//!
//! Gather rule: forces displace by gathering. Output cell `(x, y)` takes the input cell at
//! `(x - fx, y - fy)` clamped into the grid, from an immutable input snapshot, so no cell is torn
//! and no glyph is read or written outside the grid.

use ascii_core::{Budget, BudgetKind, Error, GridSize, MalformedReason};

use crate::nodes::{CharCell, CharFrame};

/// Largest tracked rectangle count.
pub const WINDOW_REACTIONS_MAX_WINDOWS: usize = 32;
/// Lifecycle events considered per step; extra events are dropped and counted.
pub const WINDOW_REACTIONS_MAX_EVENTS_PER_STEP: usize = 16;
/// Live ripple bound; the oldest ripple is replaced when full.
pub const WINDOW_REACTIONS_MAX_RIPPLES: usize = 8;
/// Largest per-axis summed force in cells.
pub const WINDOW_REACTIONS_FORCE_CLAMP: i16 = 16;
/// Largest configurable margin in cells.
pub const WINDOW_REACTIONS_MAX_MARGIN_CELLS: u8 = 32;
/// Largest configurable strength in thousandths (5.0).
pub const WINDOW_REACTIONS_MAX_STRENGTH_MILLI: u16 = 5000;
/// Largest configurable decay in milliseconds.
pub const WINDOW_REACTIONS_MAX_DECAY_MS: u16 = 3000;
/// Largest accepted absolute rectangle coordinate or extent in cells.
pub const WINDOW_REACTIONS_MAX_COORDINATE: i64 = 1 << 20;
/// Worst-case logical bytes per cell (wake field 3 + force 4 + output frame 12).
pub const WINDOW_REACTIONS_MAX_BYTES_PER_CELL: u64 = 19;

const FRAME_BYTES_PER_CELL: u64 = 12;
const FORCE_BYTES_PER_CELL: u64 = 4;
const GLOW_BYTES_PER_CELL: u64 = 1;
const WAKE_BYTES_PER_CELL: u64 = 3;
const FULL_Q16: u32 = 65_536;
const MAX_STEP_MS: u32 = 1000;
const MAX_RIPPLE_RADIUS: i64 = 48;

/// Registry window mode.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WindowMode {
    None,
    Avoid,
    Wake,
    EdgeGlow,
}

impl WindowMode {
    /// Stable registry id.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Avoid => "avoid",
            Self::Wake => "wake",
            Self::EdgeGlow => "edge-glow",
        }
    }

    /// Parses a registry id.
    #[must_use]
    pub fn from_id(id: &str) -> Option<Self> {
        [Self::None, Self::Avoid, Self::Wake, Self::EdgeGlow]
            .into_iter()
            .find(|mode| mode.id() == id)
    }
}

/// Static descriptor for registry/node-descriptor consumers (no CFG metadata ownership).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WindowReactionsDescriptor {
    pub effect_id: &'static str,
    pub stage: &'static str,
    pub is_graph_node: bool,
    pub modes: [&'static str; 4],
    pub default_mode: &'static str,
    pub margin_cells_min: u8,
    pub margin_cells_max: u8,
    pub margin_cells_default: u8,
    pub strength_milli_max: u16,
    pub strength_milli_default: u16,
    pub decay_ms_max: u16,
    pub decay_ms_default: u16,
    pub max_windows: usize,
    pub max_bytes_per_cell: u64,
    pub allocates_history: bool,
    pub allocates_offscreen_target: bool,
    pub settings_keys: [&'static str; 0],
}

pub const WINDOW_REACTIONS_DESCRIPTOR: WindowReactionsDescriptor = WindowReactionsDescriptor {
    effect_id: "window-reactions",
    stage: "character-effect",
    is_graph_node: false,
    modes: ["none", "avoid", "wake", "edge-glow"],
    default_mode: "none",
    margin_cells_min: 0,
    margin_cells_max: WINDOW_REACTIONS_MAX_MARGIN_CELLS,
    margin_cells_default: 2,
    strength_milli_max: WINDOW_REACTIONS_MAX_STRENGTH_MILLI,
    strength_milli_default: 500,
    decay_ms_max: WINDOW_REACTIONS_MAX_DECAY_MS,
    decay_ms_default: 250,
    max_windows: WINDOW_REACTIONS_MAX_WINDOWS,
    max_bytes_per_cell: WINDOW_REACTIONS_MAX_BYTES_PER_CELL,
    allocates_history: false,
    allocates_offscreen_target: false,
    settings_keys: [],
};

/// Safe preset with reset/tooltip text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WindowReactionsPresetDescriptor {
    pub id: &'static str,
    pub mode: &'static str,
    pub margin_cells: u8,
    pub strength_milli: u16,
    pub decay_ms: u16,
    pub tooltip: &'static str,
}

pub const WINDOW_REACTIONS_PRESETS: [WindowReactionsPresetDescriptor; 3] = [
    WindowReactionsPresetDescriptor {
        id: "off",
        mode: "none",
        margin_cells: 2,
        strength_milli: 500,
        decay_ms: 250,
        tooltip: "All window reactions off; output equals input (reset value).",
    },
    WindowReactionsPresetDescriptor {
        id: "gentle-avoid",
        mode: "avoid",
        margin_cells: 2,
        strength_milli: 500,
        decay_ms: 250,
        tooltip: "Nudges background glyphs a few cells away from window edges.",
    },
    WindowReactionsPresetDescriptor {
        id: "subtle-edge-glow",
        mode: "edge-glow",
        margin_cells: 2,
        strength_milli: 500,
        decay_ms: 250,
        tooltip: "Softly brightens glyphs next to window edges, behind app content.",
    },
];

/// Validated configuration. Construct only through [`WindowReactionsConfig::parse`] or
/// [`WindowReactionsConfig::from_preset`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WindowReactionsConfig {
    mode: WindowMode,
    margin_cells: u8,
    strength_milli: u16,
    decay_ms: u16,
    ripple: bool,
    focus_mood: bool,
}

fn invalid() -> Error {
    Error::Malformed(MalformedReason::InvalidConfiguration)
}

impl WindowReactionsConfig {
    /// Validates every parameter before any resource is allocated: `mode` is a registry id,
    /// `margin_cells` is `0..=32`, `strength` is finite and within `0..=5`, `decay_ms` is
    /// `0..=3000`. The internal ripple and focus-mood modes start off.
    ///
    /// # Errors
    /// Rejects unknown modes, non-finite or out-of-range numbers.
    pub fn parse(
        mode: &str,
        margin_cells: i64,
        strength: f64,
        decay_ms: i64,
    ) -> Result<Self, Error> {
        let mode = WindowMode::from_id(mode).ok_or_else(invalid)?;
        let margin_cells = u8::try_from(margin_cells)
            .ok()
            .filter(|value| *value <= WINDOW_REACTIONS_MAX_MARGIN_CELLS)
            .ok_or_else(invalid)?;
        if !strength.is_finite() || !(0.0..=5.0).contains(&strength) {
            return Err(invalid());
        }
        let decay_ms = u16::try_from(decay_ms)
            .ok()
            .filter(|value| *value <= WINDOW_REACTIONS_MAX_DECAY_MS)
            .ok_or_else(invalid)?;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let strength_milli = (strength * 1000.0).round() as u16;
        Ok(Self {
            mode,
            margin_cells,
            strength_milli,
            decay_ms,
            ripple: false,
            focus_mood: false,
        })
    }

    /// Builds the named safe preset, or `None` for an unknown id.
    #[must_use]
    pub fn from_preset(id: &str) -> Option<Self> {
        let preset = WINDOW_REACTIONS_PRESETS.iter().find(|p| p.id == id)?;
        Self::parse(
            preset.mode,
            i64::from(preset.margin_cells),
            f64::from(preset.strength_milli) / 1000.0,
            i64::from(preset.decay_ms),
        )
        .ok()
    }

    /// Enables or disables the internal open-close ripple (qualified lifecycle events only).
    #[must_use]
    pub const fn with_lifecycle_ripple(mut self, enabled: bool) -> Self {
        self.ripple = enabled;
        self
    }

    /// Enables or disables the internal focus-mood tint (focus state only, never app content).
    #[must_use]
    pub const fn with_focus_mood(mut self, enabled: bool) -> Self {
        self.focus_mood = enabled;
        self
    }

    #[must_use]
    pub const fn mode(self) -> WindowMode {
        self.mode
    }

    #[must_use]
    pub const fn margin_cells(self) -> u8 {
        self.margin_cells
    }

    #[must_use]
    pub const fn strength_milli(self) -> u16 {
        self.strength_milli
    }

    #[must_use]
    pub const fn decay_ms(self) -> u16 {
        self.decay_ms
    }

    /// True when the operator leaves every frame unchanged and creates no state.
    #[must_use]
    pub const fn is_identity(self) -> bool {
        self.strength_milli == 0
            || (matches!(self.mode, WindowMode::None) && !self.ripple && !self.focus_mood)
    }

    const fn uses_wake(self) -> bool {
        !self.is_identity() && matches!(self.mode, WindowMode::Wake)
    }

    const fn uses_force(self) -> bool {
        !self.is_identity()
            && (matches!(self.mode, WindowMode::Avoid | WindowMode::Wake) || self.ripple)
    }

    const fn uses_glow(self) -> bool {
        !self.is_identity() && matches!(self.mode, WindowMode::EdgeGlow)
    }

    /// Logical bytes needed for a grid of `cells` cells (0 when identity).
    #[must_use]
    pub const fn resource_bytes(self, cells: u64) -> u64 {
        if self.is_identity() {
            return 0;
        }
        let mut per_cell = FRAME_BYTES_PER_CELL;
        if self.uses_force() {
            per_cell += FORCE_BYTES_PER_CELL;
        }
        if self.uses_glow() {
            per_cell += GLOW_BYTES_PER_CELL;
        }
        if self.uses_wake() {
            per_cell += WAKE_BYTES_PER_CELL;
        }
        cells.saturating_mul(per_cell)
    }
}

/// Rectangle in grid cells; the origin may be negative (clipped windows) and the rectangle may
/// extend beyond the grid.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WindowRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl WindowRect {
    fn is_valid(self) -> bool {
        self.width > 0
            && self.height > 0
            && i64::from(self.width) <= WINDOW_REACTIONS_MAX_COORDINATE
            && i64::from(self.height) <= WINDOW_REACTIONS_MAX_COORDINATE
            && i64::from(self.x).abs() <= WINDOW_REACTIONS_MAX_COORDINATE
            && i64::from(self.y).abs() <= WINDOW_REACTIONS_MAX_COORDINATE
    }

    /// `(x0, y0, x1, y1)` with exclusive upper bounds.
    fn bounds(self) -> (i64, i64, i64, i64) {
        let (x, y) = (i64::from(self.x), i64::from(self.y));
        (x, y, x + i64::from(self.width), y + i64::from(self.height))
    }
}

/// One generation-validated obstacle from WIN, already mapped to cells.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WindowObstacle {
    /// Adapter-local window token.
    pub token: u64,
    /// Object generation; a reused token with another generation is a different window.
    pub generation: u32,
    pub rect: WindowRect,
    /// Influence weight (WIN freshness times feed-loss decay) in `1..=255`.
    pub weight_q8: u8,
}

/// Qualified lifecycle event.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LifecycleKind {
    Opened,
    Closed,
}

/// Qualified lifecycle event with the window's last known rectangle.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WindowLifecycleEvent {
    pub kind: LifecycleKind,
    pub rect: WindowRect,
}

/// Availability of the window feed for one step.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WindowFeed {
    /// Usable feed; `windows` is the complete current membership.
    Available,
    /// Missing, stale, denied or revoked: influence decays over `decay_ms`.
    Unavailable,
    /// Session lock: every influence clears immediately.
    Locked,
}

/// Inputs for one fixed simulation step.
#[derive(Clone, Copy, Debug)]
pub struct WindowStepInput<'a> {
    pub feed: WindowFeed,
    pub windows: &'a [WindowObstacle],
    pub events: &'a [WindowLifecycleEvent],
    /// Whether a tracked window has focus; `None` when unknown.
    pub focused: Option<bool>,
    /// Workspace membership changed: rebuild without move or lifecycle effects.
    pub workspace_changed: bool,
}

/// Counters for audit and tests.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct WindowReactionsStats {
    pub steps: u64,
    pub rebuilds: u64,
    pub locks: u64,
    pub wake_injections: u64,
    pub ripples_started: u64,
    pub windows_dropped: u64,
    pub invalid_rects: u64,
    pub events_dropped: u64,
}

#[derive(Clone, Copy, Debug)]
struct Slot {
    token: u64,
    generation: u32,
    rect: WindowRect,
    weight_q8: u8,
}

#[derive(Clone, Copy, Debug)]
struct Ripple {
    cx: i64,
    cy: i64,
    age_ms: u32,
    max_radius: i64,
}

#[derive(Clone, Copy, Debug, Default)]
struct WakeCell {
    energy: u8,
    dx: i8,
    dy: i8,
}

/// Fixed-bound window reaction state for one scene and grid.
#[derive(Clone, Debug)]
pub struct WindowReactions {
    config: WindowReactionsConfig,
    grid: GridSize,
    slots: [Option<Slot>; WINDOW_REACTIONS_MAX_WINDOWS],
    ripples: [Option<Ripple>; WINDOW_REACTIONS_MAX_RIPPLES],
    wake: Vec<WakeCell>,
    wake_live: bool,
    influence_q16: u32,
    mood_q8: u16,
    last_available: bool,
    stats: WindowReactionsStats,
}

fn decay_amount(dt_ms: u32, decay_ms: u16, full: u32) -> u32 {
    if decay_ms == 0 {
        return full;
    }
    let amount = (u64::from(full) * u64::from(dt_ms)).div_ceil(u64::from(decay_ms));
    u32::try_from(amount).unwrap_or(full)
}

fn sign(value: i64) -> i8 {
    match value {
        v if v < 0 => -1,
        v if v > 0 => 1,
        _ => 0,
    }
}

/// Octagonal distance approximation from per-axis gaps.
fn rounded_distance(a: i64, b: i64) -> i64 {
    a.max(b) + a.min(b) / 2
}

/// Per-axis gaps from a cell to a rectangle's cells; `(0, 0)` inside.
fn gaps(bounds: (i64, i64, i64, i64), x: i64, y: i64) -> (i64, i64) {
    let (x0, y0, x1, y1) = bounds;
    (
        (x0 - x).max(x - (x1 - 1)).max(0),
        (y0 - y).max(y - (y1 - 1)).max(0),
    )
}

fn add_force(force: &mut [[i16; 2]], index: usize, fx: i16, fy: i16) {
    let cell = &mut force[index];
    cell[0] = (cell[0] + fx).clamp(-WINDOW_REACTIONS_FORCE_CLAMP, WINDOW_REACTIONS_FORCE_CLAMP);
    cell[1] = (cell[1] + fy).clamp(-WINDOW_REACTIONS_FORCE_CLAMP, WINDOW_REACTIONS_FORCE_CLAMP);
}

impl WindowReactions {
    /// Creates empty state for `grid`. Parameters were validated by the config; the grid and the
    /// effective byte cost are checked against `budget` before anything is allocated.
    ///
    /// # Errors
    /// Empty grids, over-budget configurations and allocation failure.
    pub fn new(
        config: WindowReactionsConfig,
        grid: GridSize,
        budget: Budget,
    ) -> Result<Self, Error> {
        let mut state = Self {
            config,
            grid,
            slots: [None; WINDOW_REACTIONS_MAX_WINDOWS],
            ripples: [None; WINDOW_REACTIONS_MAX_RIPPLES],
            wake: Vec::new(),
            wake_live: false,
            influence_q16: 0,
            mood_q8: 0,
            last_available: false,
            stats: WindowReactionsStats::default(),
        };
        state.set_grid(grid, budget)?;
        Ok(state)
    }

    /// Re-targets the state to a new grid (resolution, scale or font change): every influence is
    /// cleared before the first incompatible frame, and the wake field is reallocated.
    ///
    /// # Errors
    /// Same as [`WindowReactions::new`]; the previous state is kept on error.
    pub fn set_grid(&mut self, grid: GridSize, budget: Budget) -> Result<(), Error> {
        if grid.is_empty() {
            return Err(Error::Malformed(MalformedReason::EmptyDimensions));
        }
        if self.config.resource_bytes(grid.cell_count()) > budget.max_frame_bytes() {
            return Err(Error::BudgetExceeded(BudgetKind::FrameBytes));
        }
        let mut wake = Vec::new();
        if self.config.uses_wake() {
            let count = usize::try_from(grid.cell_count()).map_err(|_| Error::SizeOverflow)?;
            wake.try_reserve_exact(count)
                .map_err(|_| Error::AllocationFailed)?;
            wake.resize(count, WakeCell::default());
        }
        self.grid = grid;
        self.wake = wake;
        self.clear();
        Ok(())
    }

    fn clear(&mut self) {
        self.slots = [None; WINDOW_REACTIONS_MAX_WINDOWS];
        self.ripples = [None; WINDOW_REACTIONS_MAX_RIPPLES];
        self.wake.fill(WakeCell::default());
        self.wake_live = false;
        self.influence_q16 = 0;
        self.mood_q8 = 0;
        self.last_available = false;
    }

    #[must_use]
    pub const fn config(&self) -> WindowReactionsConfig {
        self.config
    }

    #[must_use]
    pub const fn grid(&self) -> GridSize {
        self.grid
    }

    #[must_use]
    pub const fn stats(&self) -> WindowReactionsStats {
        self.stats
    }

    /// Tracked rectangles currently contributing.
    #[must_use]
    pub fn tracked_windows(&self) -> usize {
        self.slots.iter().flatten().count()
    }

    /// Live ripples.
    #[must_use]
    pub fn live_ripples(&self) -> usize {
        self.ripples.iter().flatten().count()
    }

    /// Current influence in `0..=65536` (decays when the feed is unavailable).
    #[must_use]
    pub const fn influence_q16(&self) -> u32 {
        self.influence_q16
    }

    /// Logical bytes retained between steps (the wake field).
    #[must_use]
    pub fn retained_bytes(&self) -> u64 {
        (self.wake.len() as u64).saturating_mul(WAKE_BYTES_PER_CELL)
    }

    /// Advances one fixed step of `dt_ms` (clamped to 1000 ms so a stall cannot burst).
    pub fn step(&mut self, dt_ms: u32, input: &WindowStepInput<'_>) {
        self.stats.steps += 1;
        if self.config.is_identity() {
            return;
        }
        let dt = dt_ms.min(MAX_STEP_MS);
        if input.feed == WindowFeed::Locked {
            self.stats.locks += 1;
            self.clear();
            return;
        }
        self.decay_field(dt);
        self.age_ripples(dt);
        if input.feed == WindowFeed::Available {
            let rebuild = input.workspace_changed || !self.last_available;
            self.last_available = true;
            self.influence_q16 = FULL_Q16;
            self.replace_membership(input.windows, rebuild);
            if rebuild {
                self.stats.rebuilds += 1;
            } else {
                self.spawn_ripples(input.events);
            }
        } else {
            self.last_available = false;
            self.influence_q16 =
                self.influence_q16
                    .saturating_sub(decay_amount(dt, self.config.decay_ms, FULL_Q16));
            if self.influence_q16 == 0 {
                self.slots = [None; WINDOW_REACTIONS_MAX_WINDOWS];
            }
        }
        self.update_mood(dt, input.focused);
    }

    fn decay_field(&mut self, dt: u32) {
        if !self.wake_live {
            return;
        }
        let amount =
            u8::try_from(decay_amount(dt, self.config.decay_ms, 255).min(255)).unwrap_or(255);
        let mut live = false;
        for cell in &mut self.wake {
            cell.energy = cell.energy.saturating_sub(amount);
            if cell.energy == 0 {
                *cell = WakeCell::default();
            } else {
                live = true;
            }
        }
        self.wake_live = live;
    }

    fn age_ripples(&mut self, dt: u32) {
        let life = u32::from(self.config.decay_ms);
        for slot in &mut self.ripples {
            if let Some(ripple) = slot {
                ripple.age_ms = ripple.age_ms.saturating_add(dt);
                if ripple.age_ms >= life {
                    *slot = None;
                }
            }
        }
    }

    fn replace_membership(&mut self, windows: &[WindowObstacle], rebuild: bool) {
        let mut next = [None; WINDOW_REACTIONS_MAX_WINDOWS];
        let mut count = 0;
        for window in windows {
            if !window.rect.is_valid() || window.weight_q8 == 0 {
                self.stats.invalid_rects += 1;
                continue;
            }
            let same =
                |slot: &Slot| slot.token == window.token && slot.generation == window.generation;
            if next.iter().flatten().any(same) {
                self.stats.invalid_rects += 1;
                continue;
            }
            if count == WINDOW_REACTIONS_MAX_WINDOWS {
                self.stats.windows_dropped += 1;
                continue;
            }
            // Only the identical (token, generation) keeps history; a reused token starts fresh.
            let previous = self
                .slots
                .iter()
                .flatten()
                .find(|slot| same(slot))
                .map(|slot| slot.rect);
            if let Some(old) = previous
                && !rebuild
                && old != window.rect
                && self.config.uses_wake()
            {
                self.inject_wake(old, window.rect);
            }
            next[count] = Some(Slot {
                token: window.token,
                generation: window.generation,
                rect: window.rect,
                weight_q8: window.weight_q8,
            });
            count += 1;
        }
        self.slots = next;
    }

    /// Leaves flow in the region the rectangle vacated, bounded to the inflated old rectangle
    /// clipped to the grid. Resizes (no center motion) inject energy without direction.
    fn inject_wake(&mut self, old: WindowRect, new: WindowRect) {
        let (ox0, oy0, ox1, oy1) = old.bounds();
        let (nx0, ny0, nx1, ny1) = new.bounds();
        let dir = (
            sign((nx0 + nx1) - (ox0 + ox1)),
            sign((ny0 + ny1) - (oy0 + oy1)),
        );
        let peak = u8::try_from((u32::from(self.config.strength_milli) * 255 / 2500).min(255))
            .unwrap_or(255);
        if peak == 0 {
            return;
        }
        let margin = i64::from(self.config.margin_cells);
        let (columns, rows) = (i64::from(self.grid.columns()), i64::from(self.grid.rows()));
        for y in (oy0 - margin).max(0)..(oy1 + margin).min(rows) {
            for x in (ox0 - margin).max(0)..(ox1 + margin).min(columns) {
                if x >= nx0 && x < nx1 && y >= ny0 && y < ny1 {
                    continue;
                }
                let Ok(index) = usize::try_from(y * columns + x) else {
                    continue;
                };
                let cell = &mut self.wake[index];
                if peak >= cell.energy {
                    *cell = WakeCell {
                        energy: peak,
                        dx: dir.0,
                        dy: dir.1,
                    };
                }
            }
        }
        self.wake_live = true;
        self.stats.wake_injections += 1;
    }

    fn spawn_ripples(&mut self, events: &[WindowLifecycleEvent]) {
        if !self.config.ripple || self.config.decay_ms == 0 {
            return;
        }
        let taken = events.len().min(WINDOW_REACTIONS_MAX_EVENTS_PER_STEP);
        self.stats.events_dropped += (events.len() - taken) as u64;
        for event in &events[..taken] {
            if !event.rect.is_valid() {
                self.stats.invalid_rects += 1;
                continue;
            }
            let (x0, y0, x1, y1) = event.rect.bounds();
            let ripple = Ripple {
                cx: (x0 + x1) / 2,
                cy: (y0 + y1) / 2,
                age_ms: 0,
                max_radius: (i64::from(event.rect.width.max(event.rect.height)) / 2)
                    .clamp(2, MAX_RIPPLE_RADIUS),
            };
            let target = self
                .ripples
                .iter()
                .position(Option::is_none)
                .unwrap_or_else(|| {
                    (0..WINDOW_REACTIONS_MAX_RIPPLES)
                        .max_by_key(|i| self.ripples[*i].map_or(0, |r| r.age_ms))
                        .unwrap_or(0)
                });
            self.ripples[target] = Some(ripple);
            self.stats.ripples_started += 1;
        }
    }

    fn update_mood(&mut self, dt: u32, focused: Option<bool>) {
        if !self.config.focus_mood {
            self.mood_q8 = 0;
            return;
        }
        let target: u16 = if focused == Some(false) { 255 } else { 0 };
        let step =
            u16::try_from(decay_amount(dt, self.config.decay_ms, 255).min(255)).unwrap_or(255);
        self.mood_q8 = if self.mood_q8 < target {
            (self.mood_q8 + step).min(target)
        } else {
            self.mood_q8.saturating_sub(step).max(target)
        };
    }

    fn weight(&self, slot: &Slot) -> i64 {
        i64::from(u32::from(slot.weight_q8) * self.influence_q16 / FULL_Q16)
    }

    fn has_slots(&self) -> bool {
        self.slots.iter().flatten().next().is_some()
    }

    fn has_contribution(&self, reduced_motion: bool) -> bool {
        let motion = !reduced_motion
            && (self.wake_live
                || self.ripples.iter().any(Option::is_some)
                || (matches!(self.config.mode, WindowMode::Avoid) && self.has_slots()));
        let glow = self.config.uses_glow() && self.has_slots();
        motion || glow || self.mood_q8 > 0
    }

    /// Applies the current state to `input`. Identity configurations and an empty state return
    /// the input unchanged; reduced motion disables the displacement layers (avoid, wake,
    /// ripple) without touching seed or palette. Non-identity configurations are checked
    /// against `budget` before allocation.
    ///
    /// # Errors
    /// A grid mismatch, an over-budget configuration or allocation failure.
    pub fn apply(
        &self,
        input: &CharFrame,
        reduced_motion: bool,
        budget: Budget,
    ) -> Result<CharFrame, Error> {
        if self.config.is_identity() {
            return Ok(input.clone());
        }
        if input.grid() != self.grid {
            return Err(invalid());
        }
        let cells = self.grid.cell_count();
        if self.config.resource_bytes(cells) > budget.max_frame_bytes() {
            return Err(Error::BudgetExceeded(BudgetKind::FrameBytes));
        }
        if !self.has_contribution(reduced_motion) {
            return Ok(input.clone());
        }
        let (columns, rows) = (i64::from(self.grid.columns()), i64::from(self.grid.rows()));
        let count = usize::try_from(cells).map_err(|_| Error::SizeOverflow)?;

        let mut force: Vec<[i16; 2]> = Vec::new();
        if !reduced_motion && self.config.uses_force() {
            force
                .try_reserve_exact(count)
                .map_err(|_| Error::AllocationFailed)?;
            force.resize(count, [0; 2]);
            self.add_avoid_forces(&mut force, columns, rows);
            self.add_wake_forces(&mut force);
            self.add_ripple_forces(&mut force, columns, rows);
        }
        let mut glow: Vec<u8> = Vec::new();
        if self.config.uses_glow() {
            glow.try_reserve_exact(count)
                .map_err(|_| Error::AllocationFailed)?;
            glow.resize(count, 0);
            self.add_glow(&mut glow, columns, rows);
        }

        let source = input.cells();
        let mut out: Vec<CharCell> = Vec::new();
        out.try_reserve_exact(count)
            .map_err(|_| Error::AllocationFailed)?;
        let dim = self.mood_dim();
        for (index, original) in source.iter().enumerate() {
            let mut cell = *original;
            if let Some([fx, fy]) = force.get(index).copied()
                && (fx != 0 || fy != 0)
            {
                let x = i64::try_from(index).map_err(|_| Error::SizeOverflow)? % columns;
                let y = i64::try_from(index).map_err(|_| Error::SizeOverflow)? / columns;
                let sx = (x - i64::from(fx)).clamp(0, columns - 1);
                let sy = (y - i64::from(fy)).clamp(0, rows - 1);
                cell =
                    source[usize::try_from(sy * columns + sx).map_err(|_| Error::SizeOverflow)?];
            }
            if let Some(alpha) = glow.get(index).copied()
                && alpha > 0
                && !cell.is_blank()
            {
                for channel in &mut cell.fg[..3] {
                    let lift = (255 - u32::from(*channel)) * u32::from(alpha) / 255;
                    *channel = u8::try_from(u32::from(*channel) + lift).unwrap_or(255);
                }
            }
            if dim > 0 {
                for channel in cell.fg[..3].iter_mut().chain(cell.bg[..3].iter_mut()) {
                    *channel = u8::try_from(u32::from(*channel) * (255 - dim) / 255).unwrap_or(0);
                }
            }
            out.push(cell);
        }
        CharFrame::try_new(self.grid, out)
    }

    fn mood_dim(&self) -> u32 {
        let scale = u32::from(self.config.strength_milli.min(2000));
        u32::from(self.mood_q8) * scale / 2000 / 2
    }

    /// Visits every in-grid cell within `margin` of each tracked rectangle, passing the rounded
    /// distance and the outward direction; cells inside the rectangle are skipped.
    fn for_each_margin_cell(
        &self,
        columns: i64,
        rows: i64,
        mut visit: impl FnMut(usize, i64, i16, i16, i64),
    ) {
        let margin = i64::from(self.config.margin_cells);
        for slot in self.slots.iter().flatten() {
            let weight = self.weight(slot);
            if weight == 0 {
                continue;
            }
            let bounds = slot.rect.bounds();
            let (x0, y0, x1, y1) = bounds;
            for y in (y0 - margin).max(0)..(y1 + margin).min(rows) {
                for x in (x0 - margin).max(0)..(x1 + margin).min(columns) {
                    let (gap_x, gap_y) = gaps(bounds, x, y);
                    if gap_x == 0 && gap_y == 0 {
                        continue;
                    }
                    let distance = rounded_distance(gap_x, gap_y);
                    if distance > margin {
                        continue;
                    }
                    let dir_x = i16::from(sign(if x < x0 { -1 } else { i64::from(x >= x1) }));
                    let dir_y = i16::from(sign(if y < y0 { -1 } else { i64::from(y >= y1) }));
                    let index = usize::try_from(y * columns + x).unwrap_or(0);
                    visit(index, margin + 1 - distance, dir_x, dir_y, weight);
                }
            }
        }
    }

    fn add_avoid_forces(&self, force: &mut [[i16; 2]], columns: i64, rows: i64) {
        if !matches!(self.config.mode, WindowMode::Avoid) {
            return;
        }
        let margin = i64::from(self.config.margin_cells);
        let strength = i64::from(self.config.strength_milli);
        self.for_each_margin_cell(columns, rows, |index, falloff, dir_x, dir_y, weight| {
            let milli = strength * falloff * weight / ((margin + 1) * 255);
            let cells = i16::try_from((milli + 999) / 1000).unwrap_or(WINDOW_REACTIONS_FORCE_CLAMP);
            add_force(force, index, dir_x * cells, dir_y * cells);
        });
    }

    fn add_wake_forces(&self, force: &mut [[i16; 2]]) {
        if !self.config.uses_wake() || !self.wake_live {
            return;
        }
        let margin = u32::from(self.config.margin_cells.max(1));
        for (index, cell) in self.wake.iter().enumerate() {
            if cell.energy == 0 || (cell.dx == 0 && cell.dy == 0) {
                continue;
            }
            let mag = i16::try_from((u32::from(cell.energy) * margin).div_ceil(255)).unwrap_or(1);
            add_force(
                force,
                index,
                i16::from(cell.dx) * mag,
                i16::from(cell.dy) * mag,
            );
        }
    }

    fn add_ripple_forces(&self, force: &mut [[i16; 2]], columns: i64, rows: i64) {
        if !self.config.ripple || self.config.decay_ms == 0 {
            return;
        }
        let life = i64::from(self.config.decay_ms);
        for ripple in self.ripples.iter().flatten() {
            let radius = ripple.max_radius * i64::from(ripple.age_ms) / life;
            let reach = radius + 1;
            for y in (ripple.cy - reach).max(0)..(ripple.cy + reach + 1).min(rows) {
                for x in (ripple.cx - reach).max(0)..(ripple.cx + reach + 1).min(columns) {
                    let (ax, ay) = ((x - ripple.cx).abs(), (y - ripple.cy).abs());
                    if (rounded_distance(ax, ay) - radius).abs() > 1 {
                        continue;
                    }
                    let index = usize::try_from(y * columns + x).unwrap_or(0);
                    add_force(
                        force,
                        index,
                        i16::from(sign(x - ripple.cx)),
                        i16::from(sign(y - ripple.cy)),
                    );
                }
            }
        }
    }

    fn add_glow(&self, glow: &mut [u8], columns: i64, rows: i64) {
        let margin = i64::from(self.config.margin_cells);
        let strength = i64::from(self.config.strength_milli);
        self.for_each_margin_cell(columns, rows, |index, falloff, _, _, weight| {
            // Subtle by construction: at most half-way to white at strength 5.
            let alpha = strength * falloff * weight / ((margin + 1) * 5000 * 2);
            let alpha = u8::try_from(alpha.min(127)).unwrap_or(127);
            glow[index] = glow[index].max(alpha);
        });
    }
}
