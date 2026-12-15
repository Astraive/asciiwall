//! `program-field` layers (SDK-002): a verified `field` program evaluated once per cell per
//! frame in MON-004 layout space.
//!
//! - Steps advance the scene clock and pointer only; the field is evaluated once per advance
//!   (never once per catch-up step), so frame work is exactly `static_cost * cells`.
//! - Evaluation writes a back buffer, polling cancellation at least every 256 cells. Only a
//!   complete frame is published; a cancelled or over-fuel evaluation keeps the last complete
//!   frame and stops the layer.
//! - Nothing allocates after `prepare`.

use ascii_convert::GlyphTable;
use ascii_core::{
    AsciiCell, AsciiFrame, Budget, BudgetKind, CancellationToken, Error, FrameMetadata,
    GlyphTableId, MalformedReason, validate_grid_budget,
};
use ascii_program::{CellOutput, LayerPlan, Uniforms, VerifiedProgram};

use crate::descriptor::GeneratorDescriptor;
use crate::generator::SceneGenerator;
use crate::generator::sealed::{RuntimeLimits, Sealed};
use crate::params::{SceneDimensions, SceneParameters};
use crate::program_layer::{
    CELL_POLL_INTERVAL, LayerRuntime, PROGRAM_LAYER_LAYOUT, PROGRAM_RUNTIME_LIMITS, ProgramFault,
    alloc, checked_cost, commit, descriptor, poll, prepare_error, resolve_cell,
};
use crate::resource::GeneratorPreparationPermit;
use crate::simulation::FixedStepContext;
use crate::snapshots::ApprovedSnapshots;
use crate::viewport::SceneLayoutPolicy;

/// Generator declaration of `program-field` layers.
pub const PROGRAM_FIELD_DESCRIPTOR: GeneratorDescriptor = descriptor("builtin.program-field");

/// One resolved output cell: glyph-table index and sRGBA8 colours.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct FieldCell {
    glyph: u16,
    fg: u32,
    bg: u32,
}

const _: () = assert!(core::mem::size_of::<FieldCell>() as u64 == ascii_program::FIELD_CELL_BYTES);

/// A verified `field` program bound to one layer.
pub struct ProgramFieldGenerator<'a> {
    node_id: &'a str,
    glyph_table: &'a GlyphTable,
    program: VerifiedProgram,
    policy: SceneLayoutPolicy,
    cancellation: Option<&'a CancellationToken>,
    runtime: LayerRuntime,
    front: Vec<FieldCell>,
    back: Vec<FieldCell>,
    dirty: bool,
    output_changed: bool,
    fault: Option<ProgramFault>,
    last_frame_work: u64,
}

impl<'a> ProgramFieldGenerator<'a> {
    /// Binds a verified `field` program with its layer's uniform block.
    ///
    /// # Errors
    /// The program is not a `field` program.
    pub fn new(
        node_id: &'a str,
        glyph_table: &'a GlyphTable,
        program: VerifiedProgram,
        uniforms: Box<Uniforms>,
    ) -> Result<Self, Error> {
        if program.role() != ascii_program::opcodes::Role::Field {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        Ok(Self {
            node_id,
            glyph_table,
            program,
            policy: PROGRAM_LAYER_LAYOUT,
            cancellation: None,
            runtime: LayerRuntime::new(uniforms),
            front: Vec::new(),
            back: Vec::new(),
            dirty: false,
            output_changed: false,
            fault: None,
            last_frame_work: 0,
        })
    }

    /// Places the layer's world with `policy` instead of contain-centre.
    #[must_use]
    pub const fn with_layout(mut self, policy: SceneLayoutPolicy) -> Self {
        self.policy = policy;
        self
    }

    /// Polls `token` during evaluation; once cancelled, no further frame is published.
    #[must_use]
    pub const fn with_cancellation(mut self, token: &'a CancellationToken) -> Self {
        self.cancellation = Some(token);
        self
    }

    /// Why the layer stopped, if it did.
    #[must_use]
    pub const fn fault(&self) -> Option<ProgramFault> {
        self.fault
    }

    /// Work units of the last published frame.
    #[must_use]
    pub const fn last_frame_work(&self) -> u64 {
        self.last_frame_work
    }

    /// The layer's uniform block.
    #[must_use]
    pub fn uniforms(&self) -> &Uniforms {
        &self.runtime.uniforms
    }

    /// Sets a computed custom property (the `ld.var` slot `slot`). A changed value schedules
    /// one re-evaluation at the next refresh; returns whether the value changed.
    pub fn set_var(&mut self, slot: usize, value: ascii_program::vm::Reg) -> bool {
        if self.runtime.uniforms.var(slot) == value {
            return false;
        }
        self.runtime.uniforms.set_var(slot, value);
        self.dirty = true;
        true
    }

    fn plan(&self, dimensions: SceneDimensions) -> LayerPlan<'_> {
        LayerPlan::Field {
            program: &self.program,
            cells: dimensions.cell_count() as u64,
        }
    }

    /// Evaluates every cell into the back buffer and publishes it.
    fn evaluate(&mut self, dimensions: SceneDimensions) -> Result<(), ProgramFault> {
        let cols = i64::from(dimensions.columns());
        let ramp_len = self.runtime.uniforms.ramp_len;
        let mut work = 0_u64;
        let mut out = CellOutput::default();
        for (index, cell) in self.back.iter_mut().enumerate() {
            if index % CELL_POLL_INTERVAL == 0 {
                poll(self.cancellation)?;
            }
            let input = self
                .runtime
                .map
                .cell(index as i64 % cols, index as i64 / cols);
            work += u64::from(self.runtime.vm.run_field(
                &self.program,
                &self.runtime.uniforms,
                &input,
                &mut out,
            )?);
            let (glyph, fg, bg) = resolve_cell(&out, ramp_len, 0);
            *cell = FieldCell { glyph, fg, bg };
        }
        commit(self.cancellation, &mut self.front, &mut self.back)?;
        self.last_frame_work = work;
        Ok(())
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
        if 2 * grid.work_units() > budget.max_work_units() {
            return Err(Error::BudgetExceeded(BudgetKind::WorkUnits));
        }
        if self.front.len() != grid.cell_count_usize() {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        let mut cells = Vec::new();
        cells
            .try_reserve_exact(grid.cell_count_usize())
            .map_err(|_| Error::AllocationFailed)?;
        cells.extend(self.front.iter().map(|cell| {
            AsciiCell::new(
                u32::from(cell.glyph),
                cell.fg.to_be_bytes(),
                cell.bg.to_be_bytes(),
            )
        }));
        AsciiFrame::try_new(
            dimensions.grid_size(),
            metadata,
            cells,
            u32::from(self.runtime.uniforms.ramp_len),
            budget,
            cancellation,
        )
    }
}

impl Sealed for ProgramFieldGenerator<'_> {
    fn runtime_limits(&self) -> RuntimeLimits {
        PROGRAM_RUNTIME_LIMITS
    }

    fn additional_export_work_units(
        &self,
        dimensions: SceneDimensions,
        simulation_steps: u64,
    ) -> Result<Option<u64>, Error> {
        let per_frame = u64::from(self.program.static_cost())
            .checked_mul(dimensions.cell_count() as u64)
            .ok_or(Error::SizeOverflow)?;
        Ok(Some(if simulation_steps == 0 { 0 } else { per_frame }))
    }

    fn refresh_output(&mut self, dimensions: SceneDimensions) {
        if !self.dirty || self.fault.is_some() {
            return;
        }
        self.dirty = false;
        match self.evaluate(dimensions) {
            Ok(()) => self.output_changed = true,
            Err(fault) => self.fault = Some(fault),
        }
    }
}

impl SceneGenerator for ProgramFieldGenerator<'_> {
    fn descriptor(&self) -> &'static GeneratorDescriptor {
        &PROGRAM_FIELD_DESCRIPTOR
    }

    fn node_id(&self) -> &str {
        self.node_id
    }

    fn scratch_bytes(&self, _parameters: &SceneParameters) -> Result<u64, Error> {
        ascii_program::field_memory(0).map_err(crate::program_layer::preflight_error)
    }

    fn scratch_bytes_for_dimensions(
        &self,
        _parameters: &SceneParameters,
        dimensions: SceneDimensions,
    ) -> Result<u64, Error> {
        ascii_program::field_memory(dimensions.cell_count() as u64)
            .map_err(crate::program_layer::preflight_error)
    }

    fn additional_work_units_per_advance(
        &self,
        dimensions: SceneDimensions,
        _parameters: &SceneParameters,
        max_catch_up_steps: u8,
    ) -> Result<u64, Error> {
        Ok(checked_cost(ascii_program::layer_cost(
            &self.plan(dimensions),
            max_catch_up_steps,
        ))?
        .frame_work)
    }

    fn prepare(
        &mut self,
        _permit: &GeneratorPreparationPermit<'_>,
        parameters: &SceneParameters,
        dimensions: SceneDimensions,
    ) -> Result<(), Error> {
        checked_cost(ascii_program::layer_cost(&self.plan(dimensions), 1))?;
        self.runtime.prepare(
            self.node_id,
            parameters,
            dimensions,
            self.glyph_table,
            self.policy,
        )?;
        alloc(
            &mut self.front,
            dimensions.cell_count(),
            FieldCell::default(),
        )?;
        alloc(
            &mut self.back,
            dimensions.cell_count(),
            FieldCell::default(),
        )?;
        self.fault = None;
        self.dirty = false;
        self.output_changed = false;
        self.evaluate(dimensions).map_err(prepare_error)
    }

    fn step(
        &mut self,
        _context: FixedStepContext,
        _dimensions: SceneDimensions,
        parameters: &SceneParameters,
        snapshots: &ApprovedSnapshots<'_>,
    ) {
        if self.fault.is_some() {
            return;
        }
        self.runtime.step(parameters, snapshots);
        self.dirty = true;
    }

    fn take_output_dirty(&mut self) -> bool {
        std::mem::take(&mut self.output_changed)
    }

    fn is_static(&self) -> bool {
        !self.program.varies_over_time()
    }

    fn render(&self, dimensions: SceneDimensions, output: &mut [char]) {
        if output.len() != dimensions.cell_count() || self.front.len() != output.len() {
            return;
        }
        let glyphs = self.glyph_table.glyphs();
        for (slot, cell) in output.iter_mut().zip(&self.front) {
            *slot = glyphs
                .get(usize::from(cell.glyph))
                .map_or(' ', ascii_convert::GlyphRecord::character);
        }
    }
}
