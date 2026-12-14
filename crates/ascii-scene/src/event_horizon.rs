//! Event Horizon: a first-party lensed accretion-disk scene (SCN-012).
//!
//! The scene draws an original, stylised black hole on the character grid: a round shadow, a
//! thin photon ring, a bright accretion disk crossing the frame whose far side is lensed into an
//! arc over the shadow, a fainter secondary arc beneath it, and a sparse twinkling starfield.
//!
//! Geometry is computed once during preparation and quantized to a fixed 8-byte record per cell.
//! Preparation uses only IEEE-754 correctly rounded operations (`+ - * /` and `sqrt`); no libm
//! transcendental function is called, so the quantized geometry does not depend on the platform's
//! math library. Every per-step and per-frame operation is integer arithmetic on the rational
//! timeline `step_index / simulation_hz`.

use ascii_convert::{GlyphTable, match_coverage};
use ascii_core::{
    AsciiCell, AsciiFrame, Budget, BudgetKind, CancellationToken, Error, FrameMetadata,
    GlyphTableId, MalformedReason, validate_grid_budget,
};

use crate::descriptor::{
    GeneratorDescriptor, GeneratorLimits, MotionPolicy, ParameterDefault, ParameterDescriptor,
    ParameterKind, PresetMotion, ResourceEstimatePolicy,
};
use crate::determinism::{MAX_NODE_ID_BYTES, derive_node_seed};
use crate::generator::SceneGenerator;
use crate::params::{
    MAX_CATCH_UP_STEPS, MAX_GRID_CELLS, MAX_GRID_DIMENSION, MAX_RUNTIME_RESOURCE_BYTES,
    MAX_SIMULATION_WORK_UNITS, SceneDimensions, SceneParameters,
};
use crate::resource::GeneratorPreparationPermit;
use crate::simulation::FixedStepContext;
use crate::snapshots::ApprovedSnapshots;
use crate::viewport::{Layout, Length};

/// Declared responsive placement of this scene's subject (MON-004).
pub const LAYOUT: crate::SceneLayoutPolicy = crate::SceneLayoutPolicy::CONTAIN_CENTER;

const Q16: f64 = 65_536.0;
/// Logical bytes of one quantized per-cell geometry record.
pub const EVENT_HORIZON_CELL_RECORD_BYTES: u64 = core::mem::size_of::<CellGeometry>() as u64;
/// Fixed generator state besides per-cell records: rate table, glyph slots and counters.
const EVENT_HORIZON_FIXED_BYTES: u64 = (RATE_TABLE_LEN * core::mem::size_of::<u32>()
    + GLYPH_SLOTS * (core::mem::size_of::<u32>() + core::mem::size_of::<char>())
    + core::mem::size_of::<u64>() * 2) as u64;
/// Declared per-cell work for one colored or character refresh (two noise octaves, palette).
const WORK_UNITS_PER_CELL: u64 = 12;
/// Declared per-cell work for building the geometry record once during preparation.
const PREPARE_WORK_UNITS_PER_CELL: u64 = 4;
const EVENT_HORIZON_PARAMETER_SCHEMA_VERSION: u32 = 1;
pub const EVENT_HORIZON_NODE_ID: &str = "builtin.event-horizon.default";

// Gravitational units (G = c = M = 1): critical impact parameter and innermost stable orbit.
const CRITICAL_IMPACT: f64 = 5.196_152_422_706_632;
const DISK_INNER: f64 = 6.0;
const RHO_SCALE: f64 = 256.0;
const RATE_TABLE_LEN: usize = 256;
const RATE_BUCKET_SHIFT: u32 = 6;
const Q12: u32 = 4_096;
const BACKGROUND: [u8; 4] = [0, 0, 0, 255];

const KIND_SKY: u8 = 0;
const KIND_STAR: u8 = 1;
const KIND_RING: u8 = 2;
const FLAG_SHADOW: u8 = 1 << 4;

// Glyph slots; each resolves to the table's own character or its nearest measured coverage.
const GLYPH_SLOTS: usize = 10;
const SLOT_SPACE: usize = 0;
const SLOT_DOT: usize = 1;
const SLOT_DASH: usize = 2;
const SLOT_EQUALS: usize = 3;
/// Ring slots 4..=7 are '-', '/', '|' and '\\', indexed by the stored tangent orientation.
const SLOT_RING_H: usize = 4;
const SLOT_STAR_PLUS: usize = 8;
const SLOT_STAR_STAR: usize = 9;
const SLOT_CHARACTERS: [char; GLYPH_SLOTS] = [' ', '.', '-', '=', '-', '/', '|', '\\', '+', '*'];
const SLOT_COVERAGE: [f64; GLYPH_SLOTS] =
    [0.0, 0.06, 0.12, 0.22, 0.12, 0.14, 0.14, 0.14, 0.16, 0.2];

const EVENT_HORIZON_PARAMETERS: &[ParameterDescriptor] = &[
    ParameterDescriptor {
        name: "speed",
        group: "Motion",
        kind: ParameterKind::FiniteFloat,
        minimum: Some(0.0),
        maximum: Some(10.0),
        default: ParameterDefault::Float(4.0),
        description: "Inner-disk turns per minute; outer rings follow a Keplerian falloff. Zero stops the disk.",
    },
    ParameterDescriptor {
        name: "inclination",
        group: "Camera",
        kind: ParameterKind::FiniteFloat,
        minimum: Some(1.0),
        maximum: Some(30.0),
        default: ParameterDefault::Float(4.0),
        description: "Viewing angle above the disk plane in degrees; small values look edge-on.",
    },
    ParameterDescriptor {
        name: "roll",
        group: "Camera",
        kind: ParameterKind::FiniteFloat,
        minimum: Some(-20.0),
        maximum: Some(20.0),
        default: ParameterDefault::Float(-6.0),
        description: "In-frame tilt of the disk in degrees.",
    },
    ParameterDescriptor {
        name: "horizon",
        group: "Shape",
        kind: ParameterKind::FiniteFloat,
        minimum: Some(0.05),
        maximum: Some(0.4),
        default: ParameterDefault::Float(0.17),
        description: "Shadow radius as a fraction of the grid's shorter visual axis.",
    },
    ParameterDescriptor {
        name: "disk_extent",
        group: "Shape",
        kind: ParameterKind::FiniteFloat,
        minimum: Some(1.5),
        maximum: Some(12.0),
        default: ParameterDefault::Float(6.0),
        description: "Outer disk radius in shadow radii.",
    },
    ParameterDescriptor {
        name: "brightness",
        group: "Appearance",
        kind: ParameterKind::FiniteFloat,
        minimum: Some(0.1),
        maximum: Some(2.0),
        default: ParameterDefault::Float(1.0),
        description: "Overall disk and ring brightness multiplier.",
    },
    ParameterDescriptor {
        name: "stars",
        group: "Background",
        kind: ParameterKind::FiniteFloat,
        minimum: Some(0.0),
        maximum: Some(1.0),
        default: ParameterDefault::Float(0.35),
        description: "Starfield density; one corresponds to three percent of sky cells.",
    },
    ParameterDescriptor {
        name: "twinkle",
        group: "Background",
        kind: ParameterKind::FiniteFloat,
        minimum: Some(0.0),
        maximum: Some(1.0),
        default: ParameterDefault::Float(0.5),
        description: "Depth of slow star brightness variation; zero holds stars steady.",
    },
    ParameterDescriptor {
        name: "core_color",
        group: "Appearance",
        kind: ParameterKind::ColorRgba,
        minimum: None,
        maximum: None,
        default: ParameterDefault::ColorRgba(0xfff4_e2ff),
        description: "Portable #RRGGBBAA color of the hottest disk and ring cells.",
    },
    ParameterDescriptor {
        name: "rim_color",
        group: "Appearance",
        kind: ParameterKind::ColorRgba,
        minimum: None,
        maximum: None,
        default: ParameterDefault::ColorRgba(0xe078_2cff),
        description: "Portable #RRGGBBAA color of the disk's warm edges and falloff.",
    },
];

/// Generator-local metadata only; the portable node is owned by the package scene registry.
pub const EVENT_HORIZON_DESCRIPTOR: GeneratorDescriptor = GeneratorDescriptor {
    id: "builtin.event-horizon",
    version: 1,
    parameter_schema_version: EVENT_HORIZON_PARAMETER_SCHEMA_VERSION,
    parameters: EVENT_HORIZON_PARAMETERS,
    limits: GeneratorLimits {
        max_columns: MAX_GRID_DIMENSION,
        max_rows: MAX_GRID_DIMENSION,
        max_cells: MAX_GRID_CELLS,
        max_node_id_bytes: MAX_NODE_ID_BYTES,
        max_particles: 0,
        default_catch_up_steps: 4,
        max_catch_up_steps: MAX_CATCH_UP_STEPS,
        max_runtime_resource_bytes: MAX_RUNTIME_RESOURCE_BYTES,
        max_work_units_per_advance: MAX_SIMULATION_WORK_UNITS,
        max_velocity_q16: 0,
        max_acceleration_q16: 0,
        max_lifetime_ticks: 0,
    },
    supported_signals: &[],
    reduced_motion: MotionPolicy::FreezeWhenBackgroundMotionDisabled,
    deterministic_export: true,
    presets: &[],
    resource_estimate: ResourceEstimatePolicy {
        character_bytes_per_cell: core::mem::size_of::<char>() as u64,
        particle_record_bytes: 0,
        excludes_allocator_overhead: true,
    },
};

/// Validated Event Horizon configuration in fixed point.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EventHorizonConfig {
    speed_q16: u32,
    inclination_q16: u32,
    roll_q16: i32,
    horizon_q16: u32,
    disk_extent_q16: u32,
    brightness_q16: u32,
    stars_q16: u32,
    twinkle_q16: u32,
    core_rgba: u32,
    rim_rgba: u32,
}

impl EventHorizonConfig {
    /// Validates portable values. Every number must be finite and inside its declared range.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        speed: f64,
        inclination: f64,
        roll: f64,
        horizon: f64,
        disk_extent: f64,
        brightness: f64,
        stars: f64,
        twinkle: f64,
        core_rgba: u32,
        rim_rgba: u32,
    ) -> Result<Self, Error> {
        let ranged = |value: f64, minimum: f64, maximum: f64| {
            if value.is_finite() && (minimum..=maximum).contains(&value) {
                Ok(value)
            } else {
                Err(Error::Malformed(MalformedReason::InvalidConfiguration))
            }
        };
        let unsigned = |value: f64| (value * Q16).round() as u32;
        Ok(Self {
            speed_q16: unsigned(ranged(speed, 0.0, 10.0)?),
            inclination_q16: unsigned(ranged(inclination, 1.0, 30.0)?),
            roll_q16: (ranged(roll, -20.0, 20.0)? * Q16).round() as i32,
            horizon_q16: unsigned(ranged(horizon, 0.05, 0.4)?),
            disk_extent_q16: unsigned(ranged(disk_extent, 1.5, 12.0)?),
            brightness_q16: unsigned(ranged(brightness, 0.1, 2.0)?),
            stars_q16: unsigned(ranged(stars, 0.0, 1.0)?),
            twinkle_q16: unsigned(ranged(twinkle, 0.0, 1.0)?),
            core_rgba,
            rim_rgba,
        })
    }

    /// Parses the portable `#RRGGBBAA` spellings used by the package schema.
    #[allow(clippy::too_many_arguments)]
    pub fn from_portable(
        speed: f64,
        inclination: f64,
        roll: f64,
        horizon: f64,
        disk_extent: f64,
        brightness: f64,
        stars: f64,
        twinkle: f64,
        core_color: &str,
        rim_color: &str,
    ) -> Result<Self, Error> {
        Self::new(
            speed,
            inclination,
            roll,
            horizon,
            disk_extent,
            brightness,
            stars,
            twinkle,
            parse_rgba(core_color)?,
            parse_rgba(rim_color)?,
        )
    }

    /// Balanced default: steady rotation, edge-on view and a warm amber rim.
    #[must_use]
    pub const fn default_preset() -> Self {
        Self {
            speed_q16: 4 << 16,
            inclination_q16: 4 << 16,
            roll_q16: -(6 << 16),
            horizon_q16: 11_141, // 0.17
            disk_extent_q16: 6 << 16,
            brightness_q16: 1 << 16,
            stars_q16: 22_938, // 0.35
            twinkle_q16: 32_768,
            core_rgba: 0xfff4_e2ff,
            rim_rgba: 0xe078_2cff,
        }
    }

    /// Slow, dimmer and steadier variant for low-distraction desktops.
    #[must_use]
    pub const fn calm() -> Self {
        Self {
            speed_q16: 98_304, // 1.5
            inclination_q16: 9 << 16,
            roll_q16: -(4 << 16),
            horizon_q16: 9_830, // 0.15
            disk_extent_q16: 5 << 16,
            brightness_q16: 52_429, // 0.8
            stars_q16: 16_384,      // 0.25
            twinkle_q16: 13_107,    // 0.2
            core_rgba: 0xf2e6_d2ff,
            rim_rgba: 0xb869_2eff,
        }
    }

    /// Faster, brighter and wider disk; still non-flashing because brightness changes are slow.
    #[must_use]
    pub const fn intense() -> Self {
        Self {
            speed_q16: 9 << 16,
            inclination_q16: 5 << 16,
            roll_q16: -(8 << 16),
            horizon_q16: 13_107, // 0.2
            disk_extent_q16: 8 << 16,
            brightness_q16: 88_474, // 1.35
            stars_q16: 32_768,
            twinkle_q16: 52_429, // 0.8
            core_rgba: 0xffff_ffff,
            rim_rgba: 0xff8c_2aff,
        }
    }

    /// The default composition with all motion removed: a reduced-motion and fallback frame.
    #[must_use]
    pub const fn still() -> Self {
        Self {
            speed_q16: 0,
            twinkle_q16: 0,
            ..Self::default_preset()
        }
    }

    #[must_use]
    pub const fn speed_q16(self) -> u32 {
        self.speed_q16
    }
    #[must_use]
    pub const fn inclination_q16(self) -> u32 {
        self.inclination_q16
    }
    #[must_use]
    pub const fn roll_q16(self) -> i32 {
        self.roll_q16
    }
    #[must_use]
    pub const fn horizon_q16(self) -> u32 {
        self.horizon_q16
    }
    #[must_use]
    pub const fn disk_extent_q16(self) -> u32 {
        self.disk_extent_q16
    }
    #[must_use]
    pub const fn brightness_q16(self) -> u32 {
        self.brightness_q16
    }
    #[must_use]
    pub const fn stars_q16(self) -> u32 {
        self.stars_q16
    }
    #[must_use]
    pub const fn twinkle_q16(self) -> u32 {
        self.twinkle_q16
    }
    #[must_use]
    pub const fn core_rgba(self) -> u32 {
        self.core_rgba
    }
    #[must_use]
    pub const fn rim_rgba(self) -> u32 {
        self.rim_rgba
    }

    /// True when neither the disk nor the stars can change over time.
    #[must_use]
    pub const fn is_motionless(self) -> bool {
        self.speed_q16 == 0 && (self.twinkle_q16 == 0 || self.stars_q16 == 0)
    }

    fn is_valid(self) -> bool {
        self.speed_q16 <= 10 << 16
            && (1 << 16..=30 << 16).contains(&self.inclination_q16)
            && (-(20 << 16)..=20 << 16).contains(&self.roll_q16)
            && (3_277..=26_214).contains(&self.horizon_q16)
            && (98_304..=12 << 16).contains(&self.disk_extent_q16)
            && (6_554..=2 << 16).contains(&self.brightness_q16)
            && self.stars_q16 <= 1 << 16
            && self.twinkle_q16 <= 1 << 16
    }
}

pub(crate) fn parse_rgba(color: &str) -> Result<u32, Error> {
    let digits = color
        .strip_prefix('#')
        .filter(|digits| digits.len() == 8 && digits.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .ok_or(Error::Malformed(MalformedReason::InvalidConfiguration))?;
    u32::from_str_radix(digits, 16)
        .map_err(|_| Error::Malformed(MalformedReason::InvalidConfiguration))
}

/// Named preset with its motion class; costs are estimates until measured.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EventHorizonPresetDescriptor {
    pub name: &'static str,
    pub config: EventHorizonConfig,
    pub motion: PresetMotion,
    pub cost_is_estimate: bool,
}

pub const EVENT_HORIZON_PRESETS: &[EventHorizonPresetDescriptor] = &[
    EventHorizonPresetDescriptor {
        name: "default",
        config: EventHorizonConfig::default_preset(),
        motion: PresetMotion::Normal,
        cost_is_estimate: true,
    },
    EventHorizonPresetDescriptor {
        name: "calm",
        config: EventHorizonConfig::calm(),
        motion: PresetMotion::Normal,
        cost_is_estimate: true,
    },
    EventHorizonPresetDescriptor {
        name: "intense",
        config: EventHorizonConfig::intense(),
        motion: PresetMotion::Normal,
        cost_is_estimate: true,
    },
    EventHorizonPresetDescriptor {
        name: "still",
        config: EventHorizonConfig::still(),
        motion: PresetMotion::Static,
        cost_is_estimate: true,
    },
];

/// One quantized geometry record per cell, built once during preparation.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct CellGeometry {
    /// Disk radius sampled by this cell in units of M/256; zero means no disk sample.
    rho: u16,
    /// Disk azimuth of the sample in turns/65536, or a star's twinkle phase.
    angle: u16,
    /// Static disk intensity (profile, image weight and beaming): 0..=255 maps to 0..=2.
    disk: u8,
    /// Static additive glow: photon ring or star base brightness, 0..=255 maps to 0..=1.
    glow: u8,
    /// Low two bits: sky, star or ring; bits 2..=3 ring orientation; bit 4 shadow.
    flags: u8,
    /// Star twinkle rate selector.
    star: u8,
}

/// Deterministic lensed accretion-disk scene borrowing the immutable glyph table.
pub struct EventHorizonGenerator<'a> {
    glyph_table: &'a GlyphTable,
    config: EventHorizonConfig,
    node_id: &'a str,
    seed: u64,
    step_index: u64,
    simulation_hz: u16,
    cells: Vec<CellGeometry>,
    rates: [u32; RATE_TABLE_LEN],
    glyphs: [u32; GLYPH_SLOTS],
    characters: [char; GLYPH_SLOTS],
    lens: Option<PointerLens>,
}

impl<'a> EventHorizonGenerator<'a> {
    #[must_use]
    pub const fn new(glyph_table: &'a GlyphTable, config: EventHorizonConfig) -> Self {
        Self {
            glyph_table,
            config,
            node_id: EVENT_HORIZON_NODE_ID,
            seed: 0,
            step_index: 0,
            simulation_hz: 60,
            cells: Vec::new(),
            rates: [0; RATE_TABLE_LEN],
            glyphs: [0; GLYPH_SLOTS],
            characters: [' '; GLYPH_SLOTS],
            lens: None,
        }
    }

    #[must_use]
    pub const fn with_node_id(mut self, node_id: &'a str) -> Self {
        self.node_id = node_id;
        self
    }

    #[must_use]
    pub const fn config(&self) -> EventHorizonConfig {
        self.config
    }

    fn resolve_glyphs(&mut self) -> Result<(), Error> {
        let records = self.glyph_table.glyphs();
        for slot in 0..GLYPH_SLOTS {
            let wanted = SLOT_CHARACTERS[slot];
            let index = match records
                .iter()
                .position(|record| record.character() == wanted)
            {
                Some(position) => u32::try_from(position).map_err(|_| Error::SizeOverflow)?,
                None => match_coverage(self.glyph_table, SLOT_COVERAGE[slot])?,
            };
            self.glyphs[slot] = index;
            self.characters[slot] = records[index as usize].character();
        }
        Ok(())
    }

    fn build_rates(&mut self) {
        // Inner-edge angular rate in Q16 turns per second, falling as (r_in / r)^1.5.
        let inner = f64::from(self.config.speed_q16) / 60.0;
        for (bucket, rate) in self.rates.iter_mut().enumerate() {
            let rho = ((bucket as f64) + 0.5) * f64::from(1u32 << RATE_BUCKET_SHIFT) / RHO_SCALE;
            let ratio = if rho <= DISK_INNER {
                1.0
            } else {
                DISK_INNER / rho
            };
            *rate = (inner * ratio * ratio.sqrt()) as u32;
        }
    }

    fn build_geometry(&mut self, dimensions: SceneDimensions) {
        let columns = dimensions.columns();
        let rows = dimensions.rows();
        let subject = SubjectGeometry::new(dimensions, self.glyph_table);
        let aspect = subject.aspect;
        let shadow_rows = subject.shorter_rows * f64::from(self.config.horizon_q16) / Q16;
        let scale = CRITICAL_IMPACT / shadow_rows.max(0.25);
        let outer = CRITICAL_IMPACT * f64::from(self.config.disk_extent_q16) / Q16;
        let outer = if outer > DISK_INNER + 1.0 {
            outer
        } else {
            DISK_INNER + 1.0
        };
        let inclination = degrees_to_radians(f64::from(self.config.inclination_q16) / Q16);
        let tilt = sin_small(inclination);
        let roll = degrees_to_radians(f64::from(self.config.roll_q16) / Q16);
        let (roll_sin, roll_cos) = (sin_small(roll), cos_small(roll));
        let ring_width = (CRITICAL_IMPACT * 0.07).max(scale * 0.6);
        let star_threshold =
            (u64::from(self.config.stars_q16) * 3 * 0x0000_0001_0000_0000 / 100) >> 16;
        let (center_x, center_y) = (subject.center_x, subject.center_y);
        let geometry = Lens::new(tilt, outer, ring_width);
        for row in 0..rows {
            for column in 0..columns {
                let screen_x = (f64::from(column) + 0.5 - center_x) * aspect * scale;
                let screen_y = (center_y - f64::from(row) - 0.5) * scale;
                let x = screen_x * roll_cos + screen_y * roll_sin;
                let y = screen_y * roll_cos - screen_x * roll_sin;
                let mut cell = geometry.sample(x, y);
                if cell.rho == 0 && cell.flags & FLAG_SHADOW == 0 && cell.flags & 3 == KIND_SKY {
                    let index = u64::from(row) * u64::from(columns) + u64::from(column);
                    let hash = mix(self.seed ^ index.wrapping_mul(0x9e37_79b9_7f4a_7c15));
                    if hash & 0xffff_ffff < star_threshold {
                        let brightness = (hash >> 32) & 0xff;
                        // Most stars are faint; a few are bright.
                        let base = 40 + (brightness * brightness * 215 / (255 * 255)) as u8;
                        cell.glow = base;
                        cell.flags = KIND_STAR;
                        cell.angle = (hash >> 40) as u16;
                        cell.star = (hash >> 56) as u8;
                    }
                }
                self.cells.push(cell);
            }
        }
    }

    /// Integer time offset of a ring at `rho` in turns/65536.
    fn disk_phase(&self, rho: u16) -> u16 {
        let bucket = usize::from(rho >> RATE_BUCKET_SHIFT).min(RATE_TABLE_LEN - 1);
        let turns = u128::from(self.step_index) * u128::from(self.rates[bucket])
            / u128::from(self.simulation_hz.max(1));
        turns as u16
    }

    /// Returns the glyph slot and straight sRGBA8 foreground for one cell.
    fn shade(&self, cell: CellGeometry) -> (usize, [u8; 4]) {
        let brightness = self.config.brightness_q16;
        let mut disk = 0u32;
        if cell.rho != 0 {
            let theta = cell.angle.wrapping_sub(self.disk_phase(cell.rho));
            let coarse = value_noise(self.seed, cell.rho, theta, 410, 24);
            let fine = value_noise(self.seed ^ 0x5bd1_e995, cell.rho, theta, 140, 72);
            let texture = (coarse * 5 + fine * 3) / 8; // 0..=65535
            let factor = 1_640 + texture * 3_280 / 65_535; // 0.40..1.20 in Q12
            let base = u32::from(cell.disk) * 32; // Q12, 0..=2.0
            disk = base * factor / Q12 * brightness / 65_536;
        }
        let kind = cell.flags & 3;
        let mut glow = u32::from(cell.glow) * 16; // Q12, 0..=1.0
        if kind == KIND_STAR {
            if self.config.twinkle_q16 != 0 {
                let rate = 10_923 + u32::from(cell.star) * 120; // ~1/6..1/2 turns per second
                let phase = (u128::from(self.step_index) * u128::from(rate)
                    / u128::from(self.simulation_hz.max(1))) as u16;
                let phase = phase.wrapping_add(cell.angle);
                let triangle = u32::from(phase.abs_diff(32_768)); // 0..=32768
                let dip = self.config.twinkle_q16 * 45 / 100 * (32_768 - triangle) / 32_768;
                glow = glow * (65_536 - dip) / 65_536;
            }
        } else {
            glow = glow * brightness / 65_536;
        }
        let total = disk + glow;
        if total < 150 {
            return (SLOT_SPACE, [0, 0, 0, 255]);
        }
        let slot = if disk >= glow {
            match disk {
                0..=299 => SLOT_DOT,
                300..=1_099 => SLOT_DASH,
                _ => SLOT_EQUALS,
            }
        } else if kind == KIND_STAR {
            match glow {
                0..=1_999 => SLOT_DOT,
                2_000..=3_199 => SLOT_STAR_PLUS,
                _ => SLOT_STAR_STAR,
            }
        } else if glow < 700 {
            SLOT_DOT
        } else {
            SLOT_RING_H + usize::from((cell.flags >> 2) & 3)
        };
        let color = if kind == KIND_STAR && disk < glow {
            scale_rgba(self.config.core_rgba, total.min(Q12))
        } else {
            palette(self.config.core_rgba, self.config.rim_rgba, total)
        };
        (slot, color)
    }

    pub(crate) fn render_ascii_frame(
        &self,
        dimensions: SceneDimensions,
        metadata: FrameMetadata,
        budget: &Budget,
        cancellation: &CancellationToken,
    ) -> Result<AsciiFrame, Error> {
        if metadata.glyph_table_id() != GlyphTableId::new(*self.glyph_table.fingerprint()) {
            return Err(Error::Malformed(MalformedReason::GlyphTableMismatch));
        }
        let grid = validate_grid_budget(dimensions.grid_size(), budget, cancellation)?;
        let glyph_count =
            u32::try_from(self.glyph_table.glyphs().len()).map_err(|_| Error::SizeOverflow)?;
        if glyph_count == 0 || self.cells.len() != dimensions.cell_count() {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        let work = grid
            .work_units()
            .checked_mul(WORK_UNITS_PER_CELL)
            .ok_or(Error::SizeOverflow)?;
        if work > budget.max_work_units() {
            return Err(Error::BudgetExceeded(BudgetKind::WorkUnits));
        }
        let mut cells = Vec::new();
        cells
            .try_reserve_exact(grid.cell_count_usize())
            .map_err(|_| Error::AllocationFailed)?;
        for index in 0..self.cells.len() {
            if index % 1_024 == 0 && cancellation.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let (slot, color) = self.shade(self.lensed_cell(index));
            cells.push(AsciiCell::new(self.glyphs[slot], color, BACKGROUND));
        }
        AsciiFrame::try_new(
            dimensions.grid_size(),
            metadata,
            cells,
            glyph_count,
            budget,
            cancellation,
        )
    }

    /// The geometry record shown at `index`, after the optional pointer lens warp.
    fn lensed_cell(&self, index: usize) -> CellGeometry {
        let source = self.lens.map_or(index, |lens| lens.source(index));
        self.cells[source]
    }

    fn per_refresh_work(dimensions: SceneDimensions) -> Result<u64, Error> {
        u64::try_from(dimensions.cell_count())
            .map_err(|_| Error::SizeOverflow)?
            .checked_mul(WORK_UNITS_PER_CELL)
            .ok_or(Error::SizeOverflow)
    }
}

impl crate::generator::sealed::Sealed for EventHorizonGenerator<'_> {
    fn additional_export_work_units(
        &self,
        dimensions: SceneDimensions,
        simulation_steps: u64,
    ) -> Result<Option<u64>, Error> {
        // Geometry preparation, the initial refresh, and one final refresh when steps replay.
        let cells = u64::try_from(dimensions.cell_count()).map_err(|_| Error::SizeOverflow)?;
        let refreshes = 1 + u64::from(simulation_steps != 0);
        Self::per_refresh_work(dimensions)?
            .checked_mul(refreshes)
            .and_then(|work| work.checked_add(cells.checked_mul(PREPARE_WORK_UNITS_PER_CELL)?))
            .map(Some)
            .ok_or(Error::SizeOverflow)
    }
}

impl SceneGenerator for EventHorizonGenerator<'_> {
    fn descriptor(&self) -> &'static GeneratorDescriptor {
        &EVENT_HORIZON_DESCRIPTOR
    }

    fn node_id(&self) -> &str {
        self.node_id
    }

    fn scratch_bytes(&self, _parameters: &SceneParameters) -> Result<u64, Error> {
        Ok(EVENT_HORIZON_FIXED_BYTES)
    }

    fn scratch_bytes_for_dimensions(
        &self,
        _parameters: &SceneParameters,
        dimensions: SceneDimensions,
    ) -> Result<u64, Error> {
        u64::try_from(dimensions.cell_count())
            .map_err(|_| Error::SizeOverflow)?
            .checked_mul(EVENT_HORIZON_CELL_RECORD_BYTES)
            .and_then(|bytes| bytes.checked_add(EVENT_HORIZON_FIXED_BYTES))
            .ok_or(Error::SizeOverflow)
    }

    fn additional_work_units_per_advance(
        &self,
        dimensions: SceneDimensions,
        _parameters: &SceneParameters,
        _max_catch_up_steps: u8,
    ) -> Result<u64, Error> {
        Self::per_refresh_work(dimensions)
    }

    fn prepare(
        &mut self,
        _permit: &GeneratorPreparationPermit<'_>,
        parameters: &SceneParameters,
        dimensions: SceneDimensions,
    ) -> Result<(), Error> {
        if self.node_id.is_empty()
            || self.node_id.len() > MAX_NODE_ID_BYTES
            || !self.config.is_valid()
            || self.glyph_table.glyphs().is_empty()
        {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        self.seed = derive_node_seed(parameters.seed(), self.node_id)?;
        self.simulation_hz = parameters.simulation_hz();
        self.step_index = 0;
        self.resolve_glyphs()?;
        self.build_rates();
        self.lens = None;
        self.cells.clear();
        self.cells
            .try_reserve_exact(dimensions.cell_count())
            .map_err(|_| Error::AllocationFailed)?;
        self.build_geometry(dimensions);
        Ok(())
    }

    fn step(
        &mut self,
        context: FixedStepContext,
        dimensions: SceneDimensions,
        parameters: &SceneParameters,
        snapshots: &ApprovedSnapshots<'_>,
    ) {
        // MON-004: the cursor is a small lensing mass, only while pointer consent is granted.
        self.lens = PointerLens::from_snapshots(dimensions, self.glyph_table, snapshots);
        if parameters.time_scale_q16() == 0 || !parameters.background_motion() {
            return;
        }
        self.step_index = context.step_index();
    }

    fn is_static(&self) -> bool {
        self.config.is_motionless()
    }

    fn render(&self, dimensions: SceneDimensions, output: &mut [char]) {
        if output.len() != dimensions.cell_count() || self.cells.len() != output.len() {
            output.fill(' ');
            return;
        }
        for (index, slot) in output.iter_mut().enumerate() {
            *slot = self.characters[self.shade(self.lensed_cell(index)).0];
        }
    }
}

/// Subject placement shared by both Event Horizon models (MON-004).
///
/// The hole is the scene's contained, centred square subject: its size comes from the shorter
/// side of the safe area and the layout's exact physical cell aspect keeps it round. Without a
/// host viewport the grid is shown at the glyph table's native cell size, and the legacy
/// arithmetic is kept bit-for-bit so previews and exports do not change.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SubjectGeometry {
    /// Physical cell width / height.
    pub(crate) aspect: f64,
    /// The subject square's side, in rows.
    pub(crate) shorter_rows: f64,
    /// Subject centre in fractional cell coordinates.
    pub(crate) center_x: f64,
    pub(crate) center_y: f64,
}

impl SubjectGeometry {
    pub(crate) fn new(dimensions: SceneDimensions, table: &GlyphTable) -> Self {
        let columns = f64::from(dimensions.columns());
        let rows = f64::from(dimensions.rows());
        let layout = Layout::for_table(dimensions, table);
        if !layout.is_hosted() {
            let aspect =
                f64::from(table.cell_width().max(1)) / f64::from(table.cell_height().max(1));
            let visual_width = columns * aspect;
            return Self {
                aspect,
                shorter_rows: if visual_width < rows {
                    visual_width
                } else {
                    rows
                },
                center_x: columns / 2.0,
                center_y: rows / 2.0,
            };
        }
        let frame = LAYOUT.frame(&layout);
        let (origin_x, origin_y) = frame.origin_px();
        Self {
            aspect: layout.cell_aspect(),
            shorter_rows: 2.0 * frame.unit_px() / layout.cell_height_px(),
            center_x: origin_x / layout.cell_width_px(),
            center_y: origin_y / layout.cell_height_px(),
        }
    }
}

/// Radius of the cursor's lensing influence (MON-004).
const POINTER_LENS_RADIUS: Length = Length::Vmin(8.0);
/// Einstein radius of the cursor mass, as a fraction of its influence radius.
const POINTER_LENS_EINSTEIN: f64 = 0.35;

/// The cursor as a small point-mass lens: a cheap per-frame warp of which precomputed cell
/// record each cell shows. Physical pixel space, so the lens is round on every screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PointerLens {
    x_px: f64,
    y_px: f64,
    cell_w: f64,
    cell_h: f64,
    einstein_sq: f64,
    radius: f64,
    columns: usize,
    rows: usize,
}

impl PointerLens {
    /// The lens for the approved pointer, or `None` when no pointer data was approved.
    pub(crate) fn from_snapshots(
        dimensions: SceneDimensions,
        table: &GlyphTable,
        snapshots: &ApprovedSnapshots<'_>,
    ) -> Option<Self> {
        let point = snapshots.pointer_position()?;
        let layout = Layout::for_table(dimensions, table);
        let (x_px, y_px) = layout.point_px(point);
        let radius = layout
            .resolve(POINTER_LENS_RADIUS)
            .max(layout.cell_height_px());
        let einstein = radius * POINTER_LENS_EINSTEIN;
        Some(Self {
            x_px,
            y_px,
            cell_w: layout.cell_width_px(),
            cell_h: layout.cell_height_px(),
            einstein_sq: einstein * einstein,
            radius,
            columns: dimensions.columns() as usize,
            rows: dimensions.rows() as usize,
        })
    }

    /// Index of the cell whose record appears at `index` through the lens. Cells outside the
    /// influence radius map to themselves.
    pub(crate) fn source(&self, index: usize) -> usize {
        if self.columns == 0 || index >= self.columns * self.rows {
            return index;
        }
        let (column, row) = (index % self.columns, index / self.columns);
        let dx = (column as f64 + 0.5) * self.cell_w - self.x_px;
        let dy = (row as f64 + 0.5) * self.cell_h - self.y_px;
        let distance_sq = dx * dx + dy * dy;
        let radius_sq = self.radius * self.radius;
        if distance_sq >= radius_sq || distance_sq < 1e-12 {
            return index;
        }
        let distance = distance_sq.sqrt();
        let falloff = 1.0 - distance_sq / radius_sq;
        // Point-lens deflection toward the mass, faded to zero at the influence radius.
        let deflection = (self.einstein_sq / distance * falloff * falloff).min(self.radius);
        let keep = 1.0 - deflection / distance;
        let source_x = self.x_px + dx * keep;
        let source_y = self.y_px + dy * keep;
        let source_column = (source_x / self.cell_w)
            .floor()
            .clamp(0.0, (self.columns - 1) as f64) as usize;
        let source_row = (source_y / self.cell_h)
            .floor()
            .clamp(0.0, (self.rows - 1) as f64) as usize;
        source_row * self.columns + source_column
    }
}

/// Art-directed lens model in gravitational units; a stylised approximation, not a ray tracer.
///
/// Four images of the disk are composited: the near side seen directly (in front of the shadow),
/// the far side seen directly as a thin band beside the shadow, the far side lensed into an arch
/// over the shadow, and a faint secondary arc of the far side under the shadow.
struct Lens {
    tilt: f64,
    outer: f64,
    ring_width: f64,
    arch_gain: f64,
}

impl Lens {
    fn new(tilt: f64, outer: f64, ring_width: f64) -> Self {
        Self {
            tilt,
            outer,
            ring_width,
            // The whole disk maps onto an arch about 0.6 shadow radii thick.
            arch_gain: (outer - DISK_INNER) / (CRITICAL_IMPACT * 0.6),
        }
    }

    fn sample(&self, x: f64, y: f64) -> CellGeometry {
        let impact = (x * x + y * y).sqrt();
        let mut cell = CellGeometry::default();
        let captured = impact < CRITICAL_IMPACT;
        let near = if y < 0.0 {
            self.disk_point(x, y / self.tilt, 1.0)
        } else {
            None
        };
        let mut hit = near;
        if hit.is_none() && !captured {
            let sine = y.abs() / impact;
            let lifted = impact - CRITICAL_IMPACT;
            if y >= 0.0 {
                let direct = self.disk_point(x, y / self.tilt, 0.9);
                // Lensed far side: concentric with the shadow, strongest straight above it.
                let rho = DISK_INNER + lifted * self.arch_gain;
                let arch = if rho <= self.outer {
                    let across = x / impact * rho;
                    let depth = (rho * rho - across * across).max(0.0).sqrt();
                    self.disk_point(across, depth, 0.95 * sine.sqrt())
                } else {
                    None
                };
                hit = brighter(direct, arch);
            } else {
                // Secondary image: a thin, faint arc hugging the base of the shadow.
                let rho = DISK_INNER + lifted * self.arch_gain * 2.8;
                if rho <= self.outer {
                    let across = x / impact * rho;
                    let depth = (rho * rho - across * across).max(0.0).sqrt();
                    hit = self.disk_point(across, depth, 0.55 * sine.sqrt());
                }
            }
        }
        if let Some((rho, angle, intensity)) = hit {
            cell.rho = ((rho * RHO_SCALE) as u16).max(1);
            cell.angle = angle;
            cell.disk = (intensity * 127.5).clamp(0.0, 255.0) as u8;
        }
        if captured {
            cell.flags |= FLAG_SHADOW;
        } else if near.is_none() {
            let distance = impact - CRITICAL_IMPACT;
            if distance < self.ring_width * 2.0 {
                let falloff = 1.0 - distance / (self.ring_width * 2.0);
                cell.glow = (falloff * falloff * 255.0).clamp(0.0, 255.0) as u8;
                cell.flags |= KIND_RING;
                // Tangent orientation: '-', '/', '|' or '\' by the cell's position on the ring.
                let (horizontal, vertical) = (x.abs() / impact, y.abs() / impact);
                let orientation = if vertical > 0.92 {
                    0
                } else if horizontal > 0.92 {
                    2
                } else if (x > 0.0) == (y > 0.0) {
                    3
                } else {
                    1
                };
                cell.flags |= orientation << 2;
            }
        }
        cell
    }

    /// Disk sample at in-plane coordinates (across, depth): radius, azimuth and static intensity.
    fn disk_point(&self, across: f64, depth: f64, weight: f64) -> Option<(f64, u16, f64)> {
        let rho = (across * across + depth * depth).sqrt();
        if !(DISK_INNER..=self.outer).contains(&rho) {
            return None;
        }
        let inner_edge = smoothstep((rho - DISK_INNER) / 0.7);
        let outer_edge = smoothstep((self.outer - rho) / (self.outer * 0.35));
        let ratio = DISK_INNER / rho;
        let profile = ratio * (0.6 + ratio) * 1.6 + 0.12;
        // Doppler beaming: the approaching (left) side is brighter.
        let beaming = 1.0 - 0.22 * across / rho;
        let intensity = profile * inner_edge * outer_edge * beaming * weight;
        Some((rho, turns(depth, across), intensity))
    }
}

fn brighter(a: Option<(f64, u16, f64)>, b: Option<(f64, u16, f64)>) -> Option<(f64, u16, f64)> {
    match (a, b) {
        (Some(a), Some(b)) => Some(if b.2 > a.2 { b } else { a }),
        (a, None) => a,
        (None, b) => b,
    }
}

fn smoothstep(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

pub(crate) fn degrees_to_radians(degrees: f64) -> f64 {
    degrees * (core::f64::consts::PI / 180.0)
}

/// Taylor sine for |x| <= pi/4 using only correctly rounded basic operations.
pub(crate) fn sin_small(x: f64) -> f64 {
    let x2 = x * x;
    x * (1.0 - x2 / 6.0 * (1.0 - x2 / 20.0 * (1.0 - x2 / 42.0 * (1.0 - x2 / 72.0))))
}

pub(crate) fn cos_small(x: f64) -> f64 {
    let x2 = x * x;
    1.0 - x2 / 2.0 * (1.0 - x2 / 12.0 * (1.0 - x2 / 30.0 * (1.0 - x2 / 56.0)))
}

/// atan2 as unsigned turns/65536, from an octant-reduced odd polynomial (|error| < 1e-5 rad).
pub(crate) fn turns(y: f64, x: f64) -> u16 {
    let (ax, ay) = (x.abs(), y.abs());
    if ax == 0.0 && ay == 0.0 {
        return 0;
    }
    let (small, large) = if ax > ay { (ay, ax) } else { (ax, ay) };
    let z = small / large;
    let z2 = z * z;
    let mut angle = z
        * (0.999_866_0
            + z2 * (-0.330_299_5 + z2 * (0.180_141_0 + z2 * (-0.085_133_0 + z2 * 0.020_835_1))));
    if ay > ax {
        angle = core::f64::consts::FRAC_PI_2 - angle;
    }
    if x < 0.0 {
        angle = core::f64::consts::PI - angle;
    }
    if y < 0.0 {
        angle = 2.0 * core::f64::consts::PI - angle;
    }
    let fraction = angle / (2.0 * core::f64::consts::PI);
    ((fraction * Q16) as u32 & 0xffff) as u16
}

/// SplitMix64 finalizer used for stateless lattice and star hashes.
pub(crate) fn mix(mut value: u64) -> u64 {
    value = value.wrapping_add(0x9e37_79b9_7f4a_7c15);
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

fn lattice(seed: u64, radial: u32, angular: u32) -> u32 {
    (mix(seed ^ (u64::from(radial) << 32 | u64::from(angular))) >> 48) as u32
}

/// Integer value noise over (radius, azimuth); azimuth wraps every `around` cells.
pub(crate) fn value_noise(seed: u64, rho: u16, theta: u16, radial_cell: u32, around: u32) -> u32 {
    let radial = u32::from(rho) * 256 / radial_cell;
    let (r0, rf) = (radial >> 8, radial & 255);
    let angular = u32::from(theta) * around;
    let (a0, af) = (angular >> 16, (angular >> 8) & 255);
    let a1 = (a0 + 1) % around;
    let ease = |t: u32| t * t * (768 - 2 * t) / 65_536; // smoothstep in Q8
    let (rs, as_) = (ease(rf), ease(af));
    let blend = |a: u32, b: u32, t: u32| (a * (256 - t) + b * t) / 256;
    let near = blend(lattice(seed, r0, a0), lattice(seed, r0, a1), as_);
    let far = blend(lattice(seed, r0 + 1, a0), lattice(seed, r0 + 1, a1), as_);
    blend(near, far, rs)
}

fn channel_mix(a: u32, b: u32, t: u32, shift: u32) -> u8 {
    let a = (a >> shift) & 0xff;
    let b = (b >> shift) & 0xff;
    ((a * (Q12 - t) + b * t) / Q12) as u8
}

fn mix_rgba(a: u32, b: u32, t: u32) -> [u8; 4] {
    [
        channel_mix(a, b, t, 24),
        channel_mix(a, b, t, 16),
        channel_mix(a, b, t, 8),
        channel_mix(a, b, t, 0),
    ]
}

fn scale_rgba(color: u32, amount: u32) -> [u8; 4] {
    let mut rgba = mix_rgba(color & 0xff, color, amount);
    rgba[3] = (color & 0xff) as u8;
    rgba
}

/// Maps Q12 intensity to dark brown, rim amber, then the near-white core.
fn palette(core: u32, rim: u32, intensity: u32) -> [u8; 4] {
    let alpha = (rim & 0xff) as u8;
    let mut rgba = match intensity {
        0..=599 => scale_rgba(rim, 800 + intensity * 2_400 / 600),
        600..=1_099 => scale_rgba(rim, 3_200 + (intensity - 600) * 896 / 500),
        1_100..=2_399 => mix_rgba(rim, core, (intensity - 1_100) * Q12 / 1_300),
        _ => core.to_be_bytes(),
    };
    if intensity < 2_400 {
        rgba[3] = alpha;
    }
    rgba
}
