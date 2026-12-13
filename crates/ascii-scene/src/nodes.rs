//! Draft-v1 node operations and the in-memory character-frame model.
//!
//! Every draft-v1 node outputs a character frame. Pixel data never crosses a graph edge: image
//! and video sources embed the shared conversion step behind [`crate::FrameSourceProvider`].

use ascii_core::{Error, GridSize, MalformedReason, is_supported_single_cell_scalar};
use ascii_package::{CompositeMode, Scene, SceneNode};

/// One validated character cell with sRGBA8 colors.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CharCell {
    pub ch: char,
    pub fg: [u8; 4],
    pub bg: [u8; 4],
}

impl CharCell {
    /// Transparent blank cell.
    pub const BLANK: Self = Self {
        ch: ' ',
        fg: [0; 4],
        bg: [0; 4],
    };

    const fn is_blank(self) -> bool {
        (self.ch == ' ' && self.bg[3] == 0) || (self.fg[3] == 0 && self.bg[3] == 0)
    }
}

/// Owned character frame produced by every draft-v1 node.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CharFrame {
    grid: GridSize,
    cells: Vec<CharCell>,
}

impl CharFrame {
    /// Creates a frame, checking the cell count and every scalar against the single-cell contract.
    pub fn try_new(grid: GridSize, cells: Vec<CharCell>) -> Result<Self, Error> {
        if grid.is_empty() {
            return Err(Error::Malformed(MalformedReason::EmptyDimensions));
        }
        if u64::try_from(cells.len()).ok() != Some(grid.cell_count()) {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        if cells
            .iter()
            .any(|cell| !is_supported_single_cell_scalar(cell.ch))
        {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        Ok(Self { grid, cells })
    }

    pub(crate) fn filled(grid: GridSize, cell: CharCell) -> Result<Self, Error> {
        let count = usize::try_from(grid.cell_count()).map_err(|_| Error::SizeOverflow)?;
        let mut cells = Vec::new();
        cells
            .try_reserve_exact(count)
            .map_err(|_| Error::AllocationFailed)?;
        cells.resize(count, cell);
        Ok(Self { grid, cells })
    }

    #[must_use]
    pub const fn grid(&self) -> GridSize {
        self.grid
    }

    #[must_use]
    pub fn cells(&self) -> &[CharCell] {
        &self.cells
    }

    /// Stable FNV-1a hash of the grid and every cell, for determinism comparisons.
    #[must_use]
    pub fn content_hash(&self) -> u64 {
        let mut hash = Fnv::new();
        hash.u32(self.grid.columns());
        hash.u32(self.grid.rows());
        for cell in &self.cells {
            hash.u32(cell.ch as u32);
            hash.bytes(&cell.fg);
            hash.bytes(&cell.bg);
        }
        hash.finish()
    }
}

/// Small deterministic hasher used for cache identity (not a security primitive).
#[derive(Clone, Copy)]
pub(crate) struct Fnv(u64);

impl Fnv {
    pub(crate) const fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
    pub(crate) fn bytes(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 = (self.0 ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    pub(crate) fn u32(&mut self, value: u32) {
        self.bytes(&value.to_le_bytes());
    }
    pub(crate) fn u64(&mut self, value: u64) {
        self.bytes(&value.to_le_bytes());
    }
    pub(crate) fn str(&mut self, value: &str) {
        self.u64(value.len() as u64);
        self.bytes(value.as_bytes());
    }
    pub(crate) const fn finish(self) -> u64 {
        self.0
    }
}

/// Validated draft-v1 operation. Closed: unknown kinds cannot be constructed.
#[derive(Clone, Debug, PartialEq)]
pub enum NodeOp {
    Solid {
        color: [u8; 4],
    },
    GeneratorSource {
        kind: &'static str,
    },
    RasterSource {
        kind: &'static str,
        path: String,
    },
    GlyphColor {
        color: [u8; 4],
        strength_q8: u16,
    },
    /// Reaction node; passes its input through while its capability feed is missing.
    Reaction {
        kind: &'static str,
    },
    Trails {
        decay_q8: u16,
    },
    Composite {
        mode: CompositeMode,
        opacity_q8: u16,
    },
}

fn invalid() -> Error {
    Error::Malformed(MalformedReason::InvalidConfiguration)
}

pub(crate) fn parse_color(text: &str) -> Result<[u8; 4], Error> {
    let digits = text.strip_prefix('#').ok_or_else(invalid)?;
    if digits.len() != 8 || !digits.is_ascii() {
        return Err(invalid());
    }
    let mut out = [0_u8; 4];
    for (index, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&digits[index * 2..index * 2 + 2], 16).map_err(|_| invalid())?;
    }
    Ok(out)
}

fn q8(value: f64) -> Result<u16, Error> {
    if !value.is_finite() || !(0.0..=1.0).contains(&value) {
        return Err(invalid());
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Ok((value * 256.0).round() as u16)
}

pub(crate) fn op_for(node: &SceneNode) -> Result<NodeOp, Error> {
    Ok(match node {
        SceneNode::Solid { params, .. } => NodeOp::Solid {
            color: parse_color(&params.color)?,
        },
        SceneNode::MatrixRain { .. }
        | SceneNode::Starfield { .. }
        | SceneNode::Waves { .. }
        | SceneNode::NoiseField { .. }
        | SceneNode::CubeWireframe { .. }
        | SceneNode::EventHorizon { .. }
        | SceneNode::EventHorizonV2 { .. } => NodeOp::GeneratorSource {
            kind: node.kind_name(),
        },
        SceneNode::ImageSource { params, .. } | SceneNode::VideoSource { params, .. } => {
            NodeOp::RasterSource {
                kind: node.kind_name(),
                path: params.path.clone(),
            }
        }
        SceneNode::GlyphColor { params, .. } => NodeOp::GlyphColor {
            color: parse_color(&params.color)?,
            strength_q8: q8(params.strength)?,
        },
        SceneNode::PointerForce { .. }
        | SceneNode::ClickRipple { .. }
        | SceneNode::WindowAvoid { .. } => NodeOp::Reaction {
            kind: node.kind_name(),
        },
        SceneNode::Trails { params, .. } => NodeOp::Trails {
            decay_q8: q8(params.decay)?,
        },
        SceneNode::Composite { params, .. } => NodeOp::Composite {
            mode: params.mode,
            opacity_q8: q8(params.opacity)?,
        },
    })
}

pub(crate) fn node_id(node: &SceneNode) -> &str {
    match node {
        SceneNode::Solid { id, .. }
        | SceneNode::MatrixRain { id, .. }
        | SceneNode::Starfield { id, .. }
        | SceneNode::Waves { id, .. }
        | SceneNode::NoiseField { id, .. }
        | SceneNode::CubeWireframe { id, .. }
        | SceneNode::ImageSource { id, .. }
        | SceneNode::VideoSource { id, .. }
        | SceneNode::GlyphColor { id, .. }
        | SceneNode::PointerForce { id, .. }
        | SceneNode::ClickRipple { id, .. }
        | SceneNode::WindowAvoid { id, .. }
        | SceneNode::Trails { id, .. }
        | SceneNode::Composite { id, .. }
        | SceneNode::EventHorizon { id, .. }
        | SceneNode::EventHorizonV2 { id, .. } => id,
    }
}

pub(crate) fn scene_node<'a>(scene: &'a Scene, id: &str) -> Option<&'a SceneNode> {
    scene.nodes.iter().find(|node| node_id(node) == id)
}

fn lerp(from: u8, to: u8, weight_q8: u16) -> u8 {
    let weight = i32::from(weight_q8.min(256));
    let value = i32::from(from) * (256 - weight) + i32::from(to) * weight;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    {
        ((value + 128) >> 8).clamp(0, 255) as u8
    }
}

fn lerp_color(from: [u8; 4], to: [u8; 4], weight_q8: u16) -> [u8; 4] {
    [
        lerp(from[0], to[0], weight_q8),
        lerp(from[1], to[1], weight_q8),
        lerp(from[2], to[2], weight_q8),
        lerp(from[3], to[3], weight_q8),
    ]
}

pub(crate) fn glyph_color(input: &CharFrame, color: [u8; 4], strength_q8: u16) -> CharFrame {
    let mut out = input.clone();
    for cell in &mut out.cells {
        if !cell.is_blank() {
            cell.fg = lerp_color(cell.fg, color, strength_q8);
        }
    }
    out
}

/// Blends `input` over the decayed `history`; the result becomes the next history.
pub(crate) fn trails(input: &CharFrame, history: Option<&CharFrame>, decay_q8: u16) -> CharFrame {
    let mut out = input.clone();
    let Some(history) = history.filter(|history| history.grid == input.grid) else {
        return out;
    };
    for (cell, previous) in out.cells.iter_mut().zip(&history.cells) {
        if cell.is_blank() && !previous.is_blank() {
            let alpha = (u32::from(previous.fg[3]) * u32::from(decay_q8) + 128) >> 8;
            if alpha > 0 {
                #[allow(clippy::cast_possible_truncation)]
                let alpha = alpha.min(255) as u8;
                *cell = CharCell {
                    ch: previous.ch,
                    fg: [previous.fg[0], previous.fg[1], previous.fg[2], alpha],
                    bg: previous.bg,
                };
            }
        }
    }
    out
}

/// `base` is slot 0 and `overlay` is slot 1; the order is never swapped.
pub(crate) fn composite(
    base: &CharFrame,
    overlay: &CharFrame,
    mode: CompositeMode,
    opacity_q8: u16,
) -> Result<CharFrame, Error> {
    if base.grid != overlay.grid {
        return Err(invalid());
    }
    let mut out = base.clone();
    for (cell, over) in out.cells.iter_mut().zip(&overlay.cells) {
        if over.is_blank() || opacity_q8 == 0 {
            continue;
        }
        match mode {
            CompositeMode::Over => {
                cell.ch = over.ch;
                cell.fg = lerp_color(cell.fg, over.fg, opacity_q8);
                cell.bg = lerp_color(cell.bg, over.bg, opacity_q8);
            }
            CompositeMode::Add => {
                cell.ch = over.ch;
                for channel in 0..3 {
                    let added = cell.fg[channel].saturating_add(over.fg[channel]);
                    cell.fg[channel] = lerp(cell.fg[channel], added, opacity_q8);
                }
                cell.fg[3] = cell.fg[3].max(over.fg[3]);
            }
            CompositeMode::Multiply => {
                cell.ch = over.ch;
                for channel in 0..3 {
                    let product = ((u16::from(cell.fg[channel]) * u16::from(over.fg[channel])
                        + 127)
                        / 255) as u8;
                    cell.fg[channel] = lerp(cell.fg[channel], product, opacity_q8);
                }
                cell.fg[3] = cell.fg[3].max(over.fg[3]);
            }
        }
    }
    Ok(out)
}

/// Id-free debug text of a node's parameters, so renaming a node does not change cache identity.
pub(crate) fn params_text(node: &SceneNode) -> String {
    match node {
        SceneNode::Solid { params, .. } => format!("{params:?}"),
        SceneNode::MatrixRain { params, .. } => format!("{params:?}"),
        SceneNode::Starfield { params, .. } => format!("{params:?}"),
        SceneNode::Waves { params, .. } => format!("{params:?}"),
        SceneNode::NoiseField { params, .. } => format!("{params:?}"),
        SceneNode::CubeWireframe { params, .. } => format!("{params:?}"),
        SceneNode::ImageSource { params, .. } | SceneNode::VideoSource { params, .. } => {
            format!("{params:?}")
        }
        SceneNode::GlyphColor { params, .. } => format!("{params:?}"),
        SceneNode::PointerForce { params, .. } => format!("{params:?}"),
        SceneNode::ClickRipple { params, .. } => format!("{params:?}"),
        SceneNode::WindowAvoid { params, .. } => format!("{params:?}"),
        SceneNode::Trails { params, .. } => format!("{params:?}"),
        SceneNode::Composite { params, .. } => format!("{params:?}"),
        SceneNode::EventHorizon { params, .. } => format!("{params:?}"),
        SceneNode::EventHorizonV2 { params, .. } => format!("{params:?}"),
    }
}
