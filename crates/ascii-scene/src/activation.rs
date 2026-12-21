//! Activation boundary between the shared draft-v1 scene registry and the first-party
//! procedural generators (SCN-002..SCN-005).
//!
//! The package crate owns the schema and registry. This module never defines a second schema:
//! it runs the shared validator and graph checks first (rejecting missing or unknown parameters,
//! out-of-range values, unknown kinds and invalid arity) and only then converts the already
//! validated, typed node parameters into generator-local configurations. Generator constructors
//! re-validate every bound, so a drifting registry cannot yield an unbounded configuration.

use std::fmt;

use ascii_package::{Scene, SceneNode, SceneSemanticError, validate_graph, validate_scene};

use crate::{
    Error, EventHorizonConfig, EventHorizonV2Config, MatrixRainConfig, NoiseFieldConfig,
    StarfieldConfig, WaveFieldConfig,
};

/// Typed generator configuration extracted from one validated registry node.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ProceduralNodeConfig {
    /// A `matrix-rain` node.
    MatrixRain(MatrixRainConfig),
    /// A `starfield` node.
    Starfield(StarfieldConfig),
    /// A `waves` node.
    Waves(WaveFieldConfig),
    /// A `noise-field` node. Terrain-only controls are never part of the portable node.
    NoiseField(NoiseFieldConfig),
    /// A scene 1.1 `event-horizon` extension node (feature `scene-event-horizon-v1`).
    EventHorizon(EventHorizonConfig),
    /// A scene 1.2 `event-horizon-v2` extension node (feature `scene-event-horizon-v2`).
    EventHorizonV2(EventHorizonV2Config),
}

/// A registry-validated procedural source node ready for generator activation.
#[derive(Clone, Debug, PartialEq)]
pub struct ActivatedNode {
    /// Stable node identifier from the document (the seed-derivation input).
    pub node_id: String,
    /// Scene document seed.
    pub seed: u32,
    /// Typed, bounds-checked configuration.
    pub config: ProceduralNodeConfig,
}

/// Why a scene node could not be activated.
#[derive(Debug, PartialEq)]
pub enum ActivationError {
    /// The shared package validator rejected the document (schema, registry, bounds, size).
    Package(ascii_package::Error),
    /// The shared graph validator rejected edges, arity or the output reference.
    Graph(SceneSemanticError),
    /// No node with the requested identifier exists.
    UnknownNode,
    /// The node exists but has no generator activation path (effects, media sources, ...).
    NotProcedural(&'static str),
    /// The generator constructor refused the values (defence in depth).
    Config(Error),
    /// The program verifier rejected a scene 1.4 program at activation (SDK-002).
    Program(ascii_program::SceneVerifyError),
    /// The scene's program layers exceed the work or memory budget at this grid (SDK-002).
    Preflight(ascii_program::PreflightError),
    /// The scene's style tables do not bind to its layer tree (SDK-003..SDK-005).
    Style(crate::style::StyleError),
}

impl fmt::Display for ActivationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Package(error) => write!(formatter, "scene document rejected: {error}"),
            Self::Graph(error) => write!(formatter, "scene graph rejected: {error}"),
            Self::UnknownNode => formatter.write_str("scene has no node with that identifier"),
            Self::NotProcedural(kind) => {
                write!(
                    formatter,
                    "node kind {kind} has no generator activation path"
                )
            }
            Self::Config(error) => write!(formatter, "generator configuration rejected: {error:?}"),
            Self::Program(error) => write!(formatter, "scene program rejected: {error}"),
            Self::Preflight(error) => write!(formatter, "scene program over budget: {error}"),
            Self::Style(error) => write!(formatter, "scene style rejected: {error}"),
        }
    }
}

impl std::error::Error for ActivationError {}

/// Validates `scene_bytes` through the shared registry, then extracts `node_id`.
///
/// Nothing is allocated for simulation here; the result is a small value type.
pub fn activate_procedural_node(
    scene_bytes: &[u8],
    node_id: &str,
) -> Result<ActivatedNode, ActivationError> {
    let scene = validate_scene(scene_bytes).map_err(ActivationError::Package)?;
    activate_from_scene(&scene, node_id)
}

/// Activates `node_id` from an already deserialized scene, re-running graph and arity checks.
pub fn activate_from_scene(scene: &Scene, node_id: &str) -> Result<ActivatedNode, ActivationError> {
    validate_graph(scene).map_err(ActivationError::Graph)?;
    let node = scene
        .nodes
        .iter()
        .find(|node| crate::nodes::node_id(node) == node_id)
        .ok_or(ActivationError::UnknownNode)?;
    let config =
        procedural_config(node)?.ok_or_else(|| ActivationError::NotProcedural(node.kind_name()))?;
    Ok(ActivatedNode {
        node_id: node_id.to_owned(),
        seed: scene.seed,
        config,
    })
}

/// Converts one registry-validated node into its procedural generator configuration; other node
/// kinds return `None`. Shared by activation and the bundled graph source adapters.
pub(crate) fn procedural_config(
    node: &SceneNode,
) -> Result<Option<ProceduralNodeConfig>, ActivationError> {
    Ok(Some(match node {
        SceneNode::MatrixRain { params, .. } => ProceduralNodeConfig::MatrixRain(
            MatrixRainConfig::from_hex_rgba(
                narrow(params.density),
                narrow(params.speed),
                u16::try_from(params.trail_cells).map_err(|_| invalid())?,
                &params.color,
            )
            .map_err(ActivationError::Config)?,
        ),
        SceneNode::Starfield { params, .. } => ProceduralNodeConfig::Starfield(
            StarfieldConfig::from_hex_rgba(
                params.count,
                narrow(params.speed),
                narrow(params.depth),
                &params.color,
            )
            .map_err(ActivationError::Config)?,
        ),
        SceneNode::Waves { params, .. } => ProceduralNodeConfig::Waves(
            WaveFieldConfig::from_hex_rgba(
                narrow(params.amplitude),
                narrow(params.frequency),
                narrow(params.speed),
                &params.color,
            )
            .map_err(ActivationError::Config)?,
        ),
        SceneNode::NoiseField { params, .. } => ProceduralNodeConfig::NoiseField(
            NoiseFieldConfig::from_hex_rgba(
                narrow(params.scale),
                narrow(params.speed),
                &params.color,
            )
            .map_err(ActivationError::Config)?,
        ),
        SceneNode::EventHorizon { params, .. } => ProceduralNodeConfig::EventHorizon(
            EventHorizonConfig::from_portable(
                params.speed,
                params.inclination,
                params.roll,
                params.horizon,
                params.disk_extent,
                params.brightness,
                params.stars,
                params.twinkle,
                &params.core_color,
                &params.rim_color,
            )
            .map_err(ActivationError::Config)?,
        ),
        SceneNode::EventHorizonV2 { params, .. } => {
            let spin = match params.spin {
                ascii_package::EventHorizonSpin::Counterclockwise => "counterclockwise",
                ascii_package::EventHorizonSpin::Clockwise => "clockwise",
            };
            let quality = match params.quality {
                ascii_package::EventHorizonQuality::Low => "low",
                ascii_package::EventHorizonQuality::Standard => "standard",
                ascii_package::EventHorizonQuality::High => "high",
            };
            ProceduralNodeConfig::EventHorizonV2(
                EventHorizonV2Config::from_portable(
                    params.speed,
                    params.inclination,
                    params.roll,
                    spin,
                    params.horizon,
                    params.disk_inner,
                    params.disk_outer,
                    params.temperature,
                    params.beaming,
                    params.exposure,
                    params.stars,
                    params.twinkle,
                    quality,
                )
                .map_err(ActivationError::Config)?,
            )
        }
        _ => return Ok(None),
    }))
}

fn invalid() -> ActivationError {
    ActivationError::Config(Error::Malformed(
        ascii_core::MalformedReason::InvalidConfiguration,
    ))
}

/// Narrows a schema-bounded finite `f64` to the generator's `f32`; non-finite values are left
/// non-finite so the generator constructor rejects them.
fn narrow(value: f64) -> f32 {
    value as f32
}

/// How to activate a scene 1.4 program node (SDK-002).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProgramActivationOptions {
    /// The activation grid every field layer of the scene evaluates over.
    pub dimensions: crate::SceneDimensions,
    /// Whether the package was granted the pointer capability. Programs that read the pointer
    /// are rejected without it.
    pub pointer: bool,
    /// The runtime's catch-up limit, the preflight's steps-per-frame factor.
    pub max_catch_up_steps: u8,
}

impl ProgramActivationOptions {
    /// Options for `dimensions` at the runtime's maximum catch-up limit, without the pointer.
    #[must_use]
    pub const fn new(dimensions: crate::SceneDimensions) -> Self {
        Self {
            dimensions,
            pointer: false,
            max_catch_up_steps: crate::MAX_CATCH_UP_STEPS,
        }
    }

    #[must_use]
    pub const fn with_pointer(mut self, pointer: bool) -> Self {
        self.pointer = pointer;
        self
    }
}

const _: () = assert!(crate::MAX_CATCH_UP_STEPS == ascii_program::limits::PREFLIGHT_CATCH_UP_STEPS);

/// The verified programs of one activated program node.
#[derive(Clone, Debug)]
pub enum ProgramLayer {
    /// A `program-field` node.
    Field(ascii_program::VerifiedProgram),
    /// A `particle-system` node.
    Particles(crate::ParticleSystemPrograms),
}

/// A program node that passed re-verification and the scene-level preflight at this grid.
/// Nothing is allocated for simulation until a generator is built and prepared.
#[derive(Clone, Debug)]
pub struct ActivatedProgramNode {
    /// Stable node identifier from the document (the seed-derivation input).
    pub node_id: String,
    /// Scene document seed.
    pub seed: u32,
    /// The node's verified programs.
    pub layer: ProgramLayer,
    /// Exact worst-case cost of all the scene's program layers at the activation grid.
    pub scene_cost: ascii_program::ProgramCost,
    uniforms: Box<ascii_program::Uniforms>,
    params: Vec<ascii_program::ParamDecl>,
}

impl ActivatedProgramNode {
    /// The layer's uniform block: parameter defaults and resolvable custom property initials.
    #[must_use]
    pub fn uniforms(&self) -> &ascii_program::Uniforms {
        &self.uniforms
    }

    /// Overrides an author parameter after checking its declared type and bounds.
    ///
    /// # Errors
    /// An undeclared parameter, a wrong type or an out-of-range value.
    pub fn set_param(
        &mut self,
        id: &str,
        value: ascii_program::ParamValue,
    ) -> Result<(), ascii_program::UniformError> {
        self.uniforms.set_param_value(&self.params, id, value)
    }

    /// Sets a computed custom property (style evaluation is SDK-003).
    pub fn set_var(&mut self, slot: usize, value: ascii_program::vm::Reg) {
        self.uniforms.set_var(slot, value);
    }

    /// Builds the field generator of a `program-field` node.
    ///
    /// # Errors
    /// The node is a particle system.
    pub fn field_generator<'a>(
        &'a self,
        glyph_table: &'a ascii_convert::GlyphTable,
    ) -> Result<crate::ProgramFieldGenerator<'a>, Error> {
        let ProgramLayer::Field(program) = &self.layer else {
            return Err(Error::Malformed(
                ascii_core::MalformedReason::InvalidConfiguration,
            ));
        };
        crate::ProgramFieldGenerator::new(
            &self.node_id,
            glyph_table,
            program.clone(),
            self.uniforms.clone(),
        )
    }

    /// Builds the particle generator of a `particle-system` node.
    ///
    /// # Errors
    /// The node is a field.
    pub fn particle_generator<'a>(
        &'a self,
        glyph_table: &'a ascii_convert::GlyphTable,
    ) -> Result<crate::ParticleSystemGenerator<'a>, Error> {
        let ProgramLayer::Particles(programs) = &self.layer else {
            return Err(Error::Malformed(
                ascii_core::MalformedReason::InvalidConfiguration,
            ));
        };
        crate::ParticleSystemGenerator::new(
            &self.node_id,
            glyph_table,
            programs.clone(),
            self.uniforms.clone(),
        )
    }
}

/// Activates a scene 1.4 `program-field` or `particle-system` node: re-runs the graph checks,
/// re-verifies every program of the scene with the granted capabilities (defence in depth) and
/// preflights all program layers at the activation grid, before anything is allocated.
///
/// # Errors
/// Graph errors, an unknown or non-program node, a verifier rejection or an over-budget scene.
pub fn activate_program_from_scene(
    scene: &Scene,
    node_id: &str,
    options: &ProgramActivationOptions,
) -> Result<ActivatedProgramNode, ActivationError> {
    validate_graph(scene).map_err(ActivationError::Graph)?;
    let index = scene
        .nodes
        .iter()
        .position(|node| crate::nodes::node_id(node) == node_id)
        .ok_or(ActivationError::UnknownNode)?;
    let node = &scene.nodes[index];
    if !matches!(
        node,
        SceneNode::ProgramField { .. } | SceneNode::ParticleSystem { .. }
    ) {
        return Err(ActivationError::NotProcedural(node.kind_name()));
    }
    let program = scene
        .program
        .as_deref()
        .ok_or(ActivationError::NotProcedural(node.kind_name()))?;
    let nodes: Vec<ascii_program::NodeRef<'_>> = scene
        .nodes
        .iter()
        .map(|node| ascii_program::NodeRef {
            id: crate::nodes::node_id(node),
            binding: match node {
                SceneNode::ProgramField { params, .. } => {
                    ascii_program::NodeBinding::ProgramField(params)
                }
                SceneNode::ParticleSystem { params, .. } => {
                    ascii_program::NodeBinding::ParticleSystem(params)
                }
                SceneNode::OverlayLayout { params, .. } => {
                    ascii_program::NodeBinding::OverlayLayout(params)
                }
                _ => ascii_program::NodeBinding::Builtin,
            },
        })
        .collect();
    let verified = ascii_program::verify_scene(program, &nodes, options.pointer)
        .map_err(ActivationError::Program)?;
    let cells = options.dimensions.cell_count() as u64;
    let scene_cost = verified
        .preflight(|_| cells, options.max_catch_up_steps)
        .map_err(ActivationError::Preflight)?;
    let layer = match verified
        .into_layers()
        .into_iter()
        .find(|layer| layer.node() == index)
    {
        Some(ascii_program::VerifiedLayer::Field { program, .. }) => ProgramLayer::Field(program),
        Some(ascii_program::VerifiedLayer::Particles {
            spawn,
            update,
            draw,
            capacity,
            emit_per_step_max,
            active_param,
            ..
        }) => ProgramLayer::Particles(crate::ParticleSystemPrograms {
            spawn,
            update,
            draw,
            capacity,
            emit_per_step_max,
            active_param,
        }),
        None => return Err(ActivationError::NotProcedural(node.kind_name())),
    };
    let mut uniforms = ascii_program::Uniforms::new(0, 1);
    uniforms.load_defaults(program);
    Ok(ActivatedProgramNode {
        node_id: node_id.to_owned(),
        seed: scene.seed,
        layer,
        scene_cost,
        uniforms,
        params: program.params().to_vec(),
    })
}

/// The style tree of a scene: every node a top-level layer in document order, and the widgets
/// of every `overlay-layout` node under it (SDK-005). Element indices of the overlay widgets are
/// [`crate::style::StyleTree::find_widget`] lookups.
///
/// # Errors
///
/// Duplicate ids (the package validator rejects them first).
pub fn scene_style_tree(
    scene: &Scene,
) -> Result<crate::style::StyleTree, crate::style::StyleError> {
    let mut tree = crate::style::StyleTree::new();
    let invalid = || crate::style::StyleError::UnknownTarget { rule: 0 };
    for node in &scene.nodes {
        let id = ascii_program::Ident::new(crate::nodes::node_id(node)).ok_or_else(invalid)?;
        let layer = tree.add_layer(id, None)?;
        if let SceneNode::OverlayLayout { params, .. } = node {
            let mut elements: Vec<usize> = Vec::with_capacity(params.widgets.len());
            for widget in &params.widgets {
                let parent = widget
                    .parent
                    .and_then(|parent| elements.get(usize::from(parent)).copied());
                elements.push(tree.add_widget(layer, widget.id.clone(), parent)?);
            }
        }
    }
    Ok(tree)
}

/// A scene 1.4 `overlay-layout` node bound to the scene's style tables.
#[derive(Clone, Debug)]
pub struct ActivatedOverlayNode {
    /// Stable node identifier from the document.
    pub node_id: String,
    /// The node's widget tree (validated by the canonical decoder).
    pub params: ascii_program::OverlayLayoutParams,
    /// The style engine over the whole scene's layer tree, parameters at their defaults.
    pub engine: crate::style::StyleEngine,
    /// The overlay layer's element index in the engine's tree.
    pub overlay: usize,
}

impl ActivatedOverlayNode {
    /// Builds the node's generator.
    ///
    /// # Errors
    ///
    /// See [`crate::OverlayLayoutGenerator::new`].
    pub fn generator<'a>(
        &'a self,
        glyph_table: &'a ascii_convert::GlyphTable,
        clock: crate::OverlayClock,
    ) -> Result<crate::OverlayLayoutGenerator<'a>, Error> {
        crate::OverlayLayoutGenerator::new(
            glyph_table,
            &self.node_id,
            self.params.clone(),
            self.engine.clone(),
            self.overlay,
            clock,
        )
    }
}

/// Activates a scene 1.4 `overlay-layout` node: re-runs the graph checks, builds the scene's
/// style tree and binds the scene's style tables (if any) to it.
///
/// # Errors
///
/// Graph errors, an unknown or non-overlay node, or style tables that do not bind.
pub fn activate_overlay_from_scene(
    scene: &Scene,
    node_id: &str,
) -> Result<ActivatedOverlayNode, ActivationError> {
    validate_graph(scene).map_err(ActivationError::Graph)?;
    let node = crate::nodes::scene_node(scene, node_id).ok_or(ActivationError::UnknownNode)?;
    let SceneNode::OverlayLayout { params, .. } = node else {
        return Err(ActivationError::NotProcedural(node.kind_name()));
    };
    let tree = scene_style_tree(scene).map_err(ActivationError::Style)?;
    let overlay = tree
        .find_layer(&ascii_program::Ident::new(node_id).ok_or(ActivationError::UnknownNode)?)
        .ok_or(ActivationError::UnknownNode)?;
    let (tables, params_decls) = match scene.program.as_deref() {
        Some(program) => (
            program.style.clone().unwrap_or_default(),
            program.params().to_vec(),
        ),
        None => (ascii_program::style::StyleTables::default(), Vec::new()),
    };
    let engine = crate::style::StyleEngine::new(tables, &params_decls, tree)
        .map_err(ActivationError::Style)?;
    Ok(ActivatedOverlayNode {
        node_id: node_id.to_owned(),
        params: params.clone(),
        engine,
        overlay,
    })
}
