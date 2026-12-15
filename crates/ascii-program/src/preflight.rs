//! Scene-level cost and memory preflight (SDK-002), run before any allocation.
//!
//! The per-frame work of a scene's program layers is exact, from the verified static costs
//! and the activation grid, under the execution model of the `ascii-scene` generators:
//!
//! ```text
//! frame_work = sum(field_cost * layer_cells)                                   (once per frame)
//!            + sum(steps * (update_cost * capacity + spawn_cost * emit_per_step_max)
//!                  + draw_cost * capacity)                                     (draw once per frame)
//! activation_work = sum(field_cost * layer_cells)
//!                 + sum((spawn_cost + draw_cost) * capacity)                   (initial fill)
//! ```
//!
//! where `steps` is the runtime's catch-up limit. Both must stay within
//! [`MAX_FRAME_WORK_UNITS`], and the program memory (pools, output buffers, VMs and uniform
//! blocks) within [`MAX_PROGRAM_MEMORY_BYTES`]. A scene over budget is rejected with a typed
//! error, never run and killed.

use std::fmt;

use crate::limits::{MAX_FRAME_WORK_UNITS, MAX_PROGRAM_MEMORY_BYTES, MAX_STATE_FIELDS};
use crate::opcodes::Role;
use crate::verify::VerifiedProgram;
use crate::vm::{UNIFORM_BYTES, VM_BYTES};

/// Bytes of one field output cell (glyph-table index, foreground, background, aligned), per
/// buffer.
/// Field layers double-buffer their output so a cancelled frame never replaces the last one.
pub const FIELD_CELL_BYTES: u64 = 12;
/// Bytes of one drawn particle entry (cell index, glyph-table index, foreground, background,
/// aligned), per buffer; particle layers double-buffer their drawn list.
pub const DRAWN_PARTICLE_BYTES: u64 = 16;
/// Per-slot bookkeeping of a particle pool: the slot's SplitMix64 stream and its live flag.
pub const PARTICLE_SLOT_OVERHEAD_BYTES: u64 = 9;

/// One program layer to preflight.
#[derive(Clone, Copy, Debug)]
pub enum LayerPlan<'a> {
    /// A `program-field` node over `cells` grid cells.
    Field {
        program: &'a VerifiedProgram,
        cells: u64,
    },
    /// A `particle-system` node.
    Particles {
        spawn: &'a VerifiedProgram,
        update: &'a VerifiedProgram,
        draw: &'a VerifiedProgram,
        capacity: u32,
        emit_per_step_max: u32,
    },
}

/// Exact worst-case cost of one layer or of a whole scene.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ProgramCost {
    /// Work units of one frame at the catch-up limit.
    pub frame_work: u64,
    /// Work units of activation (initial field render and particle fill).
    pub activation_work: u64,
    /// Logical program memory in bytes.
    pub memory_bytes: u64,
}

/// What the preflight rejected.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PreflightErrorKind {
    /// Worst-case work per frame exceeds the budget.
    FrameWork,
    /// Worst-case activation work exceeds the budget.
    ActivationWork,
    /// Program memory exceeds the budget.
    Memory,
    /// A program has the wrong role for its slot, or a pool shape is invalid.
    Shape,
    /// An estimate overflowed `u64`.
    Overflow,
}

/// A rejected scene: what was required and the limit it exceeded.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PreflightError {
    pub kind: PreflightErrorKind,
    pub required: u64,
    pub limit: u64,
}

impl fmt::Display for PreflightError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind {
            PreflightErrorKind::FrameWork => write!(
                f,
                "worst-case work per frame {} exceeds the budget of {} work units",
                self.required, self.limit
            ),
            PreflightErrorKind::ActivationWork => write!(
                f,
                "worst-case activation work {} exceeds the budget of {} work units",
                self.required, self.limit
            ),
            PreflightErrorKind::Memory => write!(
                f,
                "program memory {} bytes exceeds the budget of {} bytes",
                self.required, self.limit
            ),
            PreflightErrorKind::Shape => f.write_str("program layer has an invalid shape"),
            PreflightErrorKind::Overflow => f.write_str("program cost estimate overflowed"),
        }
    }
}

impl std::error::Error for PreflightError {}

const fn overflow() -> PreflightError {
    PreflightError {
        kind: PreflightErrorKind::Overflow,
        required: u64::MAX,
        limit: u64::MAX,
    }
}

const fn shape() -> PreflightError {
    PreflightError {
        kind: PreflightErrorKind::Shape,
        required: 0,
        limit: 0,
    }
}

fn mul(a: u64, b: u64) -> Result<u64, PreflightError> {
    a.checked_mul(b).ok_or_else(overflow)
}

fn add(a: u64, b: u64) -> Result<u64, PreflightError> {
    a.checked_add(b).ok_or_else(overflow)
}

/// Program memory of a field layer over `cells` cells.
///
/// # Errors
/// [`PreflightErrorKind::Overflow`].
pub fn field_memory(cells: u64) -> Result<u64, PreflightError> {
    add(
        mul(mul(cells, FIELD_CELL_BYTES)?, 2)?,
        VM_BYTES + UNIFORM_BYTES,
    )
}

/// Program memory of a particle layer: the pool (`capacity x fields x 4` bytes plus slot
/// bookkeeping), the double-buffered drawn list, one VM and one uniform block.
///
/// # Errors
/// [`PreflightErrorKind::Overflow`].
pub fn particle_memory(capacity: u32, state_fields: usize) -> Result<u64, PreflightError> {
    let slot = add(
        mul(state_fields as u64, 4)?,
        PARTICLE_SLOT_OVERHEAD_BYTES + 2 * DRAWN_PARTICLE_BYTES,
    )?;
    add(mul(u64::from(capacity), slot)?, VM_BYTES + UNIFORM_BYTES)
}

/// Exact cost of one layer at a catch-up limit of `steps` fixed steps per frame.
///
/// # Errors
/// [`PreflightErrorKind::Shape`] for programs in the wrong slots or an invalid pool, and
/// [`PreflightErrorKind::Overflow`].
pub fn layer_cost(layer: &LayerPlan<'_>, steps: u8) -> Result<ProgramCost, PreflightError> {
    match *layer {
        LayerPlan::Field { program, cells } => {
            if program.role() != Role::Field {
                return Err(shape());
            }
            let work = mul(u64::from(program.static_cost()), cells)?;
            Ok(ProgramCost {
                frame_work: work,
                activation_work: work,
                memory_bytes: field_memory(cells)?,
            })
        }
        LayerPlan::Particles {
            spawn,
            update,
            draw,
            capacity,
            emit_per_step_max,
        } => {
            let fields = spawn.state_fields();
            if spawn.role() != Role::ParticleSpawn
                || update.role() != Role::ParticleUpdate
                || draw.role() != Role::ParticleDraw
                || update.state_fields() != fields
                || draw.state_fields() != fields
                || fields == 0
                || fields > MAX_STATE_FIELDS
                || capacity == 0
                || emit_per_step_max == 0
                || emit_per_step_max > capacity
            {
                return Err(shape());
            }
            let capacity = u64::from(capacity);
            let per_step = add(
                mul(u64::from(update.static_cost()), capacity)?,
                mul(u64::from(spawn.static_cost()), u64::from(emit_per_step_max))?,
            )?;
            let draw_work = mul(u64::from(draw.static_cost()), capacity)?;
            Ok(ProgramCost {
                frame_work: add(mul(u64::from(steps), per_step)?, draw_work)?,
                activation_work: add(mul(u64::from(spawn.static_cost()), capacity)?, draw_work)?,
                memory_bytes: particle_memory(capacity as u32, fields)?,
            })
        }
    }
}

/// Sums the layers and checks the scene budgets.
///
/// # Errors
/// The first exceeded budget, as a typed [`PreflightError`].
pub fn preflight(layers: &[LayerPlan<'_>], steps: u8) -> Result<ProgramCost, PreflightError> {
    let mut total = ProgramCost::default();
    for layer in layers {
        let cost = layer_cost(layer, steps)?;
        total.frame_work = add(total.frame_work, cost.frame_work)?;
        total.activation_work = add(total.activation_work, cost.activation_work)?;
        total.memory_bytes = add(total.memory_bytes, cost.memory_bytes)?;
    }
    check(total)?;
    Ok(total)
}

/// Checks an already summed cost against the scene budgets.
///
/// # Errors
/// The first exceeded budget.
pub const fn check(cost: ProgramCost) -> Result<(), PreflightError> {
    if cost.frame_work > MAX_FRAME_WORK_UNITS {
        return Err(PreflightError {
            kind: PreflightErrorKind::FrameWork,
            required: cost.frame_work,
            limit: MAX_FRAME_WORK_UNITS,
        });
    }
    if cost.activation_work > MAX_FRAME_WORK_UNITS {
        return Err(PreflightError {
            kind: PreflightErrorKind::ActivationWork,
            required: cost.activation_work,
            limit: MAX_FRAME_WORK_UNITS,
        });
    }
    if cost.memory_bytes > MAX_PROGRAM_MEMORY_BYTES {
        return Err(PreflightError {
            kind: PreflightErrorKind::Memory,
            required: cost.memory_bytes,
            limit: MAX_PROGRAM_MEMORY_BYTES,
        });
    }
    Ok(())
}
