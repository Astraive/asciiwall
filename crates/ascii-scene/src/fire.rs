//! First-party bounded fire simulation (SCN-008).
//!
//! Internal engine capability only: `fire` is not a draft-v1 node kind, so no scene document
//! can name it. Export is baked character/color frames until a reviewed registry extension
//! enables portable authoring.

use ascii_convert::GlyphTable;
use ascii_core::{
    AsciiCell, AsciiFrame, Budget, BudgetKind, CancellationToken, Error, FrameMetadata,
    GlyphTableId, MalformedReason, validate_grid_budget,
};

use crate::descriptor::{
    GeneratorDescriptor, GeneratorLimits, MotionPolicy, ParameterDefault, ParameterDescriptor,
    ParameterKind, PresetDescriptor, PresetMotion, ResourceEstimatePolicy,
};
use crate::determinism::{MAX_NODE_ID_BYTES, RandomStream};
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
pub const LAYOUT: crate::SceneLayoutPolicy = crate::SceneLayoutPolicy::COVER_BOTTOM;

const Q16_ONE: u32 = 65_536;
/// Cell aspect (width / height) the heat kernel was tuned for: one column of lateral spread
/// per row of rise on a 1:2 terminal cell (MON-004).
const FIRE_REFERENCE_CELL_ASPECT: f64 = 0.5;
/// Rows per `vmin` the cooling rate was tuned for; hosted grids keep that flame height.
const FIRE_REFERENCE_ROWS_PER_VMIN: f64 = 40.0;
/// Declared inclusive heat range of every cell: `0..=FIRE_HEAT_MAX`.
pub const FIRE_HEAT_MAX: u16 = u16::MAX;
/// Cells colder than this render as the blank glyph with a transparent foreground.
pub const FIRE_VISIBLE_HEAT: u16 = FIRE_HEAT_MAX / 64;
/// Extra heat every cell loses per step while fuel is zero (the documented decay rule).
pub const FIRE_FUEL_ZERO_DECAY: u16 = FIRE_HEAT_MAX / 64;
/// Steps needed for any state to reach all-zero heat at zero fuel, from any starting heat.
pub const FIRE_FUEL_ZERO_QUIET_STEPS: u32 = 64;
/// Heat removed per row at cooling 1.0; cooling is linear in between.
pub const FIRE_COOLING_STEP_MAX: u16 = 4_096;
/// Fixed settle steps of the static/reduced-motion frame (the "selected timestamp").
pub const FIRE_STILL_SETTLE_STEPS: u64 = 8;
const HEAT_BYTES: u64 = core::mem::size_of::<u16>() as u64;
const STREAM_BYTES: u64 = core::mem::size_of::<RandomStream>() as u64;

pub const FIRE_NODE_ID: &str = "builtin.fire.default";
pub const FIRE_ALGORITHM: &str = "fire-heat-u16-v1: bottom-row fuel ignition, 4-tap upward heat averaging, linear cooling, per-row SplitMix64 turbulence";

const FIRE_PARAMETERS: &[ParameterDescriptor] = &[
    ParameterDescriptor {
        name: "cooling",
        group: "Flame",
        kind: ParameterKind::FiniteFloat,
        minimum: Some(0.0),
        maximum: Some(1.0),
        default: ParameterDefault::Float(0.2),
        description: "How fast heat is lost as it rises; higher gives shorter flames. Reset restores 0.2.",
    },
    ParameterDescriptor {
        name: "turbulence",
        group: "Flame",
        kind: ParameterKind::FiniteFloat,
        minimum: Some(0.0),
        maximum: Some(1.0),
        default: ParameterDefault::Float(0.3),
        description: "Chance per cell per step of a random sideways flicker. Reset restores 0.3.",
    },
    ParameterDescriptor {
        name: "fuel",
        group: "Flame",
        kind: ParameterKind::FiniteFloat,
        minimum: Some(0.0),
        maximum: Some(1.0),
        default: ParameterDefault::Float(0.5),
        description: "Heat injected along the bottom row; zero lets the fire die out. Reset restores 0.5.",
    },
    ParameterDescriptor {
        name: "gust",
        group: "Wind",
        kind: ParameterKind::FiniteFloat,
        minimum: Some(-1.0),
        maximum: Some(1.0),
        default: ParameterDefault::Float(0.0),
        description: "Optional constant sideways drift, negative left and positive right; zero is the no-wind fallback and no input feed is ever read. Reset restores 0.",
    },
];

const DESCRIPTOR_PRESETS: &[PresetDescriptor] = &[
    PresetDescriptor {
        name: "embers",
        motion: PresetMotion::Normal,
        seed: 1,
        time_scale_q16: 65_536,
        max_particles: 0,
        simulation_hz: 60,
        background_motion: true,
        cost_is_estimate: true,
    },
    PresetDescriptor {
        name: "hearth",
        motion: PresetMotion::Normal,
        seed: 1,
        time_scale_q16: 65_536,
        max_particles: 0,
        simulation_hz: 60,
        background_motion: true,
        cost_is_estimate: true,
    },
    PresetDescriptor {
        name: "still",
        motion: PresetMotion::Static,
        seed: 1,
        time_scale_q16: 0,
        max_particles: 0,
        simulation_hz: 60,
        background_motion: false,
        cost_is_estimate: true,
    },
];

/// Documented fire presets: embers .4/.1/.2, hearth .2/.3/.5, still (hearth values, fixed step, gust 0).
pub const FIRE_PRESETS: &[FirePresetDescriptor] = &[
    FirePresetDescriptor {
        name: "embers",
        config: FireConfig::embers(),
        motion: PresetMotion::Normal,
        cost_is_estimate: true,
    },
    FirePresetDescriptor {
        name: "hearth",
        config: FireConfig::hearth(),
        motion: PresetMotion::Normal,
        cost_is_estimate: true,
    },
    FirePresetDescriptor {
        name: "still",
        config: FireConfig::still(),
        motion: PresetMotion::Static,
        cost_is_estimate: true,
    },
];

/// Generator-local metadata only; it is not a package or application schema and `fire` is not
/// a registered scene node kind.
pub const FIRE_DESCRIPTOR: GeneratorDescriptor = GeneratorDescriptor {
    id: "builtin.fire",
    version: 1,
    parameter_schema_version: 1,
    parameters: FIRE_PARAMETERS,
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
    presets: DESCRIPTOR_PRESETS,
    resource_estimate: ResourceEstimatePolicy {
        character_bytes_per_cell: core::mem::size_of::<char>() as u64,
        particle_record_bytes: 0,
        excludes_allocator_overhead: true,
    },
};

/// Validated fire configuration. Every value is checked before any allocation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FireConfig {
    cooling_q16: u32,
    turbulence_q16: u32,
    fuel_q16: u32,
    gust_q16: i32,
    still: bool,
}

fn unit_q16(value: f32) -> Result<u32, Error> {
    if !value.is_finite() || !(0.0..=1.0).contains(&value) {
        return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
    }
    Ok((f64::from(value) * f64::from(Q16_ONE)).round() as u32)
}

impl FireConfig {
    /// `cooling`, `turbulence`, `fuel` in `0..=1` and `gust` in `-1..=1` (0 means no wind).
    /// Non-finite or out-of-range values fail with `InvalidConfiguration`.
    pub fn new(cooling: f32, turbulence: f32, fuel: f32, gust: f32) -> Result<Self, Error> {
        if !gust.is_finite() || !(-1.0..=1.0).contains(&gust) {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        let gust_q16 = (f64::from(gust) * f64::from(Q16_ONE)).round() as i32;
        Ok(Self {
            cooling_q16: unit_q16(cooling)?,
            turbulence_q16: unit_q16(turbulence)?,
            fuel_q16: unit_q16(fuel)?,
            gust_q16,
            still: false,
        })
    }

    #[must_use]
    pub const fn embers() -> Self {
        Self {
            cooling_q16: 26_214,
            turbulence_q16: 6_554,
            fuel_q16: 13_107,
            gust_q16: 0,
            still: false,
        }
    }

    #[must_use]
    pub const fn hearth() -> Self {
        Self {
            cooling_q16: 13_107,
            turbulence_q16: 19_661,
            fuel_q16: 32_768,
            gust_q16: 0,
            still: false,
        }
    }

    /// Hearth values sampled at the fixed settle step with gust zero; never evolves.
    #[must_use]
    pub const fn still() -> Self {
        Self {
            still: true,
            ..Self::hearth()
        }
    }

    /// Selects the static variant: one deterministic frame, no continuous evolution.
    #[must_use]
    pub const fn with_still(mut self, still: bool) -> Self {
        self.still = still;
        self
    }

    #[must_use]
    pub const fn cooling_q16(self) -> u32 {
        self.cooling_q16
    }
    #[must_use]
    pub const fn turbulence_q16(self) -> u32 {
        self.turbulence_q16
    }
    #[must_use]
    pub const fn fuel_q16(self) -> u32 {
        self.fuel_q16
    }
    #[must_use]
    pub const fn gust_q16(self) -> i32 {
        self.gust_q16
    }
    #[must_use]
    pub const fn is_still(self) -> bool {
        self.still
    }

    fn is_valid(self) -> bool {
        self.cooling_q16 <= Q16_ONE
            && self.turbulence_q16 <= Q16_ONE
            && self.fuel_q16 <= Q16_ONE
            && self.gust_q16.unsigned_abs() <= Q16_ONE
    }

    fn cooling_step(self) -> u32 {
        ((u64::from(self.cooling_q16) * u64::from(FIRE_COOLING_STEP_MAX)) >> 16) as u32
    }

    fn fuel_target(self) -> u32 {
        ((u64::from(self.fuel_q16) * u64::from(FIRE_HEAT_MAX)) >> 16) as u32
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FirePresetDescriptor {
    pub name: &'static str,
    pub config: FireConfig,
    pub motion: PresetMotion,
    pub cost_is_estimate: bool,
}

/// Bounded heat-field fire borrowing the immutable glyph table.
pub struct FireGenerator<'a> {
    glyph_table: &'a GlyphTable,
    config: FireConfig,
    node_id: &'a str,
    heat: Vec<u16>,
    row_streams: Vec<RandomStream>,
    ignition: RandomStream,
    columns: usize,
    rows: usize,
    blank_index: Option<u32>,
    static_motion: bool,
    /// Lateral kernel reach in Q16 columns; `Q16_ONE` is the legacy one-column kernel.
    lateral_q16: u32,
    /// Cooling multiplier in Q16; `Q16_ONE` is the legacy per-row loss.
    loss_scale_q16: u32,
}

impl<'a> FireGenerator<'a> {
    #[must_use]
    pub const fn new(glyph_table: &'a GlyphTable, config: FireConfig) -> Self {
        Self {
            glyph_table,
            config,
            node_id: FIRE_NODE_ID,
            heat: Vec::new(),
            row_streams: Vec::new(),
            ignition: RandomStream::new(0),
            columns: 0,
            rows: 0,
            blank_index: None,
            static_motion: config.still,
            lateral_q16: Q16_ONE,
            loss_scale_q16: Q16_ONE,
        }
    }

    #[must_use]
    pub const fn with_node_id(mut self, node_id: &'a str) -> Self {
        self.node_id = node_id;
        self
    }

    #[must_use]
    pub const fn config(&self) -> FireConfig {
        self.config
    }

    /// Current heat field, row-major, every value within `0..=FIRE_HEAT_MAX`.
    #[must_use]
    pub fn heat(&self) -> &[u16] {
        &self.heat
    }

    /// Actual logical bytes of the heat and random-stream buffers held right now.
    #[must_use]
    pub fn state_bytes(&self) -> u64 {
        self.heat.capacity() as u64 * HEAT_BYTES
            + self.row_streams.capacity() as u64 * STREAM_BYTES
            + STREAM_BYTES
    }

    fn find_blank(&self) -> Option<u32> {
        self.glyph_table
            .glyphs()
            .iter()
            .position(|glyph| glyph.character() == ' ')
            .map(|index| index as u32)
    }

    /// Cold cells use the table's blank glyph (index 0 if it has none); visible heat spreads
    /// evenly over the remaining glyphs in table order, hottest last.
    fn glyph_for_heat(&self, heat: u16, glyph_count: usize) -> usize {
        if heat < FIRE_VISIBLE_HEAT {
            return self.blank_index.unwrap_or(0) as usize;
        }
        let candidates = glyph_count - usize::from(self.blank_index.is_some());
        if candidates == 0 {
            return 0;
        }
        let span = u64::from(FIRE_HEAT_MAX - FIRE_VISIBLE_HEAT) + 1;
        let rank = ((u64::from(heat - FIRE_VISIBLE_HEAT) * candidates as u64) / span) as usize;
        match self.blank_index {
            Some(blank) if rank >= blank as usize => rank + 1,
            _ => rank,
        }
    }

    fn seed_streams(&mut self, parameters: &SceneParameters) -> Result<(), Error> {
        let mut base =
            RandomStream::for_effect(parameters.seed(), self.node_id, "fire-turbulence")?;
        for stream in &mut self.row_streams {
            *stream = RandomStream::new(base.next_u64());
        }
        self.ignition = RandomStream::for_effect(parameters.seed(), self.node_id, "fire-ignition")?;
        Ok(())
    }

    /// Deterministic analytic flame column used as the start of the still frame.
    fn seed_steady_profile(&mut self) {
        let target = self.config.fuel_target();
        let cooling =
            ((u64::from(self.config.cooling_step()) * u64::from(self.loss_scale_q16)) >> 16) as u32;
        for y in 0..self.rows {
            let depth = (self.rows - 1 - y) as u32;
            let heat = target.saturating_sub(depth.saturating_mul(cooling)) as u16;
            self.heat[y * self.columns..(y + 1) * self.columns].fill(heat);
        }
    }

    /// Hosted grids reach `REFERENCE / aspect` columns sideways per row and cool per physical
    /// length, so flame width/height proportions and height in `vmin` never depend on the cell
    /// aspect or row count. Legacy grids keep the exact one-column integer kernel.
    fn configure_geometry(&mut self, dimensions: SceneDimensions) {
        let layout = Layout::for_table(dimensions, self.glyph_table);
        if !layout.is_hosted() {
            self.lateral_q16 = Q16_ONE;
            self.loss_scale_q16 = Q16_ONE;
            return;
        }
        let lateral = (FIRE_REFERENCE_CELL_ASPECT / layout.cell_aspect()).clamp(0.125, 4.0);
        let reference_cell = layout.resolve(Length::Vmin(100.0)) / FIRE_REFERENCE_ROWS_PER_VMIN;
        let loss = (layout.cell_height_px() / reference_cell).clamp(1.0 / 64.0, 64.0);
        self.lateral_q16 = (lateral * f64::from(Q16_ONE)).round() as u32;
        self.loss_scale_q16 = (loss * f64::from(Q16_ONE)).round() as u32;
    }

    fn step_once(&mut self) {
        if self.lateral_q16 != Q16_ONE || self.loss_scale_q16 != Q16_ONE {
            self.step_once_scaled();
            return;
        }
        let columns = self.columns;
        let rows = self.rows;
        let fuel = self.config.fuel_q16;
        let extra = if fuel == 0 {
            u32::from(FIRE_FUEL_ZERO_DECAY)
        } else {
            0
        };
        let loss = self.config.cooling_step() + extra;
        let turbulence = self.config.turbulence_q16;
        let gust = self.config.gust_q16;
        let gust_chance = gust.unsigned_abs();
        for y in 0..rows - 1 {
            let (upper, lower) = self.heat.split_at_mut((y + 1) * columns);
            let current = &mut upper[y * columns..];
            let near = &lower[..columns];
            let far = if y + 2 < rows {
                &lower[columns..2 * columns]
            } else {
                near
            };
            let stream = &mut self.row_streams[y];
            for (x, cell) in current.iter_mut().enumerate() {
                let bits = stream.next_u64();
                let flicker = (bits & 0xffff) as u32;
                let wind = ((bits >> 16) & 0xffff) as u32;
                let pick = ((bits >> 32) & 0xffff) as u32;
                let mut offset = 0_i32;
                if flicker < turbulence {
                    offset = ((pick * 3) >> 16) as i32 - 1;
                }
                if wind < gust_chance {
                    offset += gust.signum();
                }
                // Positive offset moves flame toward +x, so sample from the opposite side.
                let source = (x as i64 - i64::from(offset.clamp(-1, 1)))
                    .clamp(0, columns as i64 - 1) as usize;
                let left = source.saturating_sub(1);
                let right = (source + 1).min(columns - 1);
                let sum = u32::from(near[left])
                    + u32::from(near[source])
                    + u32::from(near[right])
                    + u32::from(far[source]);
                *cell = (sum / 4).saturating_sub(loss) as u16;
            }
        }
        let target = self.config.fuel_target();
        let bottom = &mut self.heat[(rows - 1) * columns..];
        for cell in bottom {
            let bits = self.ignition.next_u64();
            *cell = if fuel == 0 {
                cell.saturating_sub(FIRE_FUEL_ZERO_DECAY)
            } else {
                let scale = 32_768 + (((bits >> 48) as u32) >> 1);
                ((u64::from(target) * u64::from(scale)) >> 16) as u16
            };
        }
    }

    /// The hosted kernel: fractional lateral reach with linear interpolation, scaled cooling.
    fn step_once_scaled(&mut self) {
        let columns = self.columns;
        let rows = self.rows;
        let fuel = self.config.fuel_q16;
        let extra = if fuel == 0 {
            u32::from(FIRE_FUEL_ZERO_DECAY)
        } else {
            0
        };
        let loss = ((u64::from(self.config.cooling_step() + extra)
            * u64::from(self.loss_scale_q16))
            >> 16) as u32;
        let turbulence = self.config.turbulence_q16;
        let gust = self.config.gust_q16;
        let gust_chance = gust.unsigned_abs();
        let reach = i64::from(self.lateral_q16);
        let last = (columns as i64 - 1) << 16;
        let sample = |row: &[u16], position_q16: i64| -> u64 {
            let position = position_q16.clamp(0, last);
            let index = (position >> 16) as usize;
            let fraction = (position & 0xffff) as u64;
            let next = (index + 1).min(columns - 1);
            (u64::from(row[index]) * (65_536 - fraction) + u64::from(row[next]) * fraction) >> 16
        };
        for y in 0..rows - 1 {
            let (upper, lower) = self.heat.split_at_mut((y + 1) * columns);
            let current = &mut upper[y * columns..];
            let near = &lower[..columns];
            let far = if y + 2 < rows {
                &lower[columns..2 * columns]
            } else {
                near
            };
            let stream = &mut self.row_streams[y];
            for (x, cell) in current.iter_mut().enumerate() {
                let bits = stream.next_u64();
                let flicker = (bits & 0xffff) as u32;
                let wind = ((bits >> 16) & 0xffff) as u32;
                let pick = ((bits >> 32) & 0xffff) as u32;
                let mut offset = 0_i64;
                if flicker < turbulence {
                    offset = ((pick * 3) >> 16) as i64 - 1;
                }
                if wind < gust_chance {
                    offset += i64::from(gust.signum());
                }
                let source = ((x as i64) << 16) - offset.clamp(-1, 1) * reach;
                let sum = sample(near, source - reach)
                    + sample(near, source)
                    + sample(near, source + reach)
                    + sample(far, source);
                *cell = (sum / 4).saturating_sub(u64::from(loss)) as u16;
            }
        }
        let target = self.config.fuel_target();
        let bottom = &mut self.heat[(rows - 1) * columns..];
        for cell in bottom {
            let bits = self.ignition.next_u64();
            *cell = if fuel == 0 {
                cell.saturating_sub(FIRE_FUEL_ZERO_DECAY)
            } else {
                let scale = 32_768 + (((bits >> 48) as u32) >> 1);
                ((u64::from(target) * u64::from(scale)) >> 16) as u16
            };
        }
    }

    fn work_for_steps(dimensions: SceneDimensions, steps: u64) -> Result<u64, Error> {
        (dimensions.cell_count() as u64)
            .checked_mul(steps)
            .ok_or(Error::SizeOverflow)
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
        if glyph_count == 0 || self.heat.len() != dimensions.cell_count() {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        let work = grid
            .work_units()
            .checked_mul(2)
            .ok_or(Error::SizeOverflow)?;
        if work > budget.max_work_units() {
            return Err(Error::BudgetExceeded(BudgetKind::WorkUnits));
        }
        let mut cells = Vec::new();
        cells
            .try_reserve_exact(grid.cell_count_usize())
            .map_err(|_| Error::AllocationFailed)?;
        for (index, heat) in self.heat.iter().enumerate() {
            if index % 256 == 0 && cancellation.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let glyph = self.glyph_for_heat(*heat, glyph_count as usize) as u32;
            let foreground = if *heat < FIRE_VISIBLE_HEAT {
                [0; 4]
            } else {
                palette(*heat)
            };
            cells.push(AsciiCell::new(glyph, foreground, [0; 4]));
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
}

/// Integer sRGBA8 flame ramp: deep red, orange, yellow, pale white at increasing heat.
fn palette(heat: u16) -> [u8; 4] {
    const STOPS: [[u32; 3]; 4] = [
        [0x60, 0x08, 0x00],
        [0xe0, 0x30, 0x00],
        [0xff, 0xb0, 0x20],
        [0xff, 0xf0, 0xc0],
    ];
    let scaled = u32::from(heat) * 3;
    let segment = (scaled / u32::from(FIRE_HEAT_MAX)).min(2) as usize;
    let within = scaled - segment as u32 * u32::from(FIRE_HEAT_MAX);
    let lerp = |a: u32, b: u32| {
        ((a * (u32::from(FIRE_HEAT_MAX) - within) + b * within) / u32::from(FIRE_HEAT_MAX)) as u8
    };
    let (from, to) = (STOPS[segment], STOPS[segment + 1]);
    [
        lerp(from[0], to[0]),
        lerp(from[1], to[1]),
        lerp(from[2], to[2]),
        255,
    ]
}

impl crate::generator::sealed::Sealed for FireGenerator<'_> {
    fn additional_export_work_units(
        &self,
        dimensions: SceneDimensions,
        simulation_steps: u64,
    ) -> Result<Option<u64>, Error> {
        // Zero steps means static (or step 0): charge the still frame's settle passes.
        let steps = if simulation_steps == 0 {
            FIRE_STILL_SETTLE_STEPS + 1
        } else {
            simulation_steps + 1
        };
        Self::work_for_steps(dimensions, steps).map(Some)
    }
}

impl SceneGenerator for FireGenerator<'_> {
    fn descriptor(&self) -> &'static GeneratorDescriptor {
        &FIRE_DESCRIPTOR
    }

    fn node_id(&self) -> &str {
        self.node_id
    }

    fn scratch_bytes(&self, _parameters: &SceneParameters) -> Result<u64, Error> {
        u64::from(MAX_GRID_DIMENSION)
            .checked_mul(STREAM_BYTES)
            .and_then(|bytes| bytes.checked_add(MAX_GRID_CELLS * HEAT_BYTES + STREAM_BYTES))
            .ok_or(Error::SizeOverflow)
    }

    fn scratch_bytes_for_dimensions(
        &self,
        _parameters: &SceneParameters,
        dimensions: SceneDimensions,
    ) -> Result<u64, Error> {
        u64::from(dimensions.rows())
            .checked_mul(STREAM_BYTES)
            .and_then(|bytes| {
                bytes.checked_add(dimensions.cell_count() as u64 * HEAT_BYTES + STREAM_BYTES)
            })
            .ok_or(Error::SizeOverflow)
    }

    fn additional_work_units_per_advance(
        &self,
        dimensions: SceneDimensions,
        parameters: &SceneParameters,
        max_catch_up_steps: u8,
    ) -> Result<u64, Error> {
        let steps = if self.config.still || parameters.is_static() {
            FIRE_STILL_SETTLE_STEPS + 1
        } else {
            u64::from(max_catch_up_steps)
        };
        Self::work_for_steps(dimensions, steps)
    }

    fn prepare(
        &mut self,
        _permit: &GeneratorPreparationPermit<'_>,
        parameters: &SceneParameters,
        dimensions: SceneDimensions,
    ) -> Result<(), Error> {
        if self.node_id.is_empty()
            || self.node_id.len() > MAX_NODE_ID_BYTES
            || self.glyph_table.glyphs().is_empty()
            || !self.config.is_valid()
        {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        self.columns = dimensions.columns() as usize;
        self.rows = dimensions.rows() as usize;
        self.blank_index = self.find_blank();
        self.configure_geometry(dimensions);
        self.heat.clear();
        self.heat
            .try_reserve_exact(dimensions.cell_count())
            .map_err(|_| Error::AllocationFailed)?;
        self.heat.resize(dimensions.cell_count(), 0);
        self.row_streams.clear();
        self.row_streams
            .try_reserve_exact(self.rows)
            .map_err(|_| Error::AllocationFailed)?;
        self.row_streams.resize(self.rows, RandomStream::new(0));
        self.seed_streams(parameters)?;
        self.static_motion = self.config.still || parameters.is_static();
        if self.static_motion {
            self.seed_steady_profile();
            for _ in 0..FIRE_STILL_SETTLE_STEPS {
                self.step_once();
            }
        }
        Ok(())
    }

    fn step(
        &mut self,
        _context: FixedStepContext,
        _dimensions: SceneDimensions,
        parameters: &SceneParameters,
        _snapshots: &ApprovedSnapshots<'_>,
    ) {
        if self.static_motion || parameters.is_static() || self.heat.is_empty() {
            return;
        }
        self.step_once();
    }

    fn is_static(&self) -> bool {
        self.static_motion
    }

    fn render(&self, dimensions: SceneDimensions, output: &mut [char]) {
        if output.len() != dimensions.cell_count() || self.heat.len() != output.len() {
            return;
        }
        let glyphs = self.glyph_table.glyphs();
        if glyphs.is_empty() {
            output.fill(' ');
            return;
        }
        for (cell, heat) in output.iter_mut().zip(&self.heat) {
            *cell = glyphs[self.glyph_for_heat(*heat, glyphs.len())].character();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resource::SceneResourceBudget;

    #[allow(dead_code)]
    mod synthetic_font {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../ascii-convert/tests/support/synthetic_font.rs"
        ));
    }

    fn table() -> GlyphTable {
        use ascii_convert::{GlyphConfig, GlyphRepertoire, build_glyph_table};
        build_glyph_table(
            &synthetic_font::synthetic_font(false),
            &GlyphRepertoire::new("BA ").unwrap(),
            &GlyphConfig::new(8.0, 8, 12, 9).unwrap(),
            &Budget::new(1_000_000, 1_000_000, 1_000_000),
            &CancellationToken::new(),
        )
        .unwrap()
    }

    fn prepared<'a>(
        table: &'a GlyphTable,
        config: FireConfig,
        columns: u32,
        rows: u32,
    ) -> FireGenerator<'a> {
        let budget = SceneResourceBudget::default();
        let reservation = budget.reserve(1).unwrap();
        let permit = GeneratorPreparationPermit::new(&reservation);
        let mut generator = FireGenerator::new(table, config);
        generator
            .prepare(
                &permit,
                &SceneParameters::DEFAULT,
                SceneDimensions::new(columns, rows).unwrap(),
            )
            .unwrap();
        generator
    }

    #[test]
    fn fuel_zero_decays_to_quiet_within_the_documented_steps_from_any_heat() {
        let table = table();
        for cooling in [0.0, 0.2, 1.0] {
            let mut generator = prepared(
                &table,
                FireConfig::new(cooling, 1.0, 1.0, 1.0).unwrap(),
                12,
                10,
            );
            for _ in 0..100 {
                generator.step_once();
            }
            assert!(generator.heat.iter().any(|h| *h > 0));
            // Fuel removed: the documented rule is source decay plus an extra per-cell loss.
            generator.config.fuel_q16 = 0;
            let mut previous_peak = u32::from(FIRE_HEAT_MAX);
            for _ in 0..FIRE_FUEL_ZERO_QUIET_STEPS {
                generator.step_once();
                let peak = u32::from(*generator.heat.iter().max().unwrap());
                assert!(peak <= previous_peak);
                previous_peak = peak;
            }
            assert!(generator.heat.iter().all(|h| *h == 0), "cooling {cooling}");
        }
    }

    #[test]
    fn positive_gust_moves_heat_toward_plus_x_and_negative_toward_minus_x() {
        let table = table();
        for (gust, toward) in [(1.0_f32, 1_i64), (-1.0, -1)] {
            let mut generator =
                prepared(&table, FireConfig::new(0.0, 0.0, 0.0, gust).unwrap(), 21, 6);
            let source = 10_usize;
            generator.heat[4 * 21 + source] = 40_000;
            generator.heat[5 * 21 + source] = 40_000;
            generator.step_once();
            let lit = &generator.heat[4 * 21..5 * 21];
            let downwind = (source as i64 + toward) as usize;
            let upwind = (source as i64 - toward) as usize;
            assert!(lit[downwind] > 0 && lit[upwind] == 0, "gust {gust}");
        }
    }

    #[test]
    fn heat_never_exceeds_range_even_when_the_state_is_saturated() {
        let table = table();
        let mut generator = prepared(&table, FireConfig::new(0.0, 1.0, 1.0, 1.0).unwrap(), 9, 7);
        generator.heat.fill(FIRE_HEAT_MAX);
        for _ in 0..50 {
            generator.step_once();
        }
        // Debug overflow checks held, and the saturated start was flushed by the bounded source.
        let ceiling = generator.config.fuel_target();
        assert!(generator.heat.iter().all(|h| u32::from(*h) <= ceiling));
    }
}
