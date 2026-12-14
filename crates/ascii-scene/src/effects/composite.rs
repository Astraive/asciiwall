//! Binary `composite` operator: blends an overlay character frame onto a base frame.
//!
//! # Rules (draft v1)
//!
//! Slot 0 is the base and slot 1 the overlay; the order is never swapped, so `over` is
//! noncommutative. Both frames must share one grid and (by the executor's cache scope) one font
//! table, because a cell stores a scalar rather than an atlas index. A different grid is a typed
//! error; cross-font or cross-grid presentation uses render-layer composition (FX-013), never a
//! reinterpretation of foreign glyph indices. No glyph-table union is built and nothing is
//! allocated beyond the single output frame.
//!
//! Colors are sRGBA8 with straight alpha at the frame boundary and premultiplied alpha inside the
//! kernel. Opacity `o` (Q8, `0..=256`) scales the overlay alpha of both its colors. A cell is
//! *blank* when it has no visible glyph and no background coverage; blank overlay cells and
//! `o == 0` leave the base cell untouched, so zero strength is an exact identity.
//!
//! The overlay glyph is *selected* when it is visible (`ch != ' '`, glyph alpha `> 0`) and its
//! opacity-scaled glyph alpha is at least 128/255 (coverage threshold). Glyphs are never mixed.
//!
//! | mode       | background                         | glyph and foreground                                                     |
//! |------------|------------------------------------|--------------------------------------------------------------------------|
//! | `over`     | premultiplied source-over          | selected: overlay glyph, fg source-over base fg; else base glyph and fg   |
//! | `add`      | premultiplied add, clamped to 255  | selected: overlay glyph, fg added to base fg (clamped); else base unchanged|
//! | `multiply` | `base * (1 - a + a * overlay)`     | base glyph always kept; fg multiplied the same way; alpha is the base's   |
//!
//! Multiply is color-only: a transparent base stays transparent, so a multiply of an overlay onto
//! empty space is a no-op. All additive outputs are clamped to the declared `0..=255` range and
//! premultiplied color never exceeds alpha.

use ascii_core::{Error, MalformedReason};
use ascii_package::CompositeMode;

use crate::nodes::{CharCell, CharFrame};

/// Opacity of 1.0 in Q8.
pub const OPACITY_ONE_Q8: u16 = 256;

/// Documented safe preset: mode, opacity, label and tooltip.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CompositePresetDescriptor {
    pub id: &'static str,
    pub label: &'static str,
    pub tooltip: &'static str,
    pub mode: CompositeMode,
    pub opacity: f64,
}

/// Safe presets: `over` at full opacity, subtle `add` at 0.2, `multiply` at 0.5.
pub const COMPOSITE_PRESETS: [CompositePresetDescriptor; 3] = [
    CompositePresetDescriptor {
        id: "over",
        label: "Over",
        tooltip: "Overlay glyphs replace the base where visible; backgrounds blend by alpha.",
        mode: CompositeMode::Over,
        opacity: 1.0,
    },
    CompositePresetDescriptor {
        id: "subtle-add",
        label: "Subtle add",
        tooltip: "Adds the overlay light to the base at 20% strength, clamped to the color range.",
        mode: CompositeMode::Add,
        opacity: 0.2,
    },
    CompositePresetDescriptor {
        id: "multiply",
        label: "Multiply",
        tooltip: "Darkens the base by the overlay colors at 50% strength; glyphs are kept.",
        mode: CompositeMode::Multiply,
        opacity: 0.5,
    },
];

/// Default (reset) preset.
pub const COMPOSITE_RESET: CompositePresetDescriptor = COMPOSITE_PRESETS[0];

fn invalid() -> Error {
    Error::Malformed(MalformedReason::InvalidConfiguration)
}

/// Validates an opacity before any resource is allocated and converts it to Q8.
pub fn opacity_to_q8(opacity: f64) -> Result<u16, Error> {
    if !opacity.is_finite() || !(0.0..=1.0).contains(&opacity) {
        return Err(invalid());
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Ok((opacity * 256.0).round() as u16)
}

type Premul = [u32; 4];

fn premultiply(color: [u8; 4]) -> Premul {
    let alpha = u32::from(color[3]);
    [
        (u32::from(color[0]) * alpha + 127) / 255,
        (u32::from(color[1]) * alpha + 127) / 255,
        (u32::from(color[2]) * alpha + 127) / 255,
        alpha,
    ]
}

fn unpremultiply(color: Premul) -> [u8; 4] {
    let alpha = color[3].min(255);
    if alpha == 0 {
        return [0; 4];
    }
    let channel = |value: u32| -> u8 {
        #[allow(clippy::cast_possible_truncation)]
        {
            ((value.min(alpha) * 255 + alpha / 2) / alpha).min(255) as u8
        }
    };
    #[allow(clippy::cast_possible_truncation)]
    [
        channel(color[0]),
        channel(color[1]),
        channel(color[2]),
        alpha as u8,
    ]
}

fn scale_alpha(color: [u8; 4], opacity_q8: u16) -> [u8; 4] {
    let scaled = (u32::from(color[3]) * u32::from(opacity_q8.min(OPACITY_ONE_Q8)) + 128) >> 8;
    #[allow(clippy::cast_possible_truncation)]
    [color[0], color[1], color[2], scaled.min(255) as u8]
}

fn over_color(base: [u8; 4], over: [u8; 4]) -> [u8; 4] {
    let (b, o) = (premultiply(base), premultiply(over));
    let keep = 255 - o[3];
    let mut out = [0; 4];
    for channel in 0..4 {
        out[channel] = o[channel] + (b[channel] * keep + 127) / 255;
    }
    unpremultiply(out)
}

fn add_color(base: [u8; 4], over: [u8; 4]) -> [u8; 4] {
    let (b, o) = (premultiply(base), premultiply(over));
    let alpha = (b[3] + o[3]).min(255);
    let mut out = [0; 4];
    for channel in 0..3 {
        out[channel] = (b[channel] + o[channel]).min(alpha);
    }
    out[3] = alpha;
    unpremultiply(out)
}

/// `base * (1 - a + a * overlay)` per channel; the alpha of the base is preserved.
fn multiply_color(base: [u8; 4], over: [u8; 4], opacity_q8: u16) -> [u8; 4] {
    let a = u32::from(scale_alpha(over, opacity_q8)[3]);
    let mut out = base;
    for channel in 0..3 {
        let factor = (255 - a) * 255 + a * u32::from(over[channel]);
        #[allow(clippy::cast_possible_truncation)]
        {
            out[channel] = ((u32::from(base[channel]) * factor + 32_512) / 65_025).min(255) as u8;
        }
    }
    out
}

const fn glyph_visible(cell: &CharCell) -> bool {
    cell.ch != ' ' && cell.fg[3] > 0
}

const fn is_blank(cell: &CharCell) -> bool {
    !glyph_visible(cell) && cell.bg[3] == 0
}

/// Minimum opacity-scaled glyph alpha (of 255) for the overlay glyph to replace the base glyph.
pub const GLYPH_COVERAGE_THRESHOLD: u8 = 128;

fn glyph_selected(over: &CharCell, opacity_q8: u16) -> bool {
    glyph_visible(over) && scale_alpha(over.fg, opacity_q8)[3] >= GLYPH_COVERAGE_THRESHOLD
}

/// Composites one cell pair. Pure and total; `opacity_q8` is clamped to `0..=256`.
#[must_use]
pub fn composite_cell(
    base: CharCell,
    over: CharCell,
    mode: CompositeMode,
    opacity_q8: u16,
) -> CharCell {
    if opacity_q8 == 0 || is_blank(&over) {
        return base;
    }
    let bg_over = scale_alpha(over.bg, opacity_q8);
    let fg_over = scale_alpha(over.fg, opacity_q8);
    let selected = glyph_selected(&over, opacity_q8);
    match mode {
        CompositeMode::Over => CharCell {
            ch: if selected { over.ch } else { base.ch },
            fg: if selected {
                over_color(base.fg, fg_over)
            } else {
                base.fg
            },
            bg: over_color(base.bg, bg_over),
        },
        CompositeMode::Add => CharCell {
            ch: if selected { over.ch } else { base.ch },
            fg: if selected {
                add_color(base.fg, fg_over)
            } else {
                base.fg
            },
            bg: add_color(base.bg, bg_over),
        },
        CompositeMode::Multiply => CharCell {
            ch: base.ch,
            fg: multiply_color(base.fg, over.fg, opacity_q8),
            bg: multiply_color(base.bg, over.bg, opacity_q8),
        },
    }
}

/// Composites `overlay` (slot 1) onto `base` (slot 0).
///
/// Mismatched grids are a typed error; the output is a single frame of the shared grid.
pub fn composite_frames(
    base: &CharFrame,
    overlay: &CharFrame,
    mode: CompositeMode,
    opacity_q8: u16,
) -> Result<CharFrame, Error> {
    if base.grid() != overlay.grid() {
        return Err(invalid());
    }
    let mut out = base.clone();
    if opacity_q8 == 0 {
        return Ok(out);
    }
    for (cell, over) in out.cells_mut().iter_mut().zip(overlay.cells()) {
        *cell = composite_cell(*cell, *over, mode, opacity_q8);
    }
    Ok(out)
}
