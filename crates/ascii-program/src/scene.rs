//! Scene-level verification: every program, verified in the context of each node that runs it.
//!
//! `ascii-package` calls [`verify_scene`] during import validation and `ascii-scene` calls it
//! again at activation (defence in depth) and executes the result. State field indices are
//! resolved against the running node's state list, so a program shared by two particle systems
//! is verified once per node.

use std::fmt;

use crate::bind::{NodeBinding, NodeRef};
use crate::ir::SceneProgram;
use crate::preflight::{LayerPlan, PreflightError, ProgramCost, preflight};
use crate::verify::{VerifiedProgram, VerifyContext, VerifyError, verify};

/// One verified program layer, in node order.
#[derive(Clone, Debug)]
pub enum VerifiedLayer {
    /// A `program-field` node.
    Field {
        /// Index of the node in `/nodes`.
        node: usize,
        program: VerifiedProgram,
    },
    /// A `particle-system` node.
    Particles {
        node: usize,
        spawn: VerifiedProgram,
        update: VerifiedProgram,
        draw: VerifiedProgram,
        capacity: u32,
        emit_per_step_max: u32,
        /// Index of the `int` parameter that sets the live count, if any.
        active_param: Option<usize>,
    },
}

impl VerifiedLayer {
    /// Index of the node in `/nodes`.
    #[must_use]
    pub const fn node(&self) -> usize {
        match self {
            Self::Field { node, .. } | Self::Particles { node, .. } => *node,
        }
    }

    /// Whether any of the layer's programs reads the pointer.
    #[must_use]
    pub fn reads_pointer(&self) -> bool {
        match self {
            Self::Field { program, .. } => program.reads_pointer(),
            Self::Particles {
                spawn,
                update,
                draw,
                ..
            } => spawn.reads_pointer() || update.reads_pointer() || draw.reads_pointer(),
        }
    }

    /// The layer's preflight plan over `cells` grid cells (ignored by particle layers).
    #[must_use]
    pub const fn plan(&self, cells: u64) -> LayerPlan<'_> {
        match self {
            Self::Field { program, .. } => LayerPlan::Field { program, cells },
            Self::Particles {
                spawn,
                update,
                draw,
                capacity,
                emit_per_step_max,
                ..
            } => LayerPlan::Particles {
                spawn,
                update,
                draw,
                capacity: *capacity,
                emit_per_step_max: *emit_per_step_max,
            },
        }
    }
}

/// All verified program layers of a scene.
#[derive(Clone, Debug, Default)]
pub struct VerifiedScene {
    layers: Vec<VerifiedLayer>,
}

impl VerifiedScene {
    #[must_use]
    pub fn layers(&self) -> &[VerifiedLayer] {
        &self.layers
    }

    #[must_use]
    pub fn into_layers(self) -> Vec<VerifiedLayer> {
        self.layers
    }

    /// The verified layer of node `node`, if it is a program node.
    #[must_use]
    pub fn layer_for_node(&self, node: usize) -> Option<&VerifiedLayer> {
        self.layers.iter().find(|layer| layer.node() == node)
    }

    /// Exact scene cost with `cells(node)` grid cells for each field layer and `steps` catch-up
    /// steps per frame, checked against the scene budgets.
    ///
    /// # Errors
    /// The first exceeded budget.
    pub fn preflight(
        &self,
        cells: impl Fn(usize) -> u64,
        steps: u8,
    ) -> Result<ProgramCost, PreflightError> {
        let plans: Vec<LayerPlan<'_>> = self
            .layers
            .iter()
            .map(|layer| layer.plan(cells(layer.node())))
            .collect();
        preflight(&plans, steps)
    }
}

/// A program rejected by the verifier, with its index in `/programs`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SceneVerifyError {
    pub program: usize,
    pub error: VerifyError,
}

impl SceneVerifyError {
    /// RFC 6901 pointer of the offending program, op or operand.
    #[must_use]
    pub fn pointer(&self) -> String {
        self.error.pointer(self.program)
    }
}

impl fmt::Display for SceneVerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.pointer(), self.error)
    }
}

impl std::error::Error for SceneVerifyError {}

/// Verifies every program of `scene` for each program node that references it. `pointer` is
/// whether the package may read the pointer. References are assumed resolved by
/// [`crate::validate_bindings`]; an unresolved one is skipped here and rejected there.
///
/// # Errors
/// The first program the verifier rejects.
pub fn verify_scene(
    scene: &SceneProgram,
    nodes: &[NodeRef<'_>],
    pointer: bool,
) -> Result<VerifiedScene, SceneVerifyError> {
    let properties = scene
        .style
        .as_ref()
        .map_or(&[][..], |style| &style.properties[..]);
    let programs = scene.programs();
    let run = |id: &str, state| -> Result<Option<VerifiedProgram>, SceneVerifyError> {
        let Some(position) = programs
            .iter()
            .position(|program| program.id.as_str() == id)
        else {
            return Ok(None);
        };
        let context = VerifyContext {
            params: scene.params(),
            properties,
            state,
            pointer,
        };
        verify(&programs[position], &context)
            .map(Some)
            .map_err(|error| SceneVerifyError {
                program: position,
                error,
            })
    };
    let mut layers = Vec::new();
    for (node, reference) in nodes.iter().enumerate() {
        match reference.binding {
            NodeBinding::ProgramField(params) => {
                if let Some(program) = run(params.program.as_str(), &[])? {
                    layers.push(VerifiedLayer::Field { node, program });
                }
            }
            NodeBinding::ParticleSystem(params) => {
                let spawn = run(params.spawn.as_str(), &params.state)?;
                let update = run(params.update.as_str(), &params.state)?;
                let draw = run(params.draw.as_str(), &params.state)?;
                if let (Some(spawn), Some(update), Some(draw)) = (spawn, update, draw) {
                    let active_param = params.active_param.as_ref().and_then(|id| {
                        scene
                            .params()
                            .iter()
                            .position(|param| param.id.as_str() == id.as_str())
                    });
                    layers.push(VerifiedLayer::Particles {
                        node,
                        spawn,
                        update,
                        draw,
                        capacity: params.capacity,
                        emit_per_step_max: params.emit_per_step_max,
                        active_param,
                    });
                }
            }
            NodeBinding::OverlayLayout(_) | NodeBinding::Builtin => {}
        }
    }
    Ok(VerifiedScene { layers })
}
