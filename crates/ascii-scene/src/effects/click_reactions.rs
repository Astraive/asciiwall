//! `click-reactions`: bounded, rate-limited click ripples, bursts, reveals and color pulses.
//!
//! The operator runs at the `character-effect` stage (after generators/sources, in graph order)
//! and is not a draft-v1 graph node. [`ClickReactions::step`] is called once per fixed simulation
//! step with the qualified button events the host coalesced for that step, so a click storm never
//! raises the simulation rate. [`ClickReactions::apply`] is a pure function of `(state, input
//! frame, time, reduced-motion flag, Budget)`; wallpaper, preview and deterministic bake therefore
//! produce identical cells. Ripple is a character-space gather distortion (whole cells move), not
//! a pixel ripple. The input frame is an immutable snapshot: reveal and every other reaction
//! restore it exactly once the instance expires.
//!
//! Scope policy and button choice (left/right/middle, desktop-only vs observed) are host-owned:
//! only events the host marked `qualified` with a usable position create instances. Wheel events
//! are ignored unless explicitly enabled (default off). No event is consumed or replayed here.
//!
//! All state is fixed-size (at most [`MAX_ACTIVE_LIMIT`] instances); no allocation happens per
//! step. Burst particles are derived statelessly from `(event seed, particle index, age)` so the
//! global particle cap needs no particle storage.

use ascii_core::{Budget, BudgetKind, Error, MalformedReason};

use crate::determinism::RandomStream;
use crate::nodes::{CharCell, CharFrame};
use crate::pointer::{MAX_STEP_BUTTON_EVENTS, PointerFeed};
use crate::snapshots::NormalizedPoint;

/// Largest configurable number of simultaneously active instances.
pub const MAX_ACTIVE_LIMIT: usize = 64;
/// Global cap on live burst particles across all instances.
pub const MAX_GLOBAL_PARTICLES: usize = 256;
/// Particles per burst at strength 0, growing with strength up to [`MAX_BURST_PARTICLES`].
pub const MIN_BURST_PARTICLES: u32 = 4;
/// Largest particle count of one burst.
pub const MAX_BURST_PARTICLES: u32 = 16;
/// Logical bytes per cell: the output frame plus one reused scratch frame.
pub const CLICK_REACTIONS_BYTES_PER_CELL: u64 = 24;
/// Reduced-motion duration ceiling in milliseconds.
pub const REDUCED_MOTION_MAX_DURATION_MS: u32 = 400;
/// Reduced-motion strength ceiling in milli-units.
pub const REDUCED_MOTION_MAX_STRENGTH_MILLI: u16 = 250;
/// Largest ripple gather distance in cells.
const MAX_RIPPLE_SHIFT_MILLI: i64 = 3000;
const RIPPLE_BAND_MILLI: i64 = 1500;
const BURST_GLYPH: char = '*';
const REVEAL_PLACEHOLDER: char = '.';

/// Reaction kind selected in the registry (`none` is the default).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClickMode {
    None,
    Ripple,
    Burst,
    Reveal,
    Pulse,
}

impl ClickMode {
    /// Parses the registry token.
    #[must_use]
    pub fn from_token(token: &str) -> Option<Self> {
        Some(match token {
            "none" => Self::None,
            "ripple" => Self::Ripple,
            "burst" => Self::Burst,
            "reveal" => Self::Reveal,
            "pulse" => Self::Pulse,
            _ => return None,
        })
    }
}

/// Static descriptor for registry/node-descriptor consumers (no CFG metadata ownership).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ClickReactionsDescriptor {
    pub effect_id: &'static str,
    pub stage: &'static str,
    pub is_graph_node: bool,
    pub modes: [&'static str; 5],
    pub default_mode: &'static str,
    pub radius_cells: (u32, u32, u32),
    pub duration_ms: (u32, u32, u32),
    pub strength_milli: (u16, u16, u16),
    pub max_active: (u8, u8, u8),
    pub cooldown_ms: (u32, u32, u32),
    pub wheel_default: bool,
    pub bytes_per_cell: u64,
    pub allocates_history: bool,
    pub allocates_offscreen_target: bool,
}

pub const CLICK_REACTIONS_DESCRIPTOR: ClickReactionsDescriptor = ClickReactionsDescriptor {
    effect_id: "click-reactions",
    stage: "character-effect",
    is_graph_node: false,
    modes: ["none", "ripple", "burst", "reveal", "pulse"],
    default_mode: "none",
    radius_cells: (1, 100, 15),
    duration_ms: (50, 5000, 700),
    strength_milli: (0, 3000, 600),
    max_active: (1, 64, 8),
    cooldown_ms: (0, 2000, 60),
    wheel_default: false,
    bytes_per_cell: CLICK_REACTIONS_BYTES_PER_CELL,
    allocates_history: false,
    allocates_offscreen_target: false,
};

/// Safe preset with reset/tooltip text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ClickReactionsPresetDescriptor {
    pub id: &'static str,
    pub mode: &'static str,
    pub radius_cells: u32,
    pub duration_ms: u32,
    pub strength_milli: u16,
    pub tooltip: &'static str,
}

pub const CLICK_REACTIONS_PRESETS: [ClickReactionsPresetDescriptor; 3] = [
    ClickReactionsPresetDescriptor {
        id: "off",
        mode: "none",
        radius_cells: 15,
        duration_ms: 700,
        strength_milli: 600,
        tooltip: "No click reaction (reset value).",
    },
    ClickReactionsPresetDescriptor {
        id: "gentle-ripple",
        mode: "ripple",
        radius_cells: 15,
        duration_ms: 700,
        strength_milli: 600,
        tooltip: "A soft ring of shifted characters expands from the click.",
    },
    ClickReactionsPresetDescriptor {
        id: "reduced-motion-pulse",
        mode: "pulse",
        radius_cells: 10,
        duration_ms: 300,
        strength_milli: 200,
        tooltip: "A short, low-strength color fade without flashing.",
    },
];

/// Unvalidated parameters as the registry supplies them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClickReactionsParams {
    pub mode: ClickMode,
    pub radius_cells: i64,
    pub duration_ms: i64,
    pub strength: f64,
    pub max_active: i64,
    pub cooldown_ms: i64,
    pub wheel_enabled: bool,
    /// Effect seed (scene/node/effect derived); independent of the palette.
    pub seed: u64,
    /// RGB tint used by the color pulse and burst particles.
    pub pulse_rgb: [u8; 3],
}

impl Default for ClickReactionsParams {
    fn default() -> Self {
        Self {
            mode: ClickMode::None,
            radius_cells: 15,
            duration_ms: 700,
            strength: 0.6,
            max_active: 8,
            cooldown_ms: 60,
            wheel_enabled: false,
            seed: 0,
            pulse_rgb: [255, 255, 255],
        }
    }
}

/// Validated configuration. Construct only through [`ClickReactionsConfig::parse`] or
/// [`ClickReactionsConfig::from_preset`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ClickReactionsConfig {
    mode: ClickMode,
    radius_cells: u32,
    duration_ms: u32,
    strength_milli: u16,
    max_active: u8,
    cooldown_ms: u32,
    wheel_enabled: bool,
    seed: u64,
    pulse_rgb: [u8; 3],
}

fn ranged(value: i64, min: u32, max: u32) -> Result<u32, Error> {
    u32::try_from(value)
        .ok()
        .filter(|v| (min..=max).contains(v))
        .ok_or(Error::Malformed(MalformedReason::InvalidConfiguration))
}

impl ClickReactionsConfig {
    /// Validates every parameter before anything is allocated. Nonfinite or out-of-range values
    /// are rejected.
    pub fn parse(params: ClickReactionsParams) -> Result<Self, Error> {
        let bad = Error::Malformed(MalformedReason::InvalidConfiguration);
        if !params.strength.is_finite() || !(0.0..=3.0).contains(&params.strength) {
            return Err(bad);
        }
        // Range checked above, so the rounded value fits.
        let strength_milli = (params.strength * 1000.0).round() as u16;
        Ok(Self {
            mode: params.mode,
            radius_cells: ranged(params.radius_cells, 1, 100)?,
            duration_ms: ranged(params.duration_ms, 50, 5000)?,
            strength_milli,
            max_active: u8::try_from(ranged(params.max_active, 1, 64)?).map_err(|_| bad)?,
            cooldown_ms: ranged(params.cooldown_ms, 0, 2000)?,
            wheel_enabled: params.wheel_enabled,
            seed: params.seed,
            pulse_rgb: params.pulse_rgb,
        })
    }

    /// Builds the named safe preset (seed 0), or `None` for an unknown id.
    #[must_use]
    pub fn from_preset(id: &str) -> Option<Self> {
        let preset = CLICK_REACTIONS_PRESETS.iter().find(|p| p.id == id)?;
        Self::parse(ClickReactionsParams {
            mode: ClickMode::from_token(preset.mode)?,
            radius_cells: i64::from(preset.radius_cells),
            duration_ms: i64::from(preset.duration_ms),
            strength: f64::from(preset.strength_milli) / 1000.0,
            ..ClickReactionsParams::default()
        })
        .ok()
    }

    #[must_use]
    pub const fn mode(self) -> ClickMode {
        self.mode
    }

    #[must_use]
    pub const fn strength_milli(self) -> u16 {
        self.strength_milli
    }

    #[must_use]
    pub const fn max_active(self) -> u8 {
        self.max_active
    }

    /// True when the operator can never change a frame.
    #[must_use]
    pub const fn is_identity(self) -> bool {
        matches!(self.mode, ClickMode::None)
    }

    /// Logical bytes needed for a frame of `cells` cells while an instance is active.
    #[must_use]
    pub const fn resource_bytes(self, cells: u64) -> u64 {
        if self.is_identity() {
            0
        } else {
            cells.saturating_mul(CLICK_REACTIONS_BYTES_PER_CELL)
        }
    }
}

/// One host-qualified button (or wheel) event for a simulation step.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ClickEvent {
    /// Scene position; unknown positions never create an instance.
    pub position: Option<NormalizedPoint>,
    /// Host-approved: button choice, scope policy and observation consent already passed.
    pub qualified: bool,
    /// Wheel transition rather than a button press.
    pub wheel: bool,
}

/// Counters for diagnostics; no raw event data is retained.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ClickReactionStats {
    pub created: u64,
    pub dropped_cooldown: u64,
    pub dropped_capacity: u64,
    pub dropped_particles: u64,
    pub ignored: u64,
    pub overflow: u64,
    pub preview_created: u64,
}

#[derive(Clone, Copy, Debug)]
struct Instance {
    x_q16: u16,
    y_q16: u16,
    start_ms: u64,
    seed: u64,
    mode: ClickMode,
}

/// Bounded click-reaction state.
#[derive(Clone, Debug)]
pub struct ClickReactions {
    config: ClickReactionsConfig,
    active: [Option<Instance>; MAX_ACTIVE_LIMIT],
    last_created_ms: Option<u64>,
    counter: u64,
    generation: u32,
    stats: ClickReactionStats,
}

impl ClickReactions {
    #[must_use]
    pub const fn new(config: ClickReactionsConfig) -> Self {
        Self {
            config,
            active: [None; MAX_ACTIVE_LIMIT],
            last_created_ms: None,
            counter: 0,
            generation: 0,
            stats: ClickReactionStats {
                created: 0,
                dropped_cooldown: 0,
                dropped_capacity: 0,
                dropped_particles: 0,
                ignored: 0,
                overflow: 0,
                preview_created: 0,
            },
        }
    }

    #[must_use]
    pub const fn stats(&self) -> ClickReactionStats {
        self.stats
    }

    /// Incremented by every reset; stale impulses never survive it.
    #[must_use]
    pub const fn generation(&self) -> u32 {
        self.generation
    }

    #[must_use]
    pub fn active_count(&self) -> usize {
        self.active.iter().flatten().count()
    }

    /// Live burst particles across all instances (never above [`MAX_GLOBAL_PARTICLES`]).
    #[must_use]
    pub fn particle_count(&self) -> usize {
        self.active
            .iter()
            .flatten()
            .filter(|i| i.mode == ClickMode::Burst)
            .map(|_| burst_particles(self.config.strength_milli) as usize)
            .sum()
    }

    /// Discards every pending impulse (pause-generation, lock, output reattach). Returns whether
    /// anything was discarded.
    pub fn reset(&mut self) -> bool {
        self.generation = self.generation.wrapping_add(1);
        self.last_created_ms = None;
        let had = self.active.iter().any(Option::is_some);
        self.active = [None; MAX_ACTIVE_LIMIT];
        had
    }

    /// Advances one fixed step at simulation time `now_ms`: expires finished instances, then
    /// admits events in arrival order. An unavailable feed resets state and passes through.
    /// Returns the number of instances created.
    pub fn step(&mut self, now_ms: u64, feed: PointerFeed, events: &[ClickEvent]) -> usize {
        if feed == PointerFeed::Unavailable {
            self.reset();
            return 0;
        }
        let duration = u64::from(self.config.duration_ms);
        for slot in &mut self.active {
            if slot.is_some_and(|i| now_ms.saturating_sub(i.start_ms) >= duration) {
                *slot = None;
            }
        }
        if events.len() > MAX_STEP_BUTTON_EVENTS {
            self.stats.overflow = self
                .stats
                .overflow
                .saturating_add((events.len() - MAX_STEP_BUTTON_EVENTS) as u64);
        }
        let mut created = 0;
        for event in events.iter().take(MAX_STEP_BUTTON_EVENTS) {
            let Some(position) = event.position.filter(|_| event.qualified) else {
                self.stats.ignored += 1;
                continue;
            };
            if self.config.is_identity() || (event.wheel && !self.config.wheel_enabled) {
                self.stats.ignored += 1;
                continue;
            }
            if self.last_created_ms.is_some_and(|last| {
                now_ms.saturating_sub(last) < u64::from(self.config.cooldown_ms)
            }) {
                self.stats.dropped_cooldown += 1;
                continue;
            }
            let Some(slot) = self
                .active
                .iter()
                .take(usize::from(self.config.max_active))
                .position(Option::is_none)
            else {
                self.stats.dropped_capacity += 1;
                continue;
            };
            if self.config.mode == ClickMode::Burst
                && self.particle_count() + burst_particles(self.config.strength_milli) as usize
                    > MAX_GLOBAL_PARTICLES
            {
                self.stats.dropped_particles += 1;
                continue;
            }
            self.counter = self.counter.wrapping_add(1);
            self.active[slot] = Some(Instance {
                x_q16: position.x_q16(),
                y_q16: position.y_q16(),
                start_ms: now_ms,
                seed: RandomStream::new(
                    self.config.seed ^ self.counter.wrapping_mul(0x9e37_79b9_7f4a_7c15),
                )
                .next_u64(),
                mode: self.config.mode,
            });
            self.last_created_ms = Some(now_ms);
            self.stats.created += 1;
            if feed == PointerFeed::PreviewOnly {
                self.stats.preview_created += 1;
            }
            created += 1;
        }
        created
    }

    /// Applies every active instance at `time_ms` in creation order. With no active instance,
    /// mode `none`, or an unavailable feed the input is returned unchanged. Reduced motion forces
    /// the no-flash color pulse with capped duration and strength; seed and palette are never
    /// altered. Checked against `budget` before the scratch frame is allocated.
    pub fn apply(
        &self,
        input: &CharFrame,
        time_ms: u64,
        reduced_motion: bool,
        budget: Budget,
    ) -> Result<CharFrame, Error> {
        let mut live: Vec<(Instance, u64)> = Vec::new();
        let duration = self.effective_duration(reduced_motion);
        for instance in self.active.iter().flatten() {
            let age = time_ms.saturating_sub(instance.start_ms);
            if time_ms >= instance.start_ms && age < duration {
                live.push((*instance, age));
            }
        }
        if live.is_empty() {
            return Ok(input.clone());
        }
        let grid = input.grid();
        if self.config.resource_bytes(grid.cell_count()) > budget.max_frame_bytes() {
            return Err(Error::BudgetExceeded(BudgetKind::FrameBytes));
        }
        let (columns, rows) = (i64::from(grid.columns()), i64::from(grid.rows()));
        let strength = if reduced_motion {
            self.config
                .strength_milli
                .min(REDUCED_MOTION_MAX_STRENGTH_MILLI)
        } else {
            self.config.strength_milli
        };
        let mut current = input.cells().to_vec();
        let mut scratch = current.clone();
        for (instance, age) in live {
            let mode = if reduced_motion {
                ClickMode::Pulse
            } else {
                instance.mode
            };
            let shape = Shape {
                cx: (i64::from(instance.x_q16) * columns) >> 16,
                cy: (i64::from(instance.y_q16) * rows) >> 16,
                radius: i64::from(self.config.radius_cells),
                age: i64::try_from(age).unwrap_or(i64::MAX),
                duration: i64::try_from(duration).unwrap_or(i64::MAX),
                strength: i64::from(strength),
                columns,
                rows,
            };
            match mode {
                ClickMode::Ripple => {
                    shape.ripple(&current, &mut scratch);
                    std::mem::swap(&mut current, &mut scratch);
                }
                ClickMode::Reveal => shape.reveal(input.cells(), &mut current),
                ClickMode::Pulse => shape.pulse(&mut current, self.config.pulse_rgb),
                ClickMode::Burst => shape.burst(
                    &mut current,
                    instance.seed,
                    self.config.strength_milli,
                    self.config.pulse_rgb,
                ),
                ClickMode::None => {}
            }
        }
        CharFrame::try_new(grid, current)
    }

    fn effective_duration(&self, reduced_motion: bool) -> u64 {
        let duration = self.config.duration_ms;
        u64::from(if reduced_motion {
            duration.min(REDUCED_MOTION_MAX_DURATION_MS)
        } else {
            duration
        })
    }
}

/// Integer division rounding half away from zero (`den > 0`).
fn round_div(num: i64, den: i64) -> i64 {
    (num + num.signum() * den / 2) / den
}

fn burst_particles(strength_milli: u16) -> u32 {
    (MIN_BURST_PARTICLES + u32::from(strength_milli) * 4 / 1000).min(MAX_BURST_PARTICLES)
}

struct Shape {
    cx: i64,
    cy: i64,
    radius: i64,
    age: i64,
    duration: i64,
    strength: i64,
    columns: i64,
    rows: i64,
}

impl Shape {
    fn index(&self, x: i64, y: i64) -> Option<usize> {
        if (0..self.columns).contains(&x) && (0..self.rows).contains(&y) {
            usize::try_from(y * self.columns + x).ok()
        } else {
            None
        }
    }

    /// Distance from the click in milli-cells.
    fn dist_milli(dx: i64, dy: i64) -> i64 {
        i64::try_from(
            u64::try_from(dx * dx + dy * dy)
                .unwrap_or(0)
                .saturating_mul(1_000_000)
                .isqrt(),
        )
        .unwrap_or(i64::MAX)
    }

    /// Character-space gather: cells on the expanding ring take a neighbouring input cell.
    fn ripple(&self, src: &[CharCell], dst: &mut [CharCell]) {
        dst.copy_from_slice(src);
        let ring = self.radius * 1000 * self.age / self.duration;
        let fade = 1000 - 1000 * self.age / self.duration;
        let reach = (self.radius + 2).min(self.columns.max(self.rows) + 2);
        for y in (self.cy - reach).max(0)..=(self.cy + reach).min(self.rows - 1) {
            for x in (self.cx - reach).max(0)..=(self.cx + reach).min(self.columns - 1) {
                let (dx, dy) = (x - self.cx, y - self.cy);
                let dist = Self::dist_milli(dx, dy);
                let off = (dist - ring).abs();
                if dist == 0 || off >= RIPPLE_BAND_MILLI {
                    continue;
                }
                let weight = 1000 * (RIPPLE_BAND_MILLI - off) / RIPPLE_BAND_MILLI;
                let amp =
                    (3 * self.strength * weight / 1000 * fade / 1000).min(MAX_RIPPLE_SHIFT_MILLI);
                let (sx, sy) = (x - round_div(dx * amp, dist), y - round_div(dy * amp, dist));
                if let (Some(to), Some(from)) = (self.index(x, y), self.index(sx, sy)) {
                    dst[to] = src[from];
                }
            }
        }
    }

    /// Cells inside the expanding front show the immutable input; the rest of the disc shows a
    /// dim placeholder until the front passes. After the duration the instance is gone.
    fn reveal(&self, immutable: &[CharCell], out: &mut [CharCell]) {
        let front = self.radius * 1000 * self.age / self.duration;
        let full = self.radius * 1000;
        for y in (self.cy - self.radius).max(0)..=(self.cy + self.radius).min(self.rows - 1) {
            for x in (self.cx - self.radius).max(0)..=(self.cx + self.radius).min(self.columns - 1)
            {
                let dist = Self::dist_milli(x - self.cx, y - self.cy);
                if dist > full {
                    continue;
                }
                let Some(i) = self.index(x, y) else { continue };
                if dist <= front {
                    out[i] = immutable[i];
                } else if out[i].ch != ' ' {
                    out[i].ch = REVEAL_PLACEHOLDER;
                    out[i].fg[3] /= 4;
                }
            }
        }
    }

    /// Smooth attack/decay tint (single monotonic rise then fall, no alternation, no full-screen
    /// brightening beyond the disc).
    fn pulse(&self, cells: &mut [CharCell], rgb: [u8; 3]) {
        let attack = (self.duration / 5).max(1);
        let envelope = if self.age < attack {
            1000 * self.age / attack
        } else {
            1000 * (self.duration - self.age) / (self.duration - attack).max(1)
        };
        let full = self.radius * 1000;
        for y in (self.cy - self.radius).max(0)..=(self.cy + self.radius).min(self.rows - 1) {
            for x in (self.cx - self.radius).max(0)..=(self.cx + self.radius).min(self.columns - 1)
            {
                let dist = Self::dist_milli(x - self.cx, y - self.cy);
                if dist > full {
                    continue;
                }
                let falloff = 1000 - 1000 * dist / full.max(1);
                let weight =
                    (self.strength.min(1000) * falloff / 1000 * envelope / 1000).clamp(0, 1000);
                let Some(i) = self.index(x, y) else { continue };
                for c in 0..3 {
                    let from = i64::from(cells[i].fg[c]);
                    let to = i64::from(rgb[c]);
                    cells[i].fg[c] =
                        u8::try_from(from + (to - from) * weight / 1000).unwrap_or(255);
                }
            }
        }
    }

    /// Particles fly outward on straight lines; each has its own stream from the event seed.
    fn burst(&self, cells: &mut [CharCell], seed: u64, strength_milli: u16, rgb: [u8; 3]) {
        let fade = u8::try_from(255 - 255 * self.age / self.duration).unwrap_or(0);
        for p in 0..burst_particles(strength_milli) {
            let mut rng = RandomStream::new(seed.wrapping_add(u64::from(p)));
            let vx = i64::from(rng.below(2001).unwrap_or(1000)) - 1000;
            let vy = i64::from(rng.below(2001).unwrap_or(1000)) - 1000;
            let x = self.cx + vx * self.radius * self.age / (self.duration * 1000);
            let y = self.cy + vy * self.radius * self.age / (self.duration * 1000);
            if let Some(i) = self.index(x, y) {
                cells[i].ch = BURST_GLYPH;
                cells[i].fg = [rgb[0], rgb[1], rgb[2], fade.max(1)];
            }
        }
    }
}
