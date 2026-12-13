//! `cell-displacement`: a bounded, character-space gather displacement.
//!
//! The operator runs at the character-effect stage (after generators/sources, in graph order) and
//! is a pure function of `(input frame, validated config, timeline time, reduced-motion flag,
//! Budget)`, so wallpaper, preview and deterministic bake produce identical cells. It moves whole
//! character cells; it is not a pixel-space warp of a baked image, and it is not a draft-v1 graph
//! node.
//!
//! Gather rule: every output cell `(x, y)` takes the *input* cell at `(x + dx, y + dy)`, where
//! `(dx, dy)` comes from the internal field below. The input is an immutable snapshot and the
//! output is a separate buffer written exactly once per cell, so no pass can read a half-written
//! cell (no torn writes) and a gather cannot observe its own output.
//!
//! Field (reviewed engine code, no external field socket or expression in v1): with
//! `p = (7x + 13y + t/50 + seed) mod 64` and `q = (11x + 3y + t/70 + 3*seed) mod 64` where `t` is
//! the timeline time in milliseconds, `tri(p) = p` for `p < 32` else `64 - p`, and
//! `s(p) = tri(p) - 16` in `-16..=16`, the offset is `dx = s(p) * max / 16` and
//! `dy = s(q) * max / 16` (integer division truncating toward zero), so `|dx|, |dy| <= max`.
//!
//! Clipping/fill policy: a source coordinate outside the grid yields [`CharCell::BLANK`]; nothing
//! outside the grid is ever read. Offset 0 is the exact identity.

use ascii_core::{Budget, BudgetKind, Error, MalformedReason};

use crate::nodes::{CharCell, CharFrame};

/// Logical bytes per cell for the output frame (no history, no offscreen target).
pub const CELL_DISPLACEMENT_BYTES_PER_CELL: u64 = 12;
/// Largest configurable offset in cells.
pub const CELL_DISPLACEMENT_MAX_OFFSET: u8 = 32;

/// Static descriptor for registry/node-descriptor consumers (no CFG metadata ownership).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CellDisplacementDescriptor {
    pub effect_id: &'static str,
    pub stage: &'static str,
    pub is_graph_node: bool,
    pub max_offset_min: u8,
    pub max_offset_max: u8,
    pub max_offset_default: u8,
    pub out_of_grid_fill: &'static str,
    pub bytes_per_cell: u64,
    pub allocates_history: bool,
    pub allocates_offscreen_target: bool,
}

pub const CELL_DISPLACEMENT_DESCRIPTOR: CellDisplacementDescriptor = CellDisplacementDescriptor {
    effect_id: "cell-displacement",
    stage: "character-effect",
    is_graph_node: false,
    max_offset_min: 0,
    max_offset_max: CELL_DISPLACEMENT_MAX_OFFSET,
    max_offset_default: 0,
    out_of_grid_fill: "blank",
    bytes_per_cell: CELL_DISPLACEMENT_BYTES_PER_CELL,
    allocates_history: false,
    allocates_offscreen_target: false,
};

/// Safe preset with reset/tooltip text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CellDisplacementPresetDescriptor {
    pub id: &'static str,
    pub max_offset_cells: u8,
    pub tooltip: &'static str,
}

pub const CELL_DISPLACEMENT_PRESETS: [CellDisplacementPresetDescriptor; 2] = [
    CellDisplacementPresetDescriptor {
        id: "identity",
        max_offset_cells: 0,
        tooltip: "No displacement; output equals input (reset value).",
    },
    CellDisplacementPresetDescriptor {
        id: "gentle",
        max_offset_cells: 1,
        tooltip: "Shifts cells by at most 1 cell; edge cells fall back to blank.",
    },
];

/// Validated configuration. Construct only through [`CellDisplacementConfig::parse`] or
/// [`CellDisplacementConfig::from_preset`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CellDisplacementConfig {
    max_offset: u8,
    seed: u32,
}

impl CellDisplacementConfig {
    /// Validates `max_offset_cells` in `0..=32` before anything is allocated. `seed` is
    /// independent of the scene seed and palette.
    pub fn parse(max_offset_cells: i64, seed: u32) -> Result<Self, Error> {
        let max_offset = u8::try_from(max_offset_cells)
            .ok()
            .filter(|value| *value <= CELL_DISPLACEMENT_MAX_OFFSET)
            .ok_or(Error::Malformed(MalformedReason::InvalidConfiguration))?;
        Ok(Self { max_offset, seed })
    }

    /// Builds the named safe preset (seed 0), or `None` for an unknown id.
    #[must_use]
    pub fn from_preset(id: &str) -> Option<Self> {
        let preset = CELL_DISPLACEMENT_PRESETS
            .iter()
            .find(|preset| preset.id == id)?;
        Self::parse(i64::from(preset.max_offset_cells), 0).ok()
    }

    #[must_use]
    pub const fn max_offset(self) -> u8 {
        self.max_offset
    }

    #[must_use]
    pub const fn seed(self) -> u32 {
        self.seed
    }

    /// True when the operator leaves every frame unchanged.
    #[must_use]
    pub const fn is_identity(self) -> bool {
        self.max_offset == 0
    }

    /// Logical bytes needed for a frame of `cells` cells (0 when identity).
    #[must_use]
    pub const fn resource_bytes(self, cells: u64) -> u64 {
        if self.is_identity() {
            0
        } else {
            cells.saturating_mul(CELL_DISPLACEMENT_BYTES_PER_CELL)
        }
    }
}

fn signed_triangle(phase: u64) -> i64 {
    let p = (phase % 64) as i64;
    (if p < 32 { p } else { 64 - p }) - 16
}

/// The `(dx, dy)` offset for cell `(x, y)` at `time_ms`; each component is within
/// `-max_offset..=max_offset`.
#[must_use]
pub fn displacement_at(config: CellDisplacementConfig, x: u32, y: u32, time_ms: u64) -> (i64, i64) {
    let (x, y, seed) = (u64::from(x), u64::from(y), u64::from(config.seed));
    let max = i64::from(config.max_offset);
    let p = 7 * x + 13 * y + time_ms / 50 + seed;
    let q = 11 * x + 3 * y + time_ms / 70 + 3 * seed;
    (signed_triangle(p) * max / 16, signed_triangle(q) * max / 16)
}

/// Applies the displacement at `time_ms`. Zero offset and reduced motion return the input
/// unchanged (the flag is read every call, so seed and palette are never altered). Non-identity
/// configs are checked against `budget` before the output is allocated.
pub fn apply_cell_displacement(
    input: &CharFrame,
    config: CellDisplacementConfig,
    time_ms: u64,
    reduced_motion: bool,
    budget: Budget,
) -> Result<CharFrame, Error> {
    if reduced_motion || config.is_identity() {
        return Ok(input.clone());
    }
    let grid = input.grid();
    let (columns, rows) = (grid.columns(), grid.rows());
    if config.resource_bytes(grid.cell_count()) > budget.max_frame_bytes() {
        return Err(Error::BudgetExceeded(BudgetKind::FrameBytes));
    }
    let source = input.cells();
    let mut cells = Vec::with_capacity(source.len());
    for y in 0..rows {
        for x in 0..columns {
            let (dx, dy) = displacement_at(config, x, y, time_ms);
            let sx = i64::from(x) + dx;
            let sy = i64::from(y) + dy;
            let cell =
                if (0..i64::from(columns)).contains(&sx) && (0..i64::from(rows)).contains(&sy) {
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
