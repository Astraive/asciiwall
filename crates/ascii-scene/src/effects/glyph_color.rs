//! `glyph-color`: a unary, character-space foreground tint.
//!
//! The operator runs at the character-effect stage (after generators/sources, in graph order) and
//! is shared by wallpaper, preview and deterministic bake because it is a pure function of the
//! input frame and its validated configuration. It is not a post-raster color filter.
//!
//! Blend rule (documented reference): for every non-blank cell the foreground RGB channels move
//! toward the tint RGB by `strength * tint_alpha` in Q8 fixed point, rounding half up:
//! `out = (in * (256 - w) + tint * w + 128) >> 8`. Glyph identity (`ch`), foreground alpha and the
//! whole background are preserved. Blank cells are untouched. Strength 0 (or a fully transparent
//! tint) is the exact identity.

use ascii_core::{Error, MalformedReason};

use crate::nodes::{CharFrame, parse_color};

/// Logical scratch bytes per cell: the output frame is the only allocation (no history, no
/// offscreen target). Matches the `CharCell` record footprint (4 scalar + 4 fg + 4 bg).
pub const GLYPH_COLOR_BYTES_PER_CELL: u64 = 12;

/// Static descriptor for registry/node-descriptor consumers (no CFG metadata ownership).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlyphColorDescriptor {
    pub node_id: &'static str,
    pub input_slots: u8,
    pub stage: &'static str,
    pub color_format: &'static str,
    pub strength_min: f64,
    pub strength_max: f64,
    pub bytes_per_cell: u64,
    pub allocates_history: bool,
    pub allocates_offscreen_target: bool,
}

pub const GLYPH_COLOR_DESCRIPTOR: GlyphColorDescriptor = GlyphColorDescriptor {
    node_id: "glyph-color",
    input_slots: 1,
    stage: "character-effect",
    color_format: "#RRGGBBAA",
    strength_min: 0.0,
    strength_max: 1.0,
    bytes_per_cell: GLYPH_COLOR_BYTES_PER_CELL,
    allocates_history: false,
    allocates_offscreen_target: false,
};

/// Safe preset with reset/tooltip text.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlyphColorPresetDescriptor {
    pub id: &'static str,
    pub color: &'static str,
    pub strength: f64,
    pub tooltip: &'static str,
}

pub const GLYPH_COLOR_PRESETS: [GlyphColorPresetDescriptor; 3] = [
    GlyphColorPresetDescriptor {
        id: "neutral",
        color: "#ffffffff",
        strength: 0.0,
        tooltip: "No tint; output equals input (reset value).",
    },
    GlyphColorPresetDescriptor {
        id: "soft-tint",
        color: "#66ccffff",
        strength: 0.25,
        tooltip: "Gently pulls glyph color toward light blue.",
    },
    GlyphColorPresetDescriptor {
        id: "full-tint",
        color: "#66ccffff",
        strength: 1.0,
        tooltip: "Replaces glyph color with the tint.",
    },
];

/// Validated glyph-color configuration. Construct only through [`GlyphColorConfig::parse`] or
/// [`GlyphColorConfig::from_preset`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GlyphColorConfig {
    color: [u8; 4],
    strength_q8: u16,
}

impl GlyphColorConfig {
    /// Validates `#RRGGBBAA` and a finite `strength` in `0..=1` before anything is allocated.
    pub fn parse(color: &str, strength: f64) -> Result<Self, Error> {
        if !strength.is_finite() || !(0.0..=1.0).contains(&strength) {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        let color = parse_color(color)?;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let strength_q8 = (strength * 256.0).round() as u16;
        Ok(Self { color, strength_q8 })
    }

    /// Builds the named safe preset, or `None` for an unknown id.
    #[must_use]
    pub fn from_preset(id: &str) -> Option<Self> {
        let preset = GLYPH_COLOR_PRESETS.iter().find(|preset| preset.id == id)?;
        Self::parse(preset.color, preset.strength).ok()
    }

    pub(crate) const fn from_parts(color: [u8; 4], strength_q8: u16) -> Self {
        Self { color, strength_q8 }
    }

    #[must_use]
    pub const fn color(self) -> [u8; 4] {
        self.color
    }

    #[must_use]
    pub const fn strength_q8(self) -> u16 {
        self.strength_q8
    }

    /// Effective Q8 blend weight: `strength * tint_alpha`.
    #[must_use]
    pub const fn weight_q8(self) -> u16 {
        let weight = (self.strength_q8 as u32 * self.color[3] as u32 + 127) / 255;
        if weight > 256 { 256 } else { weight as u16 }
    }

    /// True when the operator leaves every frame unchanged.
    #[must_use]
    pub const fn is_identity(self) -> bool {
        self.weight_q8() == 0
    }

    /// Logical bytes the operator needs for a frame of `cells` cells (0 when identity).
    #[must_use]
    pub const fn resource_bytes(self, cells: u64) -> u64 {
        if self.is_identity() {
            0
        } else {
            cells.saturating_mul(GLYPH_COLOR_BYTES_PER_CELL)
        }
    }
}

fn mix(from: u8, to: u8, weight: u16) -> u8 {
    let weight = u32::from(weight.min(256));
    let value = u32::from(from) * (256 - weight) + u32::from(to) * weight;
    #[allow(clippy::cast_possible_truncation)]
    {
        ((value + 128) >> 8).min(255) as u8
    }
}

/// Applies the tint. Output grid, glyphs, alpha and backgrounds match the input.
#[must_use]
pub fn apply_glyph_color(input: &CharFrame, config: GlyphColorConfig) -> CharFrame {
    let mut out = input.clone();
    let weight = config.weight_q8();
    if weight == 0 {
        return out;
    }
    let tint = config.color();
    for cell in out.cells_mut() {
        if !cell.is_blank() {
            for channel in 0..3 {
                cell.fg[channel] = mix(cell.fg[channel], tint[channel], weight);
            }
        }
    }
    out
}
