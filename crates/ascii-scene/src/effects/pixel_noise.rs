//! `pixel-noise`: optional seeded, bounded grain applied to cell colors.
//!
//! The operator runs at the character-effect stage (after generators/sources, in graph order) and
//! is a pure function of `(input frame, validated config, timeline time, reduced-motion flag,
//! Budget)`, so wallpaper, preview and deterministic bake produce identical cells.
//!
//! Noise rule (documented reference): the timeline is cut into steps of
//! `1000 / NOISE_STEPS_PER_SECOND` ms (`step = time_ms * 30 / 1000`, independent of frame rate).
//! For each cell, one signed grain value `d` in `-amp..=amp` with `amp = round(strength * 255)`
//! is drawn from a stateless SplitMix64 mix of `(derive_effect_seed(seed, "pixel-noise", "grain"),
//! step, cell index)`. It is added to the R, G and B channels of the foreground (non-blank glyph
//! cells) and of every background whose alpha is non-zero, then clamped to `0..=255`. Glyph
//! identity and alpha are preserved. No shared or scene random stream is advanced: the stream is
//! derived from the independent noise seed only, so other effects are unaffected.
//!
//! Strength 0 (or `enabled == false`) is the exact identity and allocates nothing. Reduced motion
//! pins the step to 0 (a static grain), never changing the saved seed or palette.

use ascii_core::{Budget, BudgetKind, Error, MalformedReason};

use crate::determinism::{RandomStream, derive_effect_seed};
use crate::nodes::CharFrame;

/// Logical bytes per cell: the output frame is the only allocation (no history, no offscreen
/// target). Matches the `CharCell` record footprint.
pub const PIXEL_NOISE_BYTES_PER_CELL: u64 = 12;
/// Maximum strength in milli-units (0.5).
pub const PIXEL_NOISE_MAX_STRENGTH_MILLI: u16 = 500;
/// Grain refresh rate; the noise field is constant within a step.
pub const NOISE_STEPS_PER_SECOND: u64 = 30;

/// Static descriptor for registry/node-descriptor consumers (no CFG metadata ownership).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PixelNoiseDescriptor {
    pub effect_id: &'static str,
    pub stage: &'static str,
    pub is_graph_node: bool,
    pub strength_min: f64,
    pub strength_max: f64,
    pub default_strength: f64,
    pub steps_per_second: u64,
    pub bytes_per_cell: u64,
    pub allocates_history: bool,
    pub allocates_offscreen_target: bool,
    pub screenshots_disable_by_default: bool,
}

pub const PIXEL_NOISE_DESCRIPTOR: PixelNoiseDescriptor = PixelNoiseDescriptor {
    effect_id: "pixel-noise",
    stage: "character-effect",
    is_graph_node: false,
    strength_min: 0.0,
    strength_max: 0.5,
    default_strength: 0.0,
    steps_per_second: NOISE_STEPS_PER_SECOND,
    bytes_per_cell: PIXEL_NOISE_BYTES_PER_CELL,
    allocates_history: false,
    allocates_offscreen_target: false,
    screenshots_disable_by_default: true,
};

/// Safe preset with reset/tooltip text.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PixelNoisePresetDescriptor {
    pub id: &'static str,
    pub enabled: bool,
    pub strength: f64,
    pub tooltip: &'static str,
}

pub const PIXEL_NOISE_PRESETS: [PixelNoisePresetDescriptor; 3] = [
    PixelNoisePresetDescriptor {
        id: "off",
        enabled: false,
        strength: 0.0,
        tooltip: "No noise; output equals input (reset value, used for deterministic screenshots).",
    },
    PixelNoisePresetDescriptor {
        id: "subtle-grain",
        enabled: true,
        strength: 0.05,
        tooltip: "Subtle film grain: strength 0.05.",
    },
    PixelNoisePresetDescriptor {
        id: "maximum",
        enabled: true,
        strength: 0.5,
        tooltip: "Upper bound: strength 0.5, colors stay clamped.",
    },
];

/// Validated pixel-noise configuration. Construct only through [`PixelNoiseConfig::parse`] or
/// [`PixelNoiseConfig::from_preset`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PixelNoiseConfig {
    enabled: bool,
    strength_milli: u16,
    seed: u32,
}

impl PixelNoiseConfig {
    /// Validates every value before anything is allocated. `seed` is independent of the scene
    /// seed and palette.
    pub fn parse(enabled: bool, strength: f64, seed: u32) -> Result<Self, Error> {
        if !strength.is_finite() || !(0.0..=0.5).contains(&strength) {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let strength_milli = (strength * 1000.0).round() as u16;
        Ok(Self {
            enabled,
            strength_milli: strength_milli.min(PIXEL_NOISE_MAX_STRENGTH_MILLI),
            seed,
        })
    }

    /// Builds the named safe preset with the given seed, or `None` for an unknown id.
    #[must_use]
    pub fn from_preset(id: &str, seed: u32) -> Option<Self> {
        let preset = PIXEL_NOISE_PRESETS.iter().find(|preset| preset.id == id)?;
        Self::parse(preset.enabled, preset.strength, seed).ok()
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
    pub const fn seed(self) -> u32 {
        self.seed
    }

    /// Maximum absolute per-channel delta: `round(strength * 255)`.
    #[must_use]
    pub const fn amplitude(self) -> u32 {
        (self.strength_milli as u32 * 255 + 500) / 1000
    }

    /// True when the operator leaves every frame unchanged regardless of time.
    #[must_use]
    pub const fn is_identity(self) -> bool {
        !self.enabled || self.amplitude() == 0
    }

    /// Logical bytes needed for a frame of `cells` cells (0 when identity).
    #[must_use]
    pub const fn resource_bytes(self, cells: u64) -> u64 {
        if self.is_identity() {
            0
        } else {
            cells.saturating_mul(PIXEL_NOISE_BYTES_PER_CELL)
        }
    }
}

/// Noise parameters recorded alongside a screenshot that explicitly requested noise.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NoiseRecord {
    pub seed: u32,
    pub time_ms: u64,
    pub strength_milli: u16,
}

/// Outcome of the screenshot noise policy.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ScreenshotNoise {
    /// Config to render the screenshot with (disabled unless noise was explicitly requested).
    pub config: PixelNoiseConfig,
    /// Seed/time/strength actually used, present only when noise is applied.
    pub record: Option<NoiseRecord>,
}

/// Screenshot policy: noise is disabled unless `requested` is true; when requested and the config
/// is non-identity, the chosen seed, time and strength are returned for the capture record.
#[must_use]
pub fn screenshot_noise(
    config: PixelNoiseConfig,
    requested: bool,
    time_ms: u64,
) -> ScreenshotNoise {
    if requested && !config.is_identity() {
        ScreenshotNoise {
            config,
            record: Some(NoiseRecord {
                seed: config.seed,
                time_ms,
                strength_milli: config.strength_milli,
            }),
        }
    } else {
        ScreenshotNoise {
            config: PixelNoiseConfig {
                enabled: false,
                ..config
            },
            record: None,
        }
    }
}

/// Timeline step for `time_ms` (frame-rate independent). Reduced motion pins it to 0.
#[must_use]
pub const fn noise_step(time_ms: u64, reduced_motion: bool) -> u64 {
    if reduced_motion {
        0
    } else {
        time_ms / 1000 * NOISE_STEPS_PER_SECOND + time_ms % 1000 * NOISE_STEPS_PER_SECOND / 1000
    }
}

fn grain(base: u64, step: u64, index: u64, amplitude: u32) -> i32 {
    let mix = base
        ^ step.wrapping_add(1).wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ index.wrapping_add(1).wrapping_mul(0xD1B5_4A32_D192_ED03);
    let span = u64::from(amplitude) * 2 + 1;
    let draw = RandomStream::new(mix).next_u64() % span;
    #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
    {
        draw as i32 - amplitude as i32
    }
}

fn shift(channel: u8, delta: i32) -> u8 {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    {
        (i32::from(channel) + delta).clamp(0, 255) as u8
    }
}

/// Applies the noise at `time_ms`. Disabled/zero-strength configs return the input unchanged
/// without a budget check; others are checked against `budget` before the output is allocated.
pub fn apply_pixel_noise(
    input: &CharFrame,
    config: PixelNoiseConfig,
    time_ms: u64,
    reduced_motion: bool,
    budget: Budget,
) -> Result<CharFrame, Error> {
    if config.is_identity() {
        return Ok(input.clone());
    }
    let cells = input.grid().cell_count();
    if config.resource_bytes(cells) > budget.max_frame_bytes() {
        return Err(Error::BudgetExceeded(BudgetKind::FrameBytes));
    }
    let base = derive_effect_seed(config.seed, "pixel-noise", "grain")?;
    let step = noise_step(time_ms, reduced_motion);
    let amplitude = config.amplitude();
    let mut out = input.clone();
    for (index, cell) in out.cells_mut().iter_mut().enumerate() {
        let delta = grain(base, step, index as u64, amplitude);
        if !cell.is_blank() {
            for value in cell.fg.iter_mut().take(3) {
                *value = shift(*value, delta);
            }
        }
        if cell.bg[3] != 0 {
            for value in cell.bg.iter_mut().take(3) {
                *value = shift(*value, delta);
            }
        }
    }
    Ok(out)
}
