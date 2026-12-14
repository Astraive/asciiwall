//! Clipped cube wireframe projection with a controlled-orbit preview (SCN-006).
//!
//! All arithmetic is integer fixed point so every platform produces identical cells. The cube's
//! twelve edges are rotated, clipped against a near plane, perspective projected into an
//! aspect-aware cell grid, clipped to the grid rectangle, and rasterized with a loop bounded by
//! the grid dimensions.
use ascii_convert::{GlyphTable, match_coverage};
use ascii_core::{
    AsciiCell, AsciiFrame, Budget, BudgetKind, CancellationToken, Error, FrameMetadata,
    GlyphTableId, MalformedReason, validate_grid_budget,
};

use crate::descriptor::{
    GeneratorDescriptor, GeneratorLimits, MotionPolicy, ParameterDefault, ParameterDescriptor,
    ParameterKind, PresetMotion, ResourceEstimatePolicy,
};
use crate::determinism::MAX_NODE_ID_BYTES;
use crate::generator::SceneGenerator;
use crate::params::{
    MAX_CATCH_UP_STEPS, MAX_GRID_CELLS, MAX_GRID_DIMENSION, MAX_RUNTIME_RESOURCE_BYTES,
    MAX_SIMULATION_WORK_UNITS, SceneDimensions, SceneParameters,
};
use crate::resource::GeneratorPreparationPermit;
use crate::simulation::FixedStepContext;
use crate::snapshots::{ApprovedSnapshots, SignalKind};
use crate::waves::sine_q15;

/// Declared responsive placement of this scene's subject (MON-004).
pub const LAYOUT: crate::SceneLayoutPolicy = crate::SceneLayoutPolicy::CONTAIN_CENTER;

const Q16: i64 = 1 << 16;
const MAX_SPEED_Q16: u32 = 10 << 16;
const MIN_SCALE_Q16: u32 = 3_277; // 0.05 rounded
const MAX_SCALE_Q16: u32 = 1 << 16;
const FIXED_STATE_BYTES: u64 = 32;
const EDGE_COUNT: u64 = 12;
/// Per-edge allowance beyond the grid perimeter (clip setup and endpoint plotting).
const EDGE_OVERHEAD_UNITS: u64 = 8;
/// Speed 1 turns the cube one sixteenth of a turn per second.
const SPEED_DIVISOR: u128 = 16;
const TILT_TURNS_Q16: i32 = 3_641; // about 20 degrees
const ORBIT_YAW_CAP_Q16: i32 = 8_192;
const ORBIT_PITCH_CAP_Q16: i32 = 4_096;
const ORBIT_TURNS_PER_SECOND_Q16: i32 = 16_384;
const NEAR_PLANE_Q16: i64 = 16_384;
const MIN_CAMERA_Q16: u32 = 32_768;
const MAX_CAMERA_Q16: u32 = 8 << 16;
const DEFAULT_CAMERA_Q16: u32 = 4 << 16;
const MIN_ASPECT_Q16: u32 = 16_384;
const MAX_ASPECT_Q16: u32 = 2 << 16;
const DEFAULT_ASPECT_Q16: u32 = 32_768;
const SHADE_COVERAGE: [f64; 3] = [0.0, 0.6, 1.0];
const WIREFRAME_PARAMETER_SCHEMA_VERSION: u32 = 1;

pub const CUBE_WIREFRAME_NODE_ID: &str = "builtin.cube-wireframe.default";

const CUBE_WIREFRAME_PARAMETERS: &[ParameterDescriptor] = &[
    ParameterDescriptor {
        name: "speed",
        group: "Motion",
        kind: ParameterKind::FiniteFloat,
        minimum: Some(0.0),
        maximum: Some(10.0),
        default: ParameterDefault::Float(0.25),
        description: "Rotation rate in sixteenths of a turn per second; zero stops rotation.",
    },
    ParameterDescriptor {
        name: "scale",
        group: "Shape",
        kind: ParameterKind::FiniteFloat,
        minimum: Some(0.05),
        maximum: Some(1.0),
        default: ParameterDefault::Float(0.5),
        description: "Cube half-extent as a fraction of the shorter viewport half-axis.",
    },
    ParameterDescriptor {
        name: "color",
        group: "Appearance",
        kind: ParameterKind::ColorRgba,
        minimum: None,
        maximum: None,
        default: ParameterDefault::ColorRgba(0xaadd_ffff),
        description: "Portable #RRGGBBAA foreground for wireframe cells.",
    },
];

pub const CUBE_WIREFRAME_PRESETS: &[CubeWireframePresetDescriptor] = &[
    CubeWireframePresetDescriptor {
        name: "ambient",
        config: CubeWireframeConfig::ambient(),
        motion: PresetMotion::Normal,
        cost_is_estimate: true,
    },
    CubeWireframePresetDescriptor {
        name: "full frame",
        config: CubeWireframeConfig::full_frame(),
        motion: PresetMotion::Normal,
        cost_is_estimate: true,
    },
    CubeWireframePresetDescriptor {
        name: "still",
        config: CubeWireframeConfig::still(),
        motion: PresetMotion::Static,
        cost_is_estimate: true,
    },
];

/// Generator-local metadata only; it is not a package or application schema.
pub const CUBE_WIREFRAME_DESCRIPTOR: GeneratorDescriptor = GeneratorDescriptor {
    id: "builtin.cube-wireframe",
    version: 1,
    parameter_schema_version: WIREFRAME_PARAMETER_SCHEMA_VERSION,
    parameters: CUBE_WIREFRAME_PARAMETERS,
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

/// Portable draft-v1 parameters: speed `0..10`, scale `0.05..1`, color `#RRGGBBAA`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CubeWireframeConfig {
    speed_q16: u32,
    scale_q16: u32,
    color_rgba: u32,
}

impl CubeWireframeConfig {
    pub fn new(speed: f32, scale: f32, color_rgba: u32) -> Result<Self, Error> {
        if !speed.is_finite()
            || !(0.0..=10.0).contains(&speed)
            || !scale.is_finite()
            || !(0.05..=1.0).contains(&scale)
        {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        Ok(Self {
            speed_q16: (f64::from(speed) * Q16 as f64).round() as u32,
            scale_q16: ((f64::from(scale) * Q16 as f64).round() as u32)
                .clamp(MIN_SCALE_Q16, MAX_SCALE_Q16),
            color_rgba,
        })
    }

    pub fn from_hex_rgba(speed: f32, scale: f32, color: &str) -> Result<Self, Error> {
        let digits = color
            .strip_prefix('#')
            .filter(|digits| {
                digits.len() == 8 && digits.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
            .ok_or(Error::Malformed(MalformedReason::InvalidConfiguration))?;
        let color_rgba = u32::from_str_radix(digits, 16)
            .map_err(|_| Error::Malformed(MalformedReason::InvalidConfiguration))?;
        Self::new(speed, scale, color_rgba)
    }

    #[must_use]
    pub const fn ambient() -> Self {
        Self {
            speed_q16: 16_384,
            scale_q16: 32_768,
            color_rgba: 0xaadd_ffff,
        }
    }

    #[must_use]
    pub const fn full_frame() -> Self {
        Self {
            speed_q16: 65_536,
            scale_q16: 65_536,
            color_rgba: 0xffff_ffff,
        }
    }

    #[must_use]
    pub const fn still() -> Self {
        Self {
            speed_q16: 0,
            ..Self::ambient()
        }
    }

    #[must_use]
    pub const fn speed_q16(self) -> u32 {
        self.speed_q16
    }
    #[must_use]
    pub const fn scale_q16(self) -> u32 {
        self.scale_q16
    }
    #[must_use]
    pub const fn color_rgba(self) -> u32 {
        self.color_rgba
    }
    #[must_use]
    pub fn speed(self) -> f32 {
        self.speed_q16 as f32 / Q16 as f32
    }
    #[must_use]
    pub fn scale(self) -> f32 {
        self.scale_q16 as f32 / Q16 as f32
    }
}

/// Camera, cell-shape and orbit controls. These are internal/editor-only until versioned.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CubeWireframeControls {
    camera_distance_q16: u32,
    cell_aspect_q16: u32,
    orbit: bool,
}

impl CubeWireframeControls {
    /// `camera_distance` is `0.5..=8`, `cell_aspect` (cell width / height) is `0.25..=2`.
    pub fn new(camera_distance: f32, cell_aspect: f32, orbit: bool) -> Result<Self, Error> {
        if !camera_distance.is_finite()
            || !(0.5..=8.0).contains(&camera_distance)
            || !cell_aspect.is_finite()
            || !(0.25..=2.0).contains(&cell_aspect)
        {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        Ok(Self {
            camera_distance_q16: (f64::from(camera_distance) * Q16 as f64).round() as u32,
            cell_aspect_q16: (f64::from(cell_aspect) * Q16 as f64).round() as u32,
            orbit,
        })
    }

    #[must_use]
    pub const fn camera_distance_q16(self) -> u32 {
        self.camera_distance_q16
    }
    #[must_use]
    pub const fn cell_aspect_q16(self) -> u32 {
        self.cell_aspect_q16
    }
    #[must_use]
    pub const fn orbit(self) -> bool {
        self.orbit
    }
}

impl Default for CubeWireframeControls {
    fn default() -> Self {
        Self {
            camera_distance_q16: DEFAULT_CAMERA_Q16,
            cell_aspect_q16: DEFAULT_ASPECT_Q16,
            orbit: true,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CubeWireframePresetDescriptor {
    pub name: &'static str,
    pub config: CubeWireframeConfig,
    pub motion: PresetMotion,
    pub cost_is_estimate: bool,
}

/// Deterministic cube wireframe borrowing the immutable glyph table.
pub struct CubeWireframeGenerator<'a> {
    glyph_table: &'a GlyphTable,
    config: CubeWireframeConfig,
    controls: CubeWireframeControls,
    node_id: &'a str,
    /// Per-cell shade: 0 empty, 1 far edge, 2 near edge.
    shades: Vec<u8>,
    shade_glyphs: [u32; 3],
    spin_q16: u16,
    orbit_yaw_q16: i32,
    orbit_pitch_q16: i32,
    target_yaw_q16: i32,
    target_pitch_q16: i32,
}

impl<'a> CubeWireframeGenerator<'a> {
    #[must_use]
    pub const fn new(glyph_table: &'a GlyphTable, config: CubeWireframeConfig) -> Self {
        Self {
            glyph_table,
            config,
            controls: CubeWireframeControls {
                camera_distance_q16: DEFAULT_CAMERA_Q16,
                cell_aspect_q16: DEFAULT_ASPECT_Q16,
                orbit: true,
            },
            node_id: CUBE_WIREFRAME_NODE_ID,
            shades: Vec::new(),
            shade_glyphs: [0; 3],
            spin_q16: 0,
            orbit_yaw_q16: 0,
            orbit_pitch_q16: 0,
            target_yaw_q16: 0,
            target_pitch_q16: 0,
        }
    }

    #[must_use]
    pub const fn with_node_id(mut self, node_id: &'a str) -> Self {
        self.node_id = node_id;
        self
    }

    #[must_use]
    pub const fn with_controls(mut self, controls: CubeWireframeControls) -> Self {
        self.controls = controls;
        self
    }

    fn raster_work_units(dimensions: SceneDimensions) -> Result<u64, Error> {
        let perimeter = u64::from(dimensions.columns())
            .checked_add(u64::from(dimensions.rows()))
            .and_then(|sum| sum.checked_add(EDGE_OVERHEAD_UNITS))
            .ok_or(Error::SizeOverflow)?;
        perimeter.checked_mul(EDGE_COUNT).ok_or(Error::SizeOverflow)
    }

    fn rasterize(&mut self, dimensions: SceneDimensions) {
        self.shades.fill(0);
        let yaw = i64::from(self.spin_q16) + i64::from(self.orbit_yaw_q16);
        let pitch = i64::from(TILT_TURNS_Q16) + i64::from(self.orbit_pitch_q16);
        let (sin_yaw, cos_yaw) = sin_cos(yaw);
        let (sin_pitch, cos_pitch) = sin_cos(pitch);
        let scale = i64::from(self.config.scale_q16);
        let camera = i64::from(self.controls.camera_distance_q16);
        let mut points = [[0_i64; 3]; 8];
        for (index, point) in points.iter_mut().enumerate() {
            let x = if index & 1 == 0 { -scale } else { scale };
            let y = if index & 2 == 0 { -scale } else { scale };
            let z = if index & 4 == 0 { -scale } else { scale };
            let x1 = (x * cos_yaw + z * sin_yaw) >> 15;
            let z1 = (z * cos_yaw - x * sin_yaw) >> 15;
            let y2 = (y * cos_pitch - z1 * sin_pitch) >> 15;
            let z2 = (y * sin_pitch + z1 * cos_pitch) >> 15;
            *point = [x1, y2, z2 + camera];
        }
        // Hosted grids use the measured physical cell aspect from the layout layer (MON-004);
        // the configured aspect remains the native-cell fallback.
        let layout = crate::viewport::Layout::for_table(dimensions, self.glyph_table);
        let view = if layout.is_hosted() {
            View::from_frame(dimensions, &layout, LAYOUT.frame(&layout), camera)
        } else {
            View::new(dimensions, i64::from(self.controls.cell_aspect_q16), camera)
        };
        for from in 0..8_usize {
            for bit in [1_usize, 2, 4] {
                let to = from ^ bit;
                if from < to {
                    self.draw_edge(points[from], points[to], camera, &view);
                }
            }
        }
    }

    fn draw_edge(&mut self, a: [i64; 3], b: [i64; 3], camera: i64, view: &View) {
        let shade = if (a[2] + b[2]) / 2 <= camera { 2 } else { 1 };
        let Some((a, b)) = clip_near(a, b) else {
            return;
        };
        let (x0, y0) = view.project(a);
        let (x1, y1) = view.project(b);
        let Some((x0, y0, x1, y1)) = view.clip_to_grid(x0, y0, x1, y1) else {
            return;
        };
        let (cx0, cy0, cx1, cy1) = (x0 >> 16, y0 >> 16, x1 >> 16, y1 >> 16);
        let dx = cx1 - cx0;
        let dy = cy1 - cy0;
        let steps = dx.abs().max(dy.abs());
        let columns = i64::from(view.columns);
        let rows = i64::from(view.rows);
        for i in 0..=steps {
            let (x, y) = if steps == 0 {
                (cx0, cy0)
            } else {
                (
                    cx0 + (2 * dx * i + steps).div_euclid(2 * steps),
                    cy0 + (2 * dy * i + steps).div_euclid(2 * steps),
                )
            };
            if (0..columns).contains(&x) && (0..rows).contains(&y) {
                let cell = &mut self.shades[(y * columns + x) as usize];
                *cell = (*cell).max(shade);
            }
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
        let glyph_count =
            u32::try_from(self.glyph_table.glyphs().len()).map_err(|_| Error::SizeOverflow)?;
        if glyph_count == 0 || self.shades.len() != dimensions.cell_count() {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        if grid
            .work_units()
            .checked_mul(2)
            .ok_or(Error::SizeOverflow)?
            > budget.max_work_units()
        {
            return Err(Error::BudgetExceeded(BudgetKind::WorkUnits));
        }
        let mut cells = Vec::new();
        cells
            .try_reserve_exact(grid.cell_count_usize())
            .map_err(|_| Error::AllocationFailed)?;
        let color = self.config.color_rgba.to_be_bytes();
        for (index, shade) in self.shades.iter().enumerate() {
            if index % 1024 == 0 && cancellation.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let foreground = if *shade == 0 { [0; 4] } else { color };
            cells.push(AsciiCell::new(
                self.shade_glyphs[usize::from(*shade)],
                foreground,
                [0; 4],
            ));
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

/// Fixed-point mapping from camera space to cell space.
struct View {
    columns: u32,
    rows: u32,
    focal_q16: i64,
    half_x_q16: i64,
    half_y_q16: i64,
    center_x_q16: i64,
    center_y_q16: i64,
}

impl View {
    fn new(dimensions: SceneDimensions, aspect_q16: i64, camera: i64) -> Self {
        let columns = dimensions.columns();
        let rows = dimensions.rows();
        let aspect = aspect_q16;
        // Physical viewport in height units (Q16): width is columns * aspect.
        let width = i64::from(columns) * aspect;
        let height = i64::from(rows) * Q16;
        let half_y = width.min(height) / 2;
        Self {
            columns,
            rows,
            focal_q16: camera,
            half_y_q16: half_y,
            half_x_q16: half_y * Q16 / aspect,
            center_x_q16: i64::from(columns) * Q16 / 2,
            center_y_q16: i64::from(rows) * Q16 / 2,
        }
    }

    /// Hosted view: the declared contain frame (safe-area aware) in measured physical cells.
    fn from_frame(
        dimensions: SceneDimensions,
        layout: &crate::viewport::Layout,
        frame: crate::viewport::WorldFrame,
        camera: i64,
    ) -> Self {
        let q16 = Q16 as f64;
        let (origin_x, origin_y) = frame.origin_px();
        Self {
            columns: dimensions.columns(),
            rows: dimensions.rows(),
            focal_q16: camera,
            half_x_q16: ((frame.unit_px() / layout.cell_width_px() * q16).round() as i64).max(1),
            half_y_q16: ((frame.unit_px() / layout.cell_height_px() * q16).round() as i64).max(1),
            center_x_q16: (origin_x / layout.cell_width_px() * q16).round() as i64,
            center_y_q16: (origin_y / layout.cell_height_px() * q16).round() as i64,
        }
    }

    /// Returns cell-space Q16 coordinates; `point[2]` must be at or beyond the near plane.
    fn project(&self, point: [i64; 3]) -> (i64, i64) {
        let ndc_x = point[0] * self.focal_q16 / point[2];
        let ndc_y = point[1] * self.focal_q16 / point[2];
        let x = self.center_x_q16 + ndc_x * self.half_x_q16 / Q16;
        let y = self.center_y_q16 - ndc_y * self.half_y_q16 / Q16;
        (x, y)
    }

    /// Liang-Barsky clip to the grid rectangle in Q16 cell space.
    fn clip_to_grid(&self, x0: i64, y0: i64, x1: i64, y1: i64) -> Option<(i64, i64, i64, i64)> {
        let max_x = i128::from(self.columns) * i128::from(Q16) - 1;
        let max_y = i128::from(self.rows) * i128::from(Q16) - 1;
        let (x0, y0, x1, y1) = (
            i128::from(x0),
            i128::from(y0),
            i128::from(x1),
            i128::from(y1),
        );
        let (dx, dy) = (x1 - x0, y1 - y0);
        let (mut t0, mut t1) = (0_i128, 1_i128 << 30);
        for (p, q) in [(-dx, x0), (dx, max_x - x0), (-dy, y0), (dy, max_y - y0)] {
            if p == 0 {
                if q < 0 {
                    return None;
                }
                continue;
            }
            let ratio = (q << 30).div_euclid(p);
            if p < 0 {
                t0 = t0.max(ratio);
            } else {
                t1 = t1.min(ratio);
            }
            if t0 > t1 {
                return None;
            }
        }
        let at = |origin: i128, delta: i128, t: i128, max: i128| -> i64 {
            (origin + (delta * t) / (1_i128 << 30)).clamp(0, max) as i64
        };
        Some((
            at(x0, dx, t0, max_x),
            at(y0, dy, t0, max_y),
            at(x0, dx, t1, max_x),
            at(y0, dy, t1, max_y),
        ))
    }
}

/// Clips the segment to `z >= NEAR_PLANE_Q16`, returning None when entirely behind it.
fn clip_near(a: [i64; 3], b: [i64; 3]) -> Option<([i64; 3], [i64; 3])> {
    let a_in = a[2] >= NEAR_PLANE_Q16;
    let b_in = b[2] >= NEAR_PLANE_Q16;
    match (a_in, b_in) {
        (true, true) => Some((a, b)),
        (false, false) => None,
        _ => {
            let (inside, outside) = if a_in { (a, b) } else { (b, a) };
            let t = ((NEAR_PLANE_Q16 - outside[2]) << 16) / (inside[2] - outside[2]);
            let lerp = |axis: usize| outside[axis] + (((inside[axis] - outside[axis]) * t) >> 16);
            let clipped = [lerp(0), lerp(1), NEAR_PLANE_Q16];
            Some(if a_in { (a, clipped) } else { (clipped, b) })
        }
    }
}

/// Returns signed Q1.15 sine and cosine of an angle in Q16 turns.
fn sin_cos(turns_q16: i64) -> (i64, i64) {
    let angle = turns_q16.rem_euclid(Q16) as u16;
    (
        i64::from(sine_q15(angle)),
        i64::from(sine_q15(angle.wrapping_add(16_384))),
    )
}

impl crate::generator::sealed::Sealed for CubeWireframeGenerator<'_> {
    fn additional_export_work_units(
        &self,
        dimensions: SceneDimensions,
        simulation_steps: u64,
    ) -> Result<Option<u64>, Error> {
        let cells = u64::try_from(dimensions.cell_count()).map_err(|_| Error::SizeOverflow)?;
        let per_pass = cells
            .checked_add(Self::raster_work_units(dimensions)?)
            .ok_or(Error::SizeOverflow)?;
        per_pass
            .checked_mul(simulation_steps.checked_add(1).ok_or(Error::SizeOverflow)?)
            .map(Some)
            .ok_or(Error::SizeOverflow)
    }
}

impl SceneGenerator for CubeWireframeGenerator<'_> {
    fn descriptor(&self) -> &'static GeneratorDescriptor {
        &CUBE_WIREFRAME_DESCRIPTOR
    }
    fn node_id(&self) -> &str {
        self.node_id
    }

    fn scratch_bytes(&self, _parameters: &SceneParameters) -> Result<u64, Error> {
        Ok(FIXED_STATE_BYTES)
    }

    fn scratch_bytes_for_dimensions(
        &self,
        _parameters: &SceneParameters,
        dimensions: SceneDimensions,
    ) -> Result<u64, Error> {
        u64::try_from(dimensions.cell_count())
            .ok()
            .and_then(|cells| cells.checked_add(FIXED_STATE_BYTES))
            .ok_or(Error::SizeOverflow)
    }

    fn additional_work_units_per_advance(
        &self,
        dimensions: SceneDimensions,
        _parameters: &SceneParameters,
        max_catch_up_steps: u8,
    ) -> Result<u64, Error> {
        let cells = u64::try_from(dimensions.cell_count()).map_err(|_| Error::SizeOverflow)?;
        cells
            .checked_add(Self::raster_work_units(dimensions)?)
            .and_then(|pass| pass.checked_mul(u64::from(max_catch_up_steps) + 1))
            .ok_or(Error::SizeOverflow)
    }

    fn prepare(
        &mut self,
        _permit: &GeneratorPreparationPermit<'_>,
        _parameters: &SceneParameters,
        dimensions: SceneDimensions,
    ) -> Result<(), Error> {
        let controls = self.controls;
        if self.node_id.is_empty()
            || self.node_id.len() > MAX_NODE_ID_BYTES
            || self.config.speed_q16 > MAX_SPEED_Q16
            || !(MIN_SCALE_Q16..=MAX_SCALE_Q16).contains(&self.config.scale_q16)
            || !(MIN_CAMERA_Q16..=MAX_CAMERA_Q16).contains(&controls.camera_distance_q16)
            || !(MIN_ASPECT_Q16..=MAX_ASPECT_Q16).contains(&controls.cell_aspect_q16)
            || self.glyph_table.glyphs().is_empty()
        {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        for (slot, coverage) in self.shade_glyphs.iter_mut().zip(SHADE_COVERAGE) {
            *slot = match_coverage(self.glyph_table, coverage)?;
        }
        self.shades = Vec::new();
        self.shades
            .try_reserve_exact(dimensions.cell_count())
            .map_err(|_| Error::AllocationFailed)?;
        self.shades.resize(dimensions.cell_count(), 0);
        self.spin_q16 = 0;
        self.orbit_yaw_q16 = 0;
        self.orbit_pitch_q16 = 0;
        self.target_yaw_q16 = 0;
        self.target_pitch_q16 = 0;
        self.rasterize(dimensions);
        Ok(())
    }

    fn step(
        &mut self,
        context: FixedStepContext,
        dimensions: SceneDimensions,
        parameters: &SceneParameters,
        snapshots: &ApprovedSnapshots<'_>,
    ) {
        if self.config.speed_q16 == 0 || parameters.is_static() {
            return;
        }
        let spin = u128::from(context.step_index()) * u128::from(self.config.speed_q16)
            / (SPEED_DIVISOR * u128::from(context.simulation_hz()));
        self.spin_q16 = spin as u16;
        if self.controls.orbit {
            if let Some(point) = snapshots.pointer_position() {
                self.target_yaw_q16 = (i32::from(point.x_q16()) - 32_768) / 4;
                self.target_pitch_q16 = (i32::from(point.y_q16()) - 32_768) / 8;
            }
            let slew = (ORBIT_TURNS_PER_SECOND_Q16 / i32::from(context.simulation_hz())).max(1);
            self.orbit_yaw_q16 += (self.target_yaw_q16 - self.orbit_yaw_q16).clamp(-slew, slew);
            self.orbit_pitch_q16 +=
                (self.target_pitch_q16 - self.orbit_pitch_q16).clamp(-slew, slew);
            self.orbit_yaw_q16 = self
                .orbit_yaw_q16
                .clamp(-ORBIT_YAW_CAP_Q16, ORBIT_YAW_CAP_Q16);
            self.orbit_pitch_q16 = self
                .orbit_pitch_q16
                .clamp(-ORBIT_PITCH_CAP_Q16, ORBIT_PITCH_CAP_Q16);
        }
        self.rasterize(dimensions);
    }

    fn is_static(&self) -> bool {
        self.config.speed_q16 == 0
    }

    fn render(&self, dimensions: SceneDimensions, output: &mut [char]) {
        if output.len() != dimensions.cell_count() || self.shades.len() != output.len() {
            return;
        }
        let glyphs = self.glyph_table.glyphs();
        for (slot, shade) in output.iter_mut().zip(&self.shades) {
            *slot = glyphs
                .get(self.shade_glyphs[usize::from(*shade)] as usize)
                .map_or(' ', |glyph| glyph.character());
        }
    }
}
