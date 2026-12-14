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
