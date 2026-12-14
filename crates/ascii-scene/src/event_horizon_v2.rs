//! Event Horizon v2: a ray-traced Schwarzschild black hole with a thin accretion disk (SCN-013).
//!
//! Every cell is supersampled on a regular sub-cell grid. Each sample is a photon traced backwards
//! from a distant observer along a null geodesic of the Schwarzschild metric (gravitational units
//! `G = c = M = 1`). Geodesics are planar, so a photon is fully described by its impact parameter
//! `b` and the angle `phi` it has swept around the hole; the orbit equation `u'' + u = 3 u^2`
//! (`u = 1 / r`) is integrated once into a bounded deflection table indexed by `b` and `phi`. The
//! observer inclination enters analytically: the photon plane through the image point meets the
//! disk plane at sweeps `phi_0 + n pi`, so order `n = 0` is the primary image (the near side in
//! front of the shadow and the lensed far side arching over it), `n = 1` the secondary image under
//! the shadow and `n = 2` the next photon-ring image. Photons with `b < 3 sqrt(3)` are captured
//! and form the solid shadow.
//!
//! The disk is optically thick, geometrically thin and Keplerian, with its inner edge at or
//! outside the innermost stable circular orbit (`r = 6`). Its emission follows the Novikov-Thorne
//! (Page-Thorne) flux profile; the local temperature `T ~ F^(1/4)` is shifted by the redshift
//! factor `g = sqrt(1 - 3/r) / (1 - Omega lambda)` (Doppler beaming plus gravitational redshift,
//! `lambda` the photon's conserved angular momentum) to an observed temperature mapped to
//! blackbody color, and the bolometric intensity scales with `g^4`. Background stars are drawn in
//! a source plane behind the hole, reached through the escape deflection of each photon, so their
//! positions bend around the shadow and smear into an Einstein ring.
//!
//! Determinism follows SCN-012: preparation uses only IEEE-754 correctly rounded operations
//! (`+ - * /` and `sqrt`) and fixed polynomial or series approximations, never a libm
//! transcendental; its results are quantized to an 8-byte record per cell. Each refresh is integer
//! arithmetic on the rational timeline `step_index / simulation_hz`: an animated streak texture is
//! advected along the orbits with Keplerian shear, tone-mapped per channel and encoded to sRGB.

use std::sync::OnceLock;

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
use crate::event_horizon::{
    PointerLens, SubjectGeometry, cos_small, degrees_to_radians, mix, sin_small, turns, value_noise,
};
use crate::generator::SceneGenerator;
use crate::params::{
    MAX_CATCH_UP_STEPS, MAX_GRID_CELLS, MAX_GRID_DIMENSION, MAX_RUNTIME_RESOURCE_BYTES,
    MAX_SIMULATION_WORK_UNITS, SceneDimensions, SceneParameters,
};
use crate::resource::GeneratorPreparationPermit;
use crate::simulation::FixedStepContext;
use crate::snapshots::ApprovedSnapshots;

/// Declared responsive placement of this scene's subject (MON-004).
pub const LAYOUT: crate::SceneLayoutPolicy = crate::SceneLayoutPolicy::CONTAIN_CENTER;

const PI: f64 = core::f64::consts::PI;
const Q16: f64 = 65_536.0;
/// Critical impact parameter `3 sqrt(3) M`: the apparent radius of the shadow.
pub const EVENT_HORIZON_V2_CRITICAL_IMPACT: f64 = 5.196_152_422_706_632;
const CRITICAL_IMPACT: f64 = EVENT_HORIZON_V2_CRITICAL_IMPACT;
const ISCO: f64 = 6.0;

/// Impact-parameter rows of the deflection table.
pub const EVENT_HORIZON_V2_LUT_ROWS: usize = 224;
/// Sweep-angle columns of the deflection table, uniform over `[0, 3 pi]`.
pub const EVENT_HORIZON_V2_LUT_COLUMNS: usize = 256;
/// Fixed size of the process-wide deflection table (orbit samples plus one escape deflection per
/// row). It is independent of grid and configuration and is counted in every runtime's scratch.
pub const EVENT_HORIZON_V2_LUT_BYTES: u64 =
    (EVENT_HORIZON_V2_LUT_ROWS * EVENT_HORIZON_V2_LUT_COLUMNS * core::mem::size_of::<u16>()
        + EVENT_HORIZON_V2_LUT_ROWS * core::mem::size_of::<f64>()) as u64;
const LUT_ROWS: usize = EVENT_HORIZON_V2_LUT_ROWS;
const LUT_COLUMNS: usize = EVENT_HORIZON_V2_LUT_COLUMNS;
const LUT_SWEEP: f64 = 3.0 * PI;
const LUT_SUBSTEPS: usize = 8;
/// `b - b_crit` of the outermost row; wider photons use the weak-field orbit.
const LUT_OUTER_SPAN: f64 = 45.0;
/// Photons still orbiting after this sweep use the strong-deflection limit for their escape.
const ESCAPE_SEARCH_SWEEP: f64 = 8.0 * PI;
const U_SCALE: f64 = 131_072.0;
const U_CAPTURED: u16 = u16::MAX;
const U_MAX_STORED: u16 = u16::MAX - 1;
/// Below this `b - b_crit` the strong-deflection logarithm is more accurate than the table.
const STRONG_DEFLECTION_SPAN: f64 = 0.05;
/// `ln(216 (7 - 4 sqrt 3)) - pi`: the Schwarzschild strong-deflection constant (Bozza 2002).
const STRONG_DEFLECTION_OFFSET: f64 = -0.400_230_039_755_256_06;
const LN_2: f64 = core::f64::consts::LN_2;
const SQRT_2: f64 = core::f64::consts::SQRT_2;
const SQRT_3: f64 = 1.732_050_807_568_877_2;

/// Logical bytes of one quantized per-cell record.
pub const EVENT_HORIZON_V2_CELL_RECORD_BYTES: u64 = core::mem::size_of::<CellRecord>() as u64;
/// Total sub-cell samples traced during one preparation; finer tiers degrade on huge grids.
pub const EVENT_HORIZON_V2_MAX_PREPARE_SAMPLES: u64 = 131_072;
const RHO_SCALE: f64 = 256.0;
const RATE_TABLE_LEN: usize = 256;
const RATE_BUCKET_SHIFT: u32 = 6;
const LEVELS: usize = 16;
const GLYPH_CLASSES: usize = 8;
const CLASS_NONE: u8 = 0;
const CLASS_HORIZONTAL: u8 = 1;
const CLASS_VERTICAL: u8 = 2;
const CLASS_DIAGONAL_POSITIVE: u8 = 3;
const CLASS_DIAGONAL_NEGATIVE: u8 = 4;
const CLASS_STAR: u8 = 5;
/// Horizontal structure sitting low in the cell (glyph ink centroid near the bottom).
const CLASS_HORIZONTAL_LOW: u8 = 6;
/// Horizontal structure sitting high in the cell.
const CLASS_HORIZONTAL_HIGH: u8 = 7;
/// Sub-cell luminance centroid offset (in cells) beyond which a partly lit horizontal cell uses
/// a low or high glyph.
const CENTROID_SHIFT: f64 = 0.17;
/// Mean-to-peak gain of the integrated photon ring inside one cell.
const RING_COVERAGE_GAIN: f64 = 2.5;
/// Minimum sub-cell samples per axis for the integrated photon ring. The ring is analytic and
/// much thinner than a cell, so point-sampling it at the low tier (or on a grid large enough to
/// hit the preparation sample cap) lands on it only in some cells and breaks it into dashes.
/// Cheaper tiers integrate the ring on this finer grid; only ring hits pay for a geodesic.
const RING_MIN_SAMPLES_PER_AXIS: u32 = 3;
const STAR_CHARACTERS: [char; 4] = ['.', '\'', '+', '*'];
const FLAG_CLASS_MASK: u8 = 0b111;
const FLAG_STAR: u8 = 1 << 3;
const FLAG_SHADOW: u8 = 1 << 4;
const FLAG_RING: u8 = 1 << 5;
const TINT_CODES: usize = 253;
const SRGB_ENTRIES: usize = 4_097;
const ONE_Q12: u64 = 4_096;
/// Luminance code `c` decodes to `2^((c - LUMINANCE_ZERO_CODE) / 16)` in Q12.
const LUMINANCE_ZERO_CODE: i32 = 160;
const BACKGROUND: [u8; 4] = [0, 0, 0, 255];
/// Fixed generator state besides cell records and the deflection table.
const FIXED_BYTES: u64 = (RATE_TABLE_LEN * core::mem::size_of::<u32>()
    + 256 * core::mem::size_of::<u32>()
    + TINT_CODES * 3 * core::mem::size_of::<u16>()
    + SRGB_ENTRIES
    + GLYPH_CLASSES * LEVELS * (core::mem::size_of::<u32>() + core::mem::size_of::<char>())
    + core::mem::size_of::<u64>() * 4) as u64;
const PREPARE_WORK_UNITS_PER_SAMPLE: u64 = 4;
const PREPARE_WORK_UNITS_PER_CELL: u64 = 16;
/// Analytic ring test of one finer ring sample on tiers below `RING_MIN_SAMPLES_PER_AXIS`. A
/// geodesic is traced only for samples on the ring, a band about one cell wide, so that cost
/// scales with the ring's perimeter rather than the grid's area and stays within this estimate.
const PREPARE_WORK_UNITS_PER_RING_SAMPLE: u64 = 1;
const EVENT_HORIZON_V2_PARAMETER_SCHEMA_VERSION: u32 = 1;
pub const EVENT_HORIZON_V2_NODE_ID: &str = "builtin.event-horizon-v2.default";

/// Unit-luminance linear sRGB (Q12) of a blackbody at 64 log-spaced temperatures from 1000 K to
/// 40000 K, from Planck's law integrated against the CIE 1931 2-degree observer (Wyman, Sloan and
/// Shirley 2013 multi-lobe fit), converted XYZ -> linear sRGB (D65), clamped at zero and
/// normalized to Rec. 709 luminance one. Precomputed so no transcendental runs at preparation.
const BLACKBODY: [[u16; 3]; 64] = [
    [17576, 503, 0],
    [16908, 701, 0],
    [16227, 903, 0],
    [15542, 1107, 0],
    [14862, 1309, 0],
    [14191, 1509, 0],
    [13535, 1704, 0],
    [12898, 1893, 0],
    [12284, 2076, 0],
    [11693, 2251, 0],
    [11129, 2419, 0],
    [10592, 2578, 0],
    [10066, 2725, 94],
    [9565, 2863, 206],
    [9092, 2991, 331],
    [8645, 3110, 470],
    [8223, 3220, 622],
    [7827, 3321, 788],
    [7455, 3413, 966],
    [7107, 3498, 1157],
    [6781, 3574, 1359],
    [6476, 3643, 1571],
    [6192, 3705, 1793],
    [5927, 3761, 2023],
    [5681, 3810, 2259],
    [5452, 3854, 2502],
    [5240, 3892, 2749],
    [5043, 3925, 2998],
    [4861, 3954, 3250],
    [4693, 3978, 3501],
    [4538, 3999, 3752],
    [4395, 4017, 4001],
    [4264, 4031, 4246],
    [4142, 4043, 4487],
    [4031, 4052, 4723],
    [3929, 4059, 4952],
    [3835, 4065, 5175],
    [3749, 4068, 5390],
    [3670, 4071, 5598],
    [3598, 4072, 5797],
    [3531, 4073, 5988],
    [3471, 4072, 6170],
    [3415, 4072, 6344],
    [3364, 4070, 6509],
    [3317, 4068, 6666],
    [3274, 4066, 6814],
    [3234, 4064, 6954],
    [3198, 4061, 7086],
    [3165, 4058, 7211],
    [3134, 4056, 7328],
    [3106, 4053, 7438],
    [3080, 4050, 7542],
    [3056, 4048, 7640],
    [3033, 4045, 7731],
    [3013, 4042, 7817],
    [2994, 4040, 7898],
    [2976, 4037, 7973],
    [2960, 4035, 8044],
    [2945, 4033, 8110],
    [2931, 4031, 8173],
    [2918, 4029, 8231],
    [2906, 4027, 8286],
    [2895, 4025, 8337],
    [2884, 4023, 8385],
];
const BLACKBODY_MIN_K: f64 = 1_000.0;
/// `ln(40000 / 1000)`.
const BLACKBODY_LN_SPAN: f64 = 3.688_879_454_113_936;

const PARAMETERS: &[ParameterDescriptor] = &[
    ParameterDescriptor {
        name: "speed",
        group: "Motion",
        kind: ParameterKind::FiniteFloat,
        minimum: Some(0.0),
        maximum: Some(10.0),
        default: ParameterDefault::Float(3.0),
        description: "Turns per minute of gas at the ISCO (6M); outer orbits follow Kepler's r^-1.5. Zero stops the disk.",
    },
    ParameterDescriptor {
        name: "inclination",
        group: "Camera",
        kind: ParameterKind::FiniteFloat,
        minimum: Some(1.0),
        maximum: Some(30.0),
        default: ParameterDefault::Float(6.0),
        description: "Observer elevation above the disk plane in degrees; small values look edge-on.",
    },
    ParameterDescriptor {
        name: "roll",
        group: "Camera",
        kind: ParameterKind::FiniteFloat,
        minimum: Some(-20.0),
        maximum: Some(20.0),
        default: ParameterDefault::Float(-4.0),
        description: "In-frame tilt of the disk in degrees.",
    },
    ParameterDescriptor {
        name: "spin",
        group: "Disk",
        kind: ParameterKind::U16,
        minimum: Some(0.0),
        maximum: Some(1.0),
        default: ParameterDefault::U16(0),
        description: "Disk rotation seen from above: 0 counterclockwise (left side approaches), 1 clockwise.",
    },
    ParameterDescriptor {
        name: "horizon",
        group: "Camera",
        kind: ParameterKind::FiniteFloat,
        minimum: Some(0.05),
        maximum: Some(0.4),
        default: ParameterDefault::Float(0.2),
        description: "Shadow radius as a fraction of the grid's shorter visual axis.",
    },
    ParameterDescriptor {
        name: "disk_inner",
        group: "Disk",
        kind: ParameterKind::FiniteFloat,
        minimum: Some(6.0),
        maximum: Some(20.0),
        default: ParameterDefault::Float(6.0),
        description: "Inner disk edge in gravitational radii; 6 is the innermost stable circular orbit.",
    },
    ParameterDescriptor {
        name: "disk_outer",
        group: "Disk",
        kind: ParameterKind::FiniteFloat,
        minimum: Some(10.0),
        maximum: Some(60.0),
        default: ParameterDefault::Float(20.0),
        description: "Outer disk edge in gravitational radii; at least 4 beyond the inner edge.",
    },
    ParameterDescriptor {
        name: "temperature",
        group: "Disk",
        kind: ParameterKind::FiniteFloat,
        minimum: Some(1_500.0),
        maximum: Some(30_000.0),
        default: ParameterDefault::Float(5_200.0),
        description: "Peak rest-frame disk temperature in kelvin (Novikov-Thorne profile).",
    },
    ParameterDescriptor {
        name: "beaming",
        group: "Disk",
        kind: ParameterKind::FiniteFloat,
        minimum: Some(0.0),
        maximum: Some(1.0),
        default: ParameterDefault::Float(0.8),
        description: "Strength of Doppler beaming and gravitational redshift; one is physical.",
    },
    ParameterDescriptor {
        name: "exposure",
        group: "Appearance",
        kind: ParameterKind::FiniteFloat,
        minimum: Some(0.1),
        maximum: Some(4.0),
        default: ParameterDefault::Float(1.0),
        description: "Linear exposure before the tone-mapping curve.",
    },
    ParameterDescriptor {
        name: "stars",
        group: "Background",
        kind: ParameterKind::FiniteFloat,
        minimum: Some(0.0),
        maximum: Some(1.0),
        default: ParameterDefault::Float(0.35),
        description: "Lensed background star density; one corresponds to about three percent of cells.",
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
        name: "quality",
        group: "Performance",
        kind: ParameterKind::U16,
        minimum: Some(0.0),
        maximum: Some(2.0),
        default: ParameterDefault::U16(2),
        description: "0 low (1 sample, 1 texture octave), 1 standard (2x2, 2), 2 high (3x3, 3).",
    },
];

/// Generator-local metadata only; the portable node is owned by the package scene registry.
pub const EVENT_HORIZON_V2_DESCRIPTOR: GeneratorDescriptor = GeneratorDescriptor {
    id: "builtin.event-horizon",
    version: 3,
    parameter_schema_version: EVENT_HORIZON_V2_PARAMETER_SCHEMA_VERSION,
    parameters: PARAMETERS,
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

/// Disk rotation as seen from above the disk (the observer's side).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EventHorizonSpin {
    /// The left side of the disk approaches the observer.
    Counterclockwise,
    /// The right side of the disk approaches the observer.
    Clockwise,
}

impl EventHorizonSpin {
    /// Parses the portable spelling used by the package schema.
    pub fn from_portable(name: &str) -> Result<Self, Error> {
        match name {
            "counterclockwise" => Ok(Self::Counterclockwise),
            "clockwise" => Ok(Self::Clockwise),
            _ => Err(Error::Malformed(MalformedReason::InvalidConfiguration)),
        }
    }

    #[must_use]
    pub const fn portable_name(self) -> &'static str {
        match self {
            Self::Counterclockwise => "counterclockwise",
            Self::Clockwise => "clockwise",
        }
    }
}

/// Sub-cell sampling and texture detail tier.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EventHorizonQuality {
    /// One sample per cell and one texture octave.
    Low,
    /// 2 x 2 samples per cell and two texture octaves.
    Standard,
    /// 3 x 3 samples per cell and three texture octaves.
    High,
}

impl EventHorizonQuality {
    /// Parses the portable spelling used by the package schema.
    pub fn from_portable(name: &str) -> Result<Self, Error> {
        match name {
            "low" => Ok(Self::Low),
            "standard" => Ok(Self::Standard),
            "high" => Ok(Self::High),
            _ => Err(Error::Malformed(MalformedReason::InvalidConfiguration)),
        }
    }

    #[must_use]
    pub const fn portable_name(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Standard => "standard",
            Self::High => "high",
        }
    }

    /// Requested samples along each cell axis before the preparation sample cap.
    #[must_use]
    pub const fn samples_per_axis(self) -> u32 {
        match self {
            Self::Low => 1,
            Self::Standard => 2,
            Self::High => 3,
        }
    }

    /// Value-noise octaves evaluated per cell and refresh.
    #[must_use]
    pub const fn texture_octaves(self) -> u64 {
        match self {
            Self::Low => 1,
            Self::Standard => 2,
            Self::High => 3,
        }
    }

    /// Declared work units per cell for one refresh.
    #[must_use]
    pub const fn work_units_per_cell(self) -> u64 {
        6 + 2 * self.texture_octaves()
    }
}

/// Portable floating-point parameters, validated by [`EventHorizonV2Config::new`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EventHorizonV2Params {
    pub speed: f64,
    pub inclination: f64,
    pub roll: f64,
    pub spin: EventHorizonSpin,
    pub horizon: f64,
    pub disk_inner: f64,
    pub disk_outer: f64,
    pub temperature: f64,
    pub beaming: f64,
    pub exposure: f64,
    pub stars: f64,
    pub twinkle: f64,
    pub quality: EventHorizonQuality,
}

/// Validated Event Horizon v2 configuration in fixed point.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EventHorizonV2Config {
    speed_q16: u32,
    inclination_q16: u32,
    roll_q16: i32,
    spin: EventHorizonSpin,
    horizon_q16: u32,
    disk_inner_q16: u32,
    disk_outer_q16: u32,
    temperature_q16: u32,
    beaming_q16: u32,
    exposure_q16: u32,
    stars_q16: u32,
    twinkle_q16: u32,
    quality: EventHorizonQuality,
}

/// Rounds `milli / 1000` to Q16 exactly as `(value * 65536.0).round()` does (no ties exist).
const fn q16(milli: i64) -> i32 {
    let scaled = milli * 65_536;
    let quotient = scaled / 1_000;
    let remainder = scaled % 1_000;
    let adjusted = if remainder * 2 >= 1_000 {
        quotient + 1
    } else if remainder * 2 <= -1_000 {
        quotient - 1
    } else {
        quotient
    };
    adjusted as i32
}

const fn uq16(milli: i64) -> u32 {
    q16(milli) as u32
}

impl EventHorizonV2Config {
    /// Validates portable values. Every number must be finite and inside its declared range, and
    /// the outer disk edge must lie at least 4 gravitational radii beyond the inner edge.
    pub fn new(params: EventHorizonV2Params) -> Result<Self, Error> {
        let ranged = |value: f64, minimum: f64, maximum: f64| {
            if value.is_finite() && (minimum..=maximum).contains(&value) {
                Ok(value)
            } else {
                Err(Error::Malformed(MalformedReason::InvalidConfiguration))
            }
        };
        let unsigned = |value: f64| (value * Q16).round() as u32;
        let inner = ranged(params.disk_inner, 6.0, 20.0)?;
        let outer = ranged(params.disk_outer, 10.0, 60.0)?;
        if outer < inner + 4.0 {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        let config = Self {
            speed_q16: unsigned(ranged(params.speed, 0.0, 10.0)?),
            inclination_q16: unsigned(ranged(params.inclination, 1.0, 30.0)?),
            roll_q16: (ranged(params.roll, -20.0, 20.0)? * Q16).round() as i32,
            spin: params.spin,
            horizon_q16: unsigned(ranged(params.horizon, 0.05, 0.4)?),
            disk_inner_q16: unsigned(inner),
            disk_outer_q16: unsigned(outer),
            temperature_q16: unsigned(ranged(params.temperature, 1_500.0, 30_000.0)?),
            beaming_q16: unsigned(ranged(params.beaming, 0.0, 1.0)?),
            exposure_q16: unsigned(ranged(params.exposure, 0.1, 4.0)?),
            stars_q16: unsigned(ranged(params.stars, 0.0, 1.0)?),
            twinkle_q16: unsigned(ranged(params.twinkle, 0.0, 1.0)?),
            quality: params.quality,
        };
        if config.is_valid() {
            Ok(config)
        } else {
            Err(Error::Malformed(MalformedReason::InvalidConfiguration))
        }
    }

    /// Parses the portable `spin` and `quality` spellings used by the package schema.
    #[allow(clippy::too_many_arguments)]
    pub fn from_portable(
        speed: f64,
        inclination: f64,
        roll: f64,
        spin: &str,
        horizon: f64,
        disk_inner: f64,
        disk_outer: f64,
        temperature: f64,
        beaming: f64,
        exposure: f64,
        stars: f64,
        twinkle: f64,
        quality: &str,
    ) -> Result<Self, Error> {
        Self::new(EventHorizonV2Params {
            speed,
            inclination,
            roll,
            spin: EventHorizonSpin::from_portable(spin)?,
            horizon,
            disk_inner,
            disk_outer,
            temperature,
            beaming,
            exposure,
            stars,
            twinkle,
            quality: EventHorizonQuality::from_portable(quality)?,
        })
    }

    /// Balanced default: near edge-on view, white-hot inner disk, amber outer disk, high quality.
    #[must_use]
    pub const fn default_preset() -> Self {
        Self {
            speed_q16: uq16(3_000),
            inclination_q16: uq16(6_000),
            roll_q16: q16(-4_000),
            spin: EventHorizonSpin::Counterclockwise,
            horizon_q16: uq16(200),
            disk_inner_q16: uq16(6_000),
            disk_outer_q16: uq16(20_000),
            temperature_q16: uq16(5_200_000),
            beaming_q16: uq16(800),
            exposure_q16: uq16(1_000),
            stars_q16: uq16(350),
            twinkle_q16: uq16(500),
            quality: EventHorizonQuality::High,
        }
    }

    /// Slower, cooler, dimmer and more inclined for low-distraction desktops.
    #[must_use]
    pub const fn calm() -> Self {
        Self {
            speed_q16: uq16(1_200),
            inclination_q16: uq16(10_000),
            roll_q16: q16(-3_000),
            horizon_q16: uq16(180),
            disk_outer_q16: uq16(18_000),
            temperature_q16: uq16(6_000_000),
            beaming_q16: uq16(450),
            exposure_q16: uq16(800),
            stars_q16: uq16(250),
            twinkle_q16: uq16(200),
            ..Self::default_preset()
        }
    }

    /// Faster, hotter, wider and fully relativistic beaming; brightness changes stay slow.
    #[must_use]
    pub const fn intense() -> Self {
        Self {
            speed_q16: uq16(7_000),
            inclination_q16: uq16(4_000),
            roll_q16: q16(-6_000),
            horizon_q16: uq16(190),
            disk_outer_q16: uq16(28_000),
            temperature_q16: uq16(10_000_000),
            beaming_q16: uq16(1_000),
            exposure_q16: uq16(1_400),
            stars_q16: uq16(500),
            twinkle_q16: uq16(800),
            ..Self::default_preset()
        }
    }

    /// The default composition with all motion removed.
    #[must_use]
    pub const fn still() -> Self {
        Self {
            speed_q16: 0,
            twinkle_q16: 0,
            ..Self::default_preset()
        }
    }

    /// Single-sample, single-octave tier with slow rotation and steady stars.
    #[must_use]
    pub const fn low_power() -> Self {
        Self {
            speed_q16: uq16(2_000),
            twinkle_q16: 0,
            stars_q16: uq16(250),
            quality: EventHorizonQuality::Low,
            ..Self::default_preset()
        }
    }

    /// Static, slightly dimmer accessibility variant used for reduced motion and fallbacks.
    #[must_use]
    pub const fn reduced_motion() -> Self {
        Self {
            speed_q16: 0,
            twinkle_q16: 0,
            exposure_q16: uq16(900),
            quality: EventHorizonQuality::Standard,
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
    pub const fn spin(self) -> EventHorizonSpin {
        self.spin
    }
    #[must_use]
    pub const fn horizon_q16(self) -> u32 {
        self.horizon_q16
    }
    #[must_use]
    pub const fn disk_inner_q16(self) -> u32 {
        self.disk_inner_q16
    }
    #[must_use]
    pub const fn disk_outer_q16(self) -> u32 {
        self.disk_outer_q16
    }
    #[must_use]
    pub const fn temperature_q16(self) -> u32 {
        self.temperature_q16
    }
    #[must_use]
    pub const fn beaming_q16(self) -> u32 {
        self.beaming_q16
    }
    #[must_use]
    pub const fn exposure_q16(self) -> u32 {
        self.exposure_q16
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
    pub const fn quality(self) -> EventHorizonQuality {
        self.quality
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
            && (6 << 16..=20 << 16).contains(&self.disk_inner_q16)
            && (10 << 16..=60 << 16).contains(&self.disk_outer_q16)
            && self.disk_outer_q16 >= self.disk_inner_q16 + (4 << 16)
            && (1_500 << 16..=30_000 << 16).contains(&self.temperature_q16)
            && self.beaming_q16 <= 1 << 16
            && (6_554..=4 << 16).contains(&self.exposure_q16)
            && self.stars_q16 <= 1 << 16
            && self.twinkle_q16 <= 1 << 16
    }
}

/// Named preset with its motion class; costs are estimates until measured.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EventHorizonV2PresetDescriptor {
    pub name: &'static str,
    pub config: EventHorizonV2Config,
    pub motion: PresetMotion,
    pub cost_is_estimate: bool,
}

pub const EVENT_HORIZON_V2_PRESETS: &[EventHorizonV2PresetDescriptor] = &[
    EventHorizonV2PresetDescriptor {
        name: "default",
        config: EventHorizonV2Config::default_preset(),
        motion: PresetMotion::Normal,
        cost_is_estimate: true,
    },
    EventHorizonV2PresetDescriptor {
        name: "calm",
        config: EventHorizonV2Config::calm(),
        motion: PresetMotion::Normal,
        cost_is_estimate: true,
    },
    EventHorizonV2PresetDescriptor {
        name: "intense",
        config: EventHorizonV2Config::intense(),
        motion: PresetMotion::Normal,
        cost_is_estimate: true,
    },
    EventHorizonV2PresetDescriptor {
        name: "still",
        config: EventHorizonV2Config::still(),
        motion: PresetMotion::Static,
        cost_is_estimate: true,
    },
    EventHorizonV2PresetDescriptor {
        name: "low-power",
        config: EventHorizonV2Config::low_power(),
        motion: PresetMotion::Normal,
        cost_is_estimate: true,
    },
    EventHorizonV2PresetDescriptor {
        name: "reduced-motion",
        config: EventHorizonV2Config::reduced_motion(),
        motion: PresetMotion::Static,
        cost_is_estimate: true,
    },
];

/// One quantized record per cell, built once during preparation.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct CellRecord {
    /// Radius of the cell's animated disk image in units of M/256; zero means none.
    rho: u16,
    /// Azimuth of that image in turns/65536, or a star's twinkle phase and rate bits.
    angle: u16,
    /// Static luminance code of the animated disk image (supersampled coverage included).
    disk: u8,
    /// Static luminance code of other disk images (photon ring, secondary image) or a star.
    glow: u8,
    /// Observed-temperature code indexing the blackbody color table.
    tint: u8,
    /// Bits 0..=2 glyph class, bit 3 star, bit 4 fully inside the shadow, bit 5 photon ring.
    flags: u8,
}

/// Process-wide geodesic table: `u = 1/r` along each impact parameter's orbit.
struct DeflectionTable {
    /// Row-major `[row][column]` Q17 inverse radii; `U_CAPTURED` once the photon has crossed the
    /// horizon, zero once it has escaped back to infinity.
    orbits: Vec<u16>,
    /// Escape deflection `sweep - pi` per row, negative for captured rows.
    escape: Vec<f64>,
}

static DEFLECTION_TABLE: OnceLock<DeflectionTable> = OnceLock::new();

fn deflection_table() -> Result<&'static DeflectionTable, Error> {
    if let Some(table) = DEFLECTION_TABLE.get() {
        return Ok(table);
    }
    let built = DeflectionTable::build()?;
    Ok(DEFLECTION_TABLE.get_or_init(|| built))
}

/// Impact parameter of a table row: quartic spacing concentrates rows at the photon sphere.
fn row_impact(row: usize) -> f64 {
    let sigma = -1.0 + 2.0 * row as f64 / (LUT_ROWS - 1) as f64;
    let s4 = sigma * sigma * sigma * sigma;
    if sigma < 0.0 {
        CRITICAL_IMPACT * (1.0 - s4)
    } else {
        CRITICAL_IMPACT + LUT_OUTER_SPAN * s4
    }
}

/// Fractional row of an impact parameter inside the table span.
fn impact_row(b: f64) -> f64 {
    let sigma = if b < CRITICAL_IMPACT {
        -((CRITICAL_IMPACT - b) / CRITICAL_IMPACT).sqrt().sqrt()
    } else {
        ((b - CRITICAL_IMPACT) / LUT_OUTER_SPAN).sqrt().sqrt()
    };
    (sigma + 1.0) * (LUT_ROWS - 1) as f64 / 2.0
}

fn binet(u: f64) -> f64 {
    3.0 * u * u - u
}

/// One classical Runge-Kutta step of `u'' = 3u^2 - u`.
fn rk4(u: f64, v: f64, h: f64) -> (f64, f64) {
    let k1u = v;
    let k1v = binet(u);
    let k2u = v + 0.5 * h * k1v;
    let k2v = binet(u + 0.5 * h * k1u);
    let k3u = v + 0.5 * h * k2v;
    let k3v = binet(u + 0.5 * h * k2u);
    let k4u = v + h * k3v;
    let k4v = binet(u + h * k3u);
    (
        u + h / 6.0 * (k1u + 2.0 * k2u + 2.0 * k3u + k4u),
        v + h / 6.0 * (k1v + 2.0 * k2v + 2.0 * k3v + k4v),
    )
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum OrbitState {
    Active,
    Captured,
    Escaped,
}

impl DeflectionTable {
    fn build() -> Result<Self, Error> {
        let mut orbits = Vec::new();
        orbits
            .try_reserve_exact(LUT_ROWS * LUT_COLUMNS)
            .map_err(|_| Error::AllocationFailed)?;
        let mut escape = Vec::new();
        escape
            .try_reserve_exact(LUT_ROWS)
            .map_err(|_| Error::AllocationFailed)?;
        orbits.resize(LUT_ROWS * LUT_COLUMNS, 0);
        for row in 0..LUT_ROWS {
            let b = row_impact(row);
            let deflection =
                Self::trace_row(b, &mut orbits[row * LUT_COLUMNS..(row + 1) * LUT_COLUMNS]);
            escape.push(deflection);
        }
        Ok(Self { orbits, escape })
    }

    /// Integrates one orbit from the observer (`u = 0`, `u' = 1/b`) and stores `u` at every
    /// column; returns the escape deflection, or -1 for a captured photon.
    fn trace_row(b: f64, columns: &mut [u16]) -> f64 {
        let h = LUT_SWEEP / ((LUT_COLUMNS - 1) * LUT_SUBSTEPS) as f64;
        let (mut u, mut v) = (0.0, 1.0 / b);
        let mut state = OrbitState::Active;
        let mut deflection = -1.0;
        columns[0] = 0;
        let mut column = 1;
        let mut step = 0usize;
        loop {
            if state == OrbitState::Active {
                let (next_u, next_v) = rk4(u, v, h);
                if next_u >= 0.5 {
                    state = OrbitState::Captured;
                } else if next_u <= 0.0 && next_v < 0.0 {
                    // Linear interpolation of the zero crossing on the outbound leg.
                    let sweep = step as f64 * h + h * u / (u - next_u);
                    deflection = sweep - PI;
                    state = OrbitState::Escaped;
                }
                u = next_u;
                v = next_v;
            }
            step += 1;
            if step.is_multiple_of(LUT_SUBSTEPS) && column < LUT_COLUMNS {
                columns[column] = match state {
                    OrbitState::Captured => U_CAPTURED,
                    OrbitState::Escaped => 0,
                    OrbitState::Active => {
                        ((u * U_SCALE).round() as u32).min(u32::from(U_MAX_STORED)) as u16
                    }
                };
                column += 1;
            }
            let done = column >= LUT_COLUMNS && state != OrbitState::Active;
            if done || step as f64 * h >= ESCAPE_SEARCH_SWEEP {
                break;
            }
        }
        if state == OrbitState::Active && b > CRITICAL_IMPACT {
            deflection = strong_deflection(b);
        }
        deflection
    }

    /// Inverse radius at sweep `phi`; `None` once the photon has been captured.
    fn orbit_u(&self, b: f64, phi: f64) -> Option<f64> {
        let row = impact_row(b).clamp(0.0, (LUT_ROWS - 1) as f64);
        let column =
            (phi / LUT_SWEEP * (LUT_COLUMNS - 1) as f64).clamp(0.0, (LUT_COLUMNS - 1) as f64);
        let (r0, c0) = (row as usize, column as usize);
        let (r1, c1) = ((r0 + 1).min(LUT_ROWS - 1), (c0 + 1).min(LUT_COLUMNS - 1));
        let (fr, fc) = (row - r0 as f64, column - c0 as f64);
        let corners = [
            ((1.0 - fr) * (1.0 - fc), self.orbits[r0 * LUT_COLUMNS + c0]),
            ((1.0 - fr) * fc, self.orbits[r0 * LUT_COLUMNS + c1]),
            (fr * (1.0 - fc), self.orbits[r1 * LUT_COLUMNS + c0]),
            (fr * fc, self.orbits[r1 * LUT_COLUMNS + c1]),
        ];
        let (mut captured, mut weight, mut sum) = (0.0, 0.0, 0.0);
        for (w, value) in corners {
            if value == U_CAPTURED {
                captured += w;
            } else {
                weight += w;
                sum += w * f64::from(value) / U_SCALE;
            }
        }
        if captured > 0.5 || weight <= 0.0 {
            None
        } else {
            Some(sum / weight)
        }
    }

    /// Escape deflection of an uncaptured photon.
    fn deflection(&self, b: f64) -> f64 {
        if b >= CRITICAL_IMPACT + LUT_OUTER_SPAN {
            // Second-order weak-field deflection.
            return 4.0 / b + 15.0 * PI / (4.0 * b * b);
        }
        if b - CRITICAL_IMPACT < STRONG_DEFLECTION_SPAN {
            return strong_deflection(b.max(CRITICAL_IMPACT * (1.0 + 1.0e-12)));
        }
        let row = impact_row(b).clamp(0.0, (LUT_ROWS - 1) as f64);
        let r0 = row as usize;
        let r1 = (r0 + 1).min(LUT_ROWS - 1);
        let fraction = row - r0 as f64;
        let (a, c) = (self.escape[r0], self.escape[r1]);
        if a < 0.0 || c < 0.0 {
            return strong_deflection(b);
        }
        a + (c - a) * fraction
    }
}

/// Strong-deflection limit `-ln(b/b_c - 1) + offset` for photons grazing the photon sphere.
fn strong_deflection(b: f64) -> f64 {
    -ln(b / CRITICAL_IMPACT - 1.0) + STRONG_DEFLECTION_OFFSET
}

/// Natural logarithm from exact binary scaling and the atanh series (|z| <= 0.172, 14 terms).
fn ln(x: f64) -> f64 {
    if x.is_nan() || x <= 0.0 || !x.is_finite() {
        return 0.0;
    }
    let mut m = x;
    let mut exponent = 0i32;
    while m >= 2.0 {
        m *= 0.5;
        exponent += 1;
    }
    while m < 1.0 {
        m *= 2.0;
        exponent -= 1;
    }
    if m > SQRT_2 {
        m *= 0.5;
        exponent += 1;
    }
    let z = (m - 1.0) / (m + 1.0);
    let z2 = z * z;
    let mut term = z;
    let mut sum = 0.0;
    for k in 0..14 {
        sum += term / f64::from(2 * k + 1);
        term *= z2;
    }
    2.0 * sum + f64::from(exponent) * LN_2
}

/// atan2 in radians from the same octant-reduced polynomial as the v1 azimuth.
fn atan2(y: f64, x: f64) -> f64 {
    let (ax, ay) = (x.abs(), y.abs());
    if ax == 0.0 && ay == 0.0 {
        return 0.0;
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
        angle = PI - angle;
    }
    if y < 0.0 { -angle } else { angle }
}

/// Novikov-Thorne (Page-Thorne, a = 0) flux shape with a zero-torque inner edge at `inner`.
fn disk_flux(r: f64, inner: f64) -> f64 {
    if r <= inner {
        return 0.0;
    }
    let (x, x0) = (r.sqrt(), inner.sqrt());
    let log = ln(((x + SQRT_3) * (x0 - SQRT_3)) / ((x - SQRT_3) * (x0 + SQRT_3)));
    let bracket = x - x0 + SQRT_3 / 2.0 * log;
    (bracket / ((r - 3.0) * r * r * x)).max(0.0)
}

/// What a traced sample sees.
#[derive(Clone, Copy)]
enum Hit {
    Shadow,
    Disk {
        order: usize,
        r: f64,
        azimuth: u16,
        luminance: f64,
        temperature: f64,
    },
    Sky {
        star: Option<(f64, u64)>,
    },
}

/// Configuration-derived constants for tracing one preparation.
struct Camera<'t> {
    table: &'t DeflectionTable,
    sin_inclination: f64,
    cos_inclination: f64,
    inner: f64,
    outer: f64,
    fade_start: f64,
    flux_peak: f64,
    temperature: f64,
    beaming: f64,
    brightness: f64,
    spin: f64,
    lens_distance: f64,
    star_cell: f64,
    star_radius: f64,
    star_threshold: u64,
    ring_width: f64,
    seed: u64,
}

/// Visual brightness of the flux peak seen at `g = 1` and unit exposure, before tone mapping.
const PEAK_LUMINANCE: f64 = 3.6;
/// Einstein radius of the background lens in units of the shadow radius.
const EINSTEIN_RADIUS_IN_SHADOWS: f64 = 2.3;
/// Images of order three and above, as a fraction of the disk's inner surface brightness.
const PHOTON_RING_GAIN: f64 = 1.6;
/// Radius whose emission the photon-ring images carry, in units of the inner edge.
const PHOTON_RING_SOURCE: f64 = 1.3;

impl Camera<'_> {
    /// Traces the photon arriving at disk-frame image coordinates `(x, y)` (in M, `y` up).
    fn trace(&self, x: f64, y: f64) -> Hit {
        let b = (x * x + y * y).sqrt();
        if b < 1.0e-9 {
            return Hit::Shadow;
        }
        let (cos_psi, sin_psi) = (x / b, y / b);
        // The photon plane meets the disk plane at sweeps phi_0 + n pi, phi_0 in (0, pi).
        let a = self.sin_inclination;
        let c = sin_psi * self.cos_inclination;
        let norm = (a * a + c * c).sqrt();
        let (sin_phi0, cos_phi0) = (a / norm, -c / norm);
        let phi0 = atan2(sin_phi0, cos_phi0);
        for order in 0..3 {
            let phi = phi0 + order as f64 * PI;
            let sign = if order % 2 == 0 { 1.0 } else { -1.0 };
            let (sin_phi, cos_phi) = (sign * sin_phi0, sign * cos_phi0);
            let u = if b >= CRITICAL_IMPACT + LUT_OUTER_SPAN {
                let one_minus = 1.0 - cos_phi;
                Some((sin_phi / b + one_minus * one_minus / (b * b)).max(0.0))
            } else {
                self.table.orbit_u(b, phi)
            };
            let Some(u) = u else {
                return Hit::Shadow;
            };
            if u * self.outer < 1.0 || u * self.inner > 1.0 {
                continue;
            }
            let r = 1.0 / u;
            // Crossing point in disk coordinates: x right, y toward the observer.
            let px = sin_phi * cos_psi;
            let py = cos_phi * self.cos_inclination - sin_phi * sin_psi * self.sin_inclination;
            return self.emit(order, r, x, turns(py, px));
        }
        Hit::Sky {
            star: self.star(x, y, b),
        }
    }

    /// Orders three and above pile up exponentially close to `b_crit` (each about `e^-pi`
    /// narrower); below cell resolution they are integrated as one continuous ring just outside
    /// the shadow that keeps the disk's Doppler asymmetry.
    fn photon_ring(&self, x: f64, y: f64) -> Option<Hit> {
        let b = (x * x + y * y).sqrt();
        let distance = b - CRITICAL_IMPACT;
        if !(0.0..self.ring_width).contains(&distance) {
            return None;
        }
        let falloff = 1.0 - distance / self.ring_width;
        match self.emit(2, self.inner * PHOTON_RING_SOURCE, x, turns(y, x)) {
            Hit::Disk {
                order,
                r,
                azimuth,
                luminance,
                temperature,
            } => Some(Hit::Disk {
                order,
                r,
                azimuth,
                luminance: luminance * PHOTON_RING_GAIN * falloff * falloff,
                temperature,
            }),
            _ => None,
        }
    }

    fn emit(&self, order: usize, r: f64, image_x: f64, azimuth: u16) -> Hit {
        let flux = disk_flux(r, self.inner) / self.flux_peak;
        let fade = if r > self.fade_start {
            let t = (self.outer - r) / (self.outer - self.fade_start);
            t * t * (3.0 - 2.0 * t)
        } else {
            1.0
        };
        // lambda = L_z / E = -alpha sin(theta_obs) for a counterclockwise disk (left approaches).
        let lambda = -self.spin * image_x * self.cos_inclination;
        let omega = 1.0 / (r * r.sqrt());
        let g = (1.0 - 3.0 / r).sqrt() / (1.0 - omega * lambda);
        let g = 1.0 + self.beaming * (g - 1.0);
        let g2 = g * g;
        let temperature = self.temperature * flux.sqrt().sqrt() * g;
        Hit::Disk {
            order,
            r,
            azimuth,
            luminance: self.brightness * flux * fade * g2 * g2,
            temperature,
        }
    }

    /// Star seen through the lens: the photon left a source plane behind the hole at
    /// `beta = b - D alpha(b)`, so images bend around the shadow and smear near the Einstein ring.
    fn star(&self, x: f64, y: f64, b: f64) -> Option<(f64, u64)> {
        if self.star_threshold == 0 {
            return None;
        }
        let beta = b - self.lens_distance * self.table.deflection(b);
        let (sx, sy) = (x / b * beta / self.star_cell, y / b * beta / self.star_cell);
        let (fx, fy) = (floor(sx), floor(sy));
        let hash = mix(self.seed
            ^ (fx as i64 as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)
            ^ (fy as i64 as u64).wrapping_mul(0xc2b2_ae3d_27d4_eb4f));
        if hash & 0xffff_ffff >= self.star_threshold {
            return None;
        }
        let jitter = |bits: u64| 0.2 + 0.6 * ((bits & 0xffff) as f64 / 65_535.0);
        let (cx, cy) = (fx + jitter(hash >> 16), fy + jitter(hash >> 32));
        let (dx, dy) = (sx - cx, sy - cy);
        let distance2 = (dx * dx + dy * dy) * self.star_cell * self.star_cell;
        let radius2 = self.star_radius * self.star_radius;
        if distance2 >= radius2 {
            return None;
        }
        let level = ((hash >> 48) & 0xff) as f64 / 255.0;
        let brightness = 0.08 + 1.3 * level * level * level;
        Some((brightness * (1.0 - distance2 / radius2), hash))
    }
}

fn floor(value: f64) -> f64 {
    let truncated = value as i64 as f64;
    if truncated > value {
        truncated - 1.0
    } else {
        truncated
    }
}

/// Per-cell supersampling accumulator.
#[derive(Clone, Copy, Default)]
struct Accumulator {
    luminance: [f64; 3],
    luminance_r: [f64; 3],
    luminance_temperature: [f64; 3],
    brightest: [(f64, u16); 3],
    shadow: u32,
    star: Option<(f64, u64)>,
    ring: Option<(f64, f64, f64, u16)>,
    ring_sum: f64,
    centroid_sum: f64,
    centroid_weight: f64,
    lit: u32,
}

impl Accumulator {
    /// The integrated photon ring is narrower than a cell; its coverage is boosted (up to its
    /// peak) so it reads as a continuous line instead of fading where it crosses a cell corner.
    /// `weight` is the share of one main sample that this ring sample stands for; the peak
    /// stays a per-sample value so the full-coverage cap is the same on every tier.
    fn add_ring(&mut self, hit: Hit, weight: f64) {
        if let Hit::Disk {
            r,
            azimuth,
            luminance,
            temperature,
            ..
        } = hit
        {
            self.ring_sum += luminance * weight;
            if self.ring.is_none_or(|best| luminance > best.0) {
                self.ring = Some((luminance, r, temperature, azimuth));
            }
        }
    }

    /// Records where in the cell a lit sample sits (`offset` in cells, down positive).
    fn weigh(&mut self, luminance: f64, offset: f64) {
        if luminance > 0.0 {
            self.weigh_centroid(luminance, offset);
            self.lit += 1;
        }
    }

    /// Centroid contribution of a finer ring sample, which is not one of the cell's main
    /// samples and so does not count towards how many of them are lit.
    fn weigh_centroid(&mut self, luminance: f64, offset: f64) {
        if luminance > 0.0 {
            self.centroid_sum += luminance * offset;
            self.centroid_weight += luminance;
        }
    }

    fn finish_ring(&mut self, samples: f64) {
        if let Some((peak, r, temperature, azimuth)) = self.ring {
            let total = (self.ring_sum * RING_COVERAGE_GAIN).min(peak * samples);
            self.add(Hit::Disk {
                order: 2,
                r,
                azimuth,
                luminance: total,
                temperature,
            });
        }
    }

    fn add(&mut self, hit: Hit) {
        match hit {
            Hit::Shadow => self.shadow += 1,
            Hit::Disk {
                order,
                r,
                azimuth,
                luminance,
                temperature,
            } => {
                self.luminance[order] += luminance;
                self.luminance_r[order] += luminance * r;
                self.luminance_temperature[order] += luminance * temperature;
                if luminance > self.brightest[order].0 || self.brightest[order].0 == 0.0 {
                    self.brightest[order] = (luminance, azimuth);
                }
            }
            Hit::Sky { star: Some(star) } => {
                if self.star.is_none_or(|best| star.0 > best.0) {
                    self.star = Some(star);
                }
            }
            Hit::Sky { star: None } => {}
        }
    }
}

/// Deterministic lensed accretion-disk scene borrowing the immutable glyph table.
pub struct EventHorizonV2Generator<'a> {
    glyph_table: &'a GlyphTable,
    config: EventHorizonV2Config,
    node_id: &'a str,
    seed: u64,
    step_index: u64,
    simulation_hz: u16,
    samples_per_axis: u32,
    cells: Vec<CellRecord>,
    rates: [u32; RATE_TABLE_LEN],
    luminance: [u32; 256],
    colors: [[u16; 3]; TINT_CODES],
    srgb: [u8; SRGB_ENTRIES],
    glyphs: [[u32; LEVELS]; GLYPH_CLASSES],
    characters: [[char; LEVELS]; GLYPH_CLASSES],
    lens: Option<PointerLens>,
}

impl<'a> EventHorizonV2Generator<'a> {
    #[must_use]
    pub const fn new(glyph_table: &'a GlyphTable, config: EventHorizonV2Config) -> Self {
        Self {
            glyph_table,
            config,
            node_id: EVENT_HORIZON_V2_NODE_ID,
            seed: 0,
            step_index: 0,
            simulation_hz: 60,
            samples_per_axis: 1,
            cells: Vec::new(),
            rates: [0; RATE_TABLE_LEN],
            luminance: [0; 256],
            colors: [[0; 3]; TINT_CODES],
            srgb: [0; SRGB_ENTRIES],
            glyphs: [[0; LEVELS]; GLYPH_CLASSES],
            characters: [[' '; LEVELS]; GLYPH_CLASSES],
            lens: None,
        }
    }

    #[must_use]
    pub const fn with_node_id(mut self, node_id: &'a str) -> Self {
        self.node_id = node_id;
        self
    }

    #[must_use]
    pub const fn config(&self) -> EventHorizonV2Config {
        self.config
    }

    /// Sub-cell samples per axis after applying the preparation sample cap to the quality tier.
    #[must_use]
    pub fn effective_samples_per_axis(quality: EventHorizonQuality, cells: usize) -> u32 {
        let cells = (cells as u64).max(1);
        let mut samples = quality.samples_per_axis();
        while samples > 1
            && cells * u64::from(samples) * u64::from(samples)
                > EVENT_HORIZON_V2_MAX_PREPARE_SAMPLES
        {
            samples -= 1;
        }
        samples
    }

    /// Samples per axis chosen by the last preparation.
    #[must_use]
    pub const fn samples_per_axis(&self) -> u32 {
        self.samples_per_axis
    }

    fn build_tables(&mut self) {
        // Keplerian angular rate in Q16 turns per second: `speed` turns per minute at r = 6.
        let isco_rate = f64::from(self.config.speed_q16) / 60.0;
        for (bucket, rate) in self.rates.iter_mut().enumerate() {
            let r = ((bucket as f64) + 0.5) * f64::from(1u32 << RATE_BUCKET_SHIFT) / RHO_SCALE;
            let ratio = if r <= ISCO { 1.0 } else { ISCO / r };
            *rate = (isco_rate * ratio * ratio.sqrt()) as u32;
        }
        // Luminance codes: 2^(1/16) steps, built by repeated exact-rounded multiplication.
        let step = SQRT_2.sqrt().sqrt().sqrt();
        let mut value = 4_096.0;
        for _ in 0..LUMINANCE_ZERO_CODE {
            value /= step;
        }
        for (code, entry) in self.luminance.iter_mut().enumerate() {
            *entry = if code == 0 { 0 } else { value.round() as u32 };
            value *= step;
        }
        for (code, color) in self.colors.iter_mut().enumerate() {
            let position = code as f64 / 4.0;
            let lower = (position as usize).min(BLACKBODY.len() - 2);
            let fraction = position - lower as f64;
            for channel in 0..3 {
                let a = f64::from(BLACKBODY[lower][channel]);
                let b = f64::from(BLACKBODY[lower + 1][channel]);
                color[channel] = (a + (b - a) * fraction).round() as u16;
            }
        }
        for (index, entry) in self.srgb.iter_mut().enumerate() {
            *entry = (encode_srgb(index as f64 / 4_096.0) * 255.0).round() as u8;
        }
    }

    /// Picks a glyph per (orientation class, luminance level) from measured coverage and edge
    /// orientation, the same glyph metrics the structural converter scores against.
    fn build_glyphs(&mut self) -> Result<(), Error> {
        let records = self.glyph_table.glyphs();
        let blank = match_coverage(self.glyph_table, 0.0)?;
        let maximum = records
            .iter()
            .map(|record| f64::from(record.mean_coverage()))
            .fold(0.0, f64::max);
        // Stars prefer point-like characters when the table has them, densest last.
        let star_points: Vec<u32> = STAR_CHARACTERS
            .iter()
            .filter_map(|wanted| {
                records
                    .iter()
                    .position(|record| record.character() == *wanted)
                    .and_then(|position| u32::try_from(position).ok())
            })
            .collect();
        for class in 0..GLYPH_CLASSES {
            for level in 0..LEVELS {
                let index = if level == 0 || maximum <= 0.0 {
                    blank
                } else if class == usize::from(CLASS_STAR) && star_points.len() >= 2 {
                    star_points[(level - 1) * star_points.len() / (LEVELS - 1)]
                } else {
                    self.best_glyph(class as u8, level, maximum)?
                        .unwrap_or(blank)
                };
                self.glyphs[class][level] = index;
                self.characters[class][level] = records[index as usize].character();
            }
        }
        Ok(())
    }

    /// Scores coverage distance plus edge-orientation mismatch; oriented classes only accept
    /// glyphs whose measured edges mostly run in that direction when any exist.
    fn best_glyph(&self, class: u8, level: usize, maximum: f64) -> Result<Option<u32>, Error> {
        let target = maximum * level as f64 / (LEVELS - 1) as f64;
        let mut best: Option<(bool, f64, u32)> = None;
        for (position, record) in self.glyph_table.glyphs().iter().enumerate() {
            let coverage = f64::from(record.mean_coverage());
            if coverage.is_nan() || coverage <= 0.0 {
                continue;
            }
            let edges = record.edge_orientation();
            let fractions = [
                f64::from(edges.horizontal()),
                f64::from(edges.vertical()),
                f64::from(edges.diagonal_positive()),
                f64::from(edges.diagonal_negative()),
            ];
            // Ink centroid from the top edge, as a fraction of the cell height.
            let height = f64::from(self.glyph_table.cell_height().max(1));
            let centroid = record
                .centroid()
                .map_or(0.5, |centroid| f64::from(centroid.y()) / height);
            let (weight, affinity) = match class {
                CLASS_HORIZONTAL_LOW => (0.6, (2.0 * centroid - 1.0).clamp(0.0, 1.0)),
                CLASS_HORIZONTAL_HIGH => (0.6, (1.0 - 2.0 * centroid).clamp(0.0, 1.0)),
                CLASS_HORIZONTAL => (0.5, fractions[0]),
                CLASS_VERTICAL => (0.5, fractions[1]),
                CLASS_DIAGONAL_POSITIVE => (0.5, fractions[2]),
                CLASS_DIAGONAL_NEGATIVE => (0.5, fractions[3]),
                _ => {
                    let peak = fractions.iter().copied().fold(0.0, f64::max);
                    (0.25, 1.0 - (peak - 0.25).max(0.0) / 0.75)
                }
            };
            let aligned = class == CLASS_NONE || class == CLASS_STAR || affinity >= 0.3;
            let score = (coverage - target).abs() / maximum + weight * (1.0 - affinity);
            let position = u32::try_from(position).map_err(|_| Error::SizeOverflow)?;
            let better = match best {
                None => true,
                Some((best_aligned, best_score, _)) => {
                    (aligned && !best_aligned) || (aligned == best_aligned && score < best_score)
                }
            };
            if better {
                best = Some((aligned, score, position));
            }
        }
        Ok(best.map(|(_, _, position)| position))
    }

    fn encode_luminance(&self, value: f64) -> u8 {
        let q12 = value * 4_096.0;
        if q12.is_nan() || q12 < f64::from(self.luminance[1]) {
            return 0;
        }
        let mut code = 1usize;
        while code < 255 && f64::from(self.luminance[code + 1]) <= q12 {
            code += 1;
        }
        if code < 255 {
            let (low, high) = (
                f64::from(self.luminance[code]),
                f64::from(self.luminance[code + 1]),
            );
            if q12 * q12 > low * high {
                code += 1;
            }
        }
        code as u8
    }

    fn build_geometry(&mut self, dimensions: SceneDimensions, table: &DeflectionTable) {
        let columns = dimensions.columns();
        let rows = dimensions.rows();
        let subject = SubjectGeometry::new(dimensions, self.glyph_table);
        let aspect = subject.aspect;
        let shadow_rows = subject.shorter_rows * f64::from(self.config.horizon_q16) / Q16;
        // Gravitational radii per row and per column.
        let scale = CRITICAL_IMPACT / shadow_rows.max(0.25);
        let column_scale = scale * aspect;
        let inclination = degrees_to_radians(f64::from(self.config.inclination_q16) / Q16);
        let roll = degrees_to_radians(f64::from(self.config.roll_q16) / Q16);
        let (roll_sin, roll_cos) = (sin_small(roll), cos_small(roll));
        let inner = f64::from(self.config.disk_inner_q16) / Q16;
        let outer = f64::from(self.config.disk_outer_q16) / Q16;
        let mut flux_peak = 0.0;
        for step in 1..=256 {
            let r = inner + (outer - inner) * f64::from(step) / 256.0;
            let flux = disk_flux(r, inner);
            if flux > flux_peak {
                flux_peak = flux;
            }
        }
        let einstein = EINSTEIN_RADIUS_IN_SHADOWS * CRITICAL_IMPACT;
        let camera = Camera {
            table,
            sin_inclination: sin_small(inclination),
            cos_inclination: cos_small(inclination),
            inner,
            outer,
            fade_start: outer - (outer - inner) * 0.3,
            flux_peak: if flux_peak > 0.0 { flux_peak } else { 1.0 },
            temperature: f64::from(self.config.temperature_q16) / Q16,
            beaming: f64::from(self.config.beaming_q16) / Q16,
            brightness: PEAK_LUMINANCE * f64::from(self.config.exposure_q16) / Q16,
            spin: match self.config.spin {
                EventHorizonSpin::Counterclockwise => 1.0,
                EventHorizonSpin::Clockwise => -1.0,
            },
            lens_distance: einstein * einstein / 4.0,
            star_cell: 2.4 * scale,
            star_radius: 0.28 * scale,
            star_threshold: (u64::from(self.config.stars_q16) * 0x4ccc_cccc) >> 16,
            ring_width: (0.45 * scale).max(0.2),
            seed: self.seed,
        };
        let samples = self.samples_per_axis;
        let sample_count = f64::from(samples * samples);
        let ring_supersampled = samples < RING_MIN_SAMPLES_PER_AXIS;
        let ring_samples = samples.max(RING_MIN_SAMPLES_PER_AXIS);
        let ring_weight = sample_count / f64::from(ring_samples * ring_samples);
        let (center_x, center_y) = (subject.center_x, subject.center_y);
        let disk_frame = |screen_x: f64, screen_y: f64| {
            (
                screen_x * roll_cos + screen_y * roll_sin,
                screen_y * roll_cos - screen_x * roll_sin,
            )
        };
        let image_point = |column: f64, row: f64| {
            let screen_x = (column - center_x) * column_scale;
            let screen_y = (center_y - row) * scale;
            disk_frame(screen_x, screen_y)
        };
        for row in 0..rows {
            for column in 0..columns {
                let mut accumulator = Accumulator::default();
                for sy in 0..samples {
                    for sx in 0..samples {
                        let fx = f64::from(column) + (f64::from(sx) + 0.5) / f64::from(samples);
                        let fy = f64::from(row) + (f64::from(sy) + 0.5) / f64::from(samples);
                        let (x, y) = image_point(fx, fy);
                        let hit = camera.trace(x, y);
                        let offset = (f64::from(sy) + 0.5) / f64::from(samples) - 0.5;
                        // The opaque primary image hides the ring; everything else shows it.
                        if !ring_supersampled
                            && !matches!(hit, Hit::Disk { order: 0, .. })
                            && let Some(ring) = camera.photon_ring(x, y)
                        {
                            if let Hit::Disk { luminance, .. } = ring {
                                accumulator.weigh(luminance, offset);
                            }
                            accumulator.add_ring(ring, 1.0);
                        }
                        if let Hit::Disk { luminance, .. } = hit {
                            accumulator.weigh(luminance, offset);
                        }
                        accumulator.add(hit);
                    }
                }
                if ring_supersampled {
                    // Each finer ring sample stands for `sample_count / ring_count` main samples,
                    // so the cell's luminance normalisation is unchanged.
                    for sy in 0..ring_samples {
                        for sx in 0..ring_samples {
                            let fx =
                                f64::from(column) + (f64::from(sx) + 0.5) / f64::from(ring_samples);
                            let fy =
                                f64::from(row) + (f64::from(sy) + 0.5) / f64::from(ring_samples);
                            let (x, y) = image_point(fx, fy);
                            let Some(ring) = camera.photon_ring(x, y) else {
                                continue;
                            };
                            if matches!(camera.trace(x, y), Hit::Disk { order: 0, .. }) {
                                continue;
                            }
                            let offset = (f64::from(sy) + 0.5) / f64::from(ring_samples) - 0.5;
                            if let Hit::Disk { luminance, .. } = ring {
                                accumulator.weigh_centroid(luminance * ring_weight, offset);
                            }
                            accumulator.add_ring(ring, ring_weight);
                        }
                    }
                }
                accumulator.finish_ring(sample_count);
                let (cx, cy) = (f64::from(column) + 0.5, f64::from(row) + 0.5);
                let mut cell = CellRecord::default();
                // The brightest disk image is animated; other images stay as static glow.
                let mut order = 0;
                for candidate in 1..3 {
                    if accumulator.luminance[candidate] > accumulator.luminance[order] {
                        order = candidate;
                    }
                }
                let total: f64 = accumulator.luminance.iter().sum();
                let mut tint_temperature = 0.0;
                if accumulator.luminance[order] > 0.0 {
                    let luminance = accumulator.luminance[order];
                    let r = accumulator.luminance_r[order] / luminance;
                    cell.disk = self.encode_luminance(luminance / sample_count);
                    if cell.disk != 0 {
                        cell.rho = ((r * RHO_SCALE).round() as u32).clamp(1, 0xffff) as u16;
                        cell.angle = accumulator.brightest[order].1;
                        // Disk images read as horizontal streaks along their orbits; the thin
                        // photon ring follows its own tangent.
                        cell.flags |= if order == 2 {
                            FLAG_RING | ring_class(cx, cy, center_x, center_y, aspect)
                        } else {
                            CLASS_HORIZONTAL
                        };
                    }
                }
                if total > 0.0 {
                    tint_temperature =
                        accumulator.luminance_temperature.iter().sum::<f64>() / total;
                }
                let glow = total - accumulator.luminance[order];
                if glow > 0.0 {
                    cell.glow = self.encode_luminance(glow / sample_count);
                    if cell.disk == 0 && cell.glow != 0 {
                        cell.flags = (cell.flags & !FLAG_CLASS_MASK)
                            | ring_class(cx, cy, center_x, center_y, aspect);
                    }
                }
                if cell.disk == 0
                    && cell.glow == 0
                    && let Some((brightness, hash)) = accumulator.star
                {
                    cell.glow = self.encode_luminance(brightness);
                    if cell.glow != 0 {
                        cell.flags = CLASS_STAR | FLAG_STAR;
                        cell.angle = (hash >> 24) as u16;
                        let t = ((hash >> 8) & 0xff) as f64 / 255.0;
                        tint_temperature = 3_200.0 + 8_000.0 * t * t;
                    }
                }
                if accumulator.shadow == samples * samples {
                    cell.flags |= FLAG_SHADOW;
                }
                // A partly lit cell whose light sits low or high picks a low or high glyph.
                if cell.flags & FLAG_CLASS_MASK == CLASS_HORIZONTAL
                    && accumulator.lit < samples * samples
                    && accumulator.centroid_weight > 0.0
                {
                    let centroid = accumulator.centroid_sum / accumulator.centroid_weight;
                    if centroid > CENTROID_SHIFT {
                        cell.flags = (cell.flags & !FLAG_CLASS_MASK) | CLASS_HORIZONTAL_LOW;
                    } else if centroid < -CENTROID_SHIFT {
                        cell.flags = (cell.flags & !FLAG_CLASS_MASK) | CLASS_HORIZONTAL_HIGH;
                    }
                }
                cell.tint = tint_code(tint_temperature);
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

    /// Streak texture in Q12: long along orbits, fine across radii.
    fn texture(&self, rho: u16, theta: u16) -> u64 {
        let octaves = self.config.quality.texture_octaves();
        let mut sum = u64::from(value_noise(self.seed, rho, theta, 150, 36)) * 5;
        let mut weight = 5;
        if octaves >= 2 {
            sum += u64::from(value_noise(self.seed ^ 0x5bd1_e995, rho, theta, 56, 110)) * 3;
            weight += 3;
        }
        if octaves >= 3 {
            sum += u64::from(value_noise(self.seed ^ 0x2545_f491, rho, theta, 22, 290)) * 2;
            weight += 2;
        }
        // Stretch the octave average (which clusters near one half) and cube it, so most gas is
        // dim and a few filaments are hot: factor 0.12..2.32, mean near 0.6.
        let t = (sum / weight) >> 4; // 0..=4095
        let stretched = (t * 9 / 5).saturating_sub(1_638).min(4_095);
        492 + stretched * stretched / 4_095 * stretched * 9_011 / (4_095 * 4_095)
    }

    /// Glyph index, character-grid character and straight sRGBA8 foreground of one cell.
    fn shade(&self, cell: CellRecord) -> (u32, char, [u8; 4]) {
        let mut luminance = 0u64;
        if cell.rho != 0 {
            let phase = self.disk_phase(cell.rho);
            let theta = match self.config.spin {
                EventHorizonSpin::Counterclockwise => cell.angle.wrapping_add(phase),
                EventHorizonSpin::Clockwise => cell.angle.wrapping_sub(phase),
            };
            luminance += u64::from(self.luminance[usize::from(cell.disk)])
                * self.texture(cell.rho, theta)
                / ONE_Q12;
        }
        let mut glow = u64::from(self.luminance[usize::from(cell.glow)]);
        if cell.flags & FLAG_STAR != 0 && self.config.twinkle_q16 != 0 {
            let rate = 10_923 + u64::from(cell.angle >> 8) * 120; // ~1/6..1/2 turns per second
            let phase = (u128::from(self.step_index) * u128::from(rate)
                / u128::from(self.simulation_hz.max(1))) as u16;
            let phase = phase.wrapping_add(cell.angle.rotate_left(5));
            let triangle = u64::from(phase.abs_diff(32_768)); // 0..=32768
            let dip = u64::from(self.config.twinkle_q16) * 55 / 100 * (32_768 - triangle) / 32_768;
            glow = glow * (65_536 - dip) / 65_536;
        }
        luminance += glow;
        let display = tone(luminance);
        let class = usize::from(cell.flags & FLAG_CLASS_MASK).min(GLYPH_CLASSES - 1);
        // Density follows perceived (sRGB) lightness; star points follow linear brightness.
        let level = if class == usize::from(CLASS_STAR) {
            (display as usize * LEVELS / (ONE_Q12 as usize + 1)).min(LEVELS - 1)
        } else {
            usize::from(self.srgb[display as usize]) * LEVELS / 256
        };
        if level == 0 {
            let blank = usize::from(CLASS_NONE);
            return (self.glyphs[blank][0], self.characters[blank][0], BACKGROUND);
        }
        let color = self.colors[usize::from(cell.tint).min(TINT_CODES - 1)];
        let mut toned = [0u64; 3];
        for channel in 0..3 {
            toned[channel] = tone(luminance * u64::from(color[channel]) / ONE_Q12);
        }
        // Glyph density carries most of the brightness, so lift the foreground toward full
        // brightness while keeping its hue: at most 1.3x, never past white.
        let peak = toned.iter().copied().max().unwrap_or(0).max(1);
        let lift = (ONE_Q12 * ONE_Q12 / peak).min(ONE_Q12 * 13 / 10);
        let mut rgba = [0, 0, 0, 255];
        for channel in 0..3 {
            let lifted = (toned[channel] * lift / ONE_Q12).min(ONE_Q12);
            rgba[channel] = self.srgb[lifted as usize];
        }
        (
            self.glyphs[class][level],
            self.characters[class][level],
            rgba,
        )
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
            .checked_mul(self.config.quality.work_units_per_cell())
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
            let (glyph, _, color) = self.shade(self.lensed_cell(index));
            cells.push(AsciiCell::new(glyph, color, BACKGROUND));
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

    /// The record shown at `index`, after the optional pointer lens warp.
    fn lensed_cell(&self, index: usize) -> CellRecord {
        let source = self.lens.map_or(index, |lens| lens.source(index));
        self.cells[source]
    }

    fn per_refresh_work(&self, dimensions: SceneDimensions) -> Result<u64, Error> {
        u64::try_from(dimensions.cell_count())
            .map_err(|_| Error::SizeOverflow)?
            .checked_mul(self.config.quality.work_units_per_cell())
            .ok_or(Error::SizeOverflow)
    }

    fn prepare_work(&self, dimensions: SceneDimensions) -> Result<u64, Error> {
        let cells = u64::try_from(dimensions.cell_count()).map_err(|_| Error::SizeOverflow)?;
        let samples = u64::from(Self::effective_samples_per_axis(
            self.config.quality,
            dimensions.cell_count(),
        ));
        let ring = if samples < u64::from(RING_MIN_SAMPLES_PER_AXIS) {
            u64::from(RING_MIN_SAMPLES_PER_AXIS * RING_MIN_SAMPLES_PER_AXIS)
                * PREPARE_WORK_UNITS_PER_RING_SAMPLE
        } else {
            0
        };
        let per_cell =
            samples * samples * PREPARE_WORK_UNITS_PER_SAMPLE + PREPARE_WORK_UNITS_PER_CELL + ring;
        cells
            .checked_mul(per_cell)
            .and_then(|work| work.checked_add((LUT_ROWS * LUT_COLUMNS) as u64))
            .ok_or(Error::SizeOverflow)
    }
}

/// Tangent of the photon ring around the frame center.
fn ring_class(column: f64, row: f64, center_x: f64, center_y: f64, aspect: f64) -> u8 {
    let (rx, ry) = ((column - center_x) * aspect, row - center_y);
    classify_direction(-ry, rx)
}

/// Classifies a visual direction (x right, y down) into the glyph orientation classes, with the
/// same diagonal convention as the glyph edge metrics (positive slope in y-down coordinates).
fn classify_direction(dx: f64, dy: f64) -> u8 {
    let (ax, ay) = (dx.abs(), dy.abs());
    // Streaks read best as horizontal runs: only clearly steep directions change class.
    if ay <= ax * 0.84 {
        CLASS_HORIZONTAL
    } else if ax <= ay * 0.27 {
        CLASS_VERTICAL
    } else if dx * dy > 0.0 {
        CLASS_DIAGONAL_POSITIVE
    } else {
        CLASS_DIAGONAL_NEGATIVE
    }
}

fn tint_code(temperature: f64) -> u8 {
    if temperature.is_nan() || temperature <= BLACKBODY_MIN_K {
        return 0;
    }
    let position = ln(temperature / BLACKBODY_MIN_K) / BLACKBODY_LN_SPAN * 63.0 * 4.0;
    position.round().clamp(0.0, (TINT_CODES - 1) as f64) as u8
}

/// Extended Reinhard curve per channel with white at 3.0, Q12 in and out.
fn tone(value: u64) -> u64 {
    let numerator = value * (ONE_Q12 * 9 + value);
    let denominator = 9 * (ONE_Q12 + value);
    (numerator / denominator).min(ONE_Q12)
}

/// sRGB transfer function with `x^(5/12)` from square roots and a fixed Newton cube root.
fn encode_srgb(linear: f64) -> f64 {
    if linear <= 0.003_130_8 {
        return 12.92 * linear.max(0.0);
    }
    let root = linear.sqrt();
    // linear^(1/6) = cbrt(sqrt(linear)), Newton iterations from 1.0 converge for (0, 1].
    let mut cube = 1.0;
    for _ in 0..40 {
        cube = (2.0 * cube + root / (cube * cube)) / 3.0;
    }
    (1.055 * root.sqrt() * cube - 0.055).clamp(0.0, 1.0)
}

impl crate::generator::sealed::Sealed for EventHorizonV2Generator<'_> {
    fn additional_export_work_units(
        &self,
        dimensions: SceneDimensions,
        simulation_steps: u64,
    ) -> Result<Option<u64>, Error> {
        // Preparation, the initial refresh, and one final refresh when steps replay.
        let refreshes = 1 + u64::from(simulation_steps != 0);
        self.per_refresh_work(dimensions)?
            .checked_mul(refreshes)
            .and_then(|work| work.checked_add(self.prepare_work(dimensions).ok()?))
            .map(Some)
            .ok_or(Error::SizeOverflow)
    }
}

impl SceneGenerator for EventHorizonV2Generator<'_> {
    fn descriptor(&self) -> &'static GeneratorDescriptor {
        &EVENT_HORIZON_V2_DESCRIPTOR
    }

    fn node_id(&self) -> &str {
        self.node_id
    }

    fn scratch_bytes(&self, _parameters: &SceneParameters) -> Result<u64, Error> {
        Ok(FIXED_BYTES + EVENT_HORIZON_V2_LUT_BYTES)
    }

    fn scratch_bytes_for_dimensions(
        &self,
        parameters: &SceneParameters,
        dimensions: SceneDimensions,
    ) -> Result<u64, Error> {
        u64::try_from(dimensions.cell_count())
            .map_err(|_| Error::SizeOverflow)?
            .checked_mul(EVENT_HORIZON_V2_CELL_RECORD_BYTES)
            .and_then(|bytes| bytes.checked_add(self.scratch_bytes(parameters).ok()?))
            .ok_or(Error::SizeOverflow)
    }

    fn additional_work_units_per_advance(
        &self,
        dimensions: SceneDimensions,
        _parameters: &SceneParameters,
        _max_catch_up_steps: u8,
    ) -> Result<u64, Error> {
        self.per_refresh_work(dimensions)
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
        self.samples_per_axis =
            Self::effective_samples_per_axis(self.config.quality, dimensions.cell_count());
        let table = deflection_table()?;
        self.build_tables();
        self.build_glyphs()?;
        self.lens = None;
        self.cells.clear();
        self.cells
            .try_reserve_exact(dimensions.cell_count())
            .map_err(|_| Error::AllocationFailed)?;
        self.build_geometry(dimensions, table);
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
        // A per-frame remap of precomputed records: the ray-traced geometry is never rebuilt.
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
            *slot = self.shade(self.lensed_cell(index)).1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn series_logarithm_matches_known_values() {
        for (x, expected) in [
            (1.0, 0.0),
            (2.0, LN_2),
            (10.0, core::f64::consts::LN_10),
            (0.25, -2.0 * LN_2),
        ] {
            assert!((ln(x) - expected).abs() < 1.0e-14, "{x}");
        }
        assert!((ln(216.0 * (7.0 - 4.0 * SQRT_3)) - PI - STRONG_DEFLECTION_OFFSET).abs() < 1.0e-12);
        assert!((ln(40.0) - BLACKBODY_LN_SPAN).abs() < 1.0e-14);
    }

    #[test]
    fn photons_below_the_critical_impact_parameter_are_captured() {
        let table = deflection_table().unwrap();
        // Captured within the table sweep for b < b_c, escaping with the right deflection above.
        assert!(
            table
                .orbit_u(CRITICAL_IMPACT * 0.98, LUT_SWEEP * 0.99)
                .is_none()
        );
        assert!(table.orbit_u(CRITICAL_IMPACT * 0.5, PI).is_none());
        assert!(
            table
                .orbit_u(CRITICAL_IMPACT * 1.05, LUT_SWEEP * 0.99)
                .is_some()
        );
        // Weak-field deflection 4/b at large b; strong-field growth near b_c.
        let far = table.deflection(40.0);
        assert!((far - 4.0 / 40.0).abs() < 0.02, "{far}");
        assert!(table.deflection(CRITICAL_IMPACT + 0.01) > table.deflection(CRITICAL_IMPACT + 1.0));
        // Periapsis of a b = 10 photon: r^3 - 100 r + 200 = 0 gives r_p ~ 8.77.
        let mut max_u: f64 = 0.0;
        for column in 0..LUT_COLUMNS {
            let phi = column as f64 * LUT_SWEEP / (LUT_COLUMNS - 1) as f64;
            if let Some(u) = table.orbit_u(10.0, phi) {
                max_u = max_u.max(u);
            }
        }
        let periapsis = 1.0 / max_u;
        assert!((periapsis - 8.77).abs() < 0.1, "{periapsis}");
    }

    #[test]
    fn srgb_and_tone_curves_are_monotonic_and_bounded() {
        assert_eq!(encode_srgb(0.0), 0.0);
        assert!((encode_srgb(1.0) - 1.0).abs() < 1.0e-12);
        assert!((encode_srgb(0.5) - 0.735_356_983_052_449_3).abs() < 1.0e-9);
        let mut previous = 0;
        for value in (0..200_000u64).step_by(97) {
            let toned = tone(value);
            assert!(toned >= previous && toned <= ONE_Q12);
            previous = toned;
        }
        assert_eq!(tone(3 * ONE_Q12), ONE_Q12);
    }

    fn camera(table: &DeflectionTable, spin: f64) -> Camera<'_> {
        let inclination = degrees_to_radians(6.0);
        let (inner, outer) = (6.0, 20.0);
        let mut flux_peak: f64 = 0.0;
        for step in 1..=256 {
            flux_peak = flux_peak.max(disk_flux(
                inner + (outer - inner) * f64::from(step) / 256.0,
                inner,
            ));
        }
        Camera {
            table,
            sin_inclination: sin_small(inclination),
            cos_inclination: cos_small(inclination),
            inner,
            outer,
            fade_start: outer - (outer - inner) * 0.3,
            flux_peak,
            temperature: 6_000.0,
            beaming: 1.0,
            brightness: PEAK_LUMINANCE,
            spin,
            lens_distance: 0.0,
            star_cell: 1.0,
            star_radius: 0.1,
            star_threshold: 0,
            ring_width: 0.4,
            seed: 0,
        }
    }

    fn disk(hit: Hit) -> Option<(usize, f64, f64, f64)> {
        match hit {
            Hit::Disk {
                order,
                r,
                luminance,
                temperature,
                ..
            } => Some((order, r, luminance, temperature)),
            _ => None,
        }
    }

    #[test]
    fn the_shadow_is_solid_above_the_near_disk() {
        let table = deflection_table().unwrap();
        let camera = camera(table, 1.0);
        // Every ray inside the critical curve on the upper half (no near disk in front) falls in.
        for step in 0..=40 {
            let x = CRITICAL_IMPACT * (f64::from(step) / 20.0 - 1.0);
            for fraction in [0.1, 0.5, 0.9, 0.97] {
                let limit = CRITICAL_IMPACT * fraction;
                if x.abs() >= limit {
                    continue;
                }
                let y = (limit * limit - x * x).sqrt();
                assert!(matches!(camera.trace(x, y), Hit::Shadow), "{x} {y}");
            }
        }
    }

    #[test]
    fn the_near_disk_passes_in_front_of_the_lower_shadow() {
        let table = deflection_table().unwrap();
        let camera = camera(table, 1.0);
        let (order, r, ..) = disk(camera.trace(0.0, -1.2)).expect("near band");
        assert_eq!(order, 0);
        assert!((6.0..=20.0).contains(&r), "{r}");
    }

    #[test]
    fn the_far_disk_is_lensed_into_an_arch_and_a_secondary_image_lies_below() {
        let table = deflection_table().unwrap();
        let camera = camera(table, 1.0);
        // Straight above the shadow: the far side of the disk, bent over the top.
        let (order, r, ..) = disk(camera.trace(0.0, CRITICAL_IMPACT + 2.0)).expect("arch");
        assert_eq!(order, 0);
        assert!(r > 6.0, "{r}");
        // Below the shadow, beyond the near band: the underside, wrapped once (order 1).
        let (order, ..) = disk(camera.trace(0.0, -(CRITICAL_IMPACT + 2.0))).expect("secondary");
        assert_eq!(order, 1);
        // The thin photon ring hugs the critical curve and nothing else.
        assert!(camera.photon_ring(CRITICAL_IMPACT + 0.05, 0.0).is_some());
        assert!(camera.photon_ring(CRITICAL_IMPACT + 0.5, 0.0).is_none());
        assert!(camera.photon_ring(CRITICAL_IMPACT - 0.05, 0.0).is_none());
    }

    #[test]
    fn the_approaching_side_is_brighter_and_bluer() {
        let table = deflection_table().unwrap();
        for spin in [1.0, -1.0] {
            let camera = camera(table, spin);
            let (_, _, left, left_t) = disk(camera.trace(-9.0, -0.4)).unwrap();
            let (_, _, right, right_t) = disk(camera.trace(9.0, -0.4)).unwrap();
            // Counterclockwise seen from above: the left side moves toward the observer.
            if spin > 0.0 {
                assert!(left > 2.0 * right && left_t > right_t, "{left} {right}");
            } else {
                assert!(right > 2.0 * left && right_t > left_t, "{left} {right}");
            }
        }
        // Without beaming only gravitational redshift remains: both sides match.
        let mut camera = camera(table, 1.0);
        camera.beaming = 0.0;
        let (_, _, left, _) = disk(camera.trace(-9.0, -0.4)).unwrap();
        let (_, _, right, _) = disk(camera.trace(9.0, -0.4)).unwrap();
        assert!(
            (left - right).abs() < 1.0e-9 * left.max(1.0),
            "{left} {right}"
        );
    }

    #[test]
    fn novikov_thorne_flux_vanishes_at_the_inner_edge_and_peaks_outside_it() {
        assert_eq!(disk_flux(6.0, 6.0), 0.0);
        let peak = (61..400)
            .map(|step| f64::from(step) / 10.0)
            .fold((0.0, 0.0), |best, r| {
                let flux = disk_flux(r, 6.0);
                if flux > best.1 { (r, flux) } else { best }
            });
        // The Page-Thorne a = 0 emissivity peaks near r = 9.55 M.
        assert!((peak.0 - 9.55).abs() < 0.3, "{peak:?}");
        assert!(disk_flux(30.0, 6.0) < peak.1 * 0.2);
    }

    #[allow(dead_code)]
    mod synthetic_font {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../ascii-convert/tests/support/synthetic_font.rs"
        ));
    }

    fn glyph_table() -> GlyphTable {
        use ascii_convert::{GlyphConfig, GlyphRepertoire, build_glyph_table};
        build_glyph_table(
            &synthetic_font::synthetic_font(false),
            &GlyphRepertoire::new("BA ").unwrap(),
            &GlyphConfig::new(8.0, 8, 16, 9).unwrap(),
            &ascii_core::Budget::new(1_000_000, 1_000_000, 1_000_000),
            &ascii_core::CancellationToken::new(),
        )
        .unwrap()
    }

    /// Fraction of the photon ring's upper arch (the half above the shadow, which the opaque
    /// disk never covers at these inclinations) whose angular bins hold at least one ring cell.
    fn upper_ring_coverage(config: EventHorizonV2Config, columns: u32, rows: u32) -> (f64, u32) {
        let glyphs = glyph_table();
        let mut generator = EventHorizonV2Generator::new(&glyphs, config);
        let dimensions = SceneDimensions::new(columns, rows).unwrap();
        generator.samples_per_axis = EventHorizonV2Generator::effective_samples_per_axis(
            config.quality,
            dimensions.cell_count(),
        );
        generator.build_tables();
        generator.build_glyphs().unwrap();
        generator.build_geometry(dimensions, deflection_table().unwrap());
        let aspect = f64::from(glyphs.cell_width()) / f64::from(glyphs.cell_height());
        let (center_x, center_y) = (f64::from(columns) / 2.0, f64::from(rows) / 2.0);
        const BINS: usize = 48;
        let mut bins = [false; BINS];
        for (index, cell) in generator.cells.iter().enumerate() {
            if cell.flags & FLAG_RING == 0 {
                continue;
            }
            let column = (index % columns as usize) as f64 + 0.5;
            let row = (index / columns as usize) as f64 + 0.5;
            let (dx, dy) = ((column - center_x) * aspect, center_y - row);
            if dy <= 0.0 {
                continue;
            }
            let angle = atan2(dy, dx) / PI;
            bins[((angle * BINS as f64) as usize).min(BINS - 1)] = true;
        }
        // The disk crosses the arch's two ends; score the inner 80 percent of the arch.
        let inner = &bins[BINS / 10..BINS - BINS / 10];
        let covered = inner.iter().filter(|&&bin| bin).count();
        (
            covered as f64 / inner.len() as f64,
            generator.samples_per_axis,
        )
    }

    #[test]
    fn the_photon_ring_stays_continuous_on_every_quality_tier() {
        // Regression: the low tier traced one sample per cell, so the sub-cell photon ring was
        // hit only where a cell centre happened to land on it and broke into dashes.
        for (name, config) in [
            ("high", EventHorizonV2Config::default_preset()),
            ("standard", EventHorizonV2Config::reduced_motion()),
            ("low", EventHorizonV2Config::low_power()),
        ] {
            let (coverage, samples) = upper_ring_coverage(config, 200, 56);
            assert!(
                coverage >= 0.9,
                "{name} ({samples}x{samples}): {coverage:.2}"
            );
        }
        // A grid past the preparation sample cap degrades high quality to fewer samples; the
        // ring must survive that too.
        let (coverage, samples) =
            upper_ring_coverage(EventHorizonV2Config::default_preset(), 480, 135);
        assert!(samples < EventHorizonQuality::High.samples_per_axis());
        assert!(
            coverage >= 0.9,
            "capped ({samples}x{samples}): {coverage:.2}"
        );
    }
}
