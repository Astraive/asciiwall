use std::collections::BTreeSet;

use crate::{Capability, Scene, SceneNode};

/// Version of the closed built-in scene descriptor set.
pub const SCENE_REGISTRY_VERSION: &str = "1.0";
/// Scene document version that adds the reviewed extension nodes to the closed 1.0 set.
pub const SCENE_EXTENSION_VERSION: &str = "1.1";
/// Engine feature implied by, and required for, the `event-horizon` extension node.
pub const EVENT_HORIZON_FEATURE: &str = "scene-event-horizon-v1";
/// Scene document version that adds `event-horizon-v2` to the scene 1.1 set.
pub const SCENE_EXTENSION_V2_VERSION: &str = "1.2";
/// Engine feature implied by, and required for, the `event-horizon-v2` extension node.
pub const EVENT_HORIZON_V2_FEATURE: &str = "scene-event-horizon-v2";
/// Scene document version that adds the compiled program sections and node kinds to scene 1.3.
pub const SCENE_PROGRAM_VERSION: &str = "1.4";
/// Engine feature implied by, and required for, every scene 1.4 program section and node kind.
pub const SCENE_PROGRAM_FEATURE: &str = ascii_program::SCENE_PROGRAM_FEATURE;

/// Character-frame port contract used by every v1 built-in.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScenePortType {
    CharacterFrame,
}

/// Number of incoming frame edges accepted by a built-in.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SceneArity {
    Source,
    Unary,
    Composite,
}

/// Data-only descriptor for a built-in scene operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SceneNodeDescriptor {
    pub kind: &'static str,
    pub arity: SceneArity,
    pub input: Option<ScenePortType>,
    pub output: ScenePortType,
    pub capability: Option<Capability>,
    /// Additional capability feeds consumed by this operation.
    pub additional_capabilities: &'static [Capability],
    /// Image/video conversion is part of the source node, never an implicit port cast.
    pub embeds_conversion: bool,
    /// First scene document version whose closed schema accepts this kind.
    pub scene_version: &'static str,
    /// Engine feature a host must support and a manifest must declare to use this kind.
    pub required_feature: Option<&'static str>,
}

const NO_ADDITIONAL_CAPABILITIES: &[Capability] = &[];

const SOURCE: SceneNodeDescriptor = SceneNodeDescriptor {
    kind: "",
    arity: SceneArity::Source,
    input: None,
    output: ScenePortType::CharacterFrame,
    capability: None,
    additional_capabilities: NO_ADDITIONAL_CAPABILITIES,
    embeds_conversion: false,
    scene_version: SCENE_REGISTRY_VERSION,
    required_feature: None,
};
const UNARY: SceneNodeDescriptor = SceneNodeDescriptor {
    kind: "",
    arity: SceneArity::Unary,
    input: Some(ScenePortType::CharacterFrame),
    output: ScenePortType::CharacterFrame,
    capability: None,
    additional_capabilities: NO_ADDITIONAL_CAPABILITIES,
    embeds_conversion: false,
    scene_version: SCENE_REGISTRY_VERSION,
    required_feature: None,
};

/// Exact v1 built-in kind order, shared by schema and semantic validation.
pub const SCENE_NODE_DESCRIPTORS: [SceneNodeDescriptor; 14] = [
    SceneNodeDescriptor {
        kind: "solid",
        ..SOURCE
    },
    SceneNodeDescriptor {
        kind: "matrix-rain",
        ..SOURCE
    },
    SceneNodeDescriptor {
        kind: "starfield",
        ..SOURCE
    },
    SceneNodeDescriptor {
        kind: "waves",
        ..SOURCE
    },
    SceneNodeDescriptor {
        kind: "noise-field",
        ..SOURCE
    },
    SceneNodeDescriptor {
        kind: "cube-wireframe",
        ..SOURCE
    },
    SceneNodeDescriptor {
        kind: "image-source",
        embeds_conversion: true,
        ..SOURCE
    },
    SceneNodeDescriptor {
        kind: "video-source",
        embeds_conversion: true,
        ..SOURCE
    },
    SceneNodeDescriptor {
        kind: "glyph-color",
        ..UNARY
    },
    SceneNodeDescriptor {
        kind: "pointer-force",
        capability: Some(Capability::PointerPosition),
        ..UNARY
    },
    SceneNodeDescriptor {
        kind: "click-ripple",
        capability: Some(Capability::PointerButtons),
        additional_capabilities: &[Capability::PointerPosition],
        ..UNARY
    },
    SceneNodeDescriptor {
        kind: "window-avoid",
        capability: Some(Capability::WindowRectangles),
        ..UNARY
    },
    SceneNodeDescriptor {
        kind: "trails",
        ..UNARY
    },
    SceneNodeDescriptor {
        kind: "composite",
        arity: SceneArity::Composite,
        input: Some(ScenePortType::CharacterFrame),
        output: ScenePortType::CharacterFrame,
        capability: None,
        additional_capabilities: NO_ADDITIONAL_CAPABILITIES,
        embeds_conversion: false,
        scene_version: SCENE_REGISTRY_VERSION,
        required_feature: None,
    },
];

/// Reviewed extension kinds, each accepted from its scene document version on and feature-gated.
///
/// Older scene documents keep rejecting later kinds, so older readers fail closed.
pub const SCENE_EXTENSION_DESCRIPTORS: [SceneNodeDescriptor; 2] = [
    SceneNodeDescriptor {
        kind: "event-horizon",
        scene_version: SCENE_EXTENSION_VERSION,
        required_feature: Some(EVENT_HORIZON_FEATURE),
        ..SOURCE
    },
    SceneNodeDescriptor {
        kind: "event-horizon-v2",
        scene_version: SCENE_EXTENSION_V2_VERSION,
        required_feature: Some(EVENT_HORIZON_V2_FEATURE),
        ..SOURCE
    },
];

/// Scene 1.4 program node kinds (SDK-001): zero-input sources whose behaviour is verified data
/// (programs and style tables), gated by `scene-program-v1`.
pub const SCENE_PROGRAM_DESCRIPTORS: [SceneNodeDescriptor; 3] = [
    SceneNodeDescriptor {
        kind: "program-field",
        scene_version: SCENE_PROGRAM_VERSION,
        required_feature: Some(SCENE_PROGRAM_FEATURE),
        ..SOURCE
    },
    SceneNodeDescriptor {
        kind: "particle-system",
        scene_version: SCENE_PROGRAM_VERSION,
        required_feature: Some(SCENE_PROGRAM_FEATURE),
        ..SOURCE
    },
    SceneNodeDescriptor {
        kind: "overlay-layout",
        scene_version: SCENE_PROGRAM_VERSION,
        required_feature: Some(SCENE_PROGRAM_FEATURE),
        ..SOURCE
    },
];

/// Returns the closed descriptor for a deserialized node.
#[must_use]
pub fn descriptor_for_node(node: &SceneNode) -> &'static SceneNodeDescriptor {
    let kind = node.kind_name();
    SCENE_NODE_DESCRIPTORS
        .iter()
        .chain(SCENE_EXTENSION_DESCRIPTORS.iter())
        .chain(SCENE_PROGRAM_DESCRIPTORS.iter())
        .find(|descriptor| descriptor.kind == kind)
        .expect("SceneNode is the closed v1 union plus reviewed extensions and program kinds")
}

/// Engine features implied by the scene's extension nodes and scene 1.4 program sections, in
/// stable order.
#[must_use]
pub fn required_scene_features(scene: &Scene) -> BTreeSet<&'static str> {
    let mut features: BTreeSet<&'static str> = scene
        .nodes
        .iter()
        .filter_map(|node| descriptor_for_node(node).required_feature)
        .collect();
    if scene
        .program
        .as_deref()
        .is_some_and(ascii_program::SceneProgram::has_sections)
    {
        features.insert(SCENE_PROGRAM_FEATURE);
    }
    features
}

/// Returns the JSON Schema parameter object for a registry kind.
///
/// Parameter authority remains the checked-in scene schema, avoiding a second
/// range/default table that could drift from the schema accepted at import.
pub fn parameter_schema(kind: &str) -> Option<&'static serde_json::Value> {
    static SCHEMA: std::sync::LazyLock<Option<serde_json::Value>> =
        std::sync::LazyLock::new(|| {
            serde_json::from_str(include_str!("../schemas/scene-1.0.json")).ok()
        });
    static EXTENSION_SCHEMA: std::sync::LazyLock<Option<serde_json::Value>> =
        std::sync::LazyLock::new(|| {
            serde_json::from_str(include_str!("../schemas/scene-1.1.json")).ok()
        });
    static EXTENSION_V2_SCHEMA: std::sync::LazyLock<Option<serde_json::Value>> =
        std::sync::LazyLock::new(|| {
            serde_json::from_str(include_str!("../schemas/scene-1.2.json")).ok()
        });
    static PROGRAM_SCHEMA: std::sync::LazyLock<Option<serde_json::Value>> =
        std::sync::LazyLock::new(|| {
            serde_json::from_str(include_str!("../schemas/scene-1.4.json")).ok()
        });
    let extension = SCENE_EXTENSION_DESCRIPTORS
        .iter()
        .chain(SCENE_PROGRAM_DESCRIPTORS.iter())
        .find(|descriptor| descriptor.kind == kind);
    let schema = match extension.map(|descriptor| descriptor.scene_version) {
        Some(SCENE_PROGRAM_VERSION) => PROGRAM_SCHEMA.as_ref()?,
        Some(SCENE_EXTENSION_V2_VERSION) => EXTENSION_V2_SCHEMA.as_ref()?,
        Some(_) => EXTENSION_SCHEMA.as_ref()?,
        None => SCHEMA.as_ref()?,
    };
    let branches = schema
        .pointer("/properties/nodes/items/oneOf")?
        .as_array()?;
    branches.iter().find_map(|branch| {
        (branch.pointer("/properties/kind/const")?.as_str()? == kind)
            .then(|| branch.pointer("/properties/params"))
            .flatten()
    })
}

impl SceneNode {
    /// Kind string fixed by the closed, deserializable v1 union and its reviewed extensions.
    #[must_use]
    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::Solid { .. } => "solid",
            Self::MatrixRain { .. } => "matrix-rain",
            Self::Starfield { .. } => "starfield",
            Self::Waves { .. } => "waves",
            Self::NoiseField { .. } => "noise-field",
            Self::CubeWireframe { .. } => "cube-wireframe",
            Self::ImageSource { .. } => "image-source",
            Self::VideoSource { .. } => "video-source",
            Self::GlyphColor { .. } => "glyph-color",
            Self::PointerForce { .. } => "pointer-force",
            Self::ClickRipple { .. } => "click-ripple",
            Self::WindowAvoid { .. } => "window-avoid",
            Self::Trails { .. } => "trails",
            Self::Composite { .. } => "composite",
            Self::EventHorizon { .. } => "event-horizon",
            Self::EventHorizonV2 { .. } => "event-horizon-v2",
            Self::ProgramField { .. } => "program-field",
            Self::ParticleSystem { .. } => "particle-system",
            Self::OverlayLayout { .. } => "overlay-layout",
        }
    }
}
