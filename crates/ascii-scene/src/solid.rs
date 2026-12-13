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
use crate::snapshots::ApprovedSnapshots;

const SOLID_PARAMETER_SCHEMA_VERSION: u32 = 1;
const SOLID_PARAMETERS: &[ParameterDescriptor] = &[ParameterDescriptor {
    name: "color",
    group: "Appearance",
    kind: ParameterKind::ColorRgba,
    minimum: None,
    maximum: None,
    default: ParameterDefault::ColorRgba(0x0000_00ff),
    description: "Required portable #RRGGBBAA fill; alpha is preserved exactly, including zero.",
}];

/// Documented solid presets; the generator is static, so every preset has no continuous motion.
pub const SOLID_PRESETS: &[SolidPresetDescriptor] = &[
    SolidPresetDescriptor {
        name: "opaque-black",
        config: SolidConfig::opaque_black(),
        motion: PresetMotion::Static,
        cost_is_estimate: true,
    },
    SolidPresetDescriptor {
        name: "opaque-neutral",
        config: SolidConfig::opaque_neutral(),
        motion: PresetMotion::Static,
        cost_is_estimate: true,
    },
    SolidPresetDescriptor {
        name: "transparent",
        config: SolidConfig::transparent(),
        motion: PresetMotion::Static,
        cost_is_estimate: true,
    },
];

/// Generator-local metadata only; it is not a package or application schema.
pub const SOLID_DESCRIPTOR: GeneratorDescriptor = GeneratorDescriptor {
    id: "builtin.solid",
    version: 1,
    parameter_schema_version: SOLID_PARAMETER_SCHEMA_VERSION,
    parameters: SOLID_PARAMETERS,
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

/// Solid fill configuration: one required `#RRGGBBAA` color.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SolidConfig {
    color_rgba: u32,
}

impl SolidConfig {
    /// Every 32-bit RGBA value is a valid fill, so construction cannot fail.
    #[must_use]
    pub const fn new(color_rgba: u32) -> Self {
        Self { color_rgba }
    }

    /// Parses exactly `#` followed by eight hexadecimal digits.
    pub fn from_hex_rgba(color: &str) -> Result<Self, Error> {
        let digits = color
            .strip_prefix('#')
            .filter(|digits| {
                digits.len() == 8 && digits.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
            .ok_or(Error::Malformed(MalformedReason::InvalidConfiguration))?;
        let color_rgba = u32::from_str_radix(digits, 16)
            .map_err(|_| Error::Malformed(MalformedReason::InvalidConfiguration))?;
        Ok(Self::new(color_rgba))
    }

    #[must_use]
    pub const fn opaque_black() -> Self {
        Self::new(0x0000_00ff)
    }

    #[must_use]
    pub const fn opaque_neutral() -> Self {
        Self::new(0x2020_20ff)
    }

    #[must_use]
    pub const fn transparent() -> Self {
        Self::new(0x0000_0000)
    }

    #[must_use]
    pub const fn color_rgba(self) -> u32 {
        self.color_rgba
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SolidPresetDescriptor {
    pub name: &'static str,
    pub config: SolidConfig,
    pub motion: PresetMotion,
    pub cost_is_estimate: bool,
}

pub const SOLID_NODE_ID: &str = "builtin.solid.default";

/// Static fill generator borrowing the immutable glyph table.
///
/// The blank glyph is the first table entry whose character is U+0020 SPACE. A table without one
/// is rejected at preparation with `InvalidConfiguration`; no other glyph index is ever substituted.
pub struct SolidGenerator<'a> {
    glyph_table: &'a GlyphTable,
    config: SolidConfig,
    node_id: &'a str,
    blank_index: u32,
}

impl<'a> SolidGenerator<'a> {
    #[must_use]
    pub const fn new(glyph_table: &'a GlyphTable, config: SolidConfig) -> Self {
        Self {
            glyph_table,
            config,
            node_id: SOLID_NODE_ID,
            blank_index: 0,
        }
    }

    #[must_use]
    pub const fn with_node_id(mut self, node_id: &'a str) -> Self {
        self.node_id = node_id;
        self
    }

    fn find_blank(&self) -> Result<u32, Error> {
        let index = self
            .glyph_table
            .glyphs()
            .iter()
            .position(|glyph| glyph.character() == ' ')
            .ok_or(Error::Malformed(MalformedReason::InvalidConfiguration))?;
        u32::try_from(index).map_err(|_| Error::SizeOverflow)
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
        let blank = self.find_blank()?;
        if grid.work_units() > budget.max_work_units() {
            return Err(Error::BudgetExceeded(BudgetKind::WorkUnits));
        }
        let mut cells = Vec::new();
        cells
            .try_reserve_exact(grid.cell_count_usize())
            .map_err(|_| Error::AllocationFailed)?;
        let color = self.config.color_rgba.to_be_bytes();
        for _ in 0..dimensions.cell_count() {
            if cancellation.is_cancelled() {
                return Err(Error::Cancelled);
            }
            cells.push(AsciiCell::new(blank, color, color));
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

impl crate::generator::sealed::Sealed for SolidGenerator<'_> {
    fn additional_export_work_units(
        &self,
        dimensions: SceneDimensions,
        _simulation_steps: u64,
    ) -> Result<Option<u64>, Error> {
        u64::try_from(dimensions.cell_count())
            .map(Some)
            .map_err(|_| Error::SizeOverflow)
    }
}

impl SceneGenerator for SolidGenerator<'_> {
    fn descriptor(&self) -> &'static GeneratorDescriptor {
        &SOLID_DESCRIPTOR
    }
    fn node_id(&self) -> &str {
        self.node_id
    }

    fn scratch_bytes(&self, _parameters: &SceneParameters) -> Result<u64, Error> {
        Ok(0)
    }

    fn scratch_bytes_for_dimensions(
        &self,
        _parameters: &SceneParameters,
        _dimensions: SceneDimensions,
    ) -> Result<u64, Error> {
        Ok(0)
    }

    fn additional_work_units_per_advance(
        &self,
        _dimensions: SceneDimensions,
        _parameters: &SceneParameters,
        _max_catch_up_steps: u8,
    ) -> Result<u64, Error> {
        Ok(0)
    }

    fn prepare(
        &mut self,
        _permit: &GeneratorPreparationPermit<'_>,
        _parameters: &SceneParameters,
        _dimensions: SceneDimensions,
    ) -> Result<(), Error> {
        if self.node_id.is_empty() || self.node_id.len() > MAX_NODE_ID_BYTES {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        self.blank_index = self.find_blank()?;
        Ok(())
    }

    fn step(
        &mut self,
        _context: FixedStepContext,
        _dimensions: SceneDimensions,
        _parameters: &SceneParameters,
        _snapshots: &ApprovedSnapshots<'_>,
    ) {
    }

    fn is_static(&self) -> bool {
        true
    }

    fn render(&self, dimensions: SceneDimensions, output: &mut [char]) {
        if output.len() == dimensions.cell_count() {
            output.fill(' ');
        }
    }
}
