//! Whole-scene playback of a validated scene 1.4 document (SDK-009).
//!
//! A [`ScenePlayer`] runs every node of one scene document on one grid, the way a host shows it:
//!
//! - `program-field` and `particle-system` nodes are activated with
//!   [`crate::activate_program_from_scene`] (graph checks, re-verification of every program with
//!   the granted capabilities and the scene-level preflight at this grid), parameter overrides are
//!   applied to their uniform blocks, and each runs in its own bounded [`SceneRuntime`];
//! - `overlay-layout` nodes are activated with [`crate::activate_overlay_from_scene`] and run
//!   their style engine, layout and clocks in their own runtime;
//! - every other generator node (`starfield`, `noise-field`, ...) runs through
//!   [`BundledSources`];
//! - `composite` and effect nodes run in the [`SceneExecutor`] over those frames.
//!
//! The style tables of the scene are evaluated by one scene-wide [`StyleEngine`] at the grid's
//! [`ViewportMetrics`] on the fixed-step scene clock. The computed custom properties of every
//! program layer are loaded into its uniform block (the `ld.var` slots) with
//! [`ascii_program::vm::computed_register`], so media and container queries, `@keyframes` and
//! transitions on custom properties reach the programs exactly as the compiler linked them.
//! `<length>` properties (physical pixels after style evaluation) are converted to the layer's
//! world units, so `css.length("--half-width")` with `--half-width: 50vw` is the visible half
//! width of the layer (SDK-011).
//!
//! Time is the fixed-step clock only: [`ScenePlayer::step`] advances every layer by exactly one
//! step (with an optional synthetic pointer sample) and [`ScenePlayer::render`] composes the
//! current frame. Given the document, glyph table, grid, viewport, parameters and pointer track,
//! every frame is exact on every machine. Nothing reads the wall clock, files or the network.

use ascii_convert::GlyphTable;
use ascii_core::{Budget, CancellationToken, Error, FrameMetadata, GlyphTableId, MalformedReason};
use ascii_package::{Scene, SceneNode};
use ascii_program::ParamValue;

use crate::activation::{
    ActivationError, ProgramActivationOptions, ProgramLayer, activate_overlay_from_scene,
    activate_program_from_scene, scene_style_tree,
};
use crate::bundled_sources::{BundledSources, char_frame};
use crate::executor::{ExecutionContext, FrameSourceProvider, SceneExecutor, SourceRequest};
use crate::graph::{CacheContext, compile_scene};
use crate::nodes::{CharFrame, node_id};
use crate::style::{CustomValue, SceneTime, StyleEngine, StyleEnv};
use crate::viewport::{MediaPreferences, ViewportMetrics};
use crate::{
    ApprovedSnapshots, NormalizedPoint, OverlayClock, OverlayLayoutGenerator,
    ParticleSystemGenerator, ProgramFieldGenerator, SceneDimensions, SceneParameters,
    SceneResourceBudget, SceneRuntime, SnapshotCandidates, SnapshotCapabilities,
};

/// Fixed simulation rate of the player (the runtime default).
pub const PLAYER_HZ: u16 = 60;

/// How to play a scene.
#[derive(Clone, Debug, PartialEq)]
pub struct PlayerOptions {
    /// The grid every layer renders, with the physical viewport it fills when one is attached.
    pub dimensions: SceneDimensions,
    /// Whether the scene was granted the pointer capability (programs reading the pointer are
    /// rejected without it, and pointer samples are dropped).
    pub pointer: bool,
    /// Reduced motion and contrast, for style evaluation.
    pub preferences: MediaPreferences,
    /// Author parameter overrides by id, validated against the declared type and bounds.
    pub params: Vec<(String, ParamValue)>,
}

impl PlayerOptions {
    /// Options for `dimensions` with no pointer, default preferences and default parameters.
    #[must_use]
    pub const fn new(dimensions: SceneDimensions) -> Self {
        Self {
            dimensions,
            pointer: false,
            preferences: MediaPreferences {
                reduced_motion: false,
                contrast: crate::viewport::ContrastPreference::NoPreference,
            },
            params: Vec::new(),
        }
    }
}

/// Why a scene cannot be played.
#[derive(Debug, PartialEq)]
pub enum PlayerError {
    /// A node failed activation (graph, verifier, preflight or style binding).
    Activation(String, ActivationError),
    /// A parameter override names no declared parameter, has the wrong type or is out of range.
    Param(String),
    /// The engine refused the grid, budget or a generator.
    Engine(Error),
}

impl std::fmt::Display for PlayerError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Activation(node, error) => write!(formatter, "node `{node}`: {error}"),
            Self::Param(id) => write!(
                formatter,
                "parameter `{id}` is not declared, has another type or is out of range"
            ),
            Self::Engine(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for PlayerError {}

impl From<Error> for PlayerError {
    fn from(error: Error) -> Self {
        Self::Engine(error)
    }
}

enum Runtime<'a> {
    Field(Box<SceneRuntime<ProgramFieldGenerator<'a>>>),
    Particles(Box<SceneRuntime<ParticleSystemGenerator<'a>>>),
    Overlay(Box<SceneRuntime<OverlayLayoutGenerator<'a>>>),
}

struct Layer<'a> {
    node_id: &'a str,
    /// Style element of the layer in the scene-wide engine (program layers only).
    element: Option<usize>,
    runtime: Runtime<'a>,
}

/// Plays one validated scene on one grid. See the module documentation.
pub struct ScenePlayer<'a> {
    table: &'a GlyphTable,
    seed: u32,
    dimensions: SceneDimensions,
    executor: SceneExecutor,
    builtins: BundledSources<'a>,
    layers: Vec<Layer<'a>>,
    style: Option<SceneStyle>,
    pointer: bool,
    step: u64,
}

/// The scene-wide style engine that feeds program layers their computed custom properties.
struct SceneStyle {
    engine: StyleEngine,
    /// `(slot, property name, syntax)` of every declared custom property.
    properties: Vec<(
        usize,
        ascii_program::CustomName,
        ascii_program::style::Syntax,
    )>,
    /// Physical pixels per world unit of a program layer (its contain-centre frame), Q16.16:
    /// `<length>` custom properties reach programs in world units (`css.length`).
    world_unit_q16: i64,
}

/// Physical pixels per world unit of the program layers on `dimensions`, Q16.16 (at least 1).
fn world_unit_q16(dimensions: SceneDimensions, table: &GlyphTable) -> i64 {
    let layout = crate::viewport::Layout::for_table(dimensions, table);
    let unit = crate::PROGRAM_LAYER_LAYOUT.frame(&layout).unit_px();
    let scaled = (unit * 65_536.0).round();
    if scaled.is_finite() && scaled >= 1.0 {
        scaled.min(f64::from(i32::MAX)) as i64
    } else {
        1
    }
}

/// A computed `<length>` (physical pixels, Q16.16) in world units, Q16.16, rounded half away
/// from zero and saturated.
fn px_to_world(px_q16: i32, unit_q16: i64) -> i32 {
    let numerator = i128::from(px_q16) << 16;
    let denominator = i128::from(unit_q16.max(1));
    let half = denominator / 2;
    let rounded = if numerator >= 0 {
        (numerator + half) / denominator
    } else {
        (numerator - half) / denominator
    };
    rounded.clamp(i128::from(i32::MIN), i128::from(i32::MAX)) as i32
}

fn activation(node: &str) -> impl Fn(ActivationError) -> PlayerError + '_ {
    move |error| PlayerError::Activation(node.to_owned(), error)
}

/// The style-engine form of a program parameter value.
fn style_param(
    decl: &ascii_program::ParamDecl,
    value: &ParamValue,
) -> Option<crate::style::ParamValue> {
    use ascii_program::ParamKind;
    Some(match (&decl.kind, value) {
        (ParamKind::Number { .. }, ParamValue::Number(v)) => crate::style::ParamValue::Number(*v),
        (ParamKind::Int { .. }, ParamValue::Int(v)) => crate::style::ParamValue::Int(*v),
        (ParamKind::Bool { .. }, ParamValue::Bool(v)) => crate::style::ParamValue::Bool(*v),
        (ParamKind::Color { .. }, ParamValue::Color(rgba)) => {
            crate::style::ParamValue::Color(*rgba)
        }
        (ParamKind::Choice { options, .. }, ParamValue::Choice(index)) => {
            crate::style::ParamValue::Choice(options.get(usize::from(*index))?.clone())
        }
        _ => return None,
    })
}

impl<'a> ScenePlayer<'a> {
    /// Activates every node of `scene` at `options.dimensions` inside `budget`.
    ///
    /// # Errors
    /// A node that fails activation, an invalid parameter override, or a grid, budget or
    /// generator the engine refuses.
    pub fn new(
        scene: &'a Scene,
        table: &'a GlyphTable,
        options: &PlayerOptions,
        budget: &SceneResourceBudget,
    ) -> Result<Self, PlayerError> {
        let dimensions = options.dimensions;
        let decls: Vec<ascii_program::ParamDecl> = scene
            .program
            .as_deref()
            .map(|program| program.params().to_vec())
            .unwrap_or_default();
        let mut style_params = Vec::with_capacity(options.params.len());
        for (id, value) in &options.params {
            let converted = decls
                .iter()
                .find(|decl| decl.id.as_str() == id)
                .and_then(|decl| Some((decl.id.clone(), style_param(decl, value)?)))
                .ok_or_else(|| PlayerError::Param(id.clone()))?;
            style_params.push(converted);
        }
        let parameters = SceneParameters::new(
            scene.seed,
            1.0,
            crate::MAX_PARTICLES,
            PLAYER_HZ,
            !options.preferences.reduced_motion,
        )?;
        let program_options =
            ProgramActivationOptions::new(dimensions).with_pointer(options.pointer);
        let env = StyleEnv {
            metrics: ViewportMetrics::new(dimensions, (table.cell_width(), table.cell_height())),
            preferences: options.preferences,
        };
        let mut style = match scene.program.as_deref() {
            Some(program) if program.style.is_some() => {
                let tables = program.style.clone().unwrap_or_default();
                let properties = tables
                    .properties
                    .iter()
                    .enumerate()
                    .take(ascii_program::limits::MAX_CUSTOM_PROPERTIES)
                    .map(|(slot, property)| (slot, property.name.clone(), property.syntax))
                    .collect();
                let tree = scene_style_tree(scene).map_err(|error| {
                    PlayerError::Activation(String::new(), ActivationError::Style(error))
                })?;
                let mut engine = StyleEngine::new(tables, &decls, tree).map_err(|error| {
                    PlayerError::Activation(String::new(), ActivationError::Style(error))
                })?;
                for (id, value) in &style_params {
                    engine
                        .set_param(id, value.clone())
                        .map_err(|_| PlayerError::Param(id.to_string()))?;
                }
                engine.advance(SceneTime::new(0, PLAYER_HZ));
                engine.relayout(env);
                engine.take_output_dirty();
                Some(SceneStyle {
                    engine,
                    properties,
                    world_unit_q16: world_unit_q16(dimensions, table),
                })
            }
            _ => None,
        };

        let mut layers = Vec::new();
        for node in &scene.nodes {
            let id = node_id(node);
            let runtime = match node {
                SceneNode::ProgramField { .. } | SceneNode::ParticleSystem { .. } => {
                    let mut activated = activate_program_from_scene(scene, id, &program_options)
                        .map_err(activation(id))?;
                    for (param, value) in &options.params {
                        activated
                            .set_param(param, *value)
                            .map_err(|_| PlayerError::Param(param.clone()))?;
                    }
                    let element = style.as_ref().and_then(|style| {
                        style
                            .engine
                            .tree()
                            .find_layer(&ascii_program::Ident::new(id)?)
                    });
                    if let (Some(style), Some(element)) = (style.as_ref(), element) {
                        for (slot, value) in style.registers(element) {
                            activated.set_var(slot, value);
                        }
                    }
                    let uniforms = Box::new(activated.uniforms().clone());
                    let runtime = match activated.layer {
                        ProgramLayer::Field(program) => {
                            Runtime::Field(Box::new(SceneRuntime::try_new(
                                parameters,
                                dimensions,
                                ProgramFieldGenerator::new(id, table, program, uniforms)?,
                                budget,
                            )?))
                        }
                        ProgramLayer::Particles(programs) => {
                            Runtime::Particles(Box::new(SceneRuntime::try_new(
                                parameters,
                                dimensions,
                                ParticleSystemGenerator::new(id, table, programs, uniforms)?,
                                budget,
                            )?))
                        }
                    };
                    layers.push(Layer {
                        node_id: id,
                        element,
                        runtime,
                    });
                    continue;
                }
                SceneNode::OverlayLayout { .. } => {
                    let mut activated =
                        activate_overlay_from_scene(scene, id).map_err(activation(id))?;
                    for (param, value) in &style_params {
                        activated
                            .engine
                            .set_param(param, value.clone())
                            .map_err(|_| PlayerError::Param(param.to_string()))?;
                    }
                    let generator = OverlayLayoutGenerator::new(
                        table,
                        id,
                        activated.params,
                        activated.engine,
                        activated.overlay,
                        OverlayClock::default(),
                    )?
                    .with_preferences(options.preferences);
                    Runtime::Overlay(Box::new(SceneRuntime::try_new(
                        parameters, dimensions, generator, budget,
                    )?))
                }
                _ => continue,
            };
            layers.push(Layer {
                node_id: id,
                element: None,
                runtime,
            });
        }
        if let Some(style) = style.as_mut() {
            style.engine.take_output_dirty();
        }
        let mut builtins = BundledSources::generators_only(scene, table, budget.clone())?;
        builtins.set_viewport(dimensions.viewport());
        let graph_budget = Budget::new(u64::MAX >> 1, u64::MAX >> 1, u64::MAX >> 1);
        let program = compile_scene(scene.clone(), &graph_budget)?;
        Ok(Self {
            table,
            seed: scene.seed,
            dimensions,
            executor: SceneExecutor::new(program),
            builtins,
            layers,
            style,
            pointer: options.pointer,
            step: 0,
        })
    }

    /// Fixed steps run so far.
    #[must_use]
    pub const fn steps(&self) -> u64 {
        self.step
    }

    /// The grid the player renders.
    #[must_use]
    pub const fn dimensions(&self) -> SceneDimensions {
        self.dimensions
    }

    /// Advances every layer by one fixed step. `pointer` is the synthetic or host pointer
    /// sample for the step; it reaches programs only when the pointer capability was granted.
    ///
    /// # Errors
    /// A layer whose step fails (budget or allocation).
    pub fn step(&mut self, pointer: Option<NormalizedPoint>) -> Result<(), Error> {
        let next = self.step.checked_add(1).ok_or(Error::SizeOverflow)?;
        let capabilities = SnapshotCapabilities::new(self.pointer, false, false, false);
        let approved: ApprovedSnapshots<'static> = ApprovedSnapshots::filter(
            capabilities,
            SnapshotCandidates::new(pointer, None, None, None),
        );
        let snapshots = same_snapshots(approved);
        let restyled = match self.style.as_mut() {
            Some(style) => {
                style.engine.advance(SceneTime::new(next, PLAYER_HZ));
                style.engine.take_output_dirty()
            }
            None => false,
        };
        for layer in &mut self.layers {
            if restyled && let (Some(style), Some(element)) = (self.style.as_ref(), layer.element) {
                for (slot, value) in style.registers(element) {
                    match &mut layer.runtime {
                        Runtime::Field(runtime) => {
                            runtime.generator_mut().set_var(slot, value);
                        }
                        Runtime::Particles(runtime) => {
                            runtime.generator_mut().set_var(slot, value);
                        }
                        Runtime::Overlay(_) => {}
                    }
                }
            }
            match &mut layer.runtime {
                Runtime::Field(runtime) => {
                    runtime.advance_exact_steps_with(1, snapshots)?;
                    runtime.refresh();
                }
                Runtime::Particles(runtime) => {
                    runtime.advance_exact_steps_with(1, snapshots)?;
                    runtime.refresh();
                }
                Runtime::Overlay(runtime) => {
                    runtime.advance_exact_steps_with(1, snapshots)?;
                }
            }
        }
        self.step = next;
        Ok(())
    }

    /// Composes the frame at the current step.
    ///
    /// # Errors
    /// Over-budget grids, cancellation, or a layer that has no complete frame.
    pub fn render(
        &mut self,
        budget: &Budget,
        cancellation: &CancellationToken,
    ) -> Result<CharFrame, Error> {
        // The first millisecond at which the builtin sources' step count reaches `self.step`.
        let time_millis = self
            .step
            .checked_mul(1_000)
            .ok_or(Error::SizeOverflow)?
            .div_ceil(u64::from(PLAYER_HZ));
        let context = ExecutionContext {
            cache: CacheContext {
                grid: self.dimensions.grid_size(),
                source_generation: 0,
                font_fingerprint: u64::from_le_bytes(
                    self.table.fingerprint()[..8]
                        .try_into()
                        .map_err(|_| Error::SizeOverflow)?,
                ),
                timeline_epoch: 0,
            },
            time_millis,
            budget,
            cancellation,
        };
        let mut provider = Provider {
            table: self.table,
            layers: &self.layers,
            builtins: &mut self.builtins,
            step: self.step,
        };
        self.executor.execute(&context, &mut provider)
    }

    /// The scene seed.
    #[must_use]
    pub const fn seed(&self) -> u32 {
        self.seed
    }
}

/// A per-step snapshot source that returns the same approved samples for every step.
fn same_snapshots(
    approved: ApprovedSnapshots<'static>,
) -> impl for<'s> Fn(u64, &'s mut [crate::NormalizedButtonEvent]) -> ApprovedSnapshots<'s> + Copy {
    move |_, _| approved
}

impl SceneStyle {
    /// The `ld.var` registers of `element`'s computed custom properties.
    fn registers(&self, element: usize) -> Vec<(usize, ascii_program::vm::Reg)> {
        let Some(computed) = self.engine.computed(element) else {
            return Vec::new();
        };
        self.properties
            .iter()
            .filter_map(
                |(slot, name, syntax)| match computed.custom(name.as_str())? {
                    CustomValue::Scalar(ascii_program::style_math::Scalar::Px(px))
                        if matches!(
                            syntax,
                            ascii_program::style::Syntax::Length
                                | ascii_program::style::Syntax::LengthPercentage
                        ) =>
                    {
                        Some((*slot, [px_to_world(*px, self.world_unit_q16), 0, 0]))
                    }
                    CustomValue::Scalar(scalar) => {
                        ascii_program::vm::computed_register(*syntax, scalar)
                            .map(|value| (*slot, value))
                    }
                    CustomValue::Glyphs(_) | CustomValue::Deferred(_) => None,
                },
            )
            .collect()
    }
}

struct Provider<'p, 'a> {
    table: &'a GlyphTable,
    layers: &'p [Layer<'a>],
    builtins: &'p mut BundledSources<'a>,
    step: u64,
}

impl FrameSourceProvider for Provider<'_, '_> {
    fn render(&mut self, request: SourceRequest<'_>) -> Result<CharFrame, Error> {
        let Some(layer) = self
            .layers
            .iter()
            .find(|layer| layer.node_id == request.node_id)
        else {
            return self.builtins.render(request);
        };
        let hz = u64::from(PLAYER_HZ);
        let metadata = FrameMetadata::new(
            GlyphTableId::new(*self.table.fingerprint()),
            self.step,
            1,
            i64::try_from(request.time_millis.saturating_mul(1_000)).unwrap_or(i64::MAX),
            1_000_000 / hz,
        );
        let frame = match &layer.runtime {
            Runtime::Field(runtime) => {
                runtime.render_ascii_frame(metadata, request.budget, request.cancellation)?
            }
            Runtime::Particles(runtime) => {
                runtime.render_ascii_frame(metadata, request.budget, request.cancellation)?
            }
            Runtime::Overlay(runtime) => {
                return runtime
                    .generator()
                    .frame()
                    .cloned()
                    .ok_or(Error::Malformed(MalformedReason::InvalidConfiguration));
            }
        };
        char_frame(self.table, &frame, request.grid)
    }
}

#[cfg(test)]
mod tests {
    use super::px_to_world;

    #[test]
    fn lengths_reach_programs_in_world_units() {
        // 960 px with 540 px per world unit (contain on 1920x1080) is 16/9 world units.
        let unit = 540 << 16;
        assert_eq!(px_to_world(960 << 16, unit), 116_508);
        assert_eq!(px_to_world(-(960 << 16), unit), -116_508);
        assert_eq!(px_to_world(540 << 16, unit), 1 << 16);
        assert_eq!(px_to_world(0, unit), 0);
        // Saturation instead of overflow, and a degenerate unit never divides by zero.
        assert_eq!(px_to_world(i32::MAX, 1), i32::MAX);
        assert_eq!(px_to_world(i32::MIN, 0), i32::MIN);
    }
}
