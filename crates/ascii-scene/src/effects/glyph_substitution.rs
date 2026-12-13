//! `glyph-substitution`: a deterministic, bounded character-space glyph replacement effect.
//!
//! Glyph substitution is an engine effect/preset at the character-effect stage, not a draft-v1
//! graph node. It is a pure function of `(input frame, bound lookup, timeline time,
//! reduced-motion flag)`, so wallpaper, preview and deterministic bake share it.
//!
//! Selection: the timeline is cut into steps of `1000 / SUBSTITUTION_STEPS_PER_SECOND` ms. For each
//! non-blank cell a SplitMix64 finalizer over `(seed, step, cell index)` yields a draw in
//! `0..1000`; the cell is replaced when the draw is below the probability in milli-units, so
//! probability 0 never replaces and probability 1 always does. The replacement is picked from the
//! validated replacement set with an independent draw. Output is recomputed from the immutable
//! input every call, so there is no history, queue or offscreen target.
//!
//! Font binding: replacement characters are validated against the active [`GlyphTable`] when a
//! [`GlyphSubstitutionLookup`] is bound, and the lookup remembers the table fingerprint. Applying
//! with any other table is rejected before use; a font change therefore requires re-binding
//! ([`GlyphSubstitutionLookup::bind`]), which remaps or rejects the replacement set.

use ascii_convert::GlyphTable;
use ascii_core::{Budget, BudgetKind, Error, MalformedReason};

use crate::determinism::derive_effect_seed;
use crate::nodes::CharFrame;

/// Logical bytes per cell for the output frame (no history, no offscreen target).
pub const GLYPH_SUBSTITUTION_BYTES_PER_CELL: u64 = 12;
/// Maximum number of distinct replacement characters.
pub const MAX_REPLACEMENT_GLYPHS: usize = 256;
/// Selection steps per second of timeline time.
pub const SUBSTITUTION_STEPS_PER_SECOND: u64 = 10;

const GOLDEN: u64 = 0x9E37_79B9_7F4A_7C15;

/// Static descriptor for registry/node-descriptor consumers (no CFG metadata ownership).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlyphSubstitutionDescriptor {
    pub effect_id: &'static str,
    pub stage: &'static str,
    pub is_graph_node: bool,
    pub probability_min: f64,
    pub probability_max: f64,
    pub max_replacement_glyphs: usize,
    pub steps_per_second: u64,
    pub bytes_per_cell: u64,
    pub allocates_history: bool,
    pub allocates_offscreen_target: bool,
}

pub const GLYPH_SUBSTITUTION_DESCRIPTOR: GlyphSubstitutionDescriptor =
    GlyphSubstitutionDescriptor {
        effect_id: "glyph-substitution",
        stage: "character-effect",
        is_graph_node: false,
        probability_min: 0.0,
        probability_max: 1.0,
        max_replacement_glyphs: MAX_REPLACEMENT_GLYPHS,
        steps_per_second: SUBSTITUTION_STEPS_PER_SECOND,
        bytes_per_cell: GLYPH_SUBSTITUTION_BYTES_PER_CELL,
        allocates_history: false,
        allocates_offscreen_target: false,
    };

/// Safe preset with reset/tooltip text.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlyphSubstitutionPresetDescriptor {
    pub id: &'static str,
    pub enabled: bool,
    pub probability: f64,
    pub tooltip: &'static str,
}

pub const GLYPH_SUBSTITUTION_PRESETS: [GlyphSubstitutionPresetDescriptor; 3] = [
    GlyphSubstitutionPresetDescriptor {
        id: "identity",
        enabled: false,
        probability: 0.0,
        tooltip: "No substitution (reset value); output equals input.",
    },
    GlyphSubstitutionPresetDescriptor {
        id: "subtle",
        enabled: true,
        probability: 0.02,
        tooltip: "About 2% of visible cells swap to a glyph from the replacement set.",
    },
    GlyphSubstitutionPresetDescriptor {
        id: "reduced-motion",
        enabled: true,
        probability: 0.02,
        tooltip: "Same density, but frozen: no per-step flicker while reduced motion is requested.",
    },
];

/// Validated configuration. Construct only through [`GlyphSubstitutionConfig::parse`] or
/// [`GlyphSubstitutionConfig::from_preset`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GlyphSubstitutionConfig {
    enabled: bool,
    probability_milli: u16,
    seed: u32,
    replacements: Vec<char>,
}

impl GlyphSubstitutionConfig {
    /// Validates every value before anything is allocated beyond the (bounded) replacement list.
    /// `seed` is independent of the scene seed and palette. Duplicate replacements, more than
    /// [`MAX_REPLACEMENT_GLYPHS`] entries, and an empty set for a non-identity config are rejected.
    pub fn parse(
        enabled: bool,
        probability: f64,
        replacements: &[char],
        seed: u32,
    ) -> Result<Self, Error> {
        let invalid = Error::Malformed(MalformedReason::InvalidConfiguration);
        if !probability.is_finite()
            || !(0.0..=1.0).contains(&probability)
            || replacements.len() > MAX_REPLACEMENT_GLYPHS
        {
            return Err(invalid);
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let probability_milli = (probability * 1000.0).round() as u16;
        if enabled && probability_milli > 0 && replacements.is_empty() {
            return Err(invalid);
        }
        let mut sorted = replacements.to_vec();
        sorted.sort_unstable();
        if sorted.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(invalid);
        }
        Ok(Self {
            enabled,
            probability_milli,
            seed,
            replacements: replacements.to_vec(),
        })
    }

    /// Builds the named safe preset, or `None` for an unknown id.
    #[must_use]
    pub fn from_preset(id: &str, replacements: &[char], seed: u32) -> Option<Self> {
        let preset = GLYPH_SUBSTITUTION_PRESETS
            .iter()
            .find(|preset| preset.id == id)?;
        Self::parse(preset.enabled, preset.probability, replacements, seed).ok()
    }

    #[must_use]
    pub const fn enabled(&self) -> bool {
        self.enabled
    }

    #[must_use]
    pub const fn probability_milli(&self) -> u16 {
        self.probability_milli
    }

    #[must_use]
    pub const fn seed(&self) -> u32 {
        self.seed
    }

    #[must_use]
    pub fn replacements(&self) -> &[char] {
        &self.replacements
    }

    /// True when the operator leaves every frame unchanged regardless of time.
    #[must_use]
    pub const fn is_identity(&self) -> bool {
        !self.enabled || self.probability_milli == 0
    }

    /// Logical bytes needed for a frame of `cells` cells (0 when identity).
    #[must_use]
    pub const fn resource_bytes(&self, cells: u64) -> u64 {
        if self.is_identity() {
            0
        } else {
            cells.saturating_mul(GLYPH_SUBSTITUTION_BYTES_PER_CELL)
        }
    }
}

/// A config bound to one active font table. Holds only characters present in that table.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GlyphSubstitutionLookup {
    config: GlyphSubstitutionConfig,
    table_fingerprint: [u8; 32],
}

impl GlyphSubstitutionLookup {
    /// Validates that every replacement is a glyph of `table` (rejecting out-of-table IDs) and
    /// records the table identity. Call again after any font change to remap the set.
    pub fn bind(config: GlyphSubstitutionConfig, table: &GlyphTable) -> Result<Self, Error> {
        let present = |ch: char| table.glyphs().iter().any(|glyph| glyph.character() == ch);
        if !config.replacements.iter().all(|&ch| present(ch)) {
            return Err(Error::Malformed(MalformedReason::GlyphIndexOutOfRange));
        }
        Ok(Self {
            config,
            table_fingerprint: *table.fingerprint(),
        })
    }

    #[must_use]
    pub const fn config(&self) -> &GlyphSubstitutionConfig {
        &self.config
    }

    /// True when this lookup was bound to `table` (same fingerprint).
    #[must_use]
    pub fn is_current_for(&self, table: &GlyphTable) -> bool {
        self.table_fingerprint == *table.fingerprint()
    }
}

fn mix(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Selection step for a timeline time; reduced motion pins it to 0 so the output is static.
#[must_use]
pub const fn substitution_step(time_ms: u64, reduced_motion: bool) -> u64 {
    if reduced_motion {
        0
    } else {
        time_ms / (1000 / SUBSTITUTION_STEPS_PER_SECOND)
    }
}

/// Applies the substitution. Disabled/zero-probability configs return the input unchanged without
/// budget checks. A lookup bound to a different font is rejected before any work. Non-identity
/// configs are checked against `budget` before the output is allocated.
pub fn apply_glyph_substitution(
    input: &CharFrame,
    lookup: &GlyphSubstitutionLookup,
    table: &GlyphTable,
    time_ms: u64,
    reduced_motion: bool,
    budget: Budget,
) -> Result<CharFrame, Error> {
    if !lookup.is_current_for(table) {
        return Err(Error::Malformed(MalformedReason::GlyphTableMismatch));
    }
    let config = &lookup.config;
    if config.is_identity() {
        return Ok(input.clone());
    }
    let cells = input.grid().cell_count();
    if config.resource_bytes(cells) > budget.max_frame_bytes() {
        return Err(Error::BudgetExceeded(BudgetKind::FrameBytes));
    }
    let base = derive_effect_seed(config.seed, "glyph-substitution", "select")?
        ^ substitution_step(time_ms, reduced_motion)
            .wrapping_add(1)
            .wrapping_mul(GOLDEN);
    let count = config.replacements.len() as u64;
    let threshold = u64::from(config.probability_milli);
    let mut out = input.clone();
    for (index, (slot, source)) in out.cells_mut().iter_mut().zip(input.cells()).enumerate() {
        if source.is_blank() {
            continue;
        }
        let h = mix(base ^ (index as u64).wrapping_add(1).wrapping_mul(GOLDEN));
        if (((h >> 32) * 1000) >> 32) < threshold {
            let pick = mix(h) % count;
            slot.ch = config.replacements[pick as usize];
        }
    }
    Ok(out)
}
