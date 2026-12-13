//! `glitch`: a deterministic, bounded character-space burst effect.
//!
//! Glitch is an engine effect/preset at the character-effect stage, not a draft-v1 graph node.
//! It is a pure function of `(input frame, validated config, timeline time, reduced-motion flag)`,
//! so wallpaper, preview and deterministic bake share it and the same seed/time yields the same
//! cells at any frame rate. There are no timers, callbacks or queues: the burst schedule is
//! computed directly from the timeline time, so the interval bounds cannot grow any queue.
//!
//! Schedule: the timeline is cut into slots of `interval_ms`. Slot `k` holds one burst of
//! [`burst_len_ms`] starting at `k * interval_ms + jitter(seed, k)`, where the jitter keeps the
//! whole burst inside its slot, so bursts never overlap.
//!
//! Burst content: `n = ceil(cells * strength * 0.25)` (at least 1, at most
//! [`MAX_AFFECTED_CELLS`]) cells are chosen from a SplitMix64 stream derived from the seed and
//! the slot index. A chosen non-blank cell is either substituted by a glyph from
//! [`GLITCH_GLYPHS`] or replaced by the *input* cell up to [`MAX_DISPLACEMENT_CELLS`] columns away
//! in the same row (never outside the grid). Colors are never brightened, so there is no
//! full-screen flash. Because the output is recomputed from the immutable input every frame, the
//! underlying cells are restored as soon as the burst ends. This is a visual-comfort bound, not a
//! medical flash-safety claim.

use ascii_core::{Budget, BudgetKind, Error, MalformedReason};

use crate::determinism::{RandomStream, derive_effect_seed};
use crate::nodes::{CharCell, CharFrame};

/// Logical bytes per cell for the output frame (no history, no offscreen target).
pub const GLITCH_BYTES_PER_CELL: u64 = 12;
/// Hard cap on cells touched by a single burst frame.
pub const MAX_AFFECTED_CELLS: u32 = 2048;
/// Maximum horizontal displacement in cells.
pub const MAX_DISPLACEMENT_CELLS: u32 = 4;
/// Maximum burst length in milliseconds (bursts are further capped at half the interval).
pub const MAX_BURST_MS: u32 = 120;
pub const INTERVAL_MIN_MS: u32 = 100;
pub const INTERVAL_MAX_MS: u32 = 60_000;
/// Substitution glyph set: printable ASCII, always a single cell.
pub const GLITCH_GLYPHS: &str = "#%&*+/<=>?@\\|~";

/// Static descriptor for registry/node-descriptor consumers (no CFG metadata ownership).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlitchDescriptor {
    pub effect_id: &'static str,
    pub stage: &'static str,
    pub is_graph_node: bool,
    pub strength_min: f64,
    pub strength_max: f64,
    pub interval_min_ms: u32,
    pub interval_max_ms: u32,
    pub max_affected_cells: u32,
    pub max_displacement_cells: u32,
    pub bytes_per_cell: u64,
    pub allocates_history: bool,
    pub allocates_offscreen_target: bool,
}

pub const GLITCH_DESCRIPTOR: GlitchDescriptor = GlitchDescriptor {
    effect_id: "glitch",
    stage: "character-effect",
    is_graph_node: false,
    strength_min: 0.0,
    strength_max: 1.0,
    interval_min_ms: INTERVAL_MIN_MS,
    interval_max_ms: INTERVAL_MAX_MS,
    max_affected_cells: MAX_AFFECTED_CELLS,
    max_displacement_cells: MAX_DISPLACEMENT_CELLS,
    bytes_per_cell: GLITCH_BYTES_PER_CELL,
    allocates_history: false,
    allocates_offscreen_target: false,
};

/// Safe preset with reset/tooltip text.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlitchPresetDescriptor {
    pub id: &'static str,
    pub enabled: bool,
    pub strength: f64,
    pub interval_ms: u32,
    pub tooltip: &'static str,
}

pub const GLITCH_PRESETS: [GlitchPresetDescriptor; 4] = [
    GlitchPresetDescriptor {
        id: "off",
        enabled: false,
        strength: 0.0,
        interval_ms: 3000,
        tooltip: "No glitch; output equals input.",
    },
    GlitchPresetDescriptor {
        id: "safe-default",
        enabled: false,
        strength: 0.1,
        interval_ms: 3000,
        tooltip: "Registry defaults (reset value): strength 0.1 every 3000 ms, off until enabled.",
    },
    GlitchPresetDescriptor {
        id: "restrained",
        enabled: true,
        strength: 0.05,
        interval_ms: 5000,
        tooltip: "Rare, small glyph bursts: strength 0.05 every 5000 ms.",
    },
    GlitchPresetDescriptor {
        id: "reduced-motion",
        enabled: false,
        strength: 0.0,
        interval_ms: 5000,
        tooltip: "No glitch while reduced motion is requested.",
    },
];

/// Validated glitch configuration. Construct only through [`GlitchConfig::parse`] or
/// [`GlitchConfig::from_preset`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GlitchConfig {
    enabled: bool,
    strength_milli: u16,
    interval_ms: u32,
    seed: u32,
}

impl GlitchConfig {
    /// Validates every value before anything is allocated. `seed` is independent of the scene
    /// seed and palette.
    pub fn parse(enabled: bool, strength: f64, interval_ms: u32, seed: u32) -> Result<Self, Error> {
        if !strength.is_finite()
            || !(0.0..=1.0).contains(&strength)
            || !(INTERVAL_MIN_MS..=INTERVAL_MAX_MS).contains(&interval_ms)
        {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let strength_milli = (strength * 1000.0).round() as u16;
        Ok(Self {
            enabled,
            strength_milli,
            interval_ms,
            seed,
        })
    }

    /// Builds the named safe preset with the given seed, or `None` for an unknown id.
    #[must_use]
    pub fn from_preset(id: &str, seed: u32) -> Option<Self> {
        let preset = GLITCH_PRESETS.iter().find(|preset| preset.id == id)?;
        Self::parse(preset.enabled, preset.strength, preset.interval_ms, seed).ok()
    }

    #[must_use]
    pub const fn enabled(self) -> bool {
        self.enabled
    }

    #[must_use]
    pub const fn strength_milli(self) -> u16 {
        self.strength_milli
    }

    #[must_use]
    pub const fn interval_ms(self) -> u32 {
        self.interval_ms
    }

    #[must_use]
    pub const fn seed(self) -> u32 {
        self.seed
    }

    /// True when the operator leaves every frame unchanged regardless of time.
    #[must_use]
    pub const fn is_identity(self) -> bool {
        !self.enabled || self.strength_milli == 0
    }

    /// Logical bytes needed for a frame of `cells` cells (0 when identity).
    #[must_use]
    pub const fn resource_bytes(self, cells: u64) -> u64 {
        if self.is_identity() {
            0
        } else {
            cells.saturating_mul(GLITCH_BYTES_PER_CELL)
        }
    }

    /// Cells touched by one burst frame on a grid of `cells` cells.
    #[must_use]
    pub fn affected_cells(self, cells: u64) -> u32 {
        if self.is_identity() || cells == 0 {
            return 0;
        }
        let scaled = u128::from(cells) * u128::from(self.strength_milli) * 250;
        let n = scaled.div_ceil(1_000_000).max(1);
        u32::try_from(n.min(u128::from(MAX_AFFECTED_CELLS))).unwrap_or(MAX_AFFECTED_CELLS)
    }
}

/// One scheduled burst on the timeline.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GlitchBurst {
    pub index: u64,
    pub start_ms: u64,
    pub end_ms: u64,
}

/// Burst length for an interval: at most [`MAX_BURST_MS`] and at most half the interval.
#[must_use]
pub const fn burst_len_ms(interval_ms: u32) -> u32 {
    let half = interval_ms / 2;
    if half < MAX_BURST_MS {
        half
    } else {
        MAX_BURST_MS
    }
}

fn burst_stream(config: GlitchConfig, index: u64) -> Result<RandomStream, Error> {
    let base = derive_effect_seed(config.seed, "glitch", "burst")?;
    Ok(RandomStream::new(
        base ^ index.wrapping_add(1).wrapping_mul(0x9E37_79B9_7F4A_7C15),
    ))
}

/// The burst of slot `index`. Pure; independent of any frame rate.
pub fn burst_for_slot(config: GlitchConfig, index: u64) -> Result<GlitchBurst, Error> {
    let interval = u64::from(config.interval_ms);
    let len = u64::from(burst_len_ms(config.interval_ms));
    let mut stream = burst_stream(config, index)?;
    let jitter = stream.next_u64() % (interval - len + 1);
    let start = index
        .checked_mul(interval)
        .and_then(|base| base.checked_add(jitter))
        .ok_or(Error::SizeOverflow)?;
    Ok(GlitchBurst {
        index,
        start_ms: start,
        end_ms: start.checked_add(len).ok_or(Error::SizeOverflow)?,
    })
}

/// The burst active at `time_ms`, if any (bursts are half-open `[start, end)`).
pub fn active_burst(config: GlitchConfig, time_ms: u64) -> Result<Option<GlitchBurst>, Error> {
    if config.is_identity() {
        return Ok(None);
    }
    let burst = burst_for_slot(config, time_ms / u64::from(config.interval_ms))?;
    Ok((burst.start_ms <= time_ms && time_ms < burst.end_ms).then_some(burst))
}

/// Applies the glitch at `time_ms`. Disabled/zero-strength configs, reduced motion and times
/// outside a burst return the input unchanged (the reduced-motion flag is read every call, so
/// toggling it mid-burst takes effect on the very next frame and the immutable input cells are
/// what is shown). Non-identity configs are checked against `budget` before the output is
/// allocated.
pub fn apply_glitch(
    input: &CharFrame,
    config: GlitchConfig,
    time_ms: u64,
    reduced_motion: bool,
    budget: Budget,
) -> Result<CharFrame, Error> {
    if reduced_motion || config.is_identity() {
        return Ok(input.clone());
    }
    let grid = input.grid();
    let cells = grid.cell_count();
    if config.resource_bytes(cells) > budget.max_frame_bytes() {
        return Err(Error::BudgetExceeded(BudgetKind::FrameBytes));
    }
    let cell_bound = u32::try_from(cells).map_err(|_| Error::SizeOverflow)?;
    let Some(burst) = active_burst(config, time_ms)? else {
        return Ok(input.clone());
    };
    let columns = grid.columns();
    let max_disp = MAX_DISPLACEMENT_CELLS.min(columns - 1);
    let glyphs: Vec<char> = GLITCH_GLYPHS.chars().collect();
    let glyph_count = u32::try_from(glyphs.len()).map_err(|_| Error::SizeOverflow)?;
    let mut stream = burst_stream(config, burst.index)?;
    let _ = stream.next_u64(); // jitter draw, keeps content independent of schedule math
    let mut out = input.clone();
    for _ in 0..config.affected_cells(cells) {
        let index = stream.below(cell_bound).ok_or(Error::SizeOverflow)?;
        let use_displacement = max_disp > 0 && stream.next_u64() & 1 == 1;
        let x = index % columns;
        let row_start = index - x;
        let slot = index as usize;
        if use_displacement {
            let distance = 1 + stream.below(max_disp).unwrap_or(0);
            let source_x = if x + distance < columns {
                x + distance
            } else if x >= distance {
                x - distance
            } else {
                x
            };
            out.cells_mut()[slot] = input.cells()[(row_start + source_x) as usize];
        } else {
            let glyph = glyphs[stream.below(glyph_count).unwrap_or(0) as usize];
            let cell: CharCell = input.cells()[slot];
            if !cell.is_blank() {
                out.cells_mut()[slot].ch = glyph;
            }
        }
    }
    Ok(out)
}
