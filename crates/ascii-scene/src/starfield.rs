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
use crate::snapshots::{
    ApprovedSnapshots, MAX_APPROVED_BUTTON_EVENTS, NormalizedPoint, SignalKind,
};
use crate::viewport::Layout;

/// Declared responsive placement of this scene's subject (MON-004).
pub const LAYOUT: crate::SceneLayoutPolicy = crate::SceneLayoutPolicy::COVER_CENTER;

const Q16: i64 = 1 << 16;
const MIN_DEPTH_Q16: i32 = 6_554;
const MAX_DEPTH_Q16: i32 = 100 * Q16 as i32;
const MAX_SPEED_Q16: u32 = 10 << 16;
const STARFIELD_PARAMETER_SCHEMA_VERSION: u32 = 1;
const STARFIELD_FIXED_BYTES: u64 = core::mem::size_of::<u64>() as u64;
const PARTICLE_RECORD_BYTES: u64 = core::mem::size_of::<StarParticle>() as u64;
const STARFIELD_PARAMETERS: &[ParameterDescriptor] = &[
    ParameterDescriptor {
        name: "count",
        group: "Particles",
        kind: ParameterKind::U32,
        minimum: Some(1.0),
        maximum: Some(20_000.0),
        default: ParameterDefault::U32(500),
        description: "Requested particle count; the scene particle cap limits the effective count.",
    },
    ParameterDescriptor {
        name: "speed",
        group: "Motion",
        kind: ParameterKind::FiniteFloat,
        minimum: Some(0.0),
        maximum: Some(10.0),
        default: ParameterDefault::Float(0.5),
        description: "Depth travel speed in units per second; zero freezes the field.",
    },
    ParameterDescriptor {
        name: "depth",
        group: "Projection",
        kind: ParameterKind::FiniteFloat,
        minimum: Some(0.1),
        maximum: Some(100.0),
        default: ParameterDefault::Float(20.0),
        description: "Far plane for depth projection; the near plane is fixed at 0.1.",
    },
    ParameterDescriptor {
        name: "color",
        group: "Appearance",
        kind: ParameterKind::ColorRgba,
        minimum: None,
        maximum: None,
        default: ParameterDefault::ColorRgba(0xd8e8_ffff),
        description: "Star foreground in #RRGGBBAA; the background is transparent.",
    },
];

pub const STARFIELD_PRESETS: &[StarfieldPresetDescriptor] = &[
    StarfieldPresetDescriptor {
        name: "ambient",
        config: StarfieldConfig::ambient(),
        motion: PresetMotion::Normal,
        cost_is_estimate: true,
    },
    StarfieldPresetDescriptor {
        name: "warp",
        config: StarfieldConfig::warp(),
        motion: PresetMotion::Normal,
        cost_is_estimate: true,
    },
    StarfieldPresetDescriptor {
        name: "still",
        config: StarfieldConfig::still(),
        motion: PresetMotion::Static,
        cost_is_estimate: true,
    },
];

/// Generator-local declaration only; no package schema or settings-registry support is implied.
pub const STARFIELD_DESCRIPTOR: GeneratorDescriptor = GeneratorDescriptor {
    id: "builtin.starfield",
    version: 1,
    parameter_schema_version: STARFIELD_PARAMETER_SCHEMA_VERSION,
    parameters: STARFIELD_PARAMETERS,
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
        max_velocity_q16: 10 << 16,
        max_acceleration_q16: 0,
        max_lifetime_ticks: 0,
    },
    supported_signals: &[SignalKind::PointerPosition, SignalKind::PointerButtons],
    reduced_motion: MotionPolicy::FreezeWhenBackgroundMotionDisabled,
    deterministic_export: true,
    presets: &[],
    resource_estimate: ResourceEstimatePolicy {
        character_bytes_per_cell: core::mem::size_of::<char>() as u64,
        particle_record_bytes: PARTICLE_RECORD_BYTES,
        excludes_allocator_overhead: true,
    },
};

/// Validated artist-facing values. Requested count is retained when the scene cap is lower.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StarfieldConfig {
    requested_count: u32,
    speed_q16: u32,
    depth_q16: i32,
    color_rgba: u32,
}

impl StarfieldConfig {
    pub fn new(count: u32, speed: f32, depth: f32, color_rgba: u32) -> Result<Self, Error> {
        if !(1..=MAX_PARTICLES).contains(&count)
            || !speed.is_finite()
            || !(0.0..=10.0).contains(&speed)
            || !depth.is_finite()
            || !(0.1..=100.0).contains(&depth)
        {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        Ok(Self {
            requested_count: count,
            speed_q16: (f64::from(speed) * 65_536.0).round() as u32,
            depth_q16: (f64::from(depth) * 65_536.0).round() as i32,
            color_rgba,
        })
    }

    pub fn from_hex_rgba(count: u32, speed: f32, depth: f32, color: &str) -> Result<Self, Error> {
        let digits = color
            .strip_prefix('#')
            .filter(|digits| {
                digits.len() == 8 && digits.as_bytes().iter().all(u8::is_ascii_hexdigit)
            })
            .ok_or(Error::Malformed(MalformedReason::InvalidConfiguration))?;
        let rgba = u32::from_str_radix(digits, 16)
            .map_err(|_| Error::Malformed(MalformedReason::InvalidConfiguration))?;
        Self::new(count, speed, depth, rgba)
    }

    #[must_use]
    pub const fn ambient() -> Self {
        Self {
            requested_count: 500,
            speed_q16: 32_768,
            depth_q16: 20 * Q16 as i32,
            color_rgba: 0xd8e8_ffff,
        }
    }
    #[must_use]
    pub const fn warp() -> Self {
        Self {
            requested_count: 2_000,
            speed_q16: 3 * 65_536,
            depth_q16: 50 * Q16 as i32,
            color_rgba: 0xffff_ffff,
        }
    }
    #[must_use]
    pub const fn still() -> Self {
        Self {
            requested_count: 500,
            speed_q16: 0,
            depth_q16: 20 * Q16 as i32,
            color_rgba: 0xd8e8_ffff,
        }
    }
    #[must_use]
    pub const fn requested_count(self) -> u32 {
        self.requested_count
    }
    #[must_use]
    pub const fn speed_q16(self) -> u32 {
        self.speed_q16
    }
    #[must_use]
    pub const fn depth_q16(self) -> i32 {
        self.depth_q16
    }
    #[must_use]
    pub const fn color_rgba(self) -> u32 {
        self.color_rgba
    }
    #[must_use]
    pub fn speed(self) -> f32 {
        self.speed_q16 as f32 / 65_536.0
    }
    #[must_use]
    pub fn depth(self) -> f32 {
        self.depth_q16 as f32 / 65_536.0
    }
    #[must_use]
    pub const fn effective_count(self, scene_cap: u32) -> u32 {
        if self.requested_count < scene_cap {
            self.requested_count
        } else {
            scene_cap
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StarfieldPresetDescriptor {
    pub name: &'static str,
    pub config: StarfieldConfig,
    pub motion: PresetMotion,
    pub cost_is_estimate: bool,
}

#[derive(Clone, Copy, Debug)]
struct StarParticle {
    x_q16: i32,
    y_q16: i32,
    depth_q16: i32,
    random: RandomStream,
}

/// Deterministic perspective starfield using only a borrowed immutable glyph table.
pub struct StarfieldGenerator<'a> {
    node_id: &'a str,
    config: StarfieldConfig,
    glyph_table: &'a GlyphTable,
    particles: Vec<StarParticle>,
    random: RandomStream,
    depth_remainder: u64,
    /// Vanishing-point offset from the layout centre in Q16 cells; eases toward the pointer.
    vanish_q16: (i64, i64),
}

/// Perspective projection into one grid, in Q16 cell units.
///
/// Hosted viewports use one isotropic focal length in physical pixels (the cover frame's unit),
/// converted to cells per axis, so a star's projected spread is equal on both axes on every
/// screen. Without a host viewport the legacy cell-space projection is kept bit-for-bit.
#[derive(Clone, Copy, Debug)]
struct Projection {
    columns: i64,
    rows: i64,
    center_x_q16: i64,
    center_y_q16: i64,
    focal_x_q16: i64,
    focal_y_q16: i64,
    /// Visible half extents of `x / z` and `y / z` in Q16 (spawn range).
    extent_x_q16: i64,
    extent_y_q16: i64,
    hosted: bool,
}

impl Projection {
    fn for_table(dimensions: SceneDimensions, table: &GlyphTable, vanish_q16: (i64, i64)) -> Self {
        Self::new(
            dimensions,
            &Layout::for_table(dimensions, table),
            vanish_q16,
        )
    }

    fn new(dimensions: SceneDimensions, layout: &Layout, vanish_q16: (i64, i64)) -> Self {
        let columns = i64::from(dimensions.columns());
        let rows = i64::from(dimensions.rows());
        if !layout.is_hosted() {
            let focal = columns.min(rows) * (Q16 / 2);
            return Self {
                columns,
                rows,
                center_x_q16: columns * Q16 / 2 + vanish_q16.0,
                center_y_q16: rows * Q16 / 2 + vanish_q16.1,
                focal_x_q16: focal,
                focal_y_q16: focal,
                extent_x_q16: Q16,
                extent_y_q16: Q16,
                hosted: false,
            };
        }
        let frame = LAYOUT.frame(layout);
        let (origin_x, origin_y) = frame.origin_px();
        let (cell_w, cell_h) = (layout.cell_width_px(), layout.cell_height_px());
        let q16 = Q16 as f64;
        let (x0, y0, x1, y1) = frame.visible();
        let extent = |low: f64, high: f64| {
            ((low.abs().max(high.abs()) * q16).round() as i64).clamp(1, 64 * Q16)
        };
        Self {
            columns,
            rows,
            center_x_q16: (origin_x / cell_w * q16).round() as i64 + vanish_q16.0,
            center_y_q16: (origin_y / cell_h * q16).round() as i64 + vanish_q16.1,
            focal_x_q16: ((frame.unit_px() / cell_w * q16).round() as i64).max(1),
            focal_y_q16: ((frame.unit_px() / cell_h * q16).round() as i64).max(1),
            extent_x_q16: extent(x0, x1),
            extent_y_q16: extent(y0, y1),
            hosted: true,
        }
    }

    /// Q16 cell coordinates of a star; `y` grows upward in star space.
    fn project(&self, x_q16: i32, y_q16: i32, depth_q16: i32) -> (i64, i64) {
        let z = i64::from(depth_q16.max(MIN_DEPTH_Q16));
        (
            self.center_x_q16 + i64::from(x_q16) * self.focal_x_q16 / z,
            self.center_y_q16 - i64::from(y_q16) * self.focal_y_q16 / z,
        )
    }

    fn visible(&self, (x, y): (i64, i64)) -> bool {
        x >= 0 && y >= 0 && x < self.columns * Q16 && y < self.rows * Q16
    }

    /// Star-space target `(x, y)` at `depth` under a pointer point.
    fn pointer_target(&self, point: NormalizedPoint, depth_q16: i32) -> (i64, i64) {
        let depth = i64::from(depth_q16);
        if !self.hosted {
            return (
                ((i64::from(point.x_q16()) * 2 - 65_535) * depth) / 65_535,
                ((65_535 - i64::from(point.y_q16()) * 2) * depth) / 65_535,
            );
        }
        let pointer_x = i64::from(point.x_q16()) * self.columns;
        let pointer_y = i64::from(point.y_q16()) * self.rows;
        (
            (pointer_x - self.center_x_q16) * depth / self.focal_x_q16,
            (self.center_y_q16 - pointer_y) * depth / self.focal_y_q16,
        )
    }
}

impl<'a> StarfieldGenerator<'a> {
    #[must_use]
    pub const fn new(
        node_id: &'a str,
        config: StarfieldConfig,
        glyph_table: &'a GlyphTable,
    ) -> Self {
        Self {
            node_id,
            config,
            glyph_table,
            particles: Vec::new(),
            random: RandomStream::new(0),
            depth_remainder: 0,
            vanish_q16: (0, 0),
        }
    }
    #[must_use]
    pub const fn config(&self) -> StarfieldConfig {
        self.config
    }
    #[must_use]
    pub const fn requested_count(&self) -> u32 {
        self.config.requested_count
    }
    #[must_use]
    pub const fn effective_count(&self) -> u32 {
        self.particles.len() as u32
    }

    fn glyphs(&self) -> Result<&[ascii_convert::GlyphRecord], Error> {
        let glyphs = self.glyph_table.glyphs();
        if glyphs.is_empty() || glyphs.len() > u32::MAX as usize {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        Ok(glyphs)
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
        // Dimensions and the effective particle cap bound all terms well below u64::MAX.
        if 2 * grid.work_units() + self.particles.len() as u64 > budget.max_work_units() {
            return Err(Error::BudgetExceeded(BudgetKind::WorkUnits));
        }
        let mut cells = Vec::new();
        cells
            .try_reserve_exact(grid.cell_count_usize())
            .map_err(|_| Error::AllocationFailed)?;
        cells.resize(grid.cell_count_usize(), AsciiCell::new(0, [0; 4], [0; 4]));
        let foreground = self.config.color_rgba.to_be_bytes();
        self.for_each_projected_cell(dimensions, glyph_count, |index, glyph| {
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

    fn for_each_projected_cell(
        &self,
        dimensions: SceneDimensions,
        glyph_count: usize,
        mut write_cell: impl FnMut(usize, usize),
    ) {
        let projection = Projection::for_table(dimensions, self.glyph_table, self.vanish_q16);
        let columns = projection.columns;
        let depth_range = i64::from(self.config.depth_q16 - MIN_DEPTH_Q16).max(1);
        let last_glyph = glyph_count as i64 - 1;
        for particle in &self.particles {
            let position = projection.project(particle.x_q16, particle.y_q16, particle.depth_q16);
            if !projection.visible(position) {
                continue;
            }
            let (column, row) = (position.0.div_euclid(Q16), position.1.div_euclid(Q16));
            let brightness = ((depth_range - i64::from(particle.depth_q16 - MIN_DEPTH_Q16))
                * last_glyph
                / depth_range)
                .clamp(0, last_glyph) as usize;
            let index = (row * columns + column) as usize;
            write_cell(index, brightness);
        }
    }

    /// Respawns a star at a random depth within the visible `x / z`, `y / z` extents (Q16).
    fn recycle(particle: &mut StarParticle, far_depth_q16: i32, extent_q16: (i64, i64)) {
        particle.depth_q16 = MIN_DEPTH_Q16
            + particle
                .random
                .below((far_depth_q16 - MIN_DEPTH_Q16) as u32)
                .unwrap_or(0) as i32;
        let spread = |extent: i64, depth: i32| {
            if extent == Q16 {
                depth
            } else {
                (i64::from(depth) * extent / Q16).clamp(1, i64::from(i32::MAX / 2)) as i32
            }
        };
        particle.x_q16 = random_signed(
            &mut particle.random,
            spread(extent_q16.0, particle.depth_q16),
        );
        particle.y_q16 = random_signed(
            &mut particle.random,
            spread(extent_q16.1, particle.depth_q16),
        );
    }
}

impl crate::generator::sealed::Sealed for StarfieldGenerator<'_> {}

impl SceneGenerator for StarfieldGenerator<'_> {
    fn descriptor(&self) -> &'static GeneratorDescriptor {
        &STARFIELD_DESCRIPTOR
    }
    fn node_id(&self) -> &str {
        self.node_id
    }
    fn scratch_bytes(&self, parameters: &SceneParameters) -> Result<u64, Error> {
        u64::from(self.config.effective_count(parameters.max_particles()))
            .checked_mul(PARTICLE_RECORD_BYTES)
            .and_then(|bytes| bytes.checked_add(STARFIELD_FIXED_BYTES))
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
        if self.config.speed_q16 == 0 || parameters.is_static() {
            return Ok(0);
        }
        u64::try_from(MAX_APPROVED_BUTTON_EVENTS)
            .map_err(|_| Error::SizeOverflow)?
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
            || self.config.requested_count == 0
            || self.config.requested_count > MAX_PARTICLES
            || self.config.speed_q16 > MAX_SPEED_Q16
            || !(MIN_DEPTH_Q16..=MAX_DEPTH_Q16).contains(&self.config.depth_q16)
        {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        self.glyphs()?;
        let count = usize::try_from(self.config.effective_count(parameters.max_particles()))
            .map_err(|_| Error::SizeOverflow)?;
        self.particles.clear();
        self.particles
            .try_reserve_exact(count)
            .map_err(|_| Error::AllocationFailed)?;
        self.random = RandomStream::for_node(parameters.seed(), self.node_id)?;
        self.depth_remainder = 0;
        self.vanish_q16 = (0, 0);
        let far = self.config.depth_q16;
        let projection = Projection::for_table(dimensions, self.glyph_table, self.vanish_q16);
        let extent = (projection.extent_x_q16, projection.extent_y_q16);
        for _ in 0..count {
            let mut particle = StarParticle {
                x_q16: 0,
                y_q16: 0,
                depth_q16: MIN_DEPTH_Q16,
                random: RandomStream::new(self.random.next_u64()),
            };
            Self::recycle(&mut particle, far, extent);
            self.particles.push(particle);
        }
        Ok(())
    }
    fn step(
        &mut self,
        context: FixedStepContext,
        dimensions: SceneDimensions,
        parameters: &SceneParameters,
        snapshots: &ApprovedSnapshots<'_>,
    ) {
        if self.config.speed_q16 == 0
            || parameters.time_scale_q16() == 0
            || !parameters.background_motion()
        {
            return;
        }
        let button_warp = snapshots.pointer_buttons().is_some_and(|events| {
            events
                .iter()
                .any(|event| event.button() == 0 && event.pressed())
        });
        let pointer = snapshots.pointer_position();
        // Parallax: the vanishing point eases toward 3/8 of the pointer's offset from the
        // layout centre, and back to the centre once the pointer is gone. Without any pointer
        // the offset stays exactly zero.
        let base = Projection::for_table(dimensions, self.glyph_table, (0, 0));
        let target = pointer.map_or((0, 0), |point| {
            (
                (i64::from(point.x_q16()) * base.columns - base.center_x_q16) * 3 / 8,
                (i64::from(point.y_q16()) * base.rows - base.center_y_q16) * 3 / 8,
            )
        });
        self.vanish_q16 = (
            self.vanish_q16.0 + (target.0 - self.vanish_q16.0) / 16,
            self.vanish_q16.1 + (target.1 - self.vanish_q16.1) / 16,
        );
        let projection = Projection::for_table(dimensions, self.glyph_table, self.vanish_q16);
        let extent = (projection.extent_x_q16, projection.extent_y_q16);
        let denominator = u64::from(context.simulation_hz()) * 65_536;
        let warp_multiplier = if button_warp { 4 } else { 1 };
        let numerator = u64::from(self.config.speed_q16)
            * u64::from(parameters.time_scale_q16())
            * warp_multiplier
            + self.depth_remainder;
        let delta = (numerator / denominator) as i32;
        self.depth_remainder = numerator % denominator;
        for particle in &mut self.particles {
            particle.depth_q16 = particle.depth_q16.saturating_sub(delta);
            if let Some(point) = pointer {
                let (target_x, target_y) = projection.pointer_target(point, particle.depth_q16);
                particle.x_q16 =
                    (i64::from(particle.x_q16) + (target_x - i64::from(particle.x_q16)) / 128)
                        .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
                particle.y_q16 =
                    (i64::from(particle.y_q16) + (target_y - i64::from(particle.y_q16)) / 128)
                        .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
            }
            if particle.depth_q16 <= MIN_DEPTH_Q16
                || !projection.visible(projection.project(
                    particle.x_q16,
                    particle.y_q16,
                    particle.depth_q16,
                ))
            {
                Self::recycle(particle, self.config.depth_q16, extent);
            }
        }
    }
    fn is_static(&self) -> bool {
        self.config.speed_q16 == 0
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
        self.for_each_projected_cell(dimensions, glyphs.len(), |index, glyph| {
            output[index] = glyphs[glyph].character();
        });
    }
}

fn random_signed(random: &mut RandomStream, magnitude: i32) -> i32 {
    let range = magnitude.unsigned_abs().saturating_mul(2).saturating_add(1);
    random.below(range).unwrap_or(0) as i32 - magnitude.abs()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::viewport::SceneViewport;

    /// Deterministic generator for property tests (no external crates).
    struct Lcg(u64);

    impl Lcg {
        fn unit(&mut self) -> f64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (self.0 >> 11) as f64 / (1_u64 << 53) as f64
        }
    }

    #[test]
    fn hosted_projection_is_isotropic_in_physical_pixels_for_any_viewport() {
        let mut random = Lcg(0x5eed);
        for _ in 0..400 {
            let aspect = ((9.0_f64 / 21.0).ln()
                + random.unit() * ((32.0_f64 / 9.0).ln() - (9.0_f64 / 21.0).ln()))
            .exp();
            let long = 640.0 + random.unit() * (7_680.0 - 640.0);
            let (width, height) = if aspect >= 1.0 {
                (long, (long / aspect).max(240.0))
            } else {
                ((long * aspect).max(240.0), long)
            };
            let scale = 100 + (random.unit() * 200.0) as u16;
            let mut cell = (
                8.0 * f64::from(scale) / 100.0,
                16.0 * f64::from(scale) / 100.0,
            );
            let grid = |cell: (f64, f64)| {
                (
                    ((width / cell.0) as u32).clamp(1, 1_024),
                    ((height / cell.1) as u32).clamp(1, 1_024),
                )
            };
            while grid(cell).0 * grid(cell).1 > 51_200 {
                cell = (cell.0 * 1.1, cell.1 * 1.1);
            }
            let (columns, rows) = grid(cell);
            let viewport = SceneViewport::new(width as u32, height as u32)
                .unwrap()
                .with_scale_percent(scale)
                .unwrap();
            let dimensions = SceneDimensions::new(columns, rows)
                .unwrap()
                .with_viewport(viewport)
                .unwrap();
            let layout = Layout::new(dimensions, (8.0, 16.0));
            let projection = Projection::new(dimensions, &layout, (0, 0));
            let depth = 4 * Q16 as i32;
            let origin = projection.project(0, 0, depth);
            let right = projection.project(depth / 2, 0, depth);
            let up = projection.project(0, depth / 2, depth);
            let horizontal = (right.0 - origin.0) as f64 / Q16 as f64 * layout.cell_width_px();
            let vertical = (origin.1 - up.1) as f64 / Q16 as f64 * layout.cell_height_px();
            assert!(
                (horizontal / vertical - 1.0).abs() < 0.03,
                "{width}x{height}@{scale}% {columns}x{rows}: {horizontal} vs {vertical}"
            );
            // Cover: one focal length is half the longer side, so the field fills the screen.
            let focal_px = horizontal * 2.0;
            assert!((focal_px / (width.max(height) / 2.0) - 1.0).abs() < 0.03);
        }
    }
}
