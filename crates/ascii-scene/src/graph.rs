//! Compilation of bounded draft-v1 character-frame graphs.
//!
//! The authoritative document model and structural rules live in `ascii-package`; this module
//! consumes them rather than defining a second, more permissive graph format. Compilation is
//! pure and allocates only after the node/edge bounds and aggregate budget have been checked, so
//! an invalid candidate leaves any active wallpaper untouched and holds no resources.

use std::collections::BTreeSet;

use ascii_config::{Registry, SettingScope};
use ascii_core::{Budget, BudgetKind, Error, GridSize, MalformedReason};
use ascii_package::{MAX_SCENE_EDGES, MAX_SCENE_NODES, Scene, SceneSemanticError, validate_graph};

use crate::nodes::{CharCell, Fnv, NodeOp, node_id, op_for, params_text, scene_node};
use crate::params::{MAX_GRID_CELLS, MAX_GRID_DIMENSION, MAX_PARTICLES};

/// The authoritative draft-v1 scene document.
pub type SceneDocument = Scene;

/// A compile rejection with a deterministic JSON-path style location.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CompileDiagnostic {
    pub location: String,
    pub reason: &'static str,
    pub error: Error,
}

impl std::fmt::Display for CompileDiagnostic {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{} at {}", self.reason, self.location)
    }
}

impl std::error::Error for CompileDiagnostic {}

impl From<CompileDiagnostic> for Error {
    fn from(value: CompileDiagnostic) -> Self {
        value.error
    }
}

fn diagnostic(location: &str, reason: &'static str, error: Error) -> CompileDiagnostic {
    CompileDiagnostic {
        location: location.to_owned(),
        reason,
        error,
    }
}

fn from_semantic(error: SceneSemanticError) -> CompileDiagnostic {
    match error {
        SceneSemanticError::InvalidGraph { location, reason }
        | SceneSemanticError::InvalidControl { location, reason } => diagnostic(
            &location,
            reason,
            Error::Malformed(MalformedReason::InvalidConfiguration),
        ),
        SceneSemanticError::ResourceOverflow(reason) => {
            diagnostic("$", reason, Error::SizeOverflow)
        }
        SceneSemanticError::ResourceLimitExceeded(reason) => {
            diagnostic("$", reason, Error::BudgetExceeded(BudgetKind::WorkUnits))
        }
        _ => diagnostic(
            "$",
            "scene is not valid draft-v1",
            Error::Malformed(MalformedReason::InvalidConfiguration),
        ),
    }
}

/// One node in stable topological position.
#[derive(Clone, Debug, PartialEq)]
pub struct CompiledNode {
    pub id: String,
    pub kind: &'static str,
    pub op: NodeOp,
    /// Positions (in compiled order) of the slot 0 and slot 1 inputs.
    pub inputs: [Option<usize>; 2],
    key: u64,
}

impl CompiledNode {
    /// Identity of this node's parameters and its (ordered) upstream subgraph.
    #[must_use]
    pub const fn structural_key(&self) -> u64 {
        self.key
    }
}

/// Checked pre-execution cost of a program on one grid.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CostEstimate {
    pub cells: u64,
    /// Output frames, trail history and reaction-node state; checked against
    /// `Budget::max_frame_bytes`.
    pub frame_bytes: u64,
    pub history_frames: u64,
    /// Worst-case reaction-node interaction state, included in `frame_bytes`.
    pub reaction_bytes: u64,
    pub particles: u64,
    pub decoders: u64,
    pub work_units: u64,
}

/// A fit failure plus a cheaper-preset warning when a smaller grid would fit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FitFailure {
    pub error: Error,
    /// Largest tested percentage (of both dimensions) of the requested grid that fits.
    pub cheaper_grid_percent: Option<u8>,
}

/// Values the cache identity depends on besides the graph itself.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CacheContext {
    pub grid: GridSize,
    pub source_generation: u64,
    pub font_fingerprint: u64,
    pub timeline_epoch: u64,
}

/// Immutable executable plan. Holds no frames, handles, or file paths it may open.
#[derive(Clone, Debug, PartialEq)]
pub struct SceneProgram {
    nodes: Vec<CompiledNode>,
    output: usize,
    seed: u32,
    structure_key: u64,
}

const CELL_BYTES: u64 = std::mem::size_of::<CharCell>() as u64;

impl SceneProgram {
    /// Node ids in the stable compiled order.
    #[must_use]
    pub fn order(&self) -> Vec<&str> {
        self.nodes.iter().map(|node| node.id.as_str()).collect()
    }

    #[must_use]
    pub fn nodes(&self) -> &[CompiledNode] {
        &self.nodes
    }

    #[must_use]
    pub const fn output_index(&self) -> usize {
        self.output
    }

    #[must_use]
    pub const fn seed(&self) -> u32 {
        self.seed
    }

    /// Identity of the explicit order, parameters and seed, independent of the grid.
    #[must_use]
    pub const fn structure_key(&self) -> u64 {
        self.structure_key
    }

    /// Cache key for the whole program under `context`.
    #[must_use]
    pub fn cache_key(&self, context: &CacheContext) -> u64 {
        self.node_cache_key(self.output, context)
    }

    /// Cache key for one node under `context`.
    #[must_use]
    pub fn node_cache_key(&self, index: usize, context: &CacheContext) -> u64 {
        let mut hash = Fnv::new();
        hash.u64(self.nodes[index].key);
        hash.u32(self.seed);
        hash.u32(context.grid.columns());
        hash.u32(context.grid.rows());
        hash.u64(context.source_generation);
        hash.u64(context.font_fingerprint);
        hash.u64(context.timeline_epoch);
        hash.finish()
    }

    /// Last node position that consumes each node, used to release intermediates early.
    pub(crate) fn last_use(&self) -> Vec<usize> {
        let mut last: Vec<usize> = (0..self.nodes.len()).collect();
        for (position, node) in self.nodes.iter().enumerate() {
            for input in node.inputs.iter().flatten() {
                last[*input] = last[*input].max(position);
            }
        }
        last[self.output] = usize::MAX;
        last
    }

    /// Checked cost estimate; performs no allocation proportional to the grid.
    pub fn estimate(&self, grid: GridSize) -> Result<CostEstimate, Error> {
        if grid.is_empty() {
            return Err(Error::Malformed(MalformedReason::EmptyDimensions));
        }
        if grid.columns() > MAX_GRID_DIMENSION
            || grid.rows() > MAX_GRID_DIMENSION
            || grid.cell_count() > MAX_GRID_CELLS
        {
            return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
        }
        let cells = grid.cell_count();
        let mut particles = 0_u64;
        let mut decoders = 0_u64;
        let mut history = 0_u64;
        let mut reaction_bytes = 0_u64;
        for node in &self.nodes {
            match &node.op {
                NodeOp::GeneratorSource { kind } => {
                    particles = particles
                        .checked_add(match *kind {
                            "starfield" => u64::from(MAX_PARTICLES).min(cells),
                            "matrix-rain" => cells,
                            _ => 0,
                        })
                        .ok_or(Error::SizeOverflow)?;
                }
                NodeOp::RasterSource { .. } => decoders += 1,
                NodeOp::Trails { .. } => history += 1,
                NodeOp::Reaction { config, .. } => {
                    reaction_bytes = cells
                        .checked_mul(config.state_bytes_per_cell())
                        .and_then(|bytes| bytes.checked_add(config.state_fixed_bytes()))
                        .and_then(|bytes| bytes.checked_add(reaction_bytes))
                        .ok_or(Error::SizeOverflow)?;
                }
                _ => {}
            }
        }
        let nodes = u64::try_from(self.nodes.len()).map_err(|_| Error::SizeOverflow)?;
        let frames = nodes.checked_add(history).ok_or(Error::SizeOverflow)?;
        let frame_bytes = cells
            .checked_mul(CELL_BYTES)
            .and_then(|bytes| bytes.checked_mul(frames))
            .and_then(|bytes| bytes.checked_add(reaction_bytes))
            .ok_or(Error::SizeOverflow)?;
        let work_units = cells
            .checked_mul(nodes)
            .and_then(|work| work.checked_add(particles))
            .ok_or(Error::SizeOverflow)?;
        Ok(CostEstimate {
            cells,
            frame_bytes,
            history_frames: history,
            reaction_bytes,
            particles,
            decoders,
            work_units,
        })
    }

    /// Checks the estimate for `grid` against `budget` before any execution allocation.
    pub fn fit(&self, grid: GridSize, budget: &Budget) -> Result<CostEstimate, FitFailure> {
        let check = |grid: GridSize| -> Result<CostEstimate, Error> {
            let estimate = self.estimate(grid)?;
            if estimate.frame_bytes > budget.max_frame_bytes() {
                return Err(Error::BudgetExceeded(BudgetKind::FrameBytes));
            }
            if estimate.work_units > budget.max_work_units() {
                return Err(Error::BudgetExceeded(BudgetKind::WorkUnits));
            }
            Ok(estimate)
        };
        check(grid).map_err(|error| {
            let cheaper_grid_percent = matches!(error, Error::BudgetExceeded(_))
                .then(|| {
                    (10..100_u8).rev().step_by(10).find(|percent| {
                        let scale = |value: u32| {
                            u32::try_from(u64::from(value) * u64::from(*percent) / 100)
                                .unwrap_or(0)
                                .max(1)
                        };
                        check(GridSize::new(scale(grid.columns()), scale(grid.rows()))).is_ok()
                    })
                })
                .flatten();
            FitFailure {
                error,
                cheaper_grid_percent,
            }
        })
    }
}

/// Compiles `scene`, reporting a located diagnostic on rejection.
pub fn compile_scene_diagnosed(
    scene: SceneDocument,
    budget: &Budget,
) -> Result<SceneProgram, CompileDiagnostic> {
    // Bounds first: nothing below allocates for an oversized candidate.
    if scene.nodes.is_empty() || scene.nodes.len() > MAX_SCENE_NODES {
        return Err(diagnostic(
            "$.nodes",
            "node count must be within 1..=128",
            Error::Malformed(MalformedReason::InvalidConfiguration),
        ));
    }
    if scene.edges.len() > MAX_SCENE_EDGES {
        return Err(diagnostic(
            "$.edges",
            "edge count must be within 0..=256",
            Error::Malformed(MalformedReason::InvalidConfiguration),
        ));
    }
    // Aggregate fit for the smallest possible grid; the real grid is re-checked by `fit`.
    let nodes = u64::try_from(scene.nodes.len()).unwrap_or(u64::MAX);
    if nodes > budget.max_work_units() {
        return Err(diagnostic(
            "$.nodes",
            "graph does not fit the aggregate work budget",
            Error::BudgetExceeded(BudgetKind::WorkUnits),
        ));
    }
    if nodes.saturating_mul(CELL_BYTES) > budget.max_frame_bytes() {
        return Err(diagnostic(
            "$.nodes",
            "graph does not fit the aggregate frame-byte budget",
            Error::BudgetExceeded(BudgetKind::FrameBytes),
        ));
    }
    let order = validate_graph(&scene).map_err(from_semantic)?;
    let position: std::collections::BTreeMap<&str, usize> = order
        .iter()
        .enumerate()
        .map(|(index, id)| (id.as_str(), index))
        .collect();

    let mut program_key: Option<u64> = None;
    let mut compiled: Vec<CompiledNode> = Vec::new();
    compiled
        .try_reserve_exact(order.len())
        .map_err(|_| diagnostic("$.nodes", "allocation failed", Error::AllocationFailed))?;
    for id in &order {
        let node = scene_node(&scene, id).ok_or_else(|| {
            diagnostic(
                "$.nodes",
                "ordered node is missing",
                Error::Malformed(MalformedReason::InvalidConfiguration),
            )
        })?;
        let index = scene
            .nodes
            .iter()
            .position(|candidate| node_id(candidate) == id.as_str())
            .unwrap_or(0);
        let op = op_for(scene.seed, node).map_err(|error| {
            diagnostic(
                &format!("$.nodes[{index}].params"),
                "node parameters are not valid",
                error,
            )
        })?;
        let mut inputs = [None, None];
        for edge in scene.edges.iter().filter(|edge| edge.to == *id) {
            // Slots were validated by `validate_graph`.
            inputs[usize::from(edge.slot)] = position.get(edge.from.as_str()).copied();
        }
        let mut hash = Fnv::new();
        hash.str(node.kind_name());
        hash.str(&params_text(node));
        if is_program_node(node) {
            // A program node's params only name programs; its output is a function of the
            // compiled sections and the pinned math tables, so both are part of its identity.
            hash.u64(*program_key.get_or_insert_with(|| program_sections_key(&scene)));
        }
        for input in inputs {
            match input {
                Some(source) => {
                    hash.u32(1);
                    hash.u64(compiled[source].key);
                }
                None => hash.u32(0),
            }
        }
        compiled.push(CompiledNode {
            id: id.clone(),
            kind: node.kind_name(),
            op,
            inputs,
            key: hash.finish(),
        });
    }
    let output = position[scene.output.as_str()];
    let mut structure = Fnv::new();
    structure.str(&scene.scene_version);
    structure.u32(scene.seed);
    structure.u64(compiled[output].key);
    Ok(SceneProgram {
        nodes: compiled,
        output,
        seed: scene.seed,
        structure_key: structure.finish(),
    })
}

/// Scene 1.4 node kinds whose output is defined by the compiled program sections (SDK-002).
fn is_program_node(node: &ascii_package::SceneNode) -> bool {
    matches!(
        node,
        ascii_package::SceneNode::ProgramField { .. }
            | ascii_package::SceneNode::ParticleSystem { .. }
            | ascii_package::SceneNode::OverlayLayout { .. }
    )
}

/// Identity of everything a program node's output depends on beyond its params: the declared
/// parameters, the style tables, the programs and the IR version 1 table fingerprint, so an
/// edited program or a table change can never reuse a cached frame. The `authoring` section is
/// metadata and is left out.
fn program_sections_key(scene: &Scene) -> u64 {
    let mut hash = Fnv::new();
    hash.u64(ascii_program::fixed::TABLES_FINGERPRINT);
    if let Some(program) = scene.program.as_deref() {
        hash.u32(1);
        hash.str(&format!("{:?}", program.params));
        hash.str(&format!("{:?}", program.style));
        hash.str(&format!("{:?}", program.programs));
    } else {
        hash.u32(0);
    }
    hash.finish()
}

/// Compiles a draft-v1 scene document under an explicit budget.
pub fn compile_scene(scene: SceneDocument, budget: &Budget) -> Result<SceneProgram, Error> {
    compile_scene_diagnosed(scene, budget).map_err(Error::from)
}

/// As [`compile_scene`], also requiring every control to name an approved portable setting.
pub fn compile_scene_with_registry(
    scene: SceneDocument,
    budget: &Budget,
    registry: &Registry,
) -> Result<SceneProgram, CompileDiagnostic> {
    let mut ids = BTreeSet::new();
    for (index, control) in scene.controls.iter().enumerate() {
        let location = format!("$.controls[{index}]");
        let invalid = Error::Malformed(MalformedReason::InvalidConfiguration);
        if !ids.insert(control.id.clone()) {
            return Err(diagnostic(&location, "control IDs must be unique", invalid));
        }
        match registry.get_str(&control.setting) {
            Some(descriptor) if descriptor.scope() == SettingScope::P => {}
            Some(_) => {
                return Err(diagnostic(
                    &location,
                    "control setting is not portable",
                    invalid,
                ));
            }
            None => {
                return Err(diagnostic(
                    &location,
                    "control setting has no CFG descriptor",
                    invalid,
                ));
            }
        }
    }
    compile_scene_diagnosed(scene, budget)
}
