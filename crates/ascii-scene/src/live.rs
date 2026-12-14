//! Live-wallpaper scene catalogue shared by hosts, previews and tests (MON-004).
//!
//! Every entry is a first-party generator with its preset, its declared responsive layout
//! policy and a renderer-ready colour frame. Hosts create one [`LiveScene`] per output, sized
//! for that output's grid and [`crate::SceneViewport`], so the same scene code adapts to every
//! monitor. Pointer data reaches a scene only through [`ApprovedSnapshots`], which the host
//! fills only while the user's pointer consent is granted.
//!
//! A [`LiveSource`] is either a built-in [`LiveSceneKind`] with its preset, or a package scene's
//! output node already activated through the shared validator ([`crate::activate_from_scene`],
//! INT-007). A package node runs on the same first-party generator, layout policy and colour path
//! as the built-in of its kind, with the document's own parameters and seed.

use std::time::Duration;

use ascii_convert::GlyphTable;
use ascii_core::{AsciiFrame, Budget, CancellationToken, Error, FrameMetadata};

use crate::{
    ActivatedNode, AdvanceReport, ApprovedSnapshots, EventHorizonConfig, EventHorizonGenerator,
    EventHorizonV2Config, EventHorizonV2Generator, FireConfig, FireGenerator, MatrixRainConfig,
    MatrixRainGenerator, NoiseFieldConfig, NoiseFieldGenerator, ParticleGardenConfig,
    ParticleGardenGenerator, ProceduralNodeConfig, SceneDimensions, SceneLayoutPolicy,
    SceneParameters, SceneResourceBudget, SceneRuntime, StarfieldConfig, StarfieldGenerator,
    WaveFieldConfig, WaveFieldGenerator,
};

/// Glyph repertoire for live rendering: the density, edge and streak ramp the shipped engine
/// previews use (`ascii-render/examples/support/cell_font.rs`, v2), so a live wallpaper matches
/// its preview glyph for glyph. Letters and digits are left out on purpose: the matchers pick
/// them for their stroke direction, and they then read as text instead of texture.
pub const LIVE_REPERTOIRE: &str = " .-=#/\\|+*'~:;,_\"ox";

/// The built-in live scenes.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum LiveSceneKind {
    Particles,
    Matrix,
    Starfield,
    Waves,
    Noise,
    Fire,
    /// Ray-traced Event Horizon (SCN-013).
    EventHorizon,
    /// Original Event Horizon (SCN-012).
    EventHorizonClassic,
}

impl LiveSceneKind {
    pub const ALL: [Self; 8] = [
        Self::Particles,
        Self::Matrix,
        Self::Starfield,
        Self::Waves,
        Self::Noise,
        Self::Fire,
        Self::EventHorizon,
        Self::EventHorizonClassic,
    ];

    /// Stable lowercase key (file names, diagnostics).
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Particles => "particles",
            Self::Matrix => "matrix",
            Self::Starfield => "starfield",
            Self::Waves => "waves",
            Self::Noise => "noise",
            Self::Fire => "fire",
            Self::EventHorizon => "event-horizon",
            Self::EventHorizonClassic => "event-horizon-classic",
        }
    }

    /// User-facing name.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Particles => "Particles",
            Self::Matrix => "Matrix",
            Self::Starfield => "Starfield",
            Self::Waves => "Waves",
            Self::Noise => "Noise",
            Self::Fire => "Fire",
            Self::EventHorizon => "Event Horizon",
            Self::EventHorizonClassic => "Event Horizon (classic)",
        }
    }

    /// The scene's declared responsive placement.
    #[must_use]
    pub const fn layout_policy(self) -> SceneLayoutPolicy {
        match self {
            Self::Particles => crate::particle_garden::LAYOUT,
            Self::Matrix => crate::matrix_rain::LAYOUT,
            Self::Starfield => crate::starfield::LAYOUT,
            Self::Waves => crate::waves::LAYOUT,
            Self::Noise => crate::noise_field::LAYOUT,
            Self::Fire => crate::fire::LAYOUT,
            Self::EventHorizon => crate::event_horizon_v2::LAYOUT,
            Self::EventHorizonClassic => crate::event_horizon::LAYOUT,
        }
    }
}

/// What a live output plays: a built-in preset or an activated package node.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LiveSource<'a> {
    Builtin(LiveSceneKind),
    /// A package scene's output node, validated and activated by [`crate::activate_from_scene`].
    Package(&'a ActivatedNode),
}

impl LiveSource<'_> {
    /// The generator family, which also fixes the responsive layout policy.
    #[must_use]
    pub const fn kind(self) -> LiveSceneKind {
        match self {
            Self::Builtin(kind) => kind,
            Self::Package(node) => match node.config {
                ProceduralNodeConfig::MatrixRain(_) => LiveSceneKind::Matrix,
                ProceduralNodeConfig::Starfield(_) => LiveSceneKind::Starfield,
                ProceduralNodeConfig::Waves(_) => LiveSceneKind::Waves,
                ProceduralNodeConfig::NoiseField(_) => LiveSceneKind::Noise,
                ProceduralNodeConfig::EventHorizon(_) => LiveSceneKind::EventHorizonClassic,
                ProceduralNodeConfig::EventHorizonV2(_) => LiveSceneKind::EventHorizon,
            },
        }
    }
}

impl From<LiveSceneKind> for LiveSource<'_> {
    fn from(kind: LiveSceneKind) -> Self {
        Self::Builtin(kind)
    }
}

/// One live scene runtime for one output grid.
pub enum LiveScene<'a> {
    Particles(Box<SceneRuntime<ParticleGardenGenerator<'a>>>),
    Matrix(SceneRuntime<MatrixRainGenerator<'a>>),
    Starfield(SceneRuntime<StarfieldGenerator<'a>>),
    Waves(SceneRuntime<WaveFieldGenerator<'a>>),
    Noise(SceneRuntime<NoiseFieldGenerator<'a>>),
    Fire(SceneRuntime<FireGenerator<'a>>),
    // Boxed: the generators keep colour, tone and glyph tables inline.
    EventHorizon(Box<SceneRuntime<EventHorizonV2Generator<'a>>>),
    EventHorizonClassic(Box<SceneRuntime<EventHorizonGenerator<'a>>>),
}

macro_rules! each {
    ($scene:expr, $runtime:ident => $body:expr) => {
        match $scene {
            LiveScene::Particles($runtime) => $body,
            LiveScene::Matrix($runtime) => $body,
            LiveScene::Starfield($runtime) => $body,
            LiveScene::Waves($runtime) => $body,
            LiveScene::Noise($runtime) => $body,
            LiveScene::Fire($runtime) => $body,
            LiveScene::EventHorizon($runtime) => $body,
            LiveScene::EventHorizonClassic($runtime) => $body,
        }
    };
}

impl<'a> LiveScene<'a> {
    /// Prepares `source` for one output grid. The dimensions should carry the output's viewport.
    ///
    /// A package node uses its document seed in place of `parameters`' seed and its own node
    /// identifier, so it renders exactly as its scene declares, at any grid size.
    pub fn from_source(
        source: LiveSource<'a>,
        table: &'a GlyphTable,
        dimensions: SceneDimensions,
        parameters: SceneParameters,
        budget: &SceneResourceBudget,
    ) -> Result<Self, Error> {
        let node = match source {
            LiveSource::Builtin(kind) => {
                return Self::new(kind, table, dimensions, parameters, budget);
            }
            LiveSource::Package(node) => node,
        };
        let parameters = parameters.with_seed(node.seed);
        let id = node.node_id.as_str();
        Ok(match node.config {
            ProceduralNodeConfig::MatrixRain(config) => Self::Matrix(SceneRuntime::try_new(
                parameters,
                dimensions,
                MatrixRainGenerator::new(id, config, table),
                budget,
            )?),
            ProceduralNodeConfig::Starfield(config) => Self::Starfield(SceneRuntime::try_new(
                parameters,
                dimensions,
                StarfieldGenerator::new(id, config, table),
                budget,
            )?),
            ProceduralNodeConfig::Waves(config) => Self::Waves(SceneRuntime::try_new(
                parameters,
                dimensions,
                WaveFieldGenerator::new(table, config).with_node_id(id),
                budget,
            )?),
            ProceduralNodeConfig::NoiseField(config) => Self::Noise(SceneRuntime::try_new(
                parameters,
                dimensions,
                NoiseFieldGenerator::new(table, config).with_node_id(id),
                budget,
            )?),
            ProceduralNodeConfig::EventHorizon(config) => {
                Self::EventHorizonClassic(Box::new(SceneRuntime::try_new(
                    parameters,
                    dimensions,
                    EventHorizonGenerator::new(table, config).with_node_id(id),
                    budget,
                )?))
            }
            ProceduralNodeConfig::EventHorizonV2(config) => {
                Self::EventHorizon(Box::new(SceneRuntime::try_new(
                    parameters,
                    dimensions,
                    EventHorizonV2Generator::new(table, config).with_node_id(id),
                    budget,
                )?))
            }
        })
    }

    /// Prepares `kind` for one output grid. The dimensions should carry the output's viewport.
    pub fn new(
        kind: LiveSceneKind,
        table: &'a GlyphTable,
        dimensions: SceneDimensions,
        parameters: SceneParameters,
        budget: &SceneResourceBudget,
    ) -> Result<Self, Error> {
        Ok(match kind {
            LiveSceneKind::Particles => Self::Particles(Box::new(SceneRuntime::try_new(
                parameters,
                dimensions,
                ParticleGardenGenerator::new(
                    "live.particles",
                    ParticleGardenConfig::garden(),
                    table,
                ),
                budget,
            )?)),
            LiveSceneKind::Matrix => Self::Matrix(SceneRuntime::try_new(
                parameters,
                dimensions,
                MatrixRainGenerator::new(
                    "live.matrix",
                    MatrixRainConfig::new(1.0, 10.0, 20, 0x00ff_66ff)?.with_trail_fade(true),
                    table,
                ),
                budget,
            )?),
            LiveSceneKind::Starfield => Self::Starfield(SceneRuntime::try_new(
                parameters,
                dimensions,
                StarfieldGenerator::new("live.starfield", StarfieldConfig::ambient(), table),
                budget,
            )?),
            LiveSceneKind::Waves => Self::Waves(SceneRuntime::try_new(
                parameters,
                dimensions,
                WaveFieldGenerator::new(table, WaveFieldConfig::new(10.0, 2.0, 0.5, 0x66cc_ffff)?),
                budget,
            )?),
            LiveSceneKind::Noise => Self::Noise(SceneRuntime::try_new(
                parameters,
                dimensions,
                NoiseFieldGenerator::new(table, NoiseFieldConfig::cloud())
                    .with_node_id("live.noise"),
                budget,
            )?),
            LiveSceneKind::Fire => Self::Fire(SceneRuntime::try_new(
                parameters,
                dimensions,
                FireGenerator::new(table, FireConfig::hearth()).with_node_id("live.fire"),
                budget,
            )?),
            LiveSceneKind::EventHorizon => Self::EventHorizon(Box::new(SceneRuntime::try_new(
                parameters,
                dimensions,
                EventHorizonV2Generator::new(table, EventHorizonV2Config::default_preset())
                    .with_node_id("live.event-horizon"),
                budget,
            )?)),
            LiveSceneKind::EventHorizonClassic => {
                Self::EventHorizonClassic(Box::new(SceneRuntime::try_new(
                    parameters,
                    dimensions,
                    EventHorizonGenerator::new(table, EventHorizonConfig::default_preset())
                        .with_node_id("live.event-horizon-classic"),
                    budget,
                )?))
            }
        })
    }

    #[must_use]
    pub const fn kind(&self) -> LiveSceneKind {
        match self {
            Self::Particles(_) => LiveSceneKind::Particles,
            Self::Matrix(_) => LiveSceneKind::Matrix,
            Self::Starfield(_) => LiveSceneKind::Starfield,
            Self::Waves(_) => LiveSceneKind::Waves,
            Self::Noise(_) => LiveSceneKind::Noise,
            Self::Fire(_) => LiveSceneKind::Fire,
            Self::EventHorizon(_) => LiveSceneKind::EventHorizon,
            Self::EventHorizonClassic(_) => LiveSceneKind::EventHorizonClassic,
        }
    }

    #[must_use]
    pub fn dimensions(&self) -> SceneDimensions {
        each!(self, scene => scene.dimensions())
    }

    #[must_use]
    pub fn simulation_step_count(&self) -> u64 {
        each!(self, scene => scene.simulation_step_count())
    }

    /// Character view of the current frame.
    #[must_use]
    pub fn frame(&self) -> &[char] {
        each!(self, scene => scene.frame())
    }

    /// Advances by wall time. Pass [`ApprovedSnapshots::empty`] without pointer consent.
    pub fn advance(
        &mut self,
        elapsed: Duration,
        snapshots: &ApprovedSnapshots<'_>,
    ) -> Result<AdvanceReport, Error> {
        each!(self, scene => scene.advance(elapsed, snapshots))
    }

    /// Snapshots the current state as a coloured, renderer-ready frame.
    pub fn render_ascii_frame(
        &self,
        metadata: FrameMetadata,
        budget: &Budget,
        cancellation: &CancellationToken,
    ) -> Result<AsciiFrame, Error> {
        each!(self, scene => scene.render_ascii_frame(metadata, budget, cancellation))
    }
}
