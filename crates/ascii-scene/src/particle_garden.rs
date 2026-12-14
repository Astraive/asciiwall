//! SCN-009 first-party particle-garden generator.
//!
//! An internal engine capability, deliberately not a draft-v1 portable node kind: scene 1.0
//! rejects a `particle-garden` node and exports are baked media until a reviewed versioned
//! registry/schema extension enables portable authoring. All state is fixed-point Q16 integer
//! arithmetic over bounded buffers, so identical seed/settings/time/input reproduce the grid.

use ascii_convert::GlyphTable;
use ascii_core::{
    AsciiCell, AsciiFrame, Budget, BudgetKind, CancellationToken, Error, FrameMetadata,
    GlyphTableId, MalformedReason, validate_grid_budget,
};

use crate::descriptor::{
    GeneratorDescriptor, GeneratorLimits, MotionPolicy, ParameterDefault, ParameterDescriptor,
    ParameterKind, PresetMotion, ResourceEstimatePolicy,
};
use crate::determinism::{MAX_NODE_ID_BYTES, RandomStream};
use crate::generator::SceneGenerator;
use crate::params::{
    MAX_CATCH_UP_STEPS, MAX_GRID_CELLS, MAX_GRID_DIMENSION, MAX_PARTICLES,
    MAX_RUNTIME_RESOURCE_BYTES, MAX_SIMULATION_WORK_UNITS, SceneDimensions, SceneParameters,
};
use crate::resource::GeneratorPreparationPermit;
use crate::simulation::FixedStepContext;
use crate::snapshots::{ApprovedSnapshots, MAX_APPROVED_BUTTON_EVENTS, NormalizedRect, SignalKind};

/// Declared responsive placement of this scene's subject (MON-004).
pub const LAYOUT: crate::SceneLayoutPolicy = crate::SceneLayoutPolicy::COVER_CENTER;

/// Stable node identifier used by default; it is not a portable package node kind.
pub const PARTICLE_GARDEN_NODE_ID: &str = "builtin.particle-garden.default";

const Q16: i64 = 1 << 16;
const PARAMETER_SCHEMA_VERSION: u32 = 1;
/// Coarse window-obstacle field resolution (columns of constraint cells).
pub const OBSTACLE_FIELD_COLUMNS: usize = 32;
/// Coarse window-obstacle field resolution (rows of constraint cells).
pub const OBSTACLE_FIELD_ROWS: usize = 18;
const OBSTACLE_CELLS: usize = OBSTACLE_FIELD_COLUMNS * OBSTACLE_FIELD_ROWS;
/// Window rectangles beyond this many per step are ignored.
pub const MAX_OBSTACLE_RECTANGLES: usize = 16;
/// Collision iterations per fixed step never exceed this.
pub const MAX_COLLISION_ITERATIONS: u32 = 4;
/// Longest fixed tick (15 Hz) in Q16 seconds.
const MAX_TICK_Q16: u64 = 4_369;
const MAX_EMISSION_MILLI: u32 = 1_000_000;
const MAX_LIFETIME_Q16: u32 = 30 << 16;
const MIN_LIFETIME_Q16: u32 = 3_277; // 0.05 s
const MAX_SPEED_Q16: u32 = 100 << 16;
const MAX_ACCELERATION_Q16: u32 = 100 << 16;
const MIN_FADE_Q16: u32 = 3_277;
const MAX_FADE_Q16: u32 = 10 << 16;
const FIXED_BYTES: u64 = (core::mem::size_of::<[u16; OBSTACLE_CELLS]>()
    + 2 * core::mem::size_of::<u64>()
    + 2 * core::mem::size_of::<RandomStream>()) as u64;
const PARTICLE_RECORD_BYTES: u64 = core::mem::size_of::<GardenParticle>() as u64;

const PARAMETERS: &[ParameterDescriptor] = &[
    ParameterDescriptor {
        name: "emission",
        group: "Emission",
        kind: ParameterKind::FiniteFloat,
        minimum: Some(0.0),
        maximum: Some(1_000.0),
        default: ParameterDefault::Float(50.0),
        description: "Particles emitted per second; zero freezes a snapshot. Reset restores 50.",
    },
    ParameterDescriptor {
        name: "lifetime",
        group: "Emission",
        kind: ParameterKind::FiniteFloat,
        minimum: Some(0.05),
        maximum: Some(30.0),
        default: ParameterDefault::Float(5.0),
        description: "Particle lifetime in seconds. Reset restores 5.",
    },
    ParameterDescriptor {
        name: "drag",
        group: "Motion",
        kind: ParameterKind::FiniteFloat,
        minimum: Some(0.0),
        maximum: Some(1.0),
        default: ParameterDefault::Float(0.1),
        description: "Fraction of velocity lost per second. Reset restores 0.1.",
    },
    ParameterDescriptor {
        name: "max_speed",
        group: "Motion",
        kind: ParameterKind::FiniteFloat,
        minimum: Some(0.0),
        maximum: Some(100.0),
        default: ParameterDefault::Float(12.0),
        description: "Speed ceiling in cells per second. Reset restores 12.",
    },
    ParameterDescriptor {
        name: "acceleration",
        group: "Motion",
        kind: ParameterKind::FiniteFloat,
        minimum: Some(0.0),
        maximum: Some(100.0),
        default: ParameterDefault::Float(24.0),
        description: "Peak pointer attraction/repulsion in cells per second squared. Reset restores 24.",
    },
    ParameterDescriptor {
        name: "cap",
        group: "Particles",
        kind: ParameterKind::U32,
        minimum: Some(0.0),
        maximum: Some(20_000.0),
        default: ParameterDefault::U32(2_000),
        description: "Artist particle cap; the scene particle cap lowers the effective pool.",
    },
    ParameterDescriptor {
        name: "initial_particles",
        group: "Particles",
        kind: ParameterKind::U32,
        minimum: Some(0.0),
        maximum: Some(20_000.0),
        default: ParameterDefault::U32(250),
        description: "Particles placed at activation (the frozen snapshot of the static preset).",
    },
    ParameterDescriptor {
        name: "collision_iterations",
        group: "Obstacles",
        kind: ParameterKind::U32,
        minimum: Some(0.0),
        maximum: Some(MAX_COLLISION_ITERATIONS as f64),
        default: ParameterDefault::U32(2),
        description: "Window-obstacle resolution passes per step; zero ignores obstacles.",
    },
    ParameterDescriptor {
        name: "obstacle_fade",
        group: "Obstacles",
        kind: ParameterKind::FiniteFloat,
        minimum: Some(0.05),
        maximum: Some(10.0),
        default: ParameterDefault::Float(1.0),
        description: "Seconds for a constraint to fade after its geometry is withdrawn.",
    },
    ParameterDescriptor {
        name: "color",
        group: "Appearance",
        kind: ParameterKind::ColorRgba,
        minimum: None,
        maximum: None,
        default: ParameterDefault::ColorRgba(0xc8f0_c0ff),
        description: "Particle foreground in #RRGGBBAA; the background is transparent.",
    },
];

pub const PARTICLE_GARDEN_PRESETS: &[ParticleGardenPresetDescriptor] = &[
    ParticleGardenPresetDescriptor {
        name: "garden",
        config: ParticleGardenConfig::garden(),
        motion: PresetMotion::Normal,
        cost_is_estimate: true,
    },
    ParticleGardenPresetDescriptor {
        name: "sparse",
        config: ParticleGardenConfig::sparse(),
        motion: PresetMotion::Normal,
        cost_is_estimate: true,
    },
    ParticleGardenPresetDescriptor {
        name: "static",
        config: ParticleGardenConfig::frozen(),
        motion: PresetMotion::Static,
        cost_is_estimate: true,
    },
];

/// Generator-local declaration only; no package schema or settings-registry support is implied.
pub const PARTICLE_GARDEN_DESCRIPTOR: GeneratorDescriptor = GeneratorDescriptor {
    id: "builtin.particle-garden",
    version: 1,
    parameter_schema_version: PARAMETER_SCHEMA_VERSION,
    parameters: PARAMETERS,
    limits: GeneratorLimits {
        max_columns: MAX_GRID_DIMENSION,
        max_rows: MAX_GRID_DIMENSION,
        max_cells: MAX_GRID_CELLS,
        max_node_id_bytes: MAX_NODE_ID_BYTES,
        max_particles: MAX_PARTICLES,
        default_catch_up_steps: 4,
        max_catch_up_steps: MAX_CATCH_UP_STEPS,
        max_runtime_resource_bytes: MAX_RUNTIME_RESOURCE_BYTES,
        max_work_units_per_advance: MAX_SIMULATION_WORK_UNITS,
        max_velocity_q16: MAX_SPEED_Q16 as i32,
        max_acceleration_q16: MAX_ACCELERATION_Q16 as i32,
        max_lifetime_ticks: 30 * 120,
    },
    supported_signals: &[
        SignalKind::PointerPosition,
        SignalKind::PointerButtons,
        SignalKind::WindowRectangles,
    ],
    reduced_motion: MotionPolicy::FreezeWhenBackgroundMotionDisabled,
    deterministic_export: true,
    presets: &[],
    resource_estimate: ResourceEstimatePolicy {
        character_bytes_per_cell: core::mem::size_of::<char>() as u64,
        particle_record_bytes: PARTICLE_RECORD_BYTES,
        excludes_allocator_overhead: true,
    },
};

/// Unvalidated artist-facing values in natural units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ParticleGardenControls {
    pub emission_per_second: f32,
    pub lifetime_seconds: f32,
    pub drag: f32,
    pub max_speed_cells_per_second: f32,
    pub acceleration_cells_per_second_squared: f32,
    pub cap: u32,
    pub initial_particles: u32,
    pub collision_iterations: u32,
    pub obstacle_fade_seconds: f32,
    pub color_rgba: u32,
}

/// Validated, copyable configuration; saved values are never altered by runtime caps.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ParticleGardenConfig {
    emission_milli: u32,
    lifetime_q16: u32,
    drag_q16: u32,
    max_speed_q16: u32,
    acceleration_q16: u32,
    cap: u32,
    initial_particles: u32,
    collision_iterations: u8,
    fade_q16: u32,
    color_rgba: u32,
}

fn in_range(value: f32, minimum: f32, maximum: f32) -> bool {
    value.is_finite() && (minimum..=maximum).contains(&value)
}

fn q16(value: f32) -> u32 {
    (f64::from(value) * 65_536.0).round() as u32
}

impl ParticleGardenConfig {
    /// Validates every value before any allocation; nothing is clamped silently.
    pub fn new(controls: ParticleGardenControls) -> Result<Self, Error> {
        if !in_range(controls.emission_per_second, 0.0, 1_000.0)
            || !in_range(controls.lifetime_seconds, 0.05, 30.0)
            || !in_range(controls.drag, 0.0, 1.0)
            || !in_range(controls.max_speed_cells_per_second, 0.0, 100.0)
            || !in_range(controls.acceleration_cells_per_second_squared, 0.0, 100.0)
            || !in_range(controls.obstacle_fade_seconds, 0.05, 10.0)
            || controls.cap > MAX_PARTICLES
            || controls.initial_particles > controls.cap
            || controls.collision_iterations > MAX_COLLISION_ITERATIONS
        {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        Ok(Self {
            emission_milli: (f64::from(controls.emission_per_second) * 1_000.0).round() as u32,
            lifetime_q16: q16(controls.lifetime_seconds),
            drag_q16: q16(controls.drag),
            max_speed_q16: q16(controls.max_speed_cells_per_second),
            acceleration_q16: q16(controls.acceleration_cells_per_second_squared),
            cap: controls.cap,
            initial_particles: controls.initial_particles,
            collision_iterations: controls.collision_iterations as u8,
            fade_q16: q16(controls.obstacle_fade_seconds),
            color_rgba: controls.color_rgba,
        })
    }

    /// Like `new`, taking the foreground as an exact `#RRGGBBAA` string.
    pub fn from_hex_rgba(mut controls: ParticleGardenControls, color: &str) -> Result<Self, Error> {
        let digits = color
            .strip_prefix('#')
            .filter(|digits| {
                digits.len() == 8 && digits.as_bytes().iter().all(u8::is_ascii_hexdigit)
            })
            .ok_or(Error::Malformed(MalformedReason::InvalidConfiguration))?;
        controls.color_rgba = u32::from_str_radix(digits, 16)
            .map_err(|_| Error::Malformed(MalformedReason::InvalidConfiguration))?;
        Self::new(controls)
    }

    /// 50 particles/s, 5 s lifetime, 0.1 drag.
    #[must_use]
    pub const fn garden() -> Self {
        Self {
            emission_milli: 50_000,
            lifetime_q16: 5 << 16,
            drag_q16: 6_554,
            max_speed_q16: 12 << 16,
            acceleration_q16: 24 << 16,
            cap: 2_000,
            initial_particles: 250,
            collision_iterations: 2,
            fade_q16: 1 << 16,
            color_rgba: 0xc8f0_c0ff,
        }
    }
    /// 10 particles/s, 2 s lifetime, 0.3 drag.
    #[must_use]
    pub const fn sparse() -> Self {
        Self {
            emission_milli: 10_000,
            lifetime_q16: 2 << 16,
            drag_q16: 19_661,
            initial_particles: 20,
            ..Self::garden()
        }
    }
    /// Emission 0 and a frozen snapshot of the garden's steady population.
    #[must_use]
    pub const fn frozen() -> Self {
        Self {
            emission_milli: 0,
            ..Self::garden()
        }
    }

    #[must_use]
    pub const fn emission_milli_per_second(self) -> u32 {
        self.emission_milli
    }
    #[must_use]
    pub const fn lifetime_q16(self) -> u32 {
        self.lifetime_q16
    }
    #[must_use]
    pub const fn drag_q16(self) -> u32 {
        self.drag_q16
    }
    #[must_use]
    pub const fn max_speed_q16(self) -> u32 {
        self.max_speed_q16
    }
    #[must_use]
    pub const fn acceleration_q16(self) -> u32 {
        self.acceleration_q16
    }
    #[must_use]
    pub const fn cap(self) -> u32 {
        self.cap
    }
    #[must_use]
    pub const fn initial_particles(self) -> u32 {
        self.initial_particles
    }
    #[must_use]
    pub const fn collision_iterations(self) -> u8 {
        self.collision_iterations
    }
    #[must_use]
    pub const fn obstacle_fade_q16(self) -> u32 {
        self.fade_q16
    }
    #[must_use]
    pub const fn color_rgba(self) -> u32 {
        self.color_rgba
    }

    /// Pool size after the artist cap, the scene cap and the steady-state population bound.
    #[must_use]
    pub fn effective_pool(self, scene_cap: u32) -> u32 {
        // Steady state is emission x lifetime. Ages advance in whole ticks (at most 1/15 s), so
        // allow two ticks of extra lifetime plus one slot of rounding headroom.
        let steady = (u64::from(self.emission_milli)
            * (u64::from(self.lifetime_q16) + 2 * MAX_TICK_Q16))
            .div_ceil(1_000 * 65_536)
            + u64::from(self.emission_milli != 0);
        let needed = steady.max(u64::from(self.initial_particles));
        needed.min(u64::from(self.cap)).min(u64::from(scene_cap)) as u32
    }

    fn is_valid(self) -> bool {
        self.emission_milli <= MAX_EMISSION_MILLI
            && (MIN_LIFETIME_Q16..=MAX_LIFETIME_Q16).contains(&self.lifetime_q16)
            && i64::from(self.drag_q16) <= Q16
            && self.max_speed_q16 <= MAX_SPEED_Q16
            && self.acceleration_q16 <= MAX_ACCELERATION_Q16
            && self.cap <= MAX_PARTICLES
            && self.initial_particles <= self.cap
            && u32::from(self.collision_iterations) <= MAX_COLLISION_ITERATIONS
            && (MIN_FADE_Q16..=MAX_FADE_Q16).contains(&self.fade_q16)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ParticleGardenPresetDescriptor {
    pub name: &'static str,
    pub config: ParticleGardenConfig,
    pub motion: PresetMotion,
    pub cost_is_estimate: bool,
}

#[derive(Clone, Copy, Debug)]
struct GardenParticle {
    x_q16: i32,
    y_q16: i32,
    vx_q16: i32,
    vy_q16: i32,
    age_q16: u32,
    life_q16: u32,
}

/// Read-only view of one live particle, for diagnostics and tests.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ParticleView {
    pub x_q16: i32,
    pub y_q16: i32,
    pub vx_q16: i32,
    pub vy_q16: i32,
    pub age_q16: u32,
    pub life_q16: u32,
}

/// Deterministic resource-capped particle garden over a borrowed immutable glyph table.
pub struct ParticleGardenGenerator<'a> {
    node_id: &'a str,
    config: ParticleGardenConfig,
    glyph_table: &'a GlyphTable,
    particles: Vec<GardenParticle>,
    pool: usize,
    obstacles: [u16; OBSTACLE_CELLS],
    emission_random: RandomStream,
    motion_random: RandomStream,
    emission_remainder: u64,
    dropped_spawns: u64,
}

fn tick_q16(simulation_hz: u16) -> i64 {
    (Q16 + i64::from(simulation_hz) / 2) / i64::from(simulation_hz.max(1))
}

fn clamp_axis(value: i64, extent_q16: i64) -> i32 {
    value.clamp(0, extent_q16 - 1) as i32
}

impl<'a> ParticleGardenGenerator<'a> {
    #[must_use]
    pub const fn new(
        node_id: &'a str,
        config: ParticleGardenConfig,
        glyph_table: &'a GlyphTable,
    ) -> Self {
        Self {
            node_id,
            config,
            glyph_table,
            particles: Vec::new(),
            pool: 0,
            obstacles: [0; OBSTACLE_CELLS],
            emission_random: RandomStream::new(0),
            motion_random: RandomStream::new(0),
            emission_remainder: 0,
            dropped_spawns: 0,
        }
    }
    #[must_use]
    pub const fn config(&self) -> ParticleGardenConfig {
        self.config
    }
    #[must_use]
    pub fn live_count(&self) -> u32 {
        self.particles.len() as u32
    }
    #[must_use]
    pub const fn pool_capacity(&self) -> u32 {
        self.pool as u32
    }
    /// Spawns refused because the pool was full (or empty); saturating.
    #[must_use]
    pub const fn dropped_spawns(&self) -> u64 {
        self.dropped_spawns
    }
    /// Strongest obstacle constraint in 0..=65535; fades to zero once geometry is withdrawn.
    #[must_use]
    pub fn obstacle_strength_max(&self) -> u16 {
        self.obstacles.iter().copied().max().unwrap_or(0)
    }
    pub fn particles(&self) -> impl Iterator<Item = ParticleView> + '_ {
        self.particles.iter().map(|p| ParticleView {
            x_q16: p.x_q16,
            y_q16: p.y_q16,
            vx_q16: p.vx_q16,
            vy_q16: p.vy_q16,
            age_q16: p.age_q16,
            life_q16: p.life_q16,
        })
    }

    fn glyphs(&self) -> Result<&[ascii_convert::GlyphRecord], Error> {
        let glyphs = self.glyph_table.glyphs();
        if glyphs.is_empty() || glyphs.len() > u32::MAX as usize {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        Ok(glyphs)
    }

    fn spawn(&mut self, dimensions: SceneDimensions, age_q16: u32) {
        if self.particles.len() >= self.pool {
            self.dropped_spawns = self.dropped_spawns.saturating_add(1);
            return;
        }
        let x = i64::from(
            self.emission_random
                .below(dimensions.columns())
                .unwrap_or(0),
        ) * Q16
            + i64::from(self.emission_random.below(1 << 16).unwrap_or(0));
        let y = i64::from(self.emission_random.below(dimensions.rows()).unwrap_or(0)) * Q16
            + i64::from(self.emission_random.below(1 << 16).unwrap_or(0));
        let half = self.config.max_speed_q16 / 2;
        let range = half.saturating_mul(2).saturating_add(1);
        let vx = self.motion_random.below(range).unwrap_or(0) as i32 - half as i32;
        let vy = self.motion_random.below(range).unwrap_or(0) as i32 - half as i32;
        let life = self.config.lifetime_q16;
        self.particles.push(GardenParticle {
            x_q16: x as i32,
            y_q16: y as i32,
            vx_q16: vx,
            vy_q16: vy,
            age_q16,
            life_q16: life,
        });
    }

    fn update_obstacles(&mut self, rectangles: Option<&[NormalizedRect]>, decay: u16) {
        for strength in &mut self.obstacles {
            *strength = strength.saturating_sub(decay);
        }
        let Some(rectangles) = rectangles else {
            return;
        };
        for rect in rectangles.iter().take(MAX_OBSTACLE_RECTANGLES) {
            let x0 = (usize::from(rect.x_q16()) * OBSTACLE_FIELD_COLUMNS) >> 16;
            let x1 = ((usize::from(rect.x_q16()) + usize::from(rect.width_q16()) - 1)
                * OBSTACLE_FIELD_COLUMNS)
                >> 16;
            let y0 = (usize::from(rect.y_q16()) * OBSTACLE_FIELD_ROWS) >> 16;
            let y1 = ((usize::from(rect.y_q16()) + usize::from(rect.height_q16()) - 1)
                * OBSTACLE_FIELD_ROWS)
                >> 16;
            for row in y0..=y1.min(OBSTACLE_FIELD_ROWS - 1) {
                for column in x0..=x1.min(OBSTACLE_FIELD_COLUMNS - 1) {
                    self.obstacles[row * OBSTACLE_FIELD_COLUMNS + column] = u16::MAX;
                }
            }
        }
    }

    fn strength_at(&self, column: i64, row: i64, fallback: u16) -> u16 {
        if column < 0
            || row < 0
            || column >= OBSTACLE_FIELD_COLUMNS as i64
            || row >= OBSTACLE_FIELD_ROWS as i64
        {
            fallback
        } else {
            self.obstacles[row as usize * OBSTACLE_FIELD_COLUMNS + column as usize]
        }
    }

    fn resolve_obstacles(&self, particle: &mut GardenParticle, columns_q16: i64, rows_q16: i64) {
        for _ in 0..self.config.collision_iterations {
            let column = i64::from(particle.x_q16) * OBSTACLE_FIELD_COLUMNS as i64 / columns_q16;
            let row = i64::from(particle.y_q16) * OBSTACLE_FIELD_ROWS as i64 / rows_q16;
            let strength = self.strength_at(column, row, 0);
            if strength == 0 {
                break;
            }
            let left = i64::from(self.strength_at(column - 1, row, strength));
            let right = i64::from(self.strength_at(column + 1, row, strength));
            let up = i64::from(self.strength_at(column, row - 1, strength));
            let down = i64::from(self.strength_at(column, row + 1, strength));
            let gx = (left - right).signum();
            let mut gy = (up - down).signum();
            if gx == 0 && gy == 0 {
                gy = -1;
            }
            let push_x = columns_q16 / OBSTACLE_FIELD_COLUMNS as i64 / 2 * i64::from(strength)
                / i64::from(u16::MAX);
            let push_y = rows_q16 / OBSTACLE_FIELD_ROWS as i64 / 2 * i64::from(strength)
                / i64::from(u16::MAX);
            particle.x_q16 = clamp_axis(i64::from(particle.x_q16) + gx * (push_x + 1), columns_q16);
            particle.y_q16 = clamp_axis(i64::from(particle.y_q16) + gy * (push_y + 1), rows_q16);
            if gx != 0 && i64::from(particle.vx_q16).signum() == -gx {
                particle.vx_q16 = -(particle.vx_q16 / 2);
            }
            if gy != 0 && i64::from(particle.vy_q16).signum() == -gy {
                particle.vy_q16 = -(particle.vy_q16 / 2);
            }
        }
    }

    fn for_each_particle_cell(
        &self,
        dimensions: SceneDimensions,
        glyph_count: usize,
        mut write_cell: impl FnMut(usize, usize),
    ) {
        let columns = i64::from(dimensions.columns());
        let rows = i64::from(dimensions.rows());
        let last_glyph = glyph_count as u64 - 1;
        for particle in &self.particles {
            let column = i64::from(particle.x_q16)
                .div_euclid(Q16)
                .clamp(0, columns - 1);
            let row = i64::from(particle.y_q16).div_euclid(Q16).clamp(0, rows - 1);
            let remaining = u64::from(particle.life_q16.saturating_sub(particle.age_q16));
            let glyph = (remaining * last_glyph / u64::from(particle.life_q16.max(1))) as usize;
            write_cell(
                (row * columns + column) as usize,
                glyph.min(last_glyph as usize),
            );
        }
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
        let glyph_count = self.glyphs()?.len();
        if 2 * grid.work_units() + self.particles.len() as u64 > budget.max_work_units() {
            return Err(Error::BudgetExceeded(BudgetKind::WorkUnits));
        }
        let mut cells = Vec::new();
        cells
            .try_reserve_exact(grid.cell_count_usize())
            .map_err(|_| Error::AllocationFailed)?;
        cells.resize(grid.cell_count_usize(), AsciiCell::new(0, [0; 4], [0; 4]));
        let foreground = self.config.color_rgba.to_be_bytes();
        self.for_each_particle_cell(dimensions, glyph_count, |index, glyph| {
            cells[index] = AsciiCell::new(glyph as u32, foreground, [0; 4]);
        });
        AsciiFrame::try_new(
            dimensions.grid_size(),
            metadata,
            cells,
            glyph_count as u32,
            budget,
            cancellation,
        )
    }
}

impl crate::generator::sealed::Sealed for ParticleGardenGenerator<'_> {
    /// Exact-step export replays no window geometry, so it charges the obstacle-field decay
    /// pass and one collision lookup per pool slot and iteration for every step.
    fn additional_export_work_units(
        &self,
        _dimensions: SceneDimensions,
        simulation_steps: u64,
    ) -> Result<Option<u64>, Error> {
        let pool = u64::from(self.config.effective_pool(u32::MAX));
        pool.checked_mul(u64::from(self.config.collision_iterations))
            .and_then(|work| work.checked_add(OBSTACLE_CELLS as u64))
            .and_then(|per_step| per_step.checked_mul(simulation_steps))
            .map(Some)
            .ok_or(Error::SizeOverflow)
    }
}

impl SceneGenerator for ParticleGardenGenerator<'_> {
    fn descriptor(&self) -> &'static GeneratorDescriptor {
        &PARTICLE_GARDEN_DESCRIPTOR
    }
    fn node_id(&self) -> &str {
        self.node_id
    }
    fn scratch_bytes(&self, parameters: &SceneParameters) -> Result<u64, Error> {
        u64::from(self.config.effective_pool(parameters.max_particles()))
            .checked_mul(PARTICLE_RECORD_BYTES)
            .and_then(|bytes| bytes.checked_add(FIXED_BYTES))
            .ok_or(Error::SizeOverflow)
    }
    fn scratch_bytes_for_dimensions(
        &self,
        parameters: &SceneParameters,
        _dimensions: SceneDimensions,
    ) -> Result<u64, Error> {
        self.scratch_bytes(parameters)
    }
    fn additional_work_units_per_advance(
        &self,
        _dimensions: SceneDimensions,
        parameters: &SceneParameters,
        max_catch_up_steps: u8,
    ) -> Result<u64, Error> {
        if self.is_static() || parameters.is_static() {
            return Ok(0);
        }
        // Per step: collision lookups per live particle, the coarse obstacle raster and the
        // worst-case button scan.
        let pool = u64::from(self.config.effective_pool(parameters.max_particles()));
        let per_step = pool
            .checked_mul(u64::from(self.config.collision_iterations))
            .and_then(|work| work.checked_add((OBSTACLE_CELLS * MAX_OBSTACLE_RECTANGLES) as u64))
            .and_then(|work| work.checked_add(MAX_APPROVED_BUTTON_EVENTS as u64))
            .ok_or(Error::SizeOverflow)?;
        per_step
            .checked_mul(u64::from(max_catch_up_steps))
            .ok_or(Error::SizeOverflow)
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
        {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        self.glyphs()?;
        let pool = usize::try_from(self.config.effective_pool(parameters.max_particles()))
            .map_err(|_| Error::SizeOverflow)?;
        self.particles.clear();
        self.particles
            .try_reserve_exact(pool)
            .map_err(|_| Error::AllocationFailed)?;
        self.pool = pool;
        self.obstacles = [0; OBSTACLE_CELLS];
        self.emission_random =
            RandomStream::for_effect(parameters.seed(), self.node_id, "emission")?;
        self.motion_random = RandomStream::for_effect(parameters.seed(), self.node_id, "motion")?;
        self.emission_remainder = 0;
        let initial = self.config.initial_particles.min(pool as u32);
        // Evenly staggered ages give the steady-state cohort exactly, so the initial population
        // never overshoots the pool through random clumping.
        for index in 0..initial {
            let age = u64::from(self.config.lifetime_q16) * u64::from(index) / u64::from(initial);
            self.spawn(dimensions, age as u32);
        }
        self.dropped_spawns = 0;
        Ok(())
    }
    fn step(
        &mut self,
        context: FixedStepContext,
        dimensions: SceneDimensions,
        parameters: &SceneParameters,
        snapshots: &ApprovedSnapshots<'_>,
    ) {
        if self.is_static() || parameters.is_static() {
            return;
        }
        let dt = tick_q16(context.simulation_hz());
        let columns_q16 = i64::from(dimensions.columns()) * Q16;
        let rows_q16 = i64::from(dimensions.rows()) * Q16;
        let fade_ticks = ((i64::from(self.config.fade_q16) + dt - 1) / dt).max(1);
        let decay = ((i64::from(u16::MAX) + fade_ticks - 1) / fade_ticks).min(i64::from(u16::MAX));
        self.update_obstacles(snapshots.window_rectangles(), decay as u16);

        let pointer = snapshots.pointer_position().map(|point| {
            (
                i64::from(point.x_q16()) * i64::from(dimensions.columns()),
                i64::from(point.y_q16()) * i64::from(dimensions.rows()),
            )
        });
        let repel = snapshots.pointer_buttons().is_some_and(|events| {
            events
                .iter()
                .any(|event| event.button() == 0 && event.pressed())
        });
        // Velocities, forces and distances are isotropic in row heights (rem); a hosted viewport
        // converts them to columns with its physical cell aspect. Without a host viewport the
        // legacy square-cell motion is kept bit-for-bit (aspect 1).
        let layout = crate::viewport::Layout::for_table(dimensions, self.glyph_table);
        let (aspect_q16, radius) = if layout.is_hosted() {
            let radius_rem = layout.resolve(crate::viewport::Length::Vmax(100.0 / 3.0))
                / layout.cell_height_px();
            (
                ((layout.cell_aspect() * Q16 as f64).round() as i64).max(1),
                ((radius_rem * Q16 as f64).round() as i64).max(1),
            )
        } else {
            (
                Q16,
                i64::from(dimensions.columns().max(dimensions.rows())) * Q16 / 3,
            )
        };
        let accel = i64::from(self.config.acceleration_q16);
        let drag_factor = (Q16 - i64::from(self.config.drag_q16) * dt / Q16).max(0);
        let max_speed = i64::from(self.config.max_speed_q16);

        let mut index = 0;
        while index < self.particles.len() {
            let mut particle = self.particles[index];
            let (mut vx, mut vy) = (i64::from(particle.vx_q16), i64::from(particle.vy_q16));
            if let Some((target_x, target_y)) = pointer {
                let dx = (target_x - i64::from(particle.x_q16)) * aspect_q16 / Q16;
                let dy = target_y - i64::from(particle.y_q16);
                let distance = (dx * dx + dy * dy).unsigned_abs().isqrt() as i64;
                if distance > 0 && distance < radius {
                    let falloff = (radius - distance) * Q16 / radius;
                    let mut strength = accel * falloff / Q16;
                    if repel {
                        strength = -strength;
                    }
                    vx += dx * strength / distance * dt / Q16;
                    vy += dy * strength / distance * dt / Q16;
                }
            }
            vx = vx * drag_factor / Q16;
            vy = vy * drag_factor / Q16;
            let speed = ((vx * vx + vy * vy) as u64).isqrt() as i64;
            if speed > max_speed {
                vx = vx * max_speed / speed;
                vy = vy * max_speed / speed;
            }
            let mut x = i64::from(particle.x_q16) + vx * dt / Q16 * Q16 / aspect_q16;
            let mut y = i64::from(particle.y_q16) + vy * dt / Q16;
            if x < 0 || x >= columns_q16 {
                vx = -vx / 2;
                x = x.clamp(0, columns_q16 - 1);
            }
            if y < 0 || y >= rows_q16 {
                vy = -vy / 2;
                y = y.clamp(0, rows_q16 - 1);
            }
            particle.x_q16 = x as i32;
            particle.y_q16 = y as i32;
            particle.vx_q16 = vx as i32;
            particle.vy_q16 = vy as i32;
            self.resolve_obstacles(&mut particle, columns_q16, rows_q16);
            particle.age_q16 = particle.age_q16.saturating_add(dt as u32);
            if particle.age_q16 >= particle.life_q16 {
                self.particles.swap_remove(index);
            } else {
                self.particles[index] = particle;
                index += 1;
            }
        }

        self.emission_remainder += u64::from(self.config.emission_milli) * dt as u64;
        let per_particle = 1_000 * Q16 as u64;
        let emit = self.emission_remainder / per_particle;
        self.emission_remainder %= per_particle;
        for _ in 0..emit {
            self.spawn(dimensions, 0);
        }
    }
    fn is_static(&self) -> bool {
        self.config.emission_milli == 0
    }
    fn render(&self, dimensions: SceneDimensions, output: &mut [char]) {
        if output.len() != dimensions.cell_count() {
            return;
        }
        output.fill(' ');
        let glyphs = self.glyph_table.glyphs();
        if glyphs.is_empty() {
            return;
        }
        self.for_each_particle_cell(dimensions, glyphs.len(), |index, glyph| {
            output[index] = glyphs[glyph].character();
        });
    }
}
