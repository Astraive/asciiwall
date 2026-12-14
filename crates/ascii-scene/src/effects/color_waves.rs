//! `color-waves`: a seeded, bounded character-space foreground palette modulation.
//!
//! Color waves is a first-party operator at the character-effect stage (graph/pass order is the
//! caller's stable order). It is a pure function of `(input frame, validated config, timeline
//! time, reduced-motion flag, Budget)`, so wallpaper, preview and deterministic bake share it. It
//! modulates the foreground color of non-blank cells toward an approved palette; it is not a
//! pixel-space post filter, never changes glyph identity, alpha or backgrounds, and never creates
//! history or an offscreen target.
//!
//! Wave rule (fixed-point, no floating point at apply time, so results are bit-reproducible on
//! every platform): the phase of a cell is a Q16 fraction of a turn
//! `phase = x * frequency / columns + time * speed + seed_offset(seed, y)` (mod 1). A triangle
//! wave of the phase gives a position `0..=256` along the palette (piecewise-linear between
//! entries); the foreground channels move toward that palette color by
//! `amplitude * palette_alpha` using `out = (in * (256 - w) + target * w + 128) >> 8`. Timeline
//! time is the only clock, so equal times give equal colors at any frame rate. Amplitude 0 is the
//! exact identity and speed 0 gives a time-invariant result.

use ascii_core::{Budget, BudgetKind, Error, MalformedReason};

use crate::determinism::derive_effect_seed;
use crate::nodes::{CharFrame, parse_color};

/// Logical bytes per cell for the output frame (no history, no offscreen target).
pub const COLOR_WAVES_BYTES_PER_CELL: u64 = 12;
/// Maximum number of palette entries.
pub const MAX_PALETTE_COLORS: usize = 16;
/// Maximum frequency (turns across the grid width).
pub const COLOR_WAVES_MAX_FREQUENCY: f64 = 20.0;
/// Maximum speed (turns per second).
pub const COLOR_WAVES_MAX_SPEED: f64 = 10.0;

const TURN: u64 = 65_536;

/// Static descriptor for registry/node-descriptor consumers (no CFG metadata ownership).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ColorWavesDescriptor {
    pub effect_id: &'static str,
    pub stage: &'static str,
    pub is_pixel_filter: bool,
    pub amplitude_min: f64,
    pub amplitude_max: f64,
    pub amplitude_default: f64,
    pub frequency_min: f64,
    pub frequency_max: f64,
    pub frequency_default: f64,
    pub speed_min: f64,
    pub speed_max: f64,
    pub speed_default: f64,
    pub max_palette_colors: usize,
    pub bytes_per_cell: u64,
    pub allocates_history: bool,
    pub allocates_offscreen_target: bool,
}

pub const COLOR_WAVES_DESCRIPTOR: ColorWavesDescriptor = ColorWavesDescriptor {
    effect_id: "color-waves",
    stage: "character-effect",
    is_pixel_filter: false,
    amplitude_min: 0.0,
    amplitude_max: 1.0,
    amplitude_default: 0.0,
    frequency_min: 0.0,
    frequency_max: COLOR_WAVES_MAX_FREQUENCY,
    frequency_default: 1.0,
    speed_min: 0.0,
    speed_max: COLOR_WAVES_MAX_SPEED,
    speed_default: 0.5,
    max_palette_colors: MAX_PALETTE_COLORS,
    bytes_per_cell: COLOR_WAVES_BYTES_PER_CELL,
    allocates_history: false,
    allocates_offscreen_target: false,
};

/// Safe preset with reset/tooltip text.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ColorWavesPresetDescriptor {
    pub id: &'static str,
    pub amplitude: f64,
    pub frequency: f64,
    pub speed: f64,
    pub tooltip: &'static str,
}

pub const COLOR_WAVES_PRESETS: [ColorWavesPresetDescriptor; 3] = [
    ColorWavesPresetDescriptor {
        id: "identity",
        amplitude: 0.0,
        frequency: 1.0,
        speed: 0.5,
        tooltip: "No color modulation (reset value); output equals input.",
    },
    ColorWavesPresetDescriptor {
        id: "gentle",
        amplitude: 0.1,
        frequency: 1.0,
        speed: 0.25,
        tooltip: "Slow, low-contrast palette drift across the grid.",
    },
    ColorWavesPresetDescriptor {
        id: "reduced-motion",
        amplitude: 0.1,
        frequency: 1.0,
        speed: 0.0,
        tooltip: "Same gentle palette bands, frozen in time (no animation).",
    },
];

/// Validated color-waves configuration. Construct only through [`ColorWavesConfig::parse`] or
/// [`ColorWavesConfig::from_preset`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ColorWavesConfig {
    amplitude_q8: u16,
    frequency_milli: u32,
    speed_milli: u32,
    seed: u32,
    palette: Vec<[u8; 4]>,
}

fn invalid() -> Error {
    Error::Malformed(MalformedReason::InvalidConfiguration)
}

impl ColorWavesConfig {
    /// Validates every value before the output is allocated. `palette` entries are `#RRGGBBAA`
    /// (1..=16 entries); `seed` is independent of the palette and never adaptive.
    pub fn parse(
        amplitude: f64,
        frequency: f64,
        speed: f64,
        palette: &[&str],
        seed: u32,
    ) -> Result<Self, Error> {
        if !amplitude.is_finite()
            || !(0.0..=1.0).contains(&amplitude)
            || !frequency.is_finite()
            || !(0.0..=COLOR_WAVES_MAX_FREQUENCY).contains(&frequency)
            || !speed.is_finite()
            || !(0.0..=COLOR_WAVES_MAX_SPEED).contains(&speed)
            || palette.is_empty()
            || palette.len() > MAX_PALETTE_COLORS
        {
            return Err(invalid());
        }
        let palette = palette
            .iter()
            .map(|color| parse_color(color))
            .collect::<Result<Vec<_>, _>>()?;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        Ok(Self {
            amplitude_q8: (amplitude * 256.0).round() as u16,
            frequency_milli: (frequency * 1000.0).round() as u32,
            speed_milli: (speed * 1000.0).round() as u32,
            seed,
            palette,
        })
    }

    /// Builds the named safe preset, or `None` for an unknown id or invalid palette.
    #[must_use]
    pub fn from_preset(id: &str, palette: &[&str], seed: u32) -> Option<Self> {
        let preset = COLOR_WAVES_PRESETS.iter().find(|preset| preset.id == id)?;
        Self::parse(
            preset.amplitude,
            preset.frequency,
            preset.speed,
            palette,
            seed,
        )
        .ok()
    }

    #[must_use]
    pub const fn amplitude_q8(&self) -> u16 {
        self.amplitude_q8
    }

    #[must_use]
    pub const fn frequency_milli(&self) -> u32 {
        self.frequency_milli
    }

    #[must_use]
    pub const fn speed_milli(&self) -> u32 {
        self.speed_milli
    }

    #[must_use]
    pub const fn seed(&self) -> u32 {
        self.seed
    }

    #[must_use]
    pub fn palette(&self) -> &[[u8; 4]] {
        &self.palette
    }

    /// True when the operator leaves every frame unchanged regardless of time.
    #[must_use]
    pub fn is_identity(&self) -> bool {
        self.amplitude_q8 == 0 || self.palette.iter().all(|color| color[3] == 0)
    }

    /// Logical bytes needed for a frame of `cells` cells (0 when identity).
    #[must_use]
    pub fn resource_bytes(&self, cells: u64) -> u64 {
        if self.is_identity() {
            0
        } else {
            cells.saturating_mul(COLOR_WAVES_BYTES_PER_CELL)
        }
    }
}

fn mix(from: u8, to: u8, weight: u32) -> u8 {
    let weight = weight.min(256);
    let value = u32::from(from) * (256 - weight) + u32::from(to) * weight;
    #[allow(clippy::cast_possible_truncation)]
    {
        ((value + 128) >> 8).min(255) as u8
    }
}

/// Timeline time used for the phase; reduced motion pins it to 0 so the output is static.
#[must_use]
pub const fn wave_time_ms(time_ms: u64, reduced_motion: bool) -> u64 {
    if reduced_motion { 0 } else { time_ms }
}

/// Q16 triangle wave position `0..=256` for a phase in `0..65536`.
fn triangle_q8(phase: u64) -> u32 {
    let tri = if phase < TURN / 2 {
        phase
    } else {
        TURN - 1 - phase
    };
    // tri in 0..=32767 -> 0..=256 (rounded).
    #[allow(clippy::cast_possible_truncation)]
    {
        ((tri * 256 + 16_383) / 32_767) as u32
    }
}

/// Piecewise-linear palette lookup for `position` in `0..=256`; alpha interpolates too.
fn palette_color(palette: &[[u8; 4]], position: u32) -> [u8; 4] {
    if palette.len() == 1 {
        return palette[0];
    }
    let segments = (palette.len() - 1) as u32;
    let scaled = position * segments; // 0..=256*segments
    let index = (scaled / 256).min(segments - 1) as usize;
    let local = scaled - index as u32 * 256;
    let (a, b) = (palette[index], palette[index + 1]);
    [
        mix(a[0], b[0], local),
        mix(a[1], b[1], local),
        mix(a[2], b[2], local),
        mix(a[3], b[3], local),
    ]
}

fn splitmix(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Applies the color waves. Identity configs return the input unchanged without a budget check.
/// Otherwise the output allocation is checked against `budget` first. Output grid, glyphs, alpha
/// and backgrounds match the input; blank cells are untouched.
pub fn apply_color_waves(
    input: &CharFrame,
    config: &ColorWavesConfig,
    time_ms: u64,
    reduced_motion: bool,
    budget: Budget,
) -> Result<CharFrame, Error> {
    if config.is_identity() {
        return Ok(input.clone());
    }
    let grid = input.grid();
    if config.resource_bytes(grid.cell_count()) > budget.max_frame_bytes() {
        return Err(Error::BudgetExceeded(BudgetKind::FrameBytes));
    }
    let columns = u64::from(grid.columns().max(1));
    let seed = derive_effect_seed(config.seed, "color-waves", "phase")?;
    // Time term in Q16 turns: speed(turns/s) * time(s) mod 1, computed in u128 to avoid overflow.
    let time_phase = (u128::from(config.speed_milli)
        * u128::from(wave_time_ms(time_ms, reduced_motion))
        * u128::from(TURN)
        / 1_000_000)
        % u128::from(TURN);
    let time_phase = time_phase as u64;
    let global = splitmix(seed) % TURN;
    let mut out = input.clone();
    let width = columns as usize;
    for (index, cell) in out.cells_mut().iter_mut().enumerate() {
        if cell.is_blank() {
            continue;
        }
        let (x, y) = ((index % width) as u64, (index / width) as u64);
        // Per-row jitter up to 1/8 turn keeps rows from marching in lockstep, from the seed alone.
        let row =
            splitmix(seed ^ y.wrapping_add(1).wrapping_mul(0x9E37_79B9_7F4A_7C15)) % (TURN / 8);
        let space = x * u64::from(config.frequency_milli) * TURN / (columns * 1000);
        let phase = (space + time_phase + global + row) % TURN;
        let target = palette_color(&config.palette, triangle_q8(phase));
        let weight = (u32::from(config.amplitude_q8) * u32::from(target[3]) + 127) / 255;
        for channel in 0..3 {
            cell.fg[channel] = mix(cell.fg[channel], target[channel], weight);
        }
    }
    Ok(out)
}
