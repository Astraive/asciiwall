//! `scanlines`: an optional pixel-space darkening of display rows.
//!
//! This is a post-raster operator (pixel-space stage, after character rasterization and before
//! presentation). It is not a glyph-space effect: it never reads or writes character cells, so
//! cell identity and glyph references are unaffected. It is a pure function of the RGBA8 buffer,
//! the validated configuration and the display-row geometry, so wallpaper, preview and
//! deterministic bake share it.
//!
//! Line spacing (documented): the line pitch is `max(2, round(2 * dpi_scale))` display pixels
//! (2 px at 100% scale). The last `pitch / 2` rows of each pitch period are darkened, selected by
//! the absolute display row `origin_y + y`, so tiles and resizes keep the same phase.
//!
//! Darkening rule: `out = (in * (256 - w) + 128) >> 8` on RGB with `w = round(strength * 256)`
//! (`w <= 128`). Alpha is preserved. Strength 0 or disabled is the exact identity. The operator
//! works in place: no history and no offscreen target are allocated.

use ascii_core::{Error, MalformedReason};

/// Maximum supported strength.
pub const SCANLINES_MAX_STRENGTH: f64 = 0.5;
/// Largest accepted DPI scale in percent (800%) so pitch arithmetic stays bounded.
pub const SCANLINES_MAX_DPI_SCALE_PERCENT: u32 = 800;

/// Static descriptor for registry/node-descriptor consumers (no CFG metadata ownership).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScanlinesDescriptor {
    pub node_id: &'static str,
    pub stage: &'static str,
    pub strength_min: f64,
    pub strength_max: f64,
    pub default_enabled: bool,
    pub default_strength: f64,
    pub extra_bytes: u64,
    pub allocates_history: bool,
    pub allocates_offscreen_target: bool,
}

pub const SCANLINES_DESCRIPTOR: ScanlinesDescriptor = ScanlinesDescriptor {
    node_id: "scanlines",
    stage: "pixel-effect",
    strength_min: 0.0,
    strength_max: SCANLINES_MAX_STRENGTH,
    default_enabled: false,
    default_strength: 0.1,
    extra_bytes: 0,
    allocates_history: false,
    allocates_offscreen_target: false,
};

/// Safe preset with reset/tooltip text.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScanlinesPresetDescriptor {
    pub id: &'static str,
    pub enabled: bool,
    pub strength: f64,
    pub tooltip: &'static str,
}

pub const SCANLINES_PRESETS: [ScanlinesPresetDescriptor; 2] = [
    ScanlinesPresetDescriptor {
        id: "off",
        enabled: false,
        strength: 0.1,
        tooltip: "Scanlines disabled; output equals input (reset value).",
    },
    ScanlinesPresetDescriptor {
        id: "subtle",
        enabled: true,
        strength: 0.1,
        tooltip: "Faint darkening of every other display row.",
    },
];

/// Validated scanlines configuration. Construct only through [`ScanlinesConfig::parse`] or
/// [`ScanlinesConfig::from_preset`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ScanlinesConfig {
    enabled: bool,
    weight_q8: u16,
}

impl ScanlinesConfig {
    /// Validates a finite `strength` in `0..=0.5` before anything is touched.
    pub fn parse(enabled: bool, strength: f64) -> Result<Self, Error> {
        if !strength.is_finite() || !(0.0..=SCANLINES_MAX_STRENGTH).contains(&strength) {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let weight_q8 = (strength * 256.0).round() as u16;
        Ok(Self { enabled, weight_q8 })
    }

    /// Builds the named safe preset, or `None` for an unknown id.
    #[must_use]
    pub fn from_preset(id: &str) -> Option<Self> {
        let preset = SCANLINES_PRESETS.iter().find(|preset| preset.id == id)?;
        Self::parse(preset.enabled, preset.strength).ok()
    }

    #[must_use]
    pub const fn enabled(self) -> bool {
        self.enabled
    }

    /// Darkening weight in Q8 (`0..=128`).
    #[must_use]
    pub const fn weight_q8(self) -> u16 {
        self.weight_q8
    }

    /// True when the operator leaves every buffer unchanged.
    #[must_use]
    pub const fn is_identity(self) -> bool {
        !self.enabled || self.weight_q8 == 0
    }

    /// Extra logical bytes needed beyond the pixel buffer itself: always 0 (in place).
    #[must_use]
    pub const fn resource_bytes(self, _pixels: u64) -> u64 {
        0
    }

    /// Line pitch in display pixels for a DPI scale given in percent (100 = 1x).
    pub fn line_pitch(dpi_scale_percent: u32) -> Result<u32, Error> {
        if dpi_scale_percent == 0 || dpi_scale_percent > SCANLINES_MAX_DPI_SCALE_PERCENT {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        Ok(((dpi_scale_percent * 2 + 50) / 100).max(2))
    }
}

/// Darkens scanline rows of a tightly packed RGBA8 buffer in place.
///
/// `origin_y` is the absolute display row of the buffer's first row (for tiles). Zero-size
/// targets are a successful no-op. Dimensions, length and scale are validated before any write.
pub fn apply_scanlines(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    origin_y: u32,
    dpi_scale_percent: u32,
    config: ScanlinesConfig,
) -> Result<(), Error> {
    let pitch = ScanlinesConfig::line_pitch(dpi_scale_percent)?;
    let expected = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or(Error::SizeOverflow)?;
    if expected != rgba.len() as u64 {
        return Err(Error::Malformed(MalformedReason::RasterBackingTooShort));
    }
    if expected == 0 || config.is_identity() {
        return Ok(());
    }
    let keep = 256 - u32::from(config.weight_q8);
    let band_start = pitch - pitch / 2;
    let row_bytes = width as usize * 4;
    for (y, row) in rgba.chunks_exact_mut(row_bytes).enumerate() {
        let display_row = u64::from(origin_y) + y as u64;
        if display_row % u64::from(pitch) < u64::from(band_start) {
            continue;
        }
        for pixel in row.as_chunks_mut::<4>().0 {
            for channel in &mut pixel[..3] {
                #[allow(clippy::cast_possible_truncation)]
                {
                    *channel = ((u32::from(*channel) * keep + 128) >> 8) as u8;
                }
            }
        }
    }
    Ok(())
}
