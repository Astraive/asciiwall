//! `pointer-reactions`: bounded pointer force, reveal, magnetic-text and parallax reactions.
//!
//! The operator runs at the `character-effect` stage (after generators/sources, in graph order)
//! and is not a draft-v1 graph node. It consumes only the already-approved, normalized latest
//! pointer position that [`crate::PointerReactions`] produced for the step (see
//! [`ReactionSample::from_step`]); it never enables sensors and never reads native input.
//!
//! Timing: [`PointerReactionState::update`] may be called at any rate (a 1000 Hz feed included).
//! Physics advances only on fixed ticks of `1000 / sim_hz` ms, at most [`MAX_CATCHUP_TICKS`] per
//! call (later ticks of a stall are dropped, never replayed), and every tick uses the latest
//! sample, so extra intermediate messages cannot change the result and a coalesced track yields
//! identical cells. Only IEEE basic arithmetic and `sqrt` are used, so results are reproducible.
//!
//! Modes: `attract`/`repel` and `magnetic` displace cells around a spring-smoothed focus point
//! (acceleration and speed are clamped); `parallax` shifts the whole frame by the smoothed pointer
//! offset from the centre (clamped to `max_offset` even when the pointer leaves the output);
//! `reveal` keeps the input frame immutable and lifts cells under a bounded brush mask that holds
//! and fades, so a faded mask restores the exact underlying cells.
//!
//! Gather rule for displacement modes: output `(x, y)` takes the *input* cell at `(x + dx, y +
//! dy)`; outside the grid the cell is blank, so no glyph is ever read or written out of bounds.
//! Missing feed, denied scope, unknown classification, zero strength/offset, mode `none`, reduced
//! motion (displacement modes) and a grid change all yield the input unchanged and release the
//! state. Only `reveal` allocates per-cell state, and only while it is active.

use ascii_core::{Budget, BudgetKind, Error, GridSize, MalformedReason};

use crate::nodes::{CharCell, CharFrame};
use crate::pointer::{PointerReactionStep, TrailReset};
use crate::snapshots::NormalizedPoint;

/// Logical bytes per cell for the output frame.
pub const POINTER_REACTIONS_BYTES_PER_CELL: u64 = 12;
/// Extra logical bytes per cell for the reveal mask.
pub const POINTER_REACTIONS_REVEAL_MASK_BYTES_PER_CELL: u64 = 2;
/// Ticks run by one `update` call at most; the rest of a stall is dropped.
pub const MAX_CATCHUP_TICKS: u64 = 4;
/// Smallest radius in cells.
pub const POINTER_REACTIONS_MIN_RADIUS: f64 = 0.5;
/// Largest radius in cells.
pub const POINTER_REACTIONS_MAX_RADIUS: f64 = 100.0;
/// Largest strength.
pub const POINTER_REACTIONS_MAX_STRENGTH: f64 = 5.0;
/// Largest smoothing time in milliseconds.
pub const POINTER_REACTIONS_MAX_SMOOTHING_MS: u32 = 1000;
/// Largest offset in cells.
pub const POINTER_REACTIONS_MAX_OFFSET: u8 = 32;
/// Largest simulation rate in Hz.
pub const POINTER_REACTIONS_MAX_SIM_HZ: u16 = 120;
/// Largest reveal hold or fade in milliseconds.
pub const POINTER_REACTIONS_MAX_REVEAL_MS: u32 = 5000;
/// Focus speed cap, in grid widths (or heights) per second.
const SPEED_CAP_GRIDS_PER_SECOND: f64 = 4.0;
/// Focus acceleration cap as a multiple of the speed cap per second.
const ACCEL_CAP_FACTOR: f64 = 8.0;

/// Reaction mode. `Magnetic` is an internal mode, not a v1 node property value.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PointerReactionMode {
    None,
    Attract,
    Repel,
    Parallax,
    Reveal,
    Magnetic,
}

impl PointerReactionMode {
    /// Registry id of the consumer mode (`magnetic` is internal).
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Attract => "attract",
            Self::Repel => "repel",
            Self::Parallax => "parallax",
            Self::Reveal => "reveal",
            Self::Magnetic => "magnetic",
        }
    }

    const fn displaces(self) -> bool {
        !matches!(self, Self::None | Self::Reveal)
    }
}

/// Static descriptor for registry/node-descriptor consumers (no CFG metadata ownership).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointerReactionsDescriptor {
    pub effect_id: &'static str,
    pub stage: &'static str,
    pub is_graph_node: bool,
    pub registry_modes: [&'static str; 5],
    pub radius_default: f64,
    pub strength_default: f64,
    pub smoothing_ms_default: u32,
    pub max_offset_default: u8,
    pub out_of_grid_fill: &'static str,
    pub bytes_per_cell: u64,
    pub reveal_mask_bytes_per_cell: u64,
    pub allocates_history: bool,
    pub allocates_offscreen_target: bool,
}

pub const POINTER_REACTIONS_DESCRIPTOR: PointerReactionsDescriptor = PointerReactionsDescriptor {
    effect_id: "pointer-reactions",
    stage: "character-effect",
    is_graph_node: false,
    registry_modes: ["none", "attract", "repel", "parallax", "reveal"],
    radius_default: 10.0,
    strength_default: 0.5,
    smoothing_ms_default: 80,
    max_offset_default: 4,
    out_of_grid_fill: "blank",
    bytes_per_cell: POINTER_REACTIONS_BYTES_PER_CELL,
    reveal_mask_bytes_per_cell: POINTER_REACTIONS_REVEAL_MASK_BYTES_PER_CELL,
    allocates_history: false,
    allocates_offscreen_target: false,
};

/// Safe preset with reset/tooltip text. Every preset except `off` is opt-in.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointerReactionsPresetDescriptor {
    pub id: &'static str,
    pub mode: PointerReactionMode,
    pub radius_cells: f64,
    pub strength: f64,
    pub smoothing_ms: u32,
    pub max_offset_cells: u8,
    pub tooltip: &'static str,
}

pub const POINTER_REACTIONS_PRESETS: [PointerReactionsPresetDescriptor; 4] = [
    PointerReactionsPresetDescriptor {
        id: "off",
        mode: PointerReactionMode::None,
        radius_cells: 10.0,
        strength: 0.5,
        smoothing_ms: 80,
        max_offset_cells: 4,
        tooltip: "No pointer reaction; output equals input (default and reset value).",
    },
    PointerReactionsPresetDescriptor {
        id: "gentle-attract",
        mode: PointerReactionMode::Attract,
        radius_cells: 10.0,
        strength: 0.5,
        smoothing_ms: 80,
        max_offset_cells: 4,
        tooltip: "Cells within 10 cells lean gently toward the pointer.",
    },
    PointerReactionsPresetDescriptor {
        id: "parallax",
        mode: PointerReactionMode::Parallax,
        radius_cells: 10.0,
        strength: 0.5,
        smoothing_ms: 120,
        max_offset_cells: 2,
        tooltip: "The whole frame shifts at most 2 cells as the pointer crosses the output.",
    },
    PointerReactionsPresetDescriptor {
        id: "local-reveal",
        mode: PointerReactionMode::Reveal,
        radius_cells: 10.0,
        strength: 1.0,
        smoothing_ms: 80,
        max_offset_cells: 0,
        tooltip: "A 10-cell brush lifts the cells under the pointer and fades back exactly.",
    },
];

/// Unvalidated parameters; pass to [`PointerReactionsConfig::parse`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointerReactionsParams {
    pub mode: PointerReactionMode,
    pub radius_cells: f64,
    pub strength: f64,
    pub smoothing_ms: u32,
    pub max_offset_cells: i64,
    /// Fixed simulation rate in Hz (`1..=120`).
    pub sim_hz: u16,
    /// Proposed internal spring stiffness in 1/s^2 (`1..=500`).
    pub spring_stiffness: f64,
    /// Proposed internal spring friction in 1/s (`0..=100`).
    pub spring_friction: f64,
    /// Proposed internal reveal hold in ms (`0..=5000`).
    pub reveal_hold_ms: u32,
    /// Proposed internal reveal fade in ms (`1..=5000`).
    pub reveal_fade_ms: u32,
}

impl Default for PointerReactionsParams {
    fn default() -> Self {
        Self {
            mode: PointerReactionMode::None,
            radius_cells: 10.0,
            strength: 0.5,
            smoothing_ms: 80,
            max_offset_cells: 4,
            sim_hz: 60,
            spring_stiffness: 120.0,
            spring_friction: 18.0,
            reveal_hold_ms: 200,
            reveal_fade_ms: 400,
        }
    }
}

/// Validated configuration, constructed only through `parse` or `from_preset`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointerReactionsConfig {
    params: PointerReactionsParams,
    max_offset: u8,
}

fn invalid() -> Error {
    Error::Malformed(MalformedReason::InvalidConfiguration)
}

fn in_range(value: f64, min: f64, max: f64) -> bool {
    value.is_finite() && value >= min && value <= max
}

impl PointerReactionsConfig {
    /// Validates every parameter before anything is allocated.
    ///
    /// # Errors
    /// Rejects non-finite or out-of-range values.
    pub fn parse(params: PointerReactionsParams) -> Result<Self, Error> {
        let max_offset = u8::try_from(params.max_offset_cells)
            .ok()
            .filter(|value| *value <= POINTER_REACTIONS_MAX_OFFSET)
            .ok_or_else(invalid)?;
        let valid = in_range(
            params.radius_cells,
            POINTER_REACTIONS_MIN_RADIUS,
            POINTER_REACTIONS_MAX_RADIUS,
        ) && in_range(params.strength, 0.0, POINTER_REACTIONS_MAX_STRENGTH)
            && params.smoothing_ms <= POINTER_REACTIONS_MAX_SMOOTHING_MS
            && (1..=POINTER_REACTIONS_MAX_SIM_HZ).contains(&params.sim_hz)
            && in_range(params.spring_stiffness, 1.0, 500.0)
            && in_range(params.spring_friction, 0.0, 100.0)
            && params.reveal_hold_ms <= POINTER_REACTIONS_MAX_REVEAL_MS
            && (1..=POINTER_REACTIONS_MAX_REVEAL_MS).contains(&params.reveal_fade_ms);
        if !valid {
            return Err(invalid());
        }
        Ok(Self { params, max_offset })
    }

    /// Builds the named safe preset, or `None` for an unknown id.
    #[must_use]
    pub fn from_preset(id: &str) -> Option<Self> {
        let preset = POINTER_REACTIONS_PRESETS.iter().find(|p| p.id == id)?;
        Self::parse(PointerReactionsParams {
            mode: preset.mode,
            radius_cells: preset.radius_cells,
            strength: preset.strength,
            smoothing_ms: preset.smoothing_ms,
            max_offset_cells: i64::from(preset.max_offset_cells),
            ..PointerReactionsParams::default()
        })
        .ok()
    }

    #[must_use]
    pub const fn mode(self) -> PointerReactionMode {
        self.params.mode
    }

    #[must_use]
    pub const fn max_offset(self) -> u8 {
        self.max_offset
    }

    /// Fixed tick length in milliseconds.
    #[must_use]
    pub const fn tick_ms(self) -> u64 {
        1000 / self.params.sim_hz as u64
    }

    /// True when the operator leaves every frame unchanged and holds no state.
    #[must_use]
    pub fn is_identity(self) -> bool {
        self.params.strength == 0.0
            || match self.params.mode {
                PointerReactionMode::None => true,
                PointerReactionMode::Reveal => false,
                _ => self.max_offset == 0,
            }
    }

    /// Logical bytes needed for a frame of `cells` cells (0 when identity).
    #[must_use]
    pub fn resource_bytes(self, cells: u64) -> u64 {
        if self.is_identity() {
            return 0;
        }
        let per_cell = POINTER_REACTIONS_BYTES_PER_CELL
            + if self.params.mode == PointerReactionMode::Reveal {
                POINTER_REACTIONS_REVEAL_MASK_BYTES_PER_CELL
            } else {
                0
            };
        cells.saturating_mul(per_cell)
    }
}

/// The approved pointer input for one update.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReactionSample {
    /// Latest approved position; `None` when the feed is unavailable, denied or unknown.
    pub position: Option<NormalizedPoint>,
    /// The scope classification is known and allows a reaction.
    pub scope_allows: bool,
    /// Teleport, output change, feed resume, stall or clear: do not interpolate across it.
    pub reset: bool,
}

impl ReactionSample {
    /// Derives the sample from an INT-001 step. Unknown scope classification suppresses it.
    #[must_use]
    pub fn from_step(step: &PointerReactionStep, scope_allows: bool) -> Self {
        let reset = step.trail_reset.is_some_and(|reset| {
            matches!(
                reset,
                TrailReset::Teleport
                    | TrailReset::OutputChanged
                    | TrailReset::FeedResumed
                    | TrailReset::Stall
                    | TrailReset::Cleared
            )
        });
        Self {
            position: step.position,
            scope_allows,
            reset,
        }
    }

    const fn effective(self) -> Option<NormalizedPoint> {
        if self.scope_allows {
            self.position
        } else {
            None
        }
    }
}

/// Counters for audit and tests.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PointerReactionsStats {
    pub updates: u64,
    pub physics_ticks: u64,
    pub dropped_ticks: u64,
    pub resets: u64,
}

/// Reaction state for one scene output.
#[derive(Clone, Debug)]
pub struct PointerReactionState {
    config: PointerReactionsConfig,
    grid: Option<GridSize>,
    next_tick_ms: Option<u64>,
    pending_reset: bool,
    focus: Option<[f64; 2]>,
    velocity: [f64; 2],
    gain: f64,
    pull: f64,
    pull_velocity: f64,
    parallax: [f64; 2],
    reveal: Vec<u16>,
    stats: PointerReactionsStats,
}

impl PointerReactionState {
    /// Creates empty state; nothing is allocated until a reveal update.
    #[must_use]
    pub const fn new(config: PointerReactionsConfig) -> Self {
        Self {
            config,
            grid: None,
            next_tick_ms: None,
            pending_reset: false,
            focus: None,
            velocity: [0.0; 2],
            gain: 0.0,
            pull: 0.0,
            pull_velocity: 0.0,
            parallax: [0.0; 2],
            reveal: Vec::new(),
            stats: PointerReactionsStats {
                updates: 0,
                physics_ticks: 0,
                dropped_ticks: 0,
                resets: 0,
            },
        }
    }

    #[must_use]
    pub const fn stats(&self) -> PointerReactionsStats {
        self.stats
    }

    /// Bytes of retained reveal mask (0 unless a reveal is active).
    #[must_use]
    pub fn retained_bytes(&self) -> u64 {
        (self.reveal.len() as u64) * POINTER_REACTIONS_REVEAL_MASK_BYTES_PER_CELL
    }

    /// Drops all interaction state (pause, lock, reattach, feed withdrawal, generation change).
    pub fn reset(&mut self) {
        let retained = self.focus.is_some()
            || self.gain != 0.0
            || self.pull != 0.0
            || self.parallax != [0.0; 2]
            || self.reveal.iter().any(|energy| *energy != 0);
        self.rest();
        self.next_tick_ms = None;
        self.pending_reset = false;
        if retained {
            self.stats.resets = self.stats.resets.saturating_add(1);
        }
    }

    fn rest(&mut self) {
        self.focus = None;
        self.velocity = [0.0; 2];
        self.gain = 0.0;
        self.pull = 0.0;
        self.pull_velocity = 0.0;
        self.parallax = [0.0; 2];
        self.reveal.clear();
        self.reveal.shrink_to_fit();
    }

    /// Feeds the latest sample at `at_ms` and runs the fixed ticks that are due. Returns the
    /// number of physics ticks run (at most [`MAX_CATCHUP_TICKS`]).
    ///
    /// # Errors
    /// `BudgetExceeded` when the configuration does not fit `budget`; nothing is allocated then.
    pub fn update(
        &mut self,
        at_ms: u64,
        sample: &ReactionSample,
        grid: GridSize,
        budget: Budget,
    ) -> Result<u64, Error> {
        self.stats.updates = self.stats.updates.saturating_add(1);
        if self.config.is_identity() {
            return Ok(0);
        }
        if self.config.resource_bytes(grid.cell_count()) > budget.max_frame_bytes() {
            return Err(Error::BudgetExceeded(BudgetKind::FrameBytes));
        }
        if self.grid != Some(grid) {
            self.reset();
            self.grid = Some(grid);
        }
        if sample.effective().is_none() {
            // Denied, unavailable or unknown scope: release everything immediately.
            self.reset();
            return Ok(0);
        }
        self.pending_reset |= sample.reset;
        let interval = self.config.tick_ms();
        let next = *self.next_tick_ms.get_or_insert(at_ms);
        if at_ms < next {
            return Ok(0);
        }
        let due = (at_ms - next) / interval + 1;
        let run = due.min(MAX_CATCHUP_TICKS);
        for _ in 0..run {
            self.tick(sample, grid);
        }
        self.stats.dropped_ticks = self.stats.dropped_ticks.saturating_add(due - run);
        self.next_tick_ms = Some(next.saturating_add(due.saturating_mul(interval)));
        Ok(run)
    }

    fn tick(&mut self, sample: &ReactionSample, grid: GridSize) {
        self.stats.physics_ticks = self.stats.physics_ticks.saturating_add(1);
        let Some(point) = sample.effective() else {
            return;
        };
        let params = self.config.params;
        let dt = 1.0 / f64::from(params.sim_hz);
        let tick_ms = dt * 1000.0;
        let (columns, rows) = (f64::from(grid.columns()), f64::from(grid.rows()));
        let target = [
            f64::from(point.x_q16()) / 65_536.0 * columns,
            f64::from(point.y_q16()) / 65_536.0 * rows,
        ];
        let reset = std::mem::take(&mut self.pending_reset);
        let alpha = tick_ms / (f64::from(params.smoothing_ms) + tick_ms);

        match (params.mode, self.focus) {
            (_, None) => {
                self.focus = Some(target);
                self.velocity = [0.0; 2];
            }
            (_, Some(_)) if reset => {
                self.focus = Some(target);
                self.velocity = [0.0; 2];
            }
            (_, Some(focus)) => {
                let speed_cap = SPEED_CAP_GRIDS_PER_SECOND * columns.max(rows);
                let accel_cap = ACCEL_CAP_FACTOR * speed_cap;
                let mut accel = [0.0; 2];
                for axis in 0..2 {
                    accel[axis] = params.spring_stiffness * (target[axis] - focus[axis])
                        - params.spring_friction * self.velocity[axis];
                }
                clamp_length(&mut accel, accel_cap);
                for axis in 0..2 {
                    self.velocity[axis] += accel[axis] * dt;
                }
                clamp_length(&mut self.velocity, speed_cap);
                self.focus = Some([
                    (focus[0] + self.velocity[0] * dt).clamp(0.0, columns),
                    (focus[1] + self.velocity[1] * dt).clamp(0.0, rows),
                ]);
            }
        }

        match params.mode {
            PointerReactionMode::Attract | PointerReactionMode::Repel => {
                self.gain += (1.0 - self.gain) * alpha;
            }
            PointerReactionMode::Magnetic => {
                let goal = (params.strength / POINTER_REACTIONS_MAX_STRENGTH).min(1.0);
                let accel = params.spring_stiffness * (goal - self.pull)
                    - params.spring_friction * self.pull_velocity;
                self.pull_velocity += accel * dt;
                self.pull = (self.pull + self.pull_velocity * dt).clamp(0.0, 1.0);
            }
            PointerReactionMode::Parallax => {
                let goal = [
                    (target[0] / columns * 2.0 - 1.0).clamp(-1.0, 1.0),
                    (target[1] / rows * 2.0 - 1.0).clamp(-1.0, 1.0),
                ];
                if reset {
                    self.parallax = goal;
                } else {
                    for axis in 0..2 {
                        self.parallax[axis] += (goal[axis] - self.parallax[axis]) * alpha;
                    }
                }
            }
            PointerReactionMode::Reveal => self.tick_reveal(grid, tick_ms),
            PointerReactionMode::None => {}
        }
    }

    fn tick_reveal(&mut self, grid: GridSize, tick_ms: f64) {
        let params = self.config.params;
        if self.reveal.len() as u64 != grid.cell_count() {
            self.reveal = vec![0; usize::try_from(grid.cell_count()).unwrap_or(0)];
        }
        let decay = tick_ms as u16;
        for energy in &mut self.reveal {
            *energy = energy.saturating_sub(decay.max(1));
        }
        let Some(focus) = self.focus else { return };
        let full = u16::try_from(params.reveal_hold_ms + params.reveal_fade_ms).unwrap_or(u16::MAX);
        let columns = grid.columns() as usize;
        let radius = params.radius_cells;
        let x0 = (focus[0] - radius).floor().max(0.0) as usize;
        let x1 = ((focus[0] + radius).ceil().max(0.0) as usize).min(columns);
        let y0 = (focus[1] - radius).floor().max(0.0) as usize;
        let y1 = ((focus[1] + radius).ceil().max(0.0) as usize).min(grid.rows() as usize);
        for y in y0..y1 {
            for x in x0..x1 {
                let (dx, dy) = (x as f64 + 0.5 - focus[0], y as f64 + 0.5 - focus[1]);
                if dx * dx + dy * dy <= radius * radius {
                    self.reveal[y * columns + x] = full;
                }
            }
        }
    }

    fn reveal_alpha(&self, index: usize) -> u32 {
        let fade = self.config.params.reveal_fade_ms;
        let energy = u32::from(self.reveal.get(index).copied().unwrap_or(0));
        if energy >= fade {
            255
        } else {
            energy * 255 / fade
        }
    }

    fn offset_at(&self, x: u32, y: u32) -> (i64, i64) {
        let params = self.config.params;
        let max = f64::from(self.config.max_offset);
        let cap = i64::from(self.config.max_offset);
        let raw = match params.mode {
            PointerReactionMode::Parallax => (self.parallax[0] * max, self.parallax[1] * max),
            PointerReactionMode::Attract
            | PointerReactionMode::Repel
            | PointerReactionMode::Magnetic => {
                let Some(focus) = self.focus else {
                    return (0, 0);
                };
                let (vx, vy) = (
                    focus[0] - (f64::from(x) + 0.5),
                    focus[1] - (f64::from(y) + 0.5),
                );
                let distance = (vx * vx + vy * vy).sqrt();
                if distance == 0.0 || distance >= params.radius_cells {
                    return (0, 0);
                }
                let falloff = 1.0 - distance / params.radius_cells;
                let amount = match params.mode {
                    PointerReactionMode::Magnetic => self.pull * falloff * max,
                    _ => {
                        self.gain * params.strength / POINTER_REACTIONS_MAX_STRENGTH * falloff * max
                    }
                };
                // Gather: reading from behind the cell moves content toward the focus.
                let sign = if params.mode == PointerReactionMode::Repel {
                    1.0
                } else {
                    -1.0
                };
                (sign * vx / distance * amount, sign * vy / distance * amount)
            }
            PointerReactionMode::None | PointerReactionMode::Reveal => (0.0, 0.0),
        };
        (
            (raw.0.round() as i64).clamp(-cap, cap),
            (raw.1.round() as i64).clamp(-cap, cap),
        )
    }

    /// Applies the current state to `input`. Identity, reduced motion (displacement modes),
    /// released state and a grid that differs from the last update return the input unchanged.
    ///
    /// # Errors
    /// `BudgetExceeded` before the output is allocated.
    pub fn apply(
        &self,
        input: &CharFrame,
        reduced_motion: bool,
        budget: Budget,
    ) -> Result<CharFrame, Error> {
        let grid = input.grid();
        let mode = self.config.params.mode;
        if self.config.is_identity()
            || self.grid != Some(grid)
            || (reduced_motion && mode.displaces())
        {
            return Ok(input.clone());
        }
        if self.config.resource_bytes(grid.cell_count()) > budget.max_frame_bytes() {
            return Err(Error::BudgetExceeded(BudgetKind::FrameBytes));
        }
        if mode == PointerReactionMode::Reveal {
            return self.apply_reveal(input);
        }
        if self.focus.is_none() && mode != PointerReactionMode::Parallax {
            return Ok(input.clone());
        }
        let (columns, rows) = (grid.columns(), grid.rows());
        let source = input.cells();
        let mut cells = Vec::with_capacity(source.len());
        for y in 0..rows {
            for x in 0..columns {
                let (dx, dy) = self.offset_at(x, y);
                let (sx, sy) = (i64::from(x) + dx, i64::from(y) + dy);
                let cell = if (0..i64::from(columns)).contains(&sx)
                    && (0..i64::from(rows)).contains(&sy)
                {
                    let index = usize::try_from(sy * i64::from(columns) + sx)
                        .map_err(|_| Error::SizeOverflow)?;
                    source[index]
                } else {
                    CharCell::BLANK
                };
                cells.push(cell);
            }
        }
        CharFrame::try_new(grid, cells)
    }

    fn apply_reveal(&self, input: &CharFrame) -> Result<CharFrame, Error> {
        if self.reveal.len() as u64 != input.grid().cell_count() {
            return Ok(input.clone());
        }
        let strength = (self.config.params.strength / POINTER_REACTIONS_MAX_STRENGTH).min(1.0);
        let weight_scale = (strength * 256.0) as u32;
        let cells = input
            .cells()
            .iter()
            .enumerate()
            .map(|(index, cell)| {
                let weight = self.reveal_alpha(index) * weight_scale / 256;
                if weight == 0 {
                    *cell
                } else {
                    lift(*cell, weight)
                }
            })
            .collect();
        CharFrame::try_new(input.grid(), cells)
    }
}

/// Lifts a cell toward full-opacity white by `weight / 255`; weight 0 is the exact identity.
fn lift(cell: CharCell, weight: u32) -> CharCell {
    let mix = |from: u8, to: u32| -> u8 {
        let from = u32::from(from);
        u8::try_from((from * (255 - weight) + to * weight + 127) / 255).unwrap_or(u8::MAX)
    };
    let mut out = cell;
    if cell.ch != ' ' {
        out.fg = [
            mix(cell.fg[0], 255),
            mix(cell.fg[1], 255),
            mix(cell.fg[2], 255),
            mix(cell.fg[3], 255),
        ];
    }
    out
}

fn clamp_length(vector: &mut [f64; 2], cap: f64) {
    let length = (vector[0] * vector[0] + vector[1] * vector[1]).sqrt();
    if length > cap {
        let scale = cap / length;
        vector[0] *= scale;
        vector[1] *= scale;
    }
}
