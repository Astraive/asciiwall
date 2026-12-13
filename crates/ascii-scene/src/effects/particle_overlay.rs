//! `particle-overlay`: a bounded, deterministic first-party particle layer drawn over a frame.
//!
//! Particle overlay is an engine effect/preset at the `character-effect` stage, not a draft-v1
//! graph node (`PARTICLE_OVERLAY_DESCRIPTOR.is_graph_node == false`). It is a pure function of
//! `(input frame, validated config, bound font table, timeline time, global cap, reduced-motion)`
//! so wallpaper, preview and deterministic bake share it and produce identical cells at any
//! frame rate.
//!
//! Pool model: emission is a fixed-rate schedule, so particle `k` is born at
//! `k * 1000 / emission_per_second` seconds and lives `lifetime` seconds. The set of live
//! particles at a time is therefore a window of the newest indices; only the newest
//! [`effective_cap`](ParticleOverlayConfig::effective_cap) of them are ever visited. No history,
//! queue or offscreen target exists, every particle expires by construction, and a storm can never
//! exceed the effective cap (older particles beyond the cap are dropped, never queued).
//!
//! Each particle derives its start cell, velocity and glyph from a SplitMix64 stream keyed by
//! the seed and its index. Position at age `a` is `start + velocity * a` (cells); particles outside
//! the grid are skipped, so no out-of-bounds cell is written. Fade is linear in age and scaled by
//! `alpha`. The particle cell (bound glyph, white foreground, transparent background) is
//! composed onto the input through [`composite_cell`] in `over` mode, so blending is the
//! declared glyph/color blend rather than an arbitrary shader. Reduced motion returns the input
//! unchanged; saved seed and palette are never altered.
//!
//! Font binding: particle glyphs are validated against the active [`GlyphTable`] when a
//! [`ParticleOverlayLookup`] is bound; applying with any other table is rejected, so a font change
//! requires re-binding and no stale glyph reference can be drawn.

use ascii_convert::GlyphTable;
use ascii_core::{Budget, BudgetKind, Error, MalformedReason};

use crate::determinism::{RandomStream, derive_effect_seed};
use ascii_package::CompositeMode;

use crate::effects::composite::{composite_cell, opacity_to_q8};
use crate::nodes::{CharCell, CharFrame};
use crate::params::MAX_PARTICLES;

/// Logical bytes per cell for the output frame.
pub const PARTICLE_OVERLAY_BYTES_PER_CELL: u64 = 12;
/// Logical bytes per pooled particle record (position, velocity, age, glyph, color).
pub const PARTICLE_OVERLAY_BYTES_PER_PARTICLE: u64 = 32;
/// Maximum emission rate in particles per second.
pub const MAX_EMISSION_PER_SECOND: f64 = 1000.0;
/// Lifetime bounds in milliseconds (`0.05..=30` s).
pub const MIN_LIFETIME_MS: u32 = 50;
pub const MAX_LIFETIME_MS: u32 = 30_000;
/// Maximum number of distinct particle glyphs.
pub const MAX_PARTICLE_GLYPHS: usize = 16;
/// Maximum particle drift speed in cells per second (per axis).
pub const MAX_DRIFT_CELLS_PER_SECOND: u32 = 4;

/// Static descriptor for registry/node-descriptor consumers (no CFG metadata ownership).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ParticleOverlayDescriptor {
    pub effect_id: &'static str,
    pub stage: &'static str,
    pub is_graph_node: bool,
    pub emission_max_per_second: f64,
    pub lifetime_min_ms: u32,
    pub lifetime_max_ms: u32,
    pub alpha_min: f64,
    pub alpha_max: f64,
    pub max_particles: u32,
    pub bytes_per_cell: u64,
    pub bytes_per_particle: u64,
    pub allocates_history: bool,
    pub allocates_offscreen_target: bool,
}

pub const PARTICLE_OVERLAY_DESCRIPTOR: ParticleOverlayDescriptor = ParticleOverlayDescriptor {
    effect_id: "particle-overlay",
    stage: "character-effect",
    is_graph_node: false,
    emission_max_per_second: MAX_EMISSION_PER_SECOND,
    lifetime_min_ms: MIN_LIFETIME_MS,
    lifetime_max_ms: MAX_LIFETIME_MS,
    alpha_min: 0.0,
    alpha_max: 1.0,
    max_particles: MAX_PARTICLES,
    bytes_per_cell: PARTICLE_OVERLAY_BYTES_PER_CELL,
    bytes_per_particle: PARTICLE_OVERLAY_BYTES_PER_PARTICLE,
    allocates_history: false,
    allocates_offscreen_target: false,
};

/// Safe preset with reset/tooltip text.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ParticleOverlayPresetDescriptor {
    pub id: &'static str,
    pub enabled: bool,
    pub emission_per_second: f64,
    pub lifetime_seconds: f64,
    pub alpha: f64,
    pub cap: u32,
    pub tooltip: &'static str,
}

pub const PARTICLE_OVERLAY_PRESETS: [ParticleOverlayPresetDescriptor; 3] = [
    ParticleOverlayPresetDescriptor {
        id: "off",
        enabled: false,
        emission_per_second: 0.0,
        lifetime_seconds: 2.0,
        alpha: 0.25,
        cap: 0,
        tooltip: "No particles; output equals input and no pool is allocated (reset value).",
    },
    ParticleOverlayPresetDescriptor {
        id: "sparse",
        enabled: true,
        emission_per_second: 10.0,
        lifetime_seconds: 2.0,
        alpha: 0.25,
        cap: 64,
        tooltip: "Sparse faint particles: 10 per second, 2 s lifetime, alpha 0.25, at most 64 live.",
    },
    ParticleOverlayPresetDescriptor {
        id: "reduced-motion",
        enabled: false,
        emission_per_second: 0.0,
        lifetime_seconds: 2.0,
        alpha: 0.25,
        cap: 0,
        tooltip: "No particles while reduced motion is requested.",
    },
];

/// Validated particle-overlay configuration. Construct only through
/// [`ParticleOverlayConfig::parse`] or [`ParticleOverlayConfig::from_preset`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ParticleOverlayConfig {
    enabled: bool,
    emission_milli: u32,
    lifetime_ms: u32,
    alpha_q8: u16,
    cap: u32,
    seed: u32,
}

impl ParticleOverlayConfig {
    /// Validates every value before anything is allocated. `seed` is independent of the scene
    /// seed and palette.
    pub fn parse(
        enabled: bool,
        emission_per_second: f64,
        lifetime_seconds: f64,
        alpha: f64,
        cap: u32,
        seed: u32,
    ) -> Result<Self, Error> {
        let invalid = Error::Malformed(MalformedReason::InvalidConfiguration);
        if !emission_per_second.is_finite()
            || !(0.0..=MAX_EMISSION_PER_SECOND).contains(&emission_per_second)
            || !lifetime_seconds.is_finite()
            || !(0.05..=30.0).contains(&lifetime_seconds)
            || cap > MAX_PARTICLES
        {
            return Err(invalid);
        }
        let alpha_q8 = opacity_to_q8(alpha)?;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let (emission_milli, lifetime_ms) = (
            (emission_per_second * 1000.0).round() as u32,
            (lifetime_seconds * 1000.0).round() as u32,
        );
        if !(MIN_LIFETIME_MS..=MAX_LIFETIME_MS).contains(&lifetime_ms) {
            return Err(invalid);
        }
        Ok(Self {
            enabled,
            emission_milli,
            lifetime_ms,
            alpha_q8,
            cap,
            seed,
        })
    }

    /// Builds the named safe preset with the given seed, or `None` for an unknown id.
    #[must_use]
    pub fn from_preset(id: &str, seed: u32) -> Option<Self> {
        let p = PARTICLE_OVERLAY_PRESETS.iter().find(|p| p.id == id)?;
        Self::parse(
            p.enabled,
            p.emission_per_second,
            p.lifetime_seconds,
            p.alpha,
            p.cap,
            seed,
        )
        .ok()
    }

    #[must_use]
    pub const fn enabled(self) -> bool {
        self.enabled
    }

    #[must_use]
    pub const fn emission_milli_per_second(self) -> u32 {
        self.emission_milli
    }

    #[must_use]
    pub const fn lifetime_ms(self) -> u32 {
        self.lifetime_ms
    }

    #[must_use]
    pub const fn alpha_q8(self) -> u16 {
        self.alpha_q8
    }

    #[must_use]
    pub const fn cap(self) -> u32 {
        self.cap
    }

    #[must_use]
    pub const fn seed(self) -> u32 {
        self.seed
    }

    /// True when the operator leaves every frame unchanged and allocates no pool.
    #[must_use]
    pub const fn is_identity(self) -> bool {
        !self.enabled || self.emission_milli == 0 || self.alpha_q8 == 0 || self.cap == 0
    }

    /// Live-particle bound: the artist cap, the global/scene cap, [`MAX_PARTICLES`] and the
    /// steady-state population (`emission x lifetime`, rounded up). Zero when identity.
    #[must_use]
    pub fn effective_cap(self, global_cap: u32) -> u32 {
        if self.is_identity() {
            return 0;
        }
        let steady =
            (u64::from(self.emission_milli) * u64::from(self.lifetime_ms)).div_ceil(1_000_000) + 1;
        let bound = steady
            .min(u64::from(self.cap))
            .min(u64::from(global_cap))
            .min(u64::from(MAX_PARTICLES));
        u32::try_from(bound).unwrap_or(MAX_PARTICLES)
    }

    /// Logical bytes for a frame of `cells` cells under `global_cap` (0 when identity).
    #[must_use]
    pub fn resource_bytes(self, cells: u64, global_cap: u32) -> u64 {
        if self.is_identity() {
            return 0;
        }
        cells
            .saturating_mul(PARTICLE_OVERLAY_BYTES_PER_CELL)
            .saturating_add(
                u64::from(self.effective_cap(global_cap))
                    .saturating_mul(PARTICLE_OVERLAY_BYTES_PER_PARTICLE),
            )
    }
}

/// A config bound to one active font table. Holds only glyphs present in that table.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ParticleOverlayLookup {
    config: ParticleOverlayConfig,
    glyphs: Vec<char>,
    table_fingerprint: [u8; 32],
}

impl ParticleOverlayLookup {
    /// Validates the glyph set (1..=[`MAX_PARTICLE_GLYPHS`] visible, non-control characters, each
    /// present in `table`) and records the table identity. Call again after any font change.
    pub fn bind(
        config: ParticleOverlayConfig,
        glyphs: &[char],
        table: &GlyphTable,
    ) -> Result<Self, Error> {
        if glyphs.is_empty()
            || glyphs.len() > MAX_PARTICLE_GLYPHS
            || glyphs
                .iter()
                .any(|ch| ch.is_control() || ch.is_whitespace())
        {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        let present = |ch: char| table.glyphs().iter().any(|g| g.character() == ch);
        if !glyphs.iter().all(|&ch| present(ch)) {
            return Err(Error::Malformed(MalformedReason::GlyphIndexOutOfRange));
        }
        Ok(Self {
            config,
            glyphs: glyphs.to_vec(),
            table_fingerprint: *table.fingerprint(),
        })
    }

    #[must_use]
    pub const fn config(&self) -> ParticleOverlayConfig {
        self.config
    }

    #[must_use]
    pub fn glyphs(&self) -> &[char] {
        &self.glyphs
    }

    /// True when this lookup was bound to `table` (same fingerprint).
    #[must_use]
    pub fn is_current_for(&self, table: &GlyphTable) -> bool {
        self.table_fingerprint == *table.fingerprint()
    }
}

/// One live particle as seen by the overlay (cell coordinates are signed; off-grid is skipped).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OverlayParticle {
    pub index: u64,
    pub x: i64,
    pub y: i64,
    pub glyph: char,
    /// Opacity in Q8 (`0..=256`) after linear fade.
    pub opacity_q8: u16,
}

/// Number of particles born at or before `time_us` (particle 0 is born at time 0).
fn emitted(config: ParticleOverlayConfig, time_us: u128) -> u128 {
    time_us * u128::from(config.emission_milli) / 1_000_000_000 + 1
}

fn birth_us(config: ParticleOverlayConfig, index: u128) -> u128 {
    index * 1_000_000_000 / u128::from(config.emission_milli)
}

/// Live particles at `time_ms` (newest first), at most `effective_cap` of them, including those
/// currently off-grid. Allocates a vector bounded by the cap and none when identity.
pub fn live_particles(
    lookup: &ParticleOverlayLookup,
    grid_columns: u32,
    grid_rows: u32,
    time_ms: u64,
    global_cap: u32,
) -> Vec<OverlayParticle> {
    let config = lookup.config;
    let cap = config.effective_cap(global_cap);
    if cap == 0 || grid_columns == 0 || grid_rows == 0 {
        return Vec::new();
    }
    let time_us = u128::from(time_ms) * 1000;
    let life_us = u128::from(config.lifetime_ms) * 1000;
    let base = derive_effect_seed(config.seed, "particle-overlay", "pool").unwrap_or(0);
    let glyph_count = u32::try_from(lookup.glyphs.len()).unwrap_or(1);
    let total = emitted(config, time_us);
    let mut out = Vec::with_capacity(cap as usize);
    let mut k = total; // exclusive upper bound; particle `total` is born in the future
    while k > 0 && out.len() < cap as usize {
        k -= 1;
        let born = birth_us(config, k);
        if born > time_us {
            continue;
        }
        let age_us = time_us - born;
        if age_us >= life_us {
            break; // older particles are older still: all expired
        }
        let mut stream = RandomStream::new(
            base ^ (k as u64)
                .wrapping_add(1)
                .wrapping_mul(0x9E37_79B9_7F4A_7C15),
        );
        let x0 = i64::from(stream.below(grid_columns).unwrap_or(0));
        let y0 = i64::from(stream.below(grid_rows).unwrap_or(0));
        let span = 2 * MAX_DRIFT_CELLS_PER_SECOND + 1;
        let vx = i64::from(stream.below(span).unwrap_or(0)) - i64::from(MAX_DRIFT_CELLS_PER_SECOND);
        let vy = i64::from(stream.below(span).unwrap_or(0)) - i64::from(MAX_DRIFT_CELLS_PER_SECOND);
        let glyph = lookup.glyphs[stream.below(glyph_count).unwrap_or(0) as usize];
        // Position in cells: start + velocity * age (age in microseconds, exact integer math).
        let age = i128::try_from(age_us).unwrap_or(0);
        let dx = i64::try_from(i128::from(vx) * age / 1_000_000).unwrap_or(0);
        let dy = i64::try_from(i128::from(vy) * age / 1_000_000).unwrap_or(0);
        // Linear fade: alpha * (1 - age / life) in Q8.
        let remaining = life_us - age_us.min(life_us);
        let fade = u128::from(config.alpha_q8) * remaining / life_us;
        out.push(OverlayParticle {
            index: k as u64,
            x: x0 + dx,
            y: y0 + dy,
            glyph,
            opacity_q8: u16::try_from(fade).unwrap_or(0),
        });
    }
    out
}

/// Applies the overlay at `time_ms` under `global_cap` (the scene particle cap or the remaining
/// global budget shared by every overlapping effect). Identity configs and reduced motion return
/// the input unchanged without allocating a pool. Non-identity configs are checked against
/// `budget` before the output or pool is allocated.
pub fn apply_particle_overlay(
    input: &CharFrame,
    lookup: &ParticleOverlayLookup,
    table: &GlyphTable,
    time_ms: u64,
    global_cap: u32,
    reduced_motion: bool,
    budget: Budget,
) -> Result<CharFrame, Error> {
    if !lookup.is_current_for(table) {
        return Err(Error::Malformed(MalformedReason::GlyphTableMismatch));
    }
    let config = lookup.config;
    if reduced_motion || config.is_identity() || global_cap == 0 {
        return Ok(input.clone());
    }
    let grid = input.grid();
    if config.resource_bytes(grid.cell_count(), global_cap) > budget.max_frame_bytes() {
        return Err(Error::BudgetExceeded(BudgetKind::FrameBytes));
    }
    let columns = i64::from(grid.columns());
    let rows = i64::from(grid.rows());
    let mut out = input.clone();
    for p in live_particles(lookup, grid.columns(), grid.rows(), time_ms, global_cap) {
        if p.opacity_q8 == 0 || p.x < 0 || p.y < 0 || p.x >= columns || p.y >= rows {
            continue;
        }
        let slot = usize::try_from(p.y * columns + p.x).map_err(|_| Error::SizeOverflow)?;
        let overlay = CharCell {
            ch: p.glyph,
            fg: [255, 255, 255, 255],
            bg: [0, 0, 0, 0],
        };
        out.cells_mut()[slot] = composite_cell(
            out.cells()[slot],
            overlay,
            CompositeMode::Over,
            p.opacity_q8,
        );
    }
    Ok(out)
}
