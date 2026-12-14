use ascii_convert::GlyphTable;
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
use crate::snapshots::{ApprovedSnapshots, NormalizedPoint, SignalKind};
use crate::viewport::{Layout, Length};

/// Declared responsive placement of this scene's subject (MON-004).
pub const LAYOUT: crate::SceneLayoutPolicy = crate::SceneLayoutPolicy::COVER_CENTER;

const Q16: u64 = 1 << 16;
const MAX_PARAMETER_Q16: u32 = 20 << 16;
const WAVE_FIXED_BYTES: u64 = core::mem::size_of::<u16>() as u64
    + (RIPPLE_POOL * core::mem::size_of::<Option<Ripple>>()) as u64;
/// Ripples alive at once; a new click replaces the oldest (MON-004).
const RIPPLE_POOL: usize = 4;
/// Ripple lifetime in seconds.
const RIPPLE_LIFETIME_S: f64 = 2.5;
/// Ring expansion speed, in `vmin` per second.
const RIPPLE_SPEED_VMIN: f64 = 30.0;
/// Half-width of the ring band, in `vmin`.
const RIPPLE_BAND_VMIN: f64 = 2.5;
/// Peak coverage a fresh ring adds at its crest (its troughs remove about 45% of that).
const RIPPLE_STRENGTH: f64 = 1.2;

/// One click ripple: where (host-normalized, layout independent) and when it started.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Ripple {
    origin: NormalizedPoint,
    birth_step: u64,
}
const WAVE_PARAMETER_SCHEMA_VERSION: u32 = 1;
const WAVE_PARAMETERS: &[ParameterDescriptor] = &[
    ParameterDescriptor {
        name: "amplitude",
        group: "Field",
        kind: ParameterKind::FiniteFloat,
        minimum: Some(0.0),
        maximum: Some(10.0),
        default: ParameterDefault::Float(0.5),
        description: "Wave displacement in normalized glyph-scale units.",
    },
    ParameterDescriptor {
        name: "frequency",
        group: "Field",
        kind: ParameterKind::FiniteFloat,
        minimum: Some(0.0),
        maximum: Some(20.0),
        default: ParameterDefault::Float(2.0),
        description: "Spatial cycles across the field; zero yields a spatially uniform phase.",
    },
    ParameterDescriptor {
        name: "speed",
        group: "Motion",
        kind: ParameterKind::FiniteFloat,
        minimum: Some(0.0),
        maximum: Some(10.0),
        default: ParameterDefault::Float(0.5),
        description: "Temporal phase cycles per second; zero freezes the field.",
    },
    ParameterDescriptor {
        name: "color",
        group: "Appearance",
        kind: ParameterKind::ColorRgba,
        minimum: None,
        maximum: None,
        default: ParameterDefault::ColorRgba(0x66cc_ffff),
        description: "Portable #RRGGBBAA foreground for colored wave snapshots.",
    },
];

pub const WAVE_FIELD_PRESETS: &[WaveFieldPresetDescriptor] = &[
    WaveFieldPresetDescriptor {
        name: "calm",
        config: WaveFieldConfig::calm(),
        motion: PresetMotion::Normal,
        cost_is_estimate: true,
    },
    WaveFieldPresetDescriptor {
        name: "contour",
        config: WaveFieldConfig::contour(),
        motion: PresetMotion::Normal,
        cost_is_estimate: true,
    },
    WaveFieldPresetDescriptor {
        name: "still",
        config: WaveFieldConfig::still(),
        motion: PresetMotion::Static,
        cost_is_estimate: true,
    },
];

/// Generator-local metadata only; it is not a package or application schema.
pub const WAVE_FIELD_DESCRIPTOR: GeneratorDescriptor = GeneratorDescriptor {
    id: "builtin.wave-field",
    version: 3,
    parameter_schema_version: WAVE_PARAMETER_SCHEMA_VERSION,
    parameters: WAVE_PARAMETERS,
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
    supported_signals: &[SignalKind::PointerPosition, SignalKind::PointerButtons],
    reduced_motion: MotionPolicy::FreezeWhenBackgroundMotionDisabled,
    deterministic_export: true,
    presets: &[],
    resource_estimate: ResourceEstimatePolicy {
        character_bytes_per_cell: core::mem::size_of::<char>() as u64,
        particle_record_bytes: 0,
        excludes_allocator_overhead: true,
    },
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WaveFieldConfig {
    amplitude_q16: u32,
    frequency_q16: u32,
    speed_q16: u32,
    color_rgba: u32,
}

impl WaveFieldConfig {
    pub fn new(amplitude: f32, frequency: f32, speed: f32, color_rgba: u32) -> Result<Self, Error> {
        if !amplitude.is_finite()
            || !(0.0..=10.0).contains(&amplitude)
            || !frequency.is_finite()
            || !(0.0..=20.0).contains(&frequency)
            || !speed.is_finite()
            || !(0.0..=10.0).contains(&speed)
        {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        Ok(Self {
            amplitude_q16: (f64::from(amplitude) * Q16 as f64).round() as u32,
            frequency_q16: (f64::from(frequency) * Q16 as f64).round() as u32,
            speed_q16: (f64::from(speed) * Q16 as f64).round() as u32,
            color_rgba,
        })
    }

    pub fn from_hex_rgba(
        amplitude: f32,
        frequency: f32,
        speed: f32,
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
        Self::new(amplitude, frequency, speed, color_rgba)
    }

    #[must_use]
    pub const fn calm() -> Self {
        Self {
            amplitude_q16: 32_768,
            frequency_q16: 2 * 65_536,
            speed_q16: 32_768,
            color_rgba: 0x66cc_ffff,
        }
    }

    #[must_use]
    pub const fn contour() -> Self {
        Self {
            amplitude_q16: 2 * 65_536,
            frequency_q16: 5 * 65_536,
            speed_q16: 65_536,
            color_rgba: 0xffff_ffff,
        }
    }

    #[must_use]
    pub const fn still() -> Self {
        Self {
            speed_q16: 0,
            ..Self::calm()
        }
    }

    #[must_use]
    pub const fn amplitude_q16(self) -> u32 {
        self.amplitude_q16
    }
    #[must_use]
    pub const fn frequency_q16(self) -> u32 {
        self.frequency_q16
    }
    #[must_use]
    pub const fn speed_q16(self) -> u32 {
        self.speed_q16
    }
    #[must_use]
    pub const fn color_rgba(self) -> u32 {
        self.color_rgba
    }
    #[must_use]
    pub fn amplitude(self) -> f32 {
        self.amplitude_q16 as f32 / Q16 as f32
    }
    #[must_use]
    pub fn frequency(self) -> f32 {
        self.frequency_q16 as f32 / Q16 as f32
    }
    #[must_use]
    pub fn speed(self) -> f32 {
        self.speed_q16 as f32 / Q16 as f32
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WaveFieldPresetDescriptor {
    pub name: &'static str,
    pub config: WaveFieldConfig,
    pub motion: PresetMotion,
    pub cost_is_estimate: bool,
}

pub const WAVE_FIELD_NODE_ID: &str = "builtin.wave-field.default";

/// Deterministic fixed-point scalar wave field borrowing the immutable glyph table.
pub struct WaveFieldGenerator<'a> {
    glyph_table: &'a GlyphTable,
    config: WaveFieldConfig,
    node_id: &'a str,
    phase_q16: u16,
    ripples: [Option<Ripple>; RIPPLE_POOL],
    step_index: u64,
    simulation_hz: u16,
    coverage: crate::coverage_index::CoverageIndex,
}

/// Per-render responsive geometry: hosted grids sample the field in isotropic world space.
struct WaveGeometry {
    layout: Layout,
    /// Pixels per world unit of the declared cover frame (half the longer side), only when the
    /// host attached a viewport; legacy grids keep the cell-fraction field.
    unit_px: Option<f64>,
}

impl<'a> WaveFieldGenerator<'a> {
    #[must_use]
    pub const fn new(glyph_table: &'a GlyphTable, config: WaveFieldConfig) -> Self {
        Self {
            glyph_table,
            config,
            node_id: WAVE_FIELD_NODE_ID,
            phase_q16: 0,
            ripples: [None; RIPPLE_POOL],
            step_index: 0,
            simulation_hz: 60,
            coverage: crate::coverage_index::CoverageIndex::empty(),
        }
    }

    fn coverage_index_bytes(&self) -> Result<u64, Error> {
        u64::try_from(self.glyph_table.glyphs().len())
            .ok()
            .and_then(|glyphs| {
                glyphs.checked_mul(crate::coverage_index::COVERAGE_INDEX_BYTES_PER_GLYPH)
            })
            .and_then(|bytes| bytes.checked_add(WAVE_FIXED_BYTES))
            .ok_or(Error::SizeOverflow)
    }

    #[must_use]
    pub const fn with_node_id(mut self, node_id: &'a str) -> Self {
        self.node_id = node_id;
        self
    }

    fn geometry(&self, dimensions: SceneDimensions) -> WaveGeometry {
        let layout = Layout::for_table(dimensions, self.glyph_table);
        let unit_px = layout.is_hosted().then(|| LAYOUT.frame(&layout).unit_px());
        WaveGeometry { layout, unit_px }
    }

    /// Spatial phase. Hosted grids use the declared cover frame: `frequency` cycles span the
    /// longer side along x and half as many along y, in square physical pixels, so crest
    /// spacing and direction never depend on the cell aspect. Legacy grids keep cell fractions.
    fn spatial_phase(
        &self,
        geometry: &WaveGeometry,
        column: u32,
        row: u32,
        columns: u64,
        rows: u64,
    ) -> u64 {
        let frequency = u64::from(self.config.frequency_q16);
        match geometry.unit_px {
            None => {
                let horizontal = u64::from(column) * frequency / columns;
                let vertical = u64::from(row) * frequency / rows / 2;
                horizontal + vertical
            }
            Some(unit_px) => {
                let (x, y) = geometry
                    .layout
                    .cell_to_px(f64::from(column), f64::from(row));
                hosted_phase(frequency as f64, unit_px, x, y)
            }
        }
    }

    /// Signed coverage the click ripples add at viewport pixel `(x, y)`; zero without ripples.
    fn ripple_coverage(&self, layout: &Layout, x: f64, y: f64) -> f64 {
        let mut added = 0.0;
        let hz = f64::from(self.simulation_hz.max(1));
        for ripple in self.ripples.iter().flatten() {
            let age = self.step_index.saturating_sub(ripple.birth_step) as f64 / hz;
            if age > RIPPLE_LIFETIME_S {
                continue;
            }
            let (cx, cy) = layout.point_px(ripple.origin);
            let radius = layout.resolve(Length::Vmin(RIPPLE_SPEED_VMIN * age));
            let band = layout
                .resolve(Length::Vmin(RIPPLE_BAND_VMIN))
                .max(layout.cell_height_px());
            let distance = ((x - cx) * (x - cx) + (y - cy) * (y - cy)).sqrt();
            let offset = (distance - radius) / band;
            if offset.abs() < 4.0 {
                // Ricker profile: a bright crest between two darker troughs, so the ring reads
                // on any base coverage, including glyph tables that saturate.
                let fade = 1.0 - age / RIPPLE_LIFETIME_S;
                let squared = offset * offset;
                added += RIPPLE_STRENGTH * fade * (1.0 - squared) * (-squared / 2.0).exp();
            }
        }
        added
    }

    fn glyph_index(
        &self,
        geometry: &WaveGeometry,
        column: u32,
        row: u32,
        columns: u64,
        rows: u64,
    ) -> Result<u32, Error> {
        let spatial = self.spatial_phase(geometry, column, row, columns, rows);
        let phase = (spatial + u64::from(self.phase_q16)) as u16;
        let wave = i64::from(sine_q15(phase));
        let scale = 32_767_i64 * 10 * Q16 as i64;
        let mut coverage =
            (scale + wave * i64::from(self.config.amplitude_q16)) as f64 / (2 * scale) as f64;
        if self.ripples.iter().any(Option::is_some) {
            let (x, y) = geometry.layout.cell_center_px(column, row);
            coverage = (coverage + self.ripple_coverage(&geometry.layout, x, y)).clamp(0.0, 1.0);
        }
        self.coverage.nearest_or_scan(self.glyph_table, coverage)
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
            .checked_mul(u64::from(glyph_count) + 2)
            .ok_or(Error::SizeOverflow)?;
        if work > budget.max_work_units() {
            return Err(Error::BudgetExceeded(BudgetKind::WorkUnits));
        }
        let mut cells = Vec::new();
        cells
            .try_reserve_exact(grid.cell_count_usize())
            .map_err(|_| Error::AllocationFailed)?;
        let color = self.config.color_rgba.to_be_bytes();
        let columns = u64::from(dimensions.columns());
        let rows = u64::from(dimensions.rows());
        let geometry = self.geometry(dimensions);
        for row in 0..dimensions.rows() {
            for column in 0..dimensions.columns() {
                if cancellation.is_cancelled() {
                    return Err(Error::Cancelled);
                }
                let glyph = self.glyph_index(&geometry, column, row, columns, rows)?;
                cells.push(AsciiCell::new(glyph, color, [0; 4]));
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

impl crate::generator::sealed::Sealed for WaveFieldGenerator<'_> {
    fn additional_export_work_units(
        &self,
        dimensions: SceneDimensions,
        simulation_steps: u64,
    ) -> Result<Option<u64>, Error> {
        let cells = u64::try_from(dimensions.cell_count()).map_err(|_| Error::SizeOverflow)?;
        let glyphs =
            crate::coverage_index::CoverageIndex::query_cost(self.glyph_table.glyphs().len());
        cells
            .checked_mul(glyphs)
            .and_then(|work| work.checked_mul(1 + u64::from(simulation_steps != 0)))
            .map(Some)
            .ok_or(Error::SizeOverflow)
    }
}

impl WaveFieldGenerator<'_> {
    /// Spawns a ripple at the pointer for each approved button press (consented input only).
    fn react_to_clicks(&mut self, snapshots: &ApprovedSnapshots<'_>) {
        let hz = u64::from(self.simulation_hz.max(1));
        let lifetime_steps = (RIPPLE_LIFETIME_S * hz as f64) as u64;
        for slot in &mut self.ripples {
            if slot.is_some_and(|ripple| {
                self.step_index.saturating_sub(ripple.birth_step) > lifetime_steps
            }) {
                *slot = None;
            }
        }
        let (Some(origin), Some(buttons)) =
            (snapshots.pointer_position(), snapshots.pointer_buttons())
        else {
            return;
        };
        if !buttons.iter().any(|event| event.pressed()) {
            return;
        }
        let ripple = Ripple {
            origin,
            birth_step: self.step_index,
        };
        let slot = match self.ripples.iter().position(Option::is_none) {
            Some(free) => free,
            None => self
                .ripples
                .iter()
                .enumerate()
                .min_by_key(|(_, ripple)| ripple.map_or(0, |ripple| ripple.birth_step))
                .map_or(0, |(index, _)| index),
        };
        self.ripples[slot] = Some(ripple);
    }
}

impl SceneGenerator for WaveFieldGenerator<'_> {
    fn descriptor(&self) -> &'static GeneratorDescriptor {
        &WAVE_FIELD_DESCRIPTOR
    }
    fn node_id(&self) -> &str {
        self.node_id
    }

    fn scratch_bytes(&self, _parameters: &SceneParameters) -> Result<u64, Error> {
        self.coverage_index_bytes()
    }

    fn scratch_bytes_for_dimensions(
        &self,
        _parameters: &SceneParameters,
        _dimensions: SceneDimensions,
    ) -> Result<u64, Error> {
        self.coverage_index_bytes()
    }

    fn additional_work_units_per_advance(
        &self,
        dimensions: SceneDimensions,
        _parameters: &SceneParameters,
        _max_catch_up_steps: u8,
    ) -> Result<u64, Error> {
        let cells = u64::try_from(dimensions.cell_count()).map_err(|_| Error::SizeOverflow)?;
        let glyphs =
            crate::coverage_index::CoverageIndex::query_cost(self.glyph_table.glyphs().len());
        cells.checked_mul(glyphs).ok_or(Error::SizeOverflow)
    }

    fn prepare(
        &mut self,
        _permit: &GeneratorPreparationPermit<'_>,
        parameters: &SceneParameters,
        _dimensions: SceneDimensions,
    ) -> Result<(), Error> {
        if self.node_id.is_empty()
            || self.node_id.len() > MAX_NODE_ID_BYTES
            || self.config.amplitude_q16 > 10 * 65_536
            || self.config.frequency_q16 > MAX_PARAMETER_Q16
            || self.config.speed_q16 > 10 * 65_536
            || self.glyph_table.glyphs().is_empty()
        {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        self.coverage = crate::coverage_index::CoverageIndex::build(self.glyph_table)?;
        self.phase_q16 = 0;
        self.ripples = [None; RIPPLE_POOL];
        self.step_index = 0;
        self.simulation_hz = parameters.simulation_hz();
        Ok(())
    }

    fn step(
        &mut self,
        context: FixedStepContext,
        _dimensions: SceneDimensions,
        parameters: &SceneParameters,
        snapshots: &ApprovedSnapshots<'_>,
    ) {
        self.step_index = context.step_index();
        self.simulation_hz = context.simulation_hz();
        self.react_to_clicks(snapshots);
        if self.config.speed_q16 == 0
            || parameters.time_scale_q16() == 0
            || !parameters.background_motion()
        {
            return;
        }
        let phase = u128::from(context.step_index()) * u128::from(self.config.speed_q16)
            / u128::from(context.simulation_hz());
        self.phase_q16 = phase as u16;
    }

    fn is_static(&self) -> bool {
        self.config.speed_q16 == 0 || self.config.amplitude_q16 == 0
    }

    fn render(&self, dimensions: SceneDimensions, output: &mut [char]) {
        if output.len() != dimensions.cell_count() {
            return;
        }
        let glyphs = self.glyph_table.glyphs();
        if glyphs.is_empty() {
            output.fill(' ');
            return;
        }
        let columns = u64::from(dimensions.columns());
        let rows = u64::from(dimensions.rows());
        let geometry = self.geometry(dimensions);
        for row in 0..dimensions.rows() {
            for column in 0..dimensions.columns() {
                let index = self
                    .glyph_index(&geometry, column, row, columns, rows)
                    .expect("validated wave coverage and glyph table");
                let cell_index = row as usize * columns as usize + column as usize;
                output[cell_index] = glyphs[index as usize].character();
            }
        }
    }
}

/// Hosted spatial phase in `u16` cycles: `frequency` cycles per longer side along x and half
/// as many along y, measured in square physical pixels from the viewport's top-left corner.
fn hosted_phase(frequency_q16: f64, unit_px: f64, x: f64, y: f64) -> u64 {
    let horizontal = frequency_q16 * x / (2.0 * unit_px);
    let vertical = frequency_q16 * y / (4.0 * unit_px);
    (horizontal + vertical).max(0.0) as u64
}

/// Integer Bhaskara sine approximation, returning signed Q1.15 in [-32767, 32767].
pub(crate) fn sine_q15(phase: u16) -> i32 {
    let phase = u32::from(phase);
    let negative = phase >= 32_768;
    let half = if negative { phase - 32_768 } else { phase };
    let x = if negative { 32_768 - half } else { half };
    let x_q16 = u64::from(x) * 2;
    let product = x_q16 * (65_536 - x_q16) / 65_536;
    let numerator = 16 * product * 32_767;
    let denominator = 5 * 65_536 - 4 * product;
    let value = (numerator / denominator) as i32;
    if negative { -value } else { value }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::viewport::SceneViewport;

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

    /// Pixels the phase needs to advance one full cycle from the origin along `(dx, dy)`.
    fn wavelength_px(frequency_q16: f64, unit_px: f64, dx: f64, dy: f64) -> f64 {
        let mut distance = 0.0;
        while hosted_phase(frequency_q16, unit_px, dx * distance, dy * distance) < 65_536 {
            distance += 0.25;
        }
        distance
    }

    #[test]
    fn crest_spacing_is_physical_and_a_fixed_fraction_of_the_longer_side() {
        let glyphs = table();
        let generator = WaveFieldGenerator::new(&glyphs, WaveFieldConfig::contour());
        let frequency = f64::from(WaveFieldConfig::contour().frequency_q16);
        for (width, height, columns, rows) in [
            (1920, 1080, 240, 67),
            (1080, 1920, 120, 120),
            (3440, 1440, 430, 90),
            (7680, 2160, 512, 60),
            (640, 1493, 80, 93),
        ] {
            let dimensions = SceneDimensions::new(columns, rows)
                .unwrap()
                .with_viewport(SceneViewport::new(width, height).unwrap())
                .unwrap();
            let unit_px = generator.geometry(dimensions).unit_px.unwrap();
            let along_x = wavelength_px(frequency, unit_px, 1.0, 0.0);
            let along_y = wavelength_px(frequency, unit_px, 0.0, 1.0);
            let longer = f64::from(width.max(height));
            // `frequency` crests per longer side along x, half as many along y, in square px.
            assert!(
                (along_x / (longer / 5.0) - 1.0).abs() <= 0.03,
                "{width}x{height}"
            );
            assert!((along_y / along_x - 2.0).abs() <= 0.06, "{width}x{height}");
        }
    }

    #[test]
    fn ripple_peaks_at_the_same_pixel_radius_in_every_direction() {
        let glyphs = table();
        let mut generator = WaveFieldGenerator::new(&glyphs, WaveFieldConfig::contour());
        generator.ripples[0] = Some(Ripple {
            origin: NormalizedPoint::new(32_768, 32_768),
            birth_step: 0,
        });
        generator.step_index = 30;
        generator.simulation_hz = 60;
        for (width, height, columns, rows) in [(1920, 1080, 240, 67), (1080, 1920, 68, 120)] {
            let dimensions = SceneDimensions::new(columns, rows)
                .unwrap()
                .with_viewport(SceneViewport::new(width, height).unwrap())
                .unwrap();
            let layout = Layout::for_table(dimensions, &glyphs);
            let (cx, cy) = layout.point_px(NormalizedPoint::new(32_768, 32_768));
            let peak = |dx: f64, dy: f64| {
                (0..4_000)
                    .map(|step| f64::from(step) * 0.25)
                    .max_by(|a, b| {
                        let at =
                            |r: f64| generator.ripple_coverage(&layout, cx + dx * r, cy + dy * r);
                        at(*a).total_cmp(&at(*b))
                    })
                    .unwrap()
            };
            let radii = [
                peak(1.0, 0.0),
                peak(-1.0, 0.0),
                peak(0.0, 1.0),
                peak(0.0, -1.0),
            ];
            let expected = layout.resolve(Length::Vmin(RIPPLE_SPEED_VMIN * 0.5));
            for radius in radii {
                assert!(
                    (radius / expected - 1.0).abs() <= 0.03,
                    "{radii:?} vs {expected}"
                );
            }
        }
    }
}
