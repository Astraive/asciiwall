//! `density-modulation`: a unary, character-space glyph-density remap.
//!
//! The operator runs at the character-effect stage (after generators/sources, in graph order) and
//! is a pure function of the input frame, an ordered [`DensityTable`] and a validated
//! [`DensityModulationConfig`], so wallpaper, preview and deterministic bake produce identical
//! cells. It is **not** the pre-conversion exposure control: it never sees source pixels, only
//! glyph choices, and it leaves foreground/background colors and geometry untouched.
//!
//! Mapping rule (documented reference): the table lists glyphs from least to most dense. A cell
//! whose glyph sits at index `i` of an `n`-glyph table has density `i / (n - 1)`. With gain and
//! bias held as milli-units, the new index is
//! `clamp(round_half_up((i * gain_milli + bias_milli * (n - 1)) / 1000), 0, n - 1)`, i.e. density
//! `clamp(density * gain + bias, 0, 1)` quantized back onto the table. Blank cells and cells
//! whose glyph is not in the table are preserved. Gain 1 with bias 0 is the exact identity.

use std::collections::HashMap;

use ascii_core::{Error, MalformedReason};

use crate::nodes::CharFrame;

/// Default ordered density ramp, least to most dense.
pub const DENSITY_DEFAULT_RAMP: &str = " .:-=+*#%@";

/// Maximum glyphs in a density table (bounds the lookup allocation).
pub const DENSITY_TABLE_MAX_GLYPHS: usize = 256;

/// Logical scratch bytes per cell: the output frame is the only per-cell allocation (no history,
/// no offscreen target). Matches the `CharCell` record footprint.
pub const DENSITY_MODULATION_BYTES_PER_CELL: u64 = 12;

/// Static descriptor for registry/node-descriptor consumers (no CFG metadata ownership).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DensityModulationDescriptor {
    pub node_id: &'static str,
    pub is_graph_node: bool,
    pub input_slots: u8,
    pub stage: &'static str,
    pub gain_min: f64,
    pub gain_max: f64,
    pub gain_default: f64,
    pub bias_min: f64,
    pub bias_max: f64,
    pub bias_default: f64,
    pub bytes_per_cell: u64,
    pub allocates_history: bool,
    pub allocates_offscreen_target: bool,
}

pub const DENSITY_MODULATION_DESCRIPTOR: DensityModulationDescriptor =
    DensityModulationDescriptor {
        node_id: "density-modulation",
        is_graph_node: false,
        input_slots: 1,
        stage: "character-effect",
        gain_min: 0.0,
        gain_max: 2.0,
        gain_default: 1.0,
        bias_min: -1.0,
        bias_max: 1.0,
        bias_default: 0.0,
        bytes_per_cell: DENSITY_MODULATION_BYTES_PER_CELL,
        allocates_history: false,
        allocates_offscreen_target: false,
    };

/// Safe preset with reset/tooltip text.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DensityModulationPresetDescriptor {
    pub id: &'static str,
    pub gain: f64,
    pub bias: f64,
    pub tooltip: &'static str,
}

pub const DENSITY_MODULATION_PRESETS: [DensityModulationPresetDescriptor; 2] = [
    DensityModulationPresetDescriptor {
        id: "identity",
        gain: 1.0,
        bias: 0.0,
        tooltip: "No density change; output equals input (reset value).",
    },
    DensityModulationPresetDescriptor {
        id: "subtle",
        gain: 0.9,
        bias: 0.05,
        tooltip: "Slightly compresses density and lifts it a touch.",
    },
];

/// Ordered (least to most dense) glyph table. Construct only through [`DensityTable::new`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DensityTable {
    glyphs: Vec<char>,
}

impl DensityTable {
    /// Validates an ordered ramp: 2..=256 unique, non-control glyphs. A missing or malformed
    /// descriptor is an explicit error; glyphs are never re-sorted ad hoc.
    pub fn new(ramp: &str) -> Result<Self, Error> {
        let glyphs: Vec<char> = ramp.chars().collect();
        if glyphs.len() < 2 || glyphs.len() > DENSITY_TABLE_MAX_GLYPHS {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        let mut seen = std::collections::HashSet::with_capacity(glyphs.len());
        for glyph in &glyphs {
            if glyph.is_control() || !seen.insert(*glyph) {
                return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
            }
        }
        Ok(Self { glyphs })
    }

    /// The default ramp ([`DENSITY_DEFAULT_RAMP`]).
    #[must_use]
    pub fn default_ramp() -> Self {
        Self {
            glyphs: DENSITY_DEFAULT_RAMP.chars().collect(),
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.glyphs.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.glyphs.is_empty()
    }

    #[must_use]
    pub fn glyphs(&self) -> &[char] {
        &self.glyphs
    }
}

/// Validated density-modulation configuration (milli-unit fixed point).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DensityModulationConfig {
    gain_milli: u16,
    bias_milli: i16,
}

impl DensityModulationConfig {
    /// Validates finite `gain` in `0..=2` and `bias` in `-1..=1` before anything is allocated.
    pub fn parse(gain: f64, bias: f64) -> Result<Self, Error> {
        if !gain.is_finite()
            || !bias.is_finite()
            || !(0.0..=2.0).contains(&gain)
            || !(-1.0..=1.0).contains(&bias)
        {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let gain_milli = (gain * 1000.0).round() as u16;
        #[allow(clippy::cast_possible_truncation)]
        let bias_milli = (bias * 1000.0).round() as i16;
        Ok(Self {
            gain_milli,
            bias_milli,
        })
    }

    /// Builds the named safe preset, or `None` for an unknown id.
    #[must_use]
    pub fn from_preset(id: &str) -> Option<Self> {
        let preset = DENSITY_MODULATION_PRESETS.iter().find(|p| p.id == id)?;
        Self::parse(preset.gain, preset.bias).ok()
    }

    #[must_use]
    pub const fn gain_milli(self) -> u16 {
        self.gain_milli
    }

    #[must_use]
    pub const fn bias_milli(self) -> i16 {
        self.bias_milli
    }

    /// True when the operator leaves every frame unchanged (gain 1, bias 0).
    #[must_use]
    pub const fn is_identity(self) -> bool {
        self.gain_milli == 1000 && self.bias_milli == 0
    }

    /// Logical bytes the operator needs for a frame of `cells` cells (0 when identity).
    #[must_use]
    pub const fn resource_bytes(self, cells: u64) -> u64 {
        if self.is_identity() {
            0
        } else {
            cells.saturating_mul(DENSITY_MODULATION_BYTES_PER_CELL)
        }
    }

    /// Remaps table index `index` of an `len`-glyph table; always `< len`.
    fn remap(self, index: usize, len: usize) -> usize {
        let last = i64::try_from(len - 1).unwrap_or(i64::MAX);
        let index = i64::try_from(index).unwrap_or(i64::MAX);
        let scaled = index * i64::from(self.gain_milli) + i64::from(self.bias_milli) * last;
        let rounded = (scaled + 500).div_euclid(1000);
        usize::try_from(rounded.clamp(0, last)).unwrap_or(0)
    }
}

/// Applies the remap. Output grid, colors and non-table/blank cells match the input.
#[must_use]
pub fn apply_density_modulation(
    input: &CharFrame,
    table: &DensityTable,
    config: DensityModulationConfig,
) -> CharFrame {
    let mut out = input.clone();
    if config.is_identity() {
        return out;
    }
    let lookup: HashMap<char, usize> = table
        .glyphs
        .iter()
        .enumerate()
        .map(|(index, glyph)| (*glyph, index))
        .collect();
    for cell in out.cells_mut() {
        if cell.is_blank() {
            continue;
        }
        if let Some(&index) = lookup.get(&cell.ch) {
            cell.ch = table.glyphs[config.remap(index, table.glyphs.len())];
        }
    }
    out
}
