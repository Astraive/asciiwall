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
    MAX_CATCH_UP_STEPS, MAX_GRID_CELLS, MAX_GRID_DIMENSION, MAX_RUNTIME_RESOURCE_BYTES,
    MAX_SIMULATION_WORK_UNITS, SceneDimensions, SceneParameters,
};
use crate::resource::GeneratorPreparationPermit;
use crate::simulation::FixedStepContext;
use crate::snapshots::{ApprovedSnapshots, NormalizedPoint, SignalKind};
use crate::viewport::{Layout, Length};

/// Declared responsive placement of this scene's subject (MON-004).
pub const LAYOUT: crate::SceneLayoutPolicy = crate::SceneLayoutPolicy::COVER_CENTER;

const Q16_ONE: i64 = 1 << 16;
const MAX_TRAIL_CELLS: u16 = 200;
const MAX_SPEED_Q16: u32 = 10 << 16;
const MAX_DENSITY_Q16: u32 = 1 << 16;
const MATRIX_PARAMETER_SCHEMA_VERSION: u32 = 1;
const COLUMN_RECORD_BYTES: u64 = core::mem::size_of::<ColumnStream>() as u64;
const MOTION_REMAINDER_BYTES: u64 = core::mem::size_of::<u32>() as u64;
/// Radius of the clearing the rain parts around the pointer.
const PARTING_RADIUS: Length = Length::Vmin(6.0);
/// Parting strength ramp per fixed step, in Q16 (about a quarter second at 60 Hz).
const PARTING_RAMP_Q16: u32 = 4_369;

const MATRIX_PARAMETERS: &[ParameterDescriptor] = &[
    ParameterDescriptor {
        name: "density",
        group: "Streams",
        kind: ParameterKind::FiniteFloat,
        minimum: Some(0.0),
        maximum: Some(1.0),
        default: ParameterDefault::Float(0.2),
        description: "Fraction of grid columns with a stream head.",
    },
    ParameterDescriptor {
        name: "speed",
        group: "Motion",
        kind: ParameterKind::FiniteFloat,
        minimum: Some(0.0),
        maximum: Some(10.0),
        default: ParameterDefault::Float(0.5),
        description: "Stream speed in cells per second; zero holds stream positions.",
    },
    ParameterDescriptor {
        name: "trail_cells",
        group: "Appearance",
        kind: ParameterKind::U16,
        minimum: Some(1.0),
        maximum: Some(200.0),
        default: ParameterDefault::U16(20),
        description: "Maximum rendered trail length, clipped to the grid.",
    },
    ParameterDescriptor {
        name: "color",
        group: "Appearance",
        kind: ParameterKind::ColorRgba,
        minimum: None,
        maximum: None,
        default: ParameterDefault::ColorRgba(0x00ff_66ff),
        description: "Portable #RRGGBBAA stream color.",
    },
];

pub const MATRIX_RAIN_PRESETS: &[MatrixRainPresetDescriptor] = &[
    MatrixRainPresetDescriptor {
        name: "ambient",
        config: MatrixRainConfig::ambient(),
        motion: PresetMotion::Normal,
        cost_is_estimate: true,
    },
    MatrixRainPresetDescriptor {
        name: "dense",
        config: MatrixRainConfig::dense(),
        motion: PresetMotion::Normal,
        cost_is_estimate: true,
    },
    MatrixRainPresetDescriptor {
        name: "static",
        config: MatrixRainConfig::static_motion(),
        motion: PresetMotion::Static,
        cost_is_estimate: true,
    },
];

/// Immutable local matrix-rain contract. Cost fields are limits/estimates until measured by a host.
pub const MATRIX_RAIN_DESCRIPTOR: GeneratorDescriptor = GeneratorDescriptor {
    id: "builtin.matrix-rain",
    version: 2,
    parameter_schema_version: MATRIX_PARAMETER_SCHEMA_VERSION,
    parameters: MATRIX_PARAMETERS,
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
        max_velocity_q16: 10 << 16,
        max_acceleration_q16: 0,
        max_lifetime_ticks: 0,
    },
    supported_signals: &[SignalKind::PointerPosition],
    reduced_motion: MotionPolicy::FreezeWhenBackgroundMotionDisabled,
    deterministic_export: true,
    presets: &[],
    resource_estimate: ResourceEstimatePolicy {
        character_bytes_per_cell: core::mem::size_of::<char>() as u64,
        particle_record_bytes: 0,
        excludes_allocator_overhead: true,
    },
};

/// Validated exact portable values for the matrix-rain node.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MatrixRainConfig {
    density_q16: u32,
    speed_q16: u32,
    trail_cells: u16,
    color_rgba: u32,
    trail_fade: bool,
}

impl MatrixRainConfig {
    /// Rejects non-finite and out-of-range values before runtime resource reservation.
    pub fn new(density: f32, speed: f32, trail_cells: u16, color_rgba: u32) -> Result<Self, Error> {
        if !density.is_finite()
            || !(0.0..=1.0).contains(&density)
            || !speed.is_finite()
            || !(0.0..=10.0).contains(&speed)
            || !(1..=MAX_TRAIL_CELLS).contains(&trail_cells)
        {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        Ok(Self {
            density_q16: (f64::from(density) * f64::from(1 << 16)).round() as u32,
            speed_q16: (f64::from(speed) * f64::from(1 << 16)).round() as u32,
            trail_cells,
            color_rgba,
            trail_fade: false,
        })
    }

    /// Opt-in live quality: the head glyph is drawn near white and the trail fades toward the
    /// tail. The character grid is unchanged; only the coloured frame differs.
    #[must_use]
    pub const fn with_trail_fade(mut self, trail_fade: bool) -> Self {
        self.trail_fade = trail_fade;
        self
    }

    #[must_use]
    pub const fn trail_fade(self) -> bool {
        self.trail_fade
    }
    /// Parses the exact portable hexadecimal spelling `#RRGGBBAA`.
    pub fn from_hex_rgba(
        density: f32,
        speed: f32,
        trail_cells: u16,
        color: &str,
    ) -> Result<Self, Error> {
        let digits = color
            .strip_prefix('#')
            .filter(|digits| {
                digits.len() == 8 && digits.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
            .ok_or(Error::Malformed(MalformedReason::InvalidConfiguration))?;
        let color_rgba = u32::from_str_radix(digits, 16)
            .map_err(|_| Error::Malformed(MalformedReason::InvalidConfiguration))?;
        Self::new(density, speed, trail_cells, color_rgba)
    }

    #[must_use]
    pub const fn ambient() -> Self {
        Self {
            density_q16: 13_107,
            speed_q16: 32_768,
            trail_cells: 20,
            color_rgba: 0x00ff_66ff,
            trail_fade: false,
        }
    }

    #[must_use]
    pub const fn dense() -> Self {
        Self {
            density_q16: 52_429,
            speed_q16: 131_072,
            trail_cells: 60,
            color_rgba: 0x00ff_66ff,
            trail_fade: false,
        }
    }

    #[must_use]
    pub const fn static_motion() -> Self {
        Self {
            density_q16: 13_107,
            speed_q16: 0,
            trail_cells: 20,
            color_rgba: 0x00ff_66ff,
            trail_fade: false,
        }
    }

    #[must_use]
    pub const fn density_q16(self) -> u32 {
        self.density_q16
    }

    #[must_use]
    pub const fn speed_q16(self) -> u32 {
        self.speed_q16
    }

    #[must_use]
    pub const fn trail_cells(self) -> u16 {
        self.trail_cells
    }

    #[must_use]
    pub const fn color_rgba(self) -> u32 {
        self.color_rgba
    }
}

/// Matrix-specific preset parameters without changing SCN-001's generic preset contract.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MatrixRainPresetDescriptor {
    pub name: &'static str,
    pub config: MatrixRainConfig,
    pub motion: PresetMotion,
    pub cost_is_estimate: bool,
}

#[derive(Clone, Copy, Debug)]
struct ColumnStream {
    head_q16: i64,
    active: bool,
    glyph_offset: u32,
    random: RandomStream,
}

impl Default for ColumnStream {
    fn default() -> Self {
        Self {
            head_q16: 0,
            active: false,
            glyph_offset: 0,
            random: RandomStream::new(0),
        }
    }
}

/// Deterministic bounded column streams backed by an immutable FNT glyph table.
pub struct MatrixRainGenerator<'a> {
    node_id: &'a str,
    config: MatrixRainConfig,
    glyph_table: &'a GlyphTable,
    columns: Vec<ColumnStream>,
    random: RandomStream,
    motion_remainder: u32,
    /// Last pointer point and the Q16 parting strength easing toward 1 while it is present.
    pointer: Option<NormalizedPoint>,
    parting_q16: u32,
}

impl<'a> MatrixRainGenerator<'a> {
    /// Creates a generator without allocating; the borrowed glyph table remains immutable.
    #[must_use]
    pub const fn new(
        node_id: &'a str,
        config: MatrixRainConfig,
        glyph_table: &'a GlyphTable,
    ) -> Self {
        Self {
            node_id,
            config,
            glyph_table,
            columns: Vec::new(),
            random: RandomStream::new(0),
            motion_remainder: 0,
            pointer: None,
            parting_q16: 0,
        }
    }

    #[must_use]
    pub const fn config(&self) -> MatrixRainConfig {
        self.config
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
        let glyph_count = self.checked_glyphs()?.len() as u32;
        // Charge clearing and validating the output, scanning each column, and clipping trails.
        // SceneDimensions and the config bound all terms well below u64::MAX.
        let column_work = if self.columns.is_empty() {
            0
        } else {
            self.column_render_work(dimensions)
        };
        if 2 * grid.work_units() + column_work > budget.max_work_units() {
            return Err(Error::BudgetExceeded(BudgetKind::WorkUnits));
        }

        let mut cells = Vec::new();
        cells
            .try_reserve_exact(grid.cell_count_usize())
            .map_err(|_| Error::AllocationFailed)?;
        cells.resize(grid.cell_count_usize(), AsciiCell::new(0, [0; 4], [0; 4]));
        let color = self.config.color_rgba.to_be_bytes();
        let fade = self.config.trail_fade;
        let trail = u32::from(self.config.trail_cells).max(1);
        self.for_each_visible_cell(dimensions, glyph_count, |index, glyph, distance| {
            let foreground = if fade {
                faded_color(color, distance, trail)
            } else {
                color
            };
            cells[index] = AsciiCell::new(glyph, foreground, [0; 4]);
        });
        AsciiFrame::try_new(
            dimensions.grid_size(),
            metadata,
            cells,
            glyph_count,
            budget,
            cancellation,
        )
    }

    /// Visits every drawn trail cell with its glyph and its distance from the stream head.
    fn for_each_visible_cell(
        &self,
        dimensions: SceneDimensions,
        glyph_count: u32,
        mut write_cell: impl FnMut(usize, u32, u32),
    ) {
        let columns = dimensions.columns() as usize;
        let bottom_row = i64::from(dimensions.rows()) - 1;
        let trail_cells = i64::from(self.config.trail_cells);
        let parting = self.parting(dimensions);
        for (column_index, stream) in self.columns.iter().take(columns).enumerate() {
            if !stream.active {
                continue;
            }
            let head_row = stream.head_q16.div_euclid(Q16_ONE);
            let top = (head_row - trail_cells + 1).max(0);
            let bottom = head_row.min(bottom_row);
            for row in (top..=bottom).rev() {
                if parting.is_some_and(|parting| parting.covers(column_index, row)) {
                    continue;
                }
                let cell_index = row as usize * columns + column_index;
                let glyph_index = (stream.glyph_offset.wrapping_add(row as u32)) % glyph_count;
                write_cell(cell_index, glyph_index, (head_row - row) as u32);
            }
        }
    }

    /// The isotropic clearing around the pointer, or `None` when the rain is not parted.
    fn parting(&self, dimensions: SceneDimensions) -> Option<Parting> {
        let point = self.pointer?;
        if self.parting_q16 == 0 {
            return None;
        }
        let layout = Layout::for_table(dimensions, self.glyph_table);
        let radius = layout.resolve(PARTING_RADIUS) * f64::from(self.parting_q16) / 65_536.0;
        let (x, y) = layout.point_px(point);
        Some(Parting {
            x,
            y,
            radius_squared: radius * radius,
            cell_width: layout.cell_width_px(),
            cell_height: layout.cell_height_px(),
        })
    }

    fn column_render_work(&self, dimensions: SceneDimensions) -> u64 {
        let trail_rows = u64::from(dimensions.rows()).min(u64::from(self.config.trail_cells));
        u64::from(dimensions.columns()) * (1 + trail_rows)
    }

    fn checked_glyphs(&self) -> Result<&[ascii_convert::GlyphRecord], Error> {
        let glyphs = self.glyph_table.glyphs();
        if glyphs.is_empty() || glyphs.len() > u32::MAX as usize {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        Ok(glyphs)
    }
}

impl crate::generator::sealed::Sealed for MatrixRainGenerator<'_> {
    fn additional_export_work_units(
        &self,
        dimensions: SceneDimensions,
        simulation_steps: u64,
    ) -> Result<Option<u64>, Error> {
        if self.config.density_q16 == 0 {
            return Ok(Some(0));
        }
        let columns = u64::from(dimensions.columns());
        let render_passes = 1 + u64::from(simulation_steps != 0);
        let setup_and_render = columns + render_passes * self.column_render_work(dimensions);
        simulation_steps
            .checked_mul(columns)
            .and_then(|work| work.checked_add(setup_and_render))
            .map(Some)
            .ok_or(Error::SizeOverflow)
    }
}

impl SceneGenerator for MatrixRainGenerator<'_> {
    fn descriptor(&self) -> &'static GeneratorDescriptor {
        &MATRIX_RAIN_DESCRIPTOR
    }

    fn node_id(&self) -> &str {
        self.node_id
    }

    fn scratch_bytes(&self, _parameters: &SceneParameters) -> Result<u64, Error> {
        if self.config.density_q16 == 0 {
            return Ok(0);
        }
        u64::from(MAX_GRID_DIMENSION)
            .checked_mul(COLUMN_RECORD_BYTES)
            .and_then(|bytes| bytes.checked_add(MOTION_REMAINDER_BYTES))
            .ok_or(Error::SizeOverflow)
    }

    fn scratch_bytes_for_dimensions(
        &self,
        _parameters: &SceneParameters,
        dimensions: SceneDimensions,
    ) -> Result<u64, Error> {
        if self.config.density_q16 == 0 {
            return Ok(0);
        }
        u64::from(dimensions.columns())
            .checked_mul(COLUMN_RECORD_BYTES)
            .and_then(|bytes| bytes.checked_add(MOTION_REMAINDER_BYTES))
            .ok_or(Error::SizeOverflow)
    }

    fn additional_work_units_per_advance(
        &self,
        dimensions: SceneDimensions,
        parameters: &SceneParameters,
        max_catch_up_steps: u8,
    ) -> Result<u64, Error> {
        if self.is_static() || parameters.is_static() {
            return Ok(0);
        }
        let columns = u64::from(dimensions.columns());
        let step_work = columns
            .checked_mul(u64::from(max_catch_up_steps))
            .ok_or(Error::SizeOverflow)?;
        step_work
            .checked_add(self.column_render_work(dimensions))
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
            || self.config.density_q16 > MAX_DENSITY_Q16
            || self.config.speed_q16 > MAX_SPEED_Q16
        {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        self.checked_glyphs()?;
        self.motion_remainder = 0;
        self.pointer = None;
        self.parting_q16 = 0;
        if self.config.density_q16 == 0 {
            return Ok(());
        }
        let column_count =
            usize::try_from(dimensions.columns()).map_err(|_| Error::SizeOverflow)?;
        self.columns.clear();
        self.columns
            .try_reserve_exact(column_count)
            .map_err(|_| Error::AllocationFailed)?;
        self.columns.resize(column_count, ColumnStream::default());
        self.random = RandomStream::for_node(parameters.seed(), self.node_id)?;
        let glyph_count = self.glyph_table.glyphs().len() as u32;
        for stream in &mut self.columns {
            stream.random = RandomStream::new(self.random.next_u64());
            stream.active =
                stream.random.below(MAX_DENSITY_Q16).unwrap_or(0) < self.config.density_q16;
            stream.head_q16 = -i64::from(
                stream
                    .random
                    .below(dimensions.rows().saturating_add(1))
                    .unwrap_or(0),
            ) * Q16_ONE;
            stream.glyph_offset = stream.random.below(glyph_count).unwrap_or(0);
        }
        Ok(())
    }

    fn step(
        &mut self,
        context: FixedStepContext,
        dimensions: SceneDimensions,
        _parameters: &SceneParameters,
        snapshots: &ApprovedSnapshots<'_>,
    ) {
        // The rain parts around a consented pointer; the clearing closes once it leaves.
        if let Some(point) = snapshots.pointer_position() {
            self.pointer = Some(point);
            self.parting_q16 = (self.parting_q16 + PARTING_RAMP_Q16).min(1 << 16);
        } else if self.parting_q16 > 0 {
            self.parting_q16 = self.parting_q16.saturating_sub(PARTING_RAMP_Q16);
            if self.parting_q16 == 0 {
                self.pointer = None;
            }
        }
        // The shared runtime clock already applies time scale when it schedules fixed steps.
        let hz = u32::from(context.simulation_hz());
        let accumulated = self.config.speed_q16 + self.motion_remainder;
        let delta = i64::from(accumulated / hz);
        self.motion_remainder = accumulated % hz;
        let bottom = i64::from(dimensions.rows()) * Q16_ONE;
        let recycle_at = bottom + i64::from(self.config.trail_cells) * Q16_ONE;
        let glyph_count = self.glyph_table.glyphs().len() as u32;
        for stream in &mut self.columns {
            if !stream.active {
                continue;
            }
            stream.head_q16 = stream.head_q16.saturating_add(delta);
            if stream.head_q16 > recycle_at {
                stream.head_q16 = -i64::from(
                    stream
                        .random
                        .below(dimensions.rows().saturating_add(1))
                        .unwrap_or(0),
                ) * Q16_ONE;
                stream.glyph_offset = stream.random.below(glyph_count).unwrap_or(0);
            }
        }
    }

    fn is_static(&self) -> bool {
        self.config.density_q16 == 0 || self.config.speed_q16 == 0
    }

    fn render(&self, dimensions: SceneDimensions, output: &mut [char]) {
        if output.len() != dimensions.cell_count() {
            return;
        }
        output.fill(' ');
        let glyphs = self.glyph_table.glyphs();
        self.for_each_visible_cell(dimensions, glyphs.len() as u32, |index, glyph, _| {
            output[index] = glyphs[glyph as usize].character();
        });
    }
}

/// A circular clearing in physical pixels, tested against cell centres.
#[derive(Clone, Copy, Debug)]
struct Parting {
    x: f64,
    y: f64,
    radius_squared: f64,
    cell_width: f64,
    cell_height: f64,
}

impl Parting {
    fn covers(self, column: usize, row: i64) -> bool {
        let dx = (column as f64 + 0.5) * self.cell_width - self.x;
        let dy = (row as f64 + 0.5) * self.cell_height - self.y;
        dx * dx + dy * dy < self.radius_squared
    }
}

/// Head near white, then a linear fade to a quarter brightness at the tail.
fn faded_color(color: [u8; 4], distance: u32, trail: u32) -> [u8; 4] {
    if distance == 0 {
        let lift = |channel: u8| (u16::from(channel) + (255 - u16::from(channel)) * 3 / 4) as u8;
        return [lift(color[0]), lift(color[1]), lift(color[2]), color[3]];
    }
    let remaining = trail.saturating_sub(distance.min(trail));
    let scale = 64 + 192 * remaining / trail;
    let dim = |channel: u8| (u32::from(channel) * scale / 256) as u8;
    [dim(color[0]), dim(color[1]), dim(color[2]), color[3]]
}
