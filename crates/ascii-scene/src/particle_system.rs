//! `particle-system` layers (SDK-002): a fixed-capacity pool driven by verified `spawn`,
//! `update` and `draw` programs.
//!
//! - The pool (`capacity x fields` state words, one SplitMix64 stream and a live flag per slot)
//!   is allocated once at prepare. Prepare spawns every active slot; slot `i`'s stream starts
//!   from the scene seed, the layer and `i` only, so adding a layer never perturbs another.
//! - Each fixed step updates live active slots in index order (`recycle` frees a slot), then
//!   respawns at most `emit_per_step_max` free active slots in index order.
//! - Drawing runs once per advance, in slot order, into a back list of drawn cells; positions
//!   are MON-004 world units mapped through the layout, off-layer particles are skipped and the
//!   last particle drawn into a cell wins, like the built-in starfield.
//! - Cancellation is polled at least every 128 particles. A cancelled or over-fuel step or draw
//!   keeps the last complete frame and stops the layer; nothing partial is published.

use ascii_convert::GlyphTable;
use ascii_core::{
    AsciiCell, AsciiFrame, Budget, BudgetKind, CancellationToken, Error, FrameMetadata,
    GlyphTableId, MalformedReason, validate_grid_budget,
};
use ascii_program::fixed::ONE;
use ascii_program::opcodes::Role;
use ascii_program::{DrawOutput, LayerPlan, Uniforms, VerifiedProgram, vm::spawn_stream};

use crate::descriptor::GeneratorDescriptor;
use crate::generator::SceneGenerator;
use crate::generator::sealed::{RuntimeLimits, Sealed};
use crate::params::{SceneDimensions, SceneParameters};
use crate::program_layer::{
    LayerRuntime, PARTICLE_POLL_INTERVAL, PROGRAM_LAYER_LAYOUT, PROGRAM_RUNTIME_LIMITS,
    ProgramFault, alloc, checked_cost, commit, descriptor, poll, prepare_error, resolve_cell,
};
use crate::resource::GeneratorPreparationPermit;
use crate::simulation::FixedStepContext;
use crate::snapshots::ApprovedSnapshots;
use crate::viewport::SceneLayoutPolicy;

/// Generator declaration of `particle-system` layers.
pub const PARTICLE_SYSTEM_DESCRIPTOR: GeneratorDescriptor = descriptor("builtin.particle-system");

/// One drawn particle: its cell and resolved appearance.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct DrawnParticle {
    cell: u32,
    glyph: u16,
    fg: u32,
    bg: u32,
}

const _: () =
    assert!(core::mem::size_of::<DrawnParticle>() as u64 == ascii_program::DRAWN_PARTICLE_BYTES);

/// The three verified programs and pool shape of one `particle-system` node.
#[derive(Clone, Debug)]
pub struct ParticleSystemPrograms {
    pub spawn: VerifiedProgram,
    pub update: VerifiedProgram,
    pub draw: VerifiedProgram,
    pub capacity: u32,
    pub emit_per_step_max: u32,
    /// Parameter slot of the `int` parameter that sets the live count.
    pub active_param: Option<usize>,
}

/// A fixed-capacity particle pool bound to one layer.
pub struct ParticleSystemGenerator<'a> {
    node_id: &'a str,
    glyph_table: &'a GlyphTable,
    programs: ParticleSystemPrograms,
    fields: usize,
    policy: SceneLayoutPolicy,
    cancellation: Option<&'a CancellationToken>,
    runtime: LayerRuntime,
    state: Vec<i32>,
    streams: Vec<u64>,
    live: Vec<bool>,
    front: Vec<DrawnParticle>,
    back: Vec<DrawnParticle>,
    max_particles: u32,
    dirty: bool,
    output_changed: bool,
    fault: Option<ProgramFault>,
    last_step_work: u64,
    last_draw_work: u64,
}

impl<'a> ParticleSystemGenerator<'a> {
    /// Binds a node's verified programs with its layer's uniform block.
    ///
    /// # Errors
    /// Programs in the wrong roles, mismatched state layouts or an invalid pool shape.
    pub fn new(
        node_id: &'a str,
        glyph_table: &'a GlyphTable,
        programs: ParticleSystemPrograms,
        uniforms: Box<Uniforms>,
    ) -> Result<Self, Error> {
        let fields = programs.spawn.state_fields();
        if programs.spawn.role() != Role::ParticleSpawn
            || programs.update.role() != Role::ParticleUpdate
            || programs.draw.role() != Role::ParticleDraw
            || programs.update.state_fields() != fields
            || programs.draw.state_fields() != fields
            || fields == 0
            || programs.capacity == 0
            || programs.capacity > crate::params::MAX_PARTICLES
            || programs.emit_per_step_max == 0
            || programs.emit_per_step_max > programs.capacity
        {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        Ok(Self {
            node_id,
            glyph_table,
            programs,
            fields,
            policy: PROGRAM_LAYER_LAYOUT,
            cancellation: None,
            runtime: LayerRuntime::new(uniforms),
            state: Vec::new(),
            streams: Vec::new(),
            live: Vec::new(),
            front: Vec::new(),
            back: Vec::new(),
            max_particles: crate::params::MAX_PARTICLES,
            dirty: false,
            output_changed: false,
            fault: None,
            last_step_work: 0,
            last_draw_work: 0,
        })
    }

    /// Places the layer's world with `policy` instead of contain-centre.
    #[must_use]
    pub const fn with_layout(mut self, policy: SceneLayoutPolicy) -> Self {
        self.policy = policy;
        self
    }

    /// Polls `token` while stepping and drawing; once cancelled, nothing more is published.
    #[must_use]
    pub const fn with_cancellation(mut self, token: &'a CancellationToken) -> Self {
        self.cancellation = Some(token);
        self
    }

    #[must_use]
    pub const fn fault(&self) -> Option<ProgramFault> {
        self.fault
    }

    #[must_use]
    pub const fn capacity(&self) -> u32 {
        self.programs.capacity
    }

    /// Slots that run: the active parameter (or the capacity), clamped to the capacity and the
    /// scene particle cap.
    #[must_use]
    pub fn active_count(&self) -> u32 {
        let requested = self
            .programs
            .active_param
            .map_or(self.programs.capacity, |slot| {
                u32::try_from(self.runtime.uniforms.param(slot)[0].max(0)).unwrap_or(0)
            });
        requested
            .min(self.programs.capacity)
            .min(self.max_particles)
    }

    /// Live particles among the active slots.
    #[must_use]
    pub fn live_count(&self) -> u32 {
        self.live
            .iter()
            .take(self.active_count() as usize)
            .filter(|live| **live)
            .count() as u32
    }

    /// Particles drawn on the layer in the published frame (before last-wins resolution).
    #[must_use]
    pub fn drawn_count(&self) -> usize {
        self.front.len()
    }

    /// Work units of the last step and of the last published draw.
    #[must_use]
    pub const fn last_work(&self) -> (u64, u64) {
        (self.last_step_work, self.last_draw_work)
    }

    /// The state record of slot `slot`, if it exists.
    #[must_use]
    pub fn particle_state(&self, slot: usize) -> Option<&[i32]> {
        self.state.get(slot * self.fields..(slot + 1) * self.fields)
    }

    #[must_use]
    pub fn uniforms(&self) -> &Uniforms {
        &self.runtime.uniforms
    }

    /// Sets a computed custom property (the `ld.var` slot `slot`). A changed value schedules
    /// one redraw at the next refresh (state advances only on steps); returns whether the
    /// value changed.
    pub fn set_var(&mut self, slot: usize, value: ascii_program::vm::Reg) -> bool {
        if self.runtime.uniforms.var(slot) == value {
            return false;
        }
        self.runtime.uniforms.set_var(slot, value);
        self.dirty = true;
        true
    }

    fn plan(&self) -> LayerPlan<'_> {
        LayerPlan::Particles {
            spawn: &self.programs.spawn,
            update: &self.programs.update,
            draw: &self.programs.draw,
            capacity: self.programs.capacity,
            emit_per_step_max: self.programs.emit_per_step_max,
        }
    }

    fn spawn(&mut self, slot: usize) -> Result<u64, ProgramFault> {
        let record = &mut self.state[slot * self.fields..(slot + 1) * self.fields];
        let work = self.runtime.vm.run_spawn(
            &self.programs.spawn,
            &self.runtime.uniforms,
            slot as u32,
            &mut self.streams[slot],
            record,
        )?;
        self.live[slot] = true;
        Ok(u64::from(work))
    }

    fn simulate(&mut self) -> Result<(), ProgramFault> {
        let active = self.active_count() as usize;
        let mut work = 0_u64;
        for slot in 0..active {
            if slot % PARTICLE_POLL_INTERVAL == 0 {
                poll(self.cancellation)?;
            }
            if !self.live[slot] {
                continue;
            }
            let record = &mut self.state[slot * self.fields..(slot + 1) * self.fields];
            let result = self.runtime.vm.run_update(
                &self.programs.update,
                &self.runtime.uniforms,
                slot as u32,
                &mut self.streams[slot],
                record,
            )?;
            work += u64::from(result.work);
            if result.recycle {
                self.live[slot] = false;
            }
        }
        let mut emitted = 0;
        for slot in 0..active {
            if emitted == self.programs.emit_per_step_max {
                break;
            }
            if slot % PARTICLE_POLL_INTERVAL == 0 {
                poll(self.cancellation)?;
            }
            if !self.live[slot] {
                work += self.spawn(slot)?;
                emitted += 1;
            }
        }
        self.last_step_work = work;
        Ok(())
    }

    fn draw(&mut self) -> Result<(), ProgramFault> {
        let active = self.active_count() as usize;
        let ramp_len = self.runtime.uniforms.ramp_len;
        let mut work = 0_u64;
        let mut out = DrawOutput::default();
        self.back.clear();
        for slot in 0..active {
            if slot % PARTICLE_POLL_INTERVAL == 0 {
                poll(self.cancellation)?;
            }
            if !self.live[slot] {
                continue;
            }
            let record = &self.state[slot * self.fields..(slot + 1) * self.fields];
            work += u64::from(self.runtime.vm.run_draw(
                &self.programs.draw,
                &self.runtime.uniforms,
                slot as u32,
                record,
                &mut out,
            )?);
            let Some(cell) = out.pos.and_then(|pos| self.runtime.map.world_to_cell(pos)) else {
                continue;
            };
            let (glyph, fg, bg) = resolve_cell(&out.cell, ramp_len, ONE);
            // Capacity was reserved at prepare: this never reallocates.
            if self.back.len() < self.back.capacity() {
                self.back.push(DrawnParticle {
                    cell: cell as u32,
                    glyph,
                    fg,
                    bg,
                });
            }
        }
        commit(self.cancellation, &mut self.front, &mut self.back)?;
        self.last_draw_work = work;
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
        if 2 * grid.work_units() + self.front.len() as u64 > budget.max_work_units() {
            return Err(Error::BudgetExceeded(BudgetKind::WorkUnits));
        }
        let mut cells = Vec::new();
        cells
            .try_reserve_exact(grid.cell_count_usize())
            .map_err(|_| Error::AllocationFailed)?;
        cells.resize(grid.cell_count_usize(), AsciiCell::new(0, [0; 4], [0; 4]));
        for particle in &self.front {
            if let Some(cell) = cells.get_mut(particle.cell as usize) {
                *cell = AsciiCell::new(
                    u32::from(particle.glyph),
                    particle.fg.to_be_bytes(),
                    particle.bg.to_be_bytes(),
                );
            }
        }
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

impl Sealed for ParticleSystemGenerator<'_> {
    fn runtime_limits(&self) -> RuntimeLimits {
        PROGRAM_RUNTIME_LIMITS
    }

    fn additional_export_work_units(
        &self,
        _dimensions: SceneDimensions,
        simulation_steps: u64,
    ) -> Result<Option<u64>, Error> {
        let capacity = u64::from(self.programs.capacity);
        let per_step = u64::from(self.programs.update.static_cost())
            .checked_mul(capacity)
            .and_then(|update| {
                u64::from(self.programs.spawn.static_cost())
                    .checked_mul(u64::from(self.programs.emit_per_step_max))
                    .and_then(|spawn| update.checked_add(spawn))
            })
            .ok_or(Error::SizeOverflow)?;
        let draw = u64::from(self.programs.draw.static_cost())
            .checked_mul(capacity)
            .ok_or(Error::SizeOverflow)?;
        Ok(Some(if simulation_steps == 0 {
            0
        } else {
            per_step
                .checked_mul(simulation_steps)
                .and_then(|work| work.checked_add(draw))
                .ok_or(Error::SizeOverflow)?
        }))
    }

    fn refresh_output(&mut self, _dimensions: SceneDimensions) {
        if !self.dirty || self.fault.is_some() {
            return;
        }
        self.dirty = false;
        match self.draw() {
            Ok(()) => self.output_changed = true,
            Err(fault) => self.fault = Some(fault),
        }
    }
}

impl SceneGenerator for ParticleSystemGenerator<'_> {
    fn descriptor(&self) -> &'static GeneratorDescriptor {
        &PARTICLE_SYSTEM_DESCRIPTOR
    }

    fn node_id(&self) -> &str {
        self.node_id
    }

    fn scratch_bytes(&self, _parameters: &SceneParameters) -> Result<u64, Error> {
        ascii_program::particle_memory(self.programs.capacity, self.fields)
            .map_err(crate::program_layer::preflight_error)
    }

    fn additional_work_units_per_advance(
        &self,
        _dimensions: SceneDimensions,
        _parameters: &SceneParameters,
        max_catch_up_steps: u8,
    ) -> Result<u64, Error> {
        Ok(checked_cost(ascii_program::layer_cost(&self.plan(), max_catch_up_steps))?.frame_work)
    }

    fn prepare(
        &mut self,
        _permit: &GeneratorPreparationPermit<'_>,
        parameters: &SceneParameters,
        dimensions: SceneDimensions,
    ) -> Result<(), Error> {
        checked_cost(ascii_program::layer_cost(&self.plan(), 1))?;
        self.runtime.prepare(
            self.node_id,
            parameters,
            dimensions,
            self.glyph_table,
            self.policy,
        )?;
        self.max_particles = parameters.max_particles();
        let capacity = self.programs.capacity as usize;
        let words = capacity
            .checked_mul(self.fields)
            .ok_or(Error::SizeOverflow)?;
        alloc(&mut self.state, words, 0)?;
        alloc(&mut self.streams, capacity, 0)?;
        alloc(&mut self.live, capacity, false)?;
        for buffer in [&mut self.front, &mut self.back] {
            buffer.clear();
            buffer
                .try_reserve_exact(capacity)
                .map_err(|_| Error::AllocationFailed)?;
        }
        let seed = self.runtime.uniforms.seed;
        for (slot, stream) in self.streams.iter_mut().enumerate() {
            *stream = spawn_stream(seed, slot as u32);
        }
        self.fault = None;
        self.dirty = false;
        self.output_changed = false;
        for slot in 0..self.active_count() as usize {
            if slot % PARTICLE_POLL_INTERVAL == 0 {
                poll(self.cancellation).map_err(prepare_error)?;
            }
            self.spawn(slot).map_err(prepare_error)?;
        }
        self.draw().map_err(prepare_error)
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
        match self.simulate() {
            Ok(()) => self.dirty = true,
            Err(fault) => self.fault = Some(fault),
        }
    }

    fn take_output_dirty(&mut self) -> bool {
        std::mem::take(&mut self.output_changed)
    }

    fn render(&self, dimensions: SceneDimensions, output: &mut [char]) {
        if output.len() != dimensions.cell_count() {
            return;
        }
        output.fill(' ');
        let glyphs = self.glyph_table.glyphs();
        for particle in &self.front {
            if let (Some(slot), Some(glyph)) = (
                output.get_mut(particle.cell as usize),
                glyphs.get(usize::from(particle.glyph)),
            ) {
                *slot = glyph.character();
            }
        }
    }
}
