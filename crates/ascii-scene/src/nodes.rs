//! Draft-v1 node operations and the in-memory character-frame model.
//!
//! Every draft-v1 node outputs a character frame. Pixel data never crosses a graph edge: image
//! and video sources embed the shared conversion step behind [`crate::FrameSourceProvider`].

use ascii_core::{Error, GridSize, MalformedReason, is_supported_single_cell_scalar};
use ascii_package::{CompositeMode, Scene, SceneNode};

use crate::effects::trails::TrailConfig;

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

    pub(crate) const fn is_blank(self) -> bool {
        (self.ch == ' ' && self.bg[3] == 0) || (self.fg[3] == 0 && self.bg[3] == 0)
    }
}

/// Owned character frame produced by every draft-v1 node.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CharFrame {
    grid: GridSize,
    pub(crate) cells: Vec<CharCell>,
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

    pub(crate) fn cells_mut(&mut self) -> &mut [CharCell] {
        &mut self.cells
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
    /// Reaction node. It reacts to its approved feed and passes its input through unchanged
    /// while that feed is missing.
    Reaction {
        kind: &'static str,
        config: crate::reaction_nodes::ReactionConfig,
    },
    Trails {
        /// Per-step decay as Q16 fixed point, within `0..=0.99`.
        decay_q16: u32,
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
    crate::effects::composite::opacity_to_q8(value)
}

pub(crate) fn op_for(scene_seed: u32, node: &SceneNode) -> Result<NodeOp, Error> {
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
        | SceneNode::EventHorizonV2 { .. }
        // Scene 1.4 program nodes resolve through the source provider like every generator.
        // Their generators are built by `activate_program_from_scene` (SDK-002); the graph
        // key also hashes the compiled program sections (see `graph::program_sections_key`).
        | SceneNode::ProgramField { .. }
        | SceneNode::ParticleSystem { .. }
        | SceneNode::OverlayLayout { .. } => NodeOp::GeneratorSource {
            kind: node.kind_name(),
        },
        SceneNode::ImageSource { params, .. } | SceneNode::VideoSource { params, .. } => {
            NodeOp::RasterSource {
                kind: node.kind_name(),
                path: params.path.clone(),
            }
        }
        SceneNode::GlyphColor { params, .. } => {
            let config = crate::effects::GlyphColorConfig::parse(&params.color, params.strength)?;
            NodeOp::GlyphColor {
                color: config.color(),
                strength_q8: config.strength_q8(),
            }
        }
        SceneNode::PointerForce { .. }
        | SceneNode::ClickRipple { .. }
        | SceneNode::WindowAvoid { .. } => NodeOp::Reaction {
            kind: node.kind_name(),
            config: crate::reaction_nodes::ReactionConfig::for_node(scene_seed, node)?
                .ok_or_else(invalid)?,
        },
        SceneNode::Trails { params, .. } => NodeOp::Trails {
            decay_q16: TrailConfig::new(true, params.decay)?.decay_q16(),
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
        | SceneNode::EventHorizonV2 { id, .. }
        | SceneNode::ProgramField { id, .. }
        | SceneNode::ParticleSystem { id, .. }
        | SceneNode::OverlayLayout { id, .. } => id,
    }
}

pub(crate) fn scene_node<'a>(scene: &'a Scene, id: &str) -> Option<&'a SceneNode> {
    scene.nodes.iter().find(|node| node_id(node) == id)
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
        SceneNode::ProgramField { params, .. } => format!("{params:?}"),
        SceneNode::ParticleSystem { params, .. } => format!("{params:?}"),
        SceneNode::OverlayLayout { params, .. } => format!("{params:?}"),
    }
}
