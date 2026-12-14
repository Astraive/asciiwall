use ascii_convert::GlyphTable;
use ascii_core::{
    AsciiCell, AsciiFrame, Budget, BudgetKind, CancellationToken, Error, FrameMetadata,
    GlyphTableId, MalformedReason, validate_grid_budget,
};

use crate::descriptor::{
    GeneratorDescriptor, GeneratorLimits, MotionPolicy, ParameterDefault, ParameterDescriptor,
    ParameterKind, PresetDescriptor, PresetMotion, ResourceEstimatePolicy,
};
use crate::determinism::MAX_NODE_ID_BYTES;
use crate::generator::SceneGenerator;
use crate::params::{
    MAX_CATCH_UP_STEPS, MAX_GRID_CELLS, MAX_GRID_DIMENSION, MAX_PARTICLES,
    MAX_RUNTIME_RESOURCE_BYTES, MAX_SIMULATION_WORK_UNITS, SceneDimensions, SceneParameters,
};
use crate::resource::GeneratorPreparationPermit;
use crate::simulation::FixedStepContext;
use crate::snapshots::{ApprovedSnapshots, NormalizedPoint, SignalKind};
use crate::viewport::{Layout, Length};

/// Declared responsive placement of this scene's subject (MON-004).
pub const LAYOUT: crate::SceneLayoutPolicy = crate::SceneLayoutPolicy::COVER_CENTER;

const Q16: u64 = 65_536;
/// Radius of the pointer lens, in `vmin` (MON-004).
const POINTER_LENS_VMIN: f64 = 10.0;
/// Fraction of the distance to the cursor removed at the lens centre (local magnification).
const POINTER_LENS_STRENGTH: f64 = 0.5;

/// Per-render responsive geometry.
struct NoiseGeometry {
    layout: Layout,
    /// Hosted grids sample the lattice in `rem` on both axes (isotropic); legacy grids in cells.
    hosted: bool,
    pointer_px: Option<(f64, f64)>,
    lens_radius_px: f64,
}
const PARAMETERS: &[ParameterDescriptor] = &[
    ParameterDescriptor {
        name: "scale",
        group: "Field",
        kind: ParameterKind::FiniteFloat,
        minimum: Some(0.01),
        maximum: Some(100.0),
        default: ParameterDefault::Float(2.0),
        description: "Spatial noise scale.",
    },
    ParameterDescriptor {
        name: "speed",
        group: "Motion",
        kind: ParameterKind::FiniteFloat,
        minimum: Some(0.0),
        maximum: Some(10.0),
        default: ParameterDefault::Float(0.2),
        description: "Temporal offset speed; zero freezes the field.",
    },
    ParameterDescriptor {
        name: "color",
        group: "Appearance",
        kind: ParameterKind::ColorRgba,
        minimum: None,
        maximum: None,
        default: ParameterDefault::ColorRgba(0xcccc_ffff),
        description: "Portable #RRGGBBAA metadata; character output does not render color.",
    },
];
const PRESETS: &[NoiseFieldPresetDescriptor] = &[
    NoiseFieldPresetDescriptor {
        name: "cloud",
        config: NoiseFieldConfig::cloud(),
        terrain: None,
        motion: PresetMotion::Normal,
    },
    NoiseFieldPresetDescriptor {
        name: "fine-noise",
        config: NoiseFieldConfig::fine_noise(),
        terrain: None,
        motion: PresetMotion::Normal,
    },
    NoiseFieldPresetDescriptor {
        name: "terrain",
        config: NoiseFieldConfig::terrain(),
        terrain: Some(TerrainControls::default()),
        motion: PresetMotion::Static,
    },
];
const DESCRIPTOR_PRESETS: &[PresetDescriptor] = &[
    PresetDescriptor {
        name: "cloud",
        motion: PresetMotion::Normal,
        seed: 1,
        time_scale_q16: 65_536,
        max_particles: 0,
        simulation_hz: 60,
        background_motion: true,
        cost_is_estimate: true,
    },
    PresetDescriptor {
        name: "fine-noise",
        motion: PresetMotion::Normal,
        seed: 1,
        time_scale_q16: 65_536,
        max_particles: 0,
        simulation_hz: 60,
        background_motion: true,
        cost_is_estimate: true,
    },
    PresetDescriptor {
        name: "terrain",
        motion: PresetMotion::Static,
        seed: 1,
        time_scale_q16: 0,
        max_particles: 0,
        simulation_hz: 60,
        background_motion: false,
        cost_is_estimate: true,
    },
];
pub const NOISE_FIELD_NODE_ID: &str = "builtin.noise-field.default";
pub const NOISE_ALGORITHM: &str =
    "value-noise-q16-v3: SplitMix64 lattice hashing, fixed-point smoothstep interpolation";
pub const NOISE_FIELD_DESCRIPTOR: GeneratorDescriptor = GeneratorDescriptor {
    id: "builtin.noise-field",
    version: 3,
    parameter_schema_version: 1,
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
        max_velocity_q16: 0,
        max_acceleration_q16: 0,
        max_lifetime_ticks: 0,
    },
    supported_signals: &[SignalKind::PointerPosition],
    reduced_motion: MotionPolicy::FreezeWhenBackgroundMotionDisabled,
    deterministic_export: true,
    presets: DESCRIPTOR_PRESETS,
    resource_estimate: ResourceEstimatePolicy {
        character_bytes_per_cell: core::mem::size_of::<char>() as u64,
        particle_record_bytes: 0,
        excludes_allocator_overhead: true,
    },
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NoiseFieldConfig {
    scale_q16: u32,
    speed_q16: u32,
    color_rgba: u32,
}
impl NoiseFieldConfig {
    pub fn new(scale: f32, speed: f32, color_rgba: u32) -> Result<Self, Error> {
        if !scale.is_finite()
            || !(0.01..=100.0).contains(&scale)
            || !speed.is_finite()
            || !(0.0..=10.0).contains(&speed)
        {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        Ok(Self {
            scale_q16: (f64::from(scale) * Q16 as f64).round() as u32,
            speed_q16: (f64::from(speed) * Q16 as f64).round() as u32,
            color_rgba,
        })
    }
    pub fn from_hex_rgba(scale: f32, speed: f32, color: &str) -> Result<Self, Error> {
        let digits = color
            .strip_prefix('#')
            .filter(|s| s.len() == 8 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or(Error::Malformed(MalformedReason::InvalidConfiguration))?;
        let rgba = u32::from_str_radix(digits, 16)
            .map_err(|_| Error::Malformed(MalformedReason::InvalidConfiguration))?;
        Self::new(scale, speed, rgba)
    }
    #[must_use]
    pub const fn cloud() -> Self {
        Self {
            scale_q16: 2 * 65_536,
            speed_q16: 13_107,
            color_rgba: 0xcccc_ffff,
        }
    }
    #[must_use]
    pub const fn fine_noise() -> Self {
        Self {
            scale_q16: 20 * 65_536,
            speed_q16: 32_768,
            color_rgba: 0x88ff_ccff,
        }
    }
    #[must_use]
    pub const fn terrain() -> Self {
        Self {
            scale_q16: 4 * 65_536,
            speed_q16: 0,
            color_rgba: 0xcccc_ffff,
        }
    }
    #[must_use]
    pub const fn scale_q16(self) -> u32 {
        self.scale_q16
    }
    #[must_use]
    pub const fn speed_q16(self) -> u32 {
        self.speed_q16
    }
    #[must_use]
    pub const fn color_rgba(self) -> u32 {
        self.color_rgba
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TerrainControls {
    contour_spacing_q16: u32,
    seed: u32,
    parallax: bool,
}
impl TerrainControls {
    pub fn new(contour_spacing: f32, seed: u32, parallax: bool) -> Result<Self, Error> {
        if !contour_spacing.is_finite() || !(0.01..=1.0).contains(&contour_spacing) {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        Ok(Self {
            contour_spacing_q16: (f64::from(contour_spacing) * Q16 as f64).round() as u32,
            seed,
            parallax,
        })
    }
    #[must_use]
    pub const fn default() -> Self {
        Self {
            contour_spacing_q16: 6_554,
            seed: 1,
            parallax: false,
        }
    }
    #[must_use]
    pub const fn contour_spacing_q16(self) -> u32 {
        self.contour_spacing_q16
    }
    #[must_use]
    pub const fn seed(self) -> u32 {
        self.seed
    }
    #[must_use]
    pub const fn parallax(self) -> bool {
        self.parallax
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NoiseFieldPresetDescriptor {
    pub name: &'static str,
    pub config: NoiseFieldConfig,
    pub terrain: Option<TerrainControls>,
    pub motion: PresetMotion,
}
pub const NOISE_FIELD_PRESETS: &[NoiseFieldPresetDescriptor] = PRESETS;

pub struct NoiseFieldGenerator<'a> {
    glyph_table: &'a GlyphTable,
    config: NoiseFieldConfig,
    terrain: Option<TerrainControls>,
    node_id: &'a str,
    phase_q16: u32,
    seed: u64,
    parallax_x_q16: i32,
    parallax_y_q16: i32,
    static_motion: bool,
    pointer: Option<NormalizedPoint>,
}
impl<'a> NoiseFieldGenerator<'a> {
    #[must_use]
    pub const fn new(glyph_table: &'a GlyphTable, config: NoiseFieldConfig) -> Self {
        Self {
            glyph_table,
            config,
            terrain: None,
            node_id: NOISE_FIELD_NODE_ID,
            phase_q16: 0,
            seed: 0,
            parallax_x_q16: 0,
            parallax_y_q16: 0,
            static_motion: config.speed_q16 == 0,
            pointer: None,
        }
    }
    #[must_use]
    pub const fn with_node_id(mut self, node_id: &'a str) -> Self {
        self.node_id = node_id;
        self
    }
    #[must_use]
    pub const fn with_terrain_controls(mut self, controls: TerrainControls) -> Self {
        self.terrain = Some(controls);
        self.static_motion = self.config.speed_q16 == 0 && !controls.parallax;
        self
    }

    fn geometry(&self, dimensions: SceneDimensions) -> NoiseGeometry {
        let layout = Layout::for_table(dimensions, self.glyph_table);
        NoiseGeometry {
            hosted: layout.is_hosted(),
            pointer_px: self.pointer.map(|point| layout.point_px(point)),
            lens_radius_px: layout.resolve(Length::Vmin(POINTER_LENS_VMIN)),
            layout,
        }
    }

    /// Lattice coordinates of cell `(x, y)`: exact cell units on legacy grids, isotropic `rem`
    /// units on hosted grids, magnified around the consented pointer.
    fn lattice_point(&self, geometry: &NoiseGeometry, x: u32, y: u32, scale: u64) -> (u32, u32) {
        let mut shift_px = (0.0, 0.0);
        if let Some((cx, cy)) = geometry.pointer_px {
            let (px, py) = geometry.layout.cell_to_px(f64::from(x), f64::from(y));
            let (dx, dy) = (px - cx, py - cy);
            let distance = (dx * dx + dy * dy).sqrt();
            if distance < geometry.lens_radius_px {
                let t = 1.0 - distance / geometry.lens_radius_px;
                let pull = POINTER_LENS_STRENGTH * t * t;
                shift_px = (-dx * pull, -dy * pull);
            }
        }
        if !geometry.hosted && shift_px == (0.0, 0.0) {
            return (spatial_coordinate(x, scale), spatial_coordinate(y, scale));
        }
        let rem = geometry.layout.cell_height_px();
        let (units_x, units_y) = if geometry.hosted {
            (
                (f64::from(x) * geometry.layout.cell_width_px() + shift_px.0) / rem,
                f64::from(y) + shift_px.1 / rem,
            )
        } else {
            (
                f64::from(x) + shift_px.0 / geometry.layout.cell_width_px(),
                f64::from(y) + shift_px.1 / rem,
            )
        };
        (
            fractional_coordinate(units_x, scale),
            fractional_coordinate(units_y, scale),
        )
    }

    fn glyph_index(
        &self,
        geometry: &NoiseGeometry,
        x: u32,
        y: u32,
        glyph_count: usize,
        scale: u64,
        spacing: u64,
    ) -> usize {
        let (lattice_x, lattice_y) = self.lattice_point(geometry, x, y, scale);
        let px = offset_coordinate(lattice_x, self.parallax_x_q16);
        let py = offset_coordinate(lattice_y, self.parallax_y_q16);
        let value = sample(self.seed, px, py.wrapping_add(self.phase_q16));
        if spacing > 0 && u64::from(value) % spacing < spacing.min(1_311) {
            0
        } else {
            (u64::from(value) * (glyph_count - 1) as u64 / 65_535) as usize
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
        if glyph_count == 0 {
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
        let foreground = self.config.color_rgba.to_be_bytes();
        let scale = u64::from(self.config.scale_q16);
        let spacing = self.terrain.map_or(0, |t| u64::from(t.contour_spacing_q16));
        let geometry = self.geometry(dimensions);
        for y in 0..dimensions.rows() {
            for x in 0..dimensions.columns() {
                if cells.len() % 256 == 0 && cancellation.is_cancelled() {
                    return Err(Error::Cancelled);
                }
                let glyph =
                    self.glyph_index(&geometry, x, y, glyph_count as usize, scale, spacing) as u32;
                cells.push(AsciiCell::new(glyph, foreground, [0; 4]));
            }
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
impl crate::generator::sealed::Sealed for NoiseFieldGenerator<'_> {}
impl SceneGenerator for NoiseFieldGenerator<'_> {
    fn descriptor(&self) -> &'static GeneratorDescriptor {
        &NOISE_FIELD_DESCRIPTOR
    }
    fn node_id(&self) -> &str {
        self.node_id
    }
    fn scratch_bytes(&self, _: &SceneParameters) -> Result<u64, Error> {
        Ok(16)
    }
    fn scratch_bytes_for_dimensions(
        &self,
        _: &SceneParameters,
        _: SceneDimensions,
    ) -> Result<u64, Error> {
        Ok(16)
    }
    fn prepare(
        &mut self,
        _: &GeneratorPreparationPermit<'_>,
        parameters: &SceneParameters,
        _: SceneDimensions,
    ) -> Result<(), Error> {
        if self.node_id.is_empty()
            || self.node_id.len() > MAX_NODE_ID_BYTES
            || self.glyph_table.glyphs().is_empty()
            || !(65..=6_553_600).contains(&self.config.scale_q16)
            || self.config.speed_q16 > 655_360
            || self
                .terrain
                .is_some_and(|t| t.contour_spacing_q16 == 0 || t.contour_spacing_q16 > 65_536)
        {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        let seed = crate::derive_node_seed(parameters.seed(), self.node_id)?;
        self.seed = if let Some(t) = self.terrain {
            crate::derive_effect_seed(parameters.seed(), self.node_id, "terrain")?
                ^ u64::from(t.seed)
        } else {
            seed
        };
        self.phase_q16 = 0;
        self.parallax_x_q16 = 0;
        self.parallax_y_q16 = 0;
        self.pointer = None;
        self.static_motion = parameters.is_static()
            || (self.config.speed_q16 == 0 && !self.terrain.is_some_and(TerrainControls::parallax));
        Ok(())
    }
    fn step(
        &mut self,
        context: FixedStepContext,
        _: SceneDimensions,
        parameters: &SceneParameters,
        snapshots: &ApprovedSnapshots<'_>,
    ) {
        if parameters.is_static() {
            return;
        }
        // Consented pointer only: an absent position leaves the field bit-identical.
        self.pointer = snapshots.pointer_position();
        if self.config.speed_q16 > 0 {
            self.phase_q16 = time_coordinate(
                context.step_index(),
                self.config.speed_q16,
                context.simulation_hz(),
            );
        }
        if self.terrain.is_some_and(TerrainControls::parallax) {
            let point = snapshots.pointer_position();
            self.parallax_x_q16 = point.map_or(0, |p| (i32::from(p.x_q16()) - 32_768) * 2);
            self.parallax_y_q16 = point.map_or(0, |p| (i32::from(p.y_q16()) - 32_768) * 2);
        }
    }
    fn is_static(&self) -> bool {
        self.static_motion
    }
    fn render(&self, dims: SceneDimensions, output: &mut [char]) {
        if output.len() != dims.cell_count() {
            return;
        }
        let glyphs = self.glyph_table.glyphs();
        if glyphs.is_empty() {
            output.fill(' ');
            return;
        }
        let scale = u64::from(self.config.scale_q16);
        let spacing = self.terrain.map_or(0, |t| u64::from(t.contour_spacing_q16));
        let geometry = self.geometry(dims);
        for y in 0..dims.rows() {
            for x in 0..dims.columns() {
                let index = self.glyph_index(&geometry, x, y, glyphs.len(), scale, spacing);
                output[y as usize * dims.columns() as usize + x as usize] =
                    glyphs[index].character();
            }
        }
    }
}
// Coordinates wrap at the Q16.16 representable period, not at each lattice cell.
fn spatial_coordinate(cell: u32, scale_q16: u64) -> u32 {
    (u64::from(cell) * Q16 * Q16 / scale_q16) as u32
}

/// Lattice coordinate of a fractional sample position, wrapping like [`spatial_coordinate`].
fn fractional_coordinate(units: f64, scale_q16: u64) -> u32 {
    let value = (units * (Q16 * Q16) as f64 / scale_q16 as f64).floor();
    (value as i64) as u32
}

fn time_coordinate(step: u64, speed_q16: u32, simulation_hz: u16) -> u32 {
    (u128::from(step) * u128::from(speed_q16) / u128::from(simulation_hz)) as u32
}

fn offset_coordinate(coordinate: u32, offset_q16: i32) -> u32 {
    coordinate.wrapping_add_signed(offset_q16)
}
fn sample(seed: u64, x: u32, y: u32) -> u16 {
    let ix = x >> 16;
    let iy = y >> 16;
    let fx = fade(x as u16);
    let fy = fade(y as u16);
    let a = lattice(seed, ix, iy);
    let next_x = (ix + 1) & 0xffff;
    let next_y = (iy + 1) & 0xffff;
    let b = lattice(seed, next_x, iy);
    let c = lattice(seed, ix, next_y);
    let d = lattice(seed, next_x, next_y);
    let top = lerp(a, b, fx);
    let bottom = lerp(c, d, fx);
    lerp(top, bottom, fy)
}
fn lattice(seed: u64, x: u32, y: u32) -> u16 {
    let mut z = seed
        ^ (u64::from(x).wrapping_mul(0x9e37_79b9_7f4a_7c15))
        ^ (u64::from(y).wrapping_mul(0xbf58_476d_1ce4_e5b9));
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    ((z ^ (z >> 31)) >> 48) as u16
}
fn fade(t: u16) -> u32 {
    let t = u64::from(t);
    let t2 = t * t / 65_535;
    (t2 * (3 * 65_535 - 2 * t) / 65_535) as u32
}
fn lerp(a: u16, b: u16, t: u32) -> u16 {
    let delta = i64::from(b) - i64::from(a);
    (i64::from(a) + delta * i64::from(t) / 65_535).clamp(0, 65_535) as u16
}
#[cfg(test)]
mod tests {
    use super::{fade, offset_coordinate, sample, spatial_coordinate, time_coordinate};

    #[test]
    fn smoothstep_has_analytic_endpoints_and_midpoint() {
        assert_eq!(fade(0), 0);
        assert_eq!(fade(32_768), 32_767);
        assert_eq!(fade(u16::MAX), 65_535);
    }

    #[test]
    fn bounded_parallax_offset_changes_the_sampled_field() {
        let start = 4 * 65_536;
        let shifted = offset_coordinate(start, 65_534);
        assert!(shifted - start <= 65_536);
        assert_ne!(sample(7, start, start), sample(7, shifted, shifted));
    }

    #[test]
    fn periodic_seams_and_signed_offsets_are_continuous() {
        assert_eq!(offset_coordinate(0, -1), u32::MAX);
        assert_eq!(offset_coordinate(u32::MAX, 1), 0);
        assert_eq!(offset_coordinate(32_768, -65_536), 0xffff_8000);
        assert_eq!(offset_coordinate(65_536, -65_536), 0);
        for y in [0, 12_345, 0x1234_5678, u32::MAX] {
            assert_eq!(sample(7, u32::MAX, y), sample(7, 0, y));
            assert_eq!(sample(7, y, u32::MAX), sample(7, y, 0));
        }
    }

    #[test]
    fn q16_coordinates_preserve_units_and_wrap_only_at_the_full_period() {
        assert_eq!(spatial_coordinate(0, 2 * 65_536), 0);
        assert_eq!(spatial_coordinate(1, 2 * 65_536), 32_768);
        assert_eq!(spatial_coordinate(2, 2 * 65_536), 65_536);
        assert_eq!(spatial_coordinate(1, 65_536), 65_536);
        assert_eq!(spatial_coordinate(1, 100 * 65_536), 655);
        assert_eq!(spatial_coordinate(65_536, 65_536), 0);

        assert_eq!(time_coordinate(59, 65_536, 60), 64_443);
        assert_eq!(time_coordinate(60, 65_536, 60), 65_536);
        assert_eq!(time_coordinate(61, 65_536, 60), 66_628);
        assert_eq!(time_coordinate(60 * 65_536, 65_536, 60), 0);
    }
}
