//! `vignette`: a bounded, pixel-space radial edge shading operator.
//!
//! This is a pixel-space stage (it runs after character rasterization, never inside the draft-v1
//! character-frame graph) and is a pure function of the straight sRGBA8 raster and its validated
//! configuration, so wallpaper, preview and deterministic bake share it. Pass order: it runs after
//! glyph raster/compositing and before presentation-only passes, in graph order.
//!
//! Reference rule: the distance of a pixel center from the raster center is divided by the center
//! to corner distance, so coordinates are aspect-aware (circular in pixels, corners at 1) and the
//! falloff is symmetric about both axes. `falloff = smoothstep(INNER_RADIUS, 1, d)`; RGB channels
//! are multiplied by `1 - strength * falloff` in Q8 fixed point (round half up). Alpha is never
//! changed and no palette data is touched. Strength 0 is the exact identity.

use ascii_core::{BudgetKind, Error, MalformedReason};

/// Bytes per pixel of the straight sRGBA8 raster.
pub const VIGNETTE_BYTES_PER_PIXEL: u64 = 4;
/// Largest accepted raster edge in pixels (rejects extreme aspect ratios before allocation).
pub const MAX_VIGNETTE_DIMENSION: u32 = 16_384;
/// Largest accepted raster area (8K UHD); the declared maximum budget of the operator.
pub const MAX_VIGNETTE_PIXELS: u64 = 33_177_600;
/// Normalized radius inside which no shading is applied.
pub const VIGNETTE_INNER_RADIUS: f64 = 0.5;
/// Gentle preset strength.
pub const VIGNETTE_GENTLE_STRENGTH: f64 = 0.15;

/// Static descriptor for registry/node-descriptor consumers (no CFG metadata ownership).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VignetteDescriptor {
    pub operator_id: &'static str,
    pub setting_key: &'static str,
    pub stage: &'static str,
    pub color_format: &'static str,
    pub strength_min: f64,
    pub strength_max: f64,
    pub max_pixels: u64,
    pub bytes_per_pixel: u64,
    pub allocates_history: bool,
    pub allocates_offscreen_target: bool,
}

pub const VIGNETTE_DESCRIPTOR: VignetteDescriptor = VignetteDescriptor {
    operator_id: "vignette",
    setting_key: "effects.vignette",
    stage: "pixel-effect",
    color_format: "straight sRGBA8",
    strength_min: 0.0,
    strength_max: 1.0,
    max_pixels: MAX_VIGNETTE_PIXELS,
    bytes_per_pixel: VIGNETTE_BYTES_PER_PIXEL,
    allocates_history: false,
    allocates_offscreen_target: false,
};

/// Safe preset with reset/tooltip text.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VignettePresetDescriptor {
    pub id: &'static str,
    pub strength: f64,
    pub tooltip: &'static str,
}

pub const VIGNETTE_PRESETS: [VignettePresetDescriptor; 2] = [
    VignettePresetDescriptor {
        id: "off",
        strength: 0.0,
        tooltip: "No edge shading; output equals input (reset value).",
    },
    VignettePresetDescriptor {
        id: "gentle",
        strength: VIGNETTE_GENTLE_STRENGTH,
        tooltip: "Subtly darkens the edges and corners.",
    },
];

/// Validated vignette configuration. Construct only through [`VignetteConfig::parse`] or
/// [`VignetteConfig::from_preset`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct VignetteConfig {
    strength_q16: u32,
}

impl VignetteConfig {
    /// Validates a finite `strength` in `0..=1` before anything is allocated.
    pub fn parse(strength: f64) -> Result<Self, Error> {
        if !strength.is_finite() || !(0.0..=1.0).contains(&strength) {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let strength_q16 = (strength * 65_536.0).round() as u32;
        Ok(Self { strength_q16 })
    }

    /// Builds the named safe preset, or `None` for an unknown id.
    #[must_use]
    pub fn from_preset(id: &str) -> Option<Self> {
        let preset = VIGNETTE_PRESETS.iter().find(|preset| preset.id == id)?;
        Self::parse(preset.strength).ok()
    }

    /// Strength in Q16 fixed point (`0..=65536`).
    #[must_use]
    pub const fn strength_q16(self) -> u32 {
        self.strength_q16
    }

    /// True when the operator leaves every raster unchanged.
    #[must_use]
    pub const fn is_identity(self) -> bool {
        self.strength_q16 == 0
    }

    /// Logical extra bytes needed beyond the caller's raster for the in-place operator: always 0
    /// (no history, no offscreen target).
    #[must_use]
    pub const fn scratch_bytes(self, _pixels: u64) -> u64 {
        0
    }

    /// Logical bytes of the copying variant's output raster (0 when identity: input is returned
    /// as-is by the in-place API).
    #[must_use]
    pub const fn resource_bytes(self, pixels: u64) -> u64 {
        if self.is_identity() {
            0
        } else {
            pixels.saturating_mul(VIGNETTE_BYTES_PER_PIXEL)
        }
    }
}

/// Checks dimensions and the buffer length; returns the pixel count.
fn validate(width: u32, height: u32, len: usize) -> Result<u64, Error> {
    if width == 0 || height == 0 {
        return Err(Error::Malformed(MalformedReason::EmptyDimensions));
    }
    if width > MAX_VIGNETTE_DIMENSION || height > MAX_VIGNETTE_DIMENSION {
        return Err(Error::BudgetExceeded(BudgetKind::WorkUnits));
    }
    let pixels = u64::from(width) * u64::from(height);
    if pixels > MAX_VIGNETTE_PIXELS {
        return Err(Error::BudgetExceeded(BudgetKind::WorkUnits));
    }
    if u64::try_from(len).ok() != Some(pixels * VIGNETTE_BYTES_PER_PIXEL) {
        return Err(Error::Malformed(MalformedReason::RasterBackingTooShort));
    }
    Ok(pixels)
}

/// Q8 shading weight (`0..=256`) for a normalized distance `d >= 0`.
fn weight_q8(distance: f64, strength: f64) -> u32 {
    let t = ((distance - VIGNETTE_INNER_RADIUS) / (1.0 - VIGNETTE_INNER_RADIUS)).clamp(0.0, 1.0);
    let falloff = t * t * (3.0 - 2.0 * t);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    {
        ((strength * falloff * 256.0).round().clamp(0.0, 256.0)) as u32
    }
}

/// Darkens `rgba` (tightly packed straight sRGBA8, `width * height * 4` bytes) in place. Zero
/// strength returns before touching the buffer. Allocates nothing.
pub fn apply_vignette_in_place(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    config: VignetteConfig,
) -> Result<(), Error> {
    validate(width, height, rgba.len())?;
    if config.is_identity() {
        return Ok(());
    }
    let strength = f64::from(config.strength_q16()) / 65_536.0;
    let half_w = f64::from(width) / 2.0;
    let half_h = f64::from(height) / 2.0;
    let inv_corner = 1.0 / (half_w * half_w + half_h * half_h).sqrt();
    let columns = usize::try_from(width).map_err(|_| Error::SizeOverflow)?;
    // Per-column dx^2 is reused for every row; rows are symmetric so this stays deterministic.
    let mut dx2 = Vec::new();
    dx2.try_reserve_exact(columns)
        .map_err(|_| Error::AllocationFailed)?;
    for x in 0..width {
        let dx = (f64::from(x) + 0.5 - half_w) * inv_corner;
        dx2.push(dx * dx);
    }
    for (y, row) in rgba.chunks_exact_mut(columns * 4).enumerate() {
        #[allow(clippy::cast_precision_loss)]
        let dy = ((y as f64) + 0.5 - half_h) * inv_corner;
        let dy2 = dy * dy;
        for (pixel, dx2) in row.as_chunks_mut::<4>().0.iter_mut().zip(&dx2) {
            let weight = weight_q8(((dx2 + dy2).sqrt()).min(2.0), strength);
            if weight != 0 {
                for channel in &mut pixel[..3] {
                    let kept = 256 - weight;
                    #[allow(clippy::cast_possible_truncation)]
                    {
                        *channel = ((u32::from(*channel) * kept + 128) >> 8).min(255) as u8;
                    }
                }
            }
        }
    }
    Ok(())
}

/// Copying variant: returns the shaded raster. Identity returns an unmodified copy.
pub fn apply_vignette(
    rgba: &[u8],
    width: u32,
    height: u32,
    config: VignetteConfig,
) -> Result<Vec<u8>, Error> {
    validate(width, height, rgba.len())?;
    let mut out = Vec::new();
    out.try_reserve_exact(rgba.len())
        .map_err(|_| Error::AllocationFailed)?;
    out.extend_from_slice(rgba);
    apply_vignette_in_place(&mut out, width, height, config)?;
    Ok(out)
}
