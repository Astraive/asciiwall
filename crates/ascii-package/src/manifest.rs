use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Manifest's package source discriminator.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Source {
    Scene { path: String },
    Image { path: String },
    Video { path: String },
    AsciiClip { path: String },
    RenderedVideo { path: String },
}

/// Declared content record; actual bytes must be checked by a later inventory phase.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Asset {
    pub path: String,
    pub media_type: String,
    pub sha256: String,
    pub size: u64,
    pub license: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attribution: Option<String>,
}

/// Read-only actual package entries supplied by an archive/filesystem phase.
/// `assets` contains regular files other than the root manifest; directory
/// records, duplicate-entry facts, and license-text evidence are separate.
/// The 4096-entry v1 budget counts assets, directories, duplicate records, and the
/// root manifest (one entry); license-text evidence is metadata, not an entry.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AssetInventory {
    pub assets: BTreeMap<String, InventoryEntry>,
    pub directories: std::collections::BTreeSet<String>,
    pub duplicate_paths: Vec<String>,
    /// `(license file path, LicenseRef identifier)` facts established by the caller.
    pub license_texts: std::collections::BTreeSet<(String, String)>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InventoryEntry {
    pub size: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Author {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EngineRequirement {
    pub min_version: String,
    pub features_required: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Capabilities {
    pub required: Vec<Capability>,
    pub optional: Vec<Capability>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Capability {
    PointerPosition,
    PointerButtons,
    WindowRectangles,
    WindowState,
    LocalClock,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Preview {
    pub path: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FallbackKind {
    Image,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Fallback {
    pub kind: FallbackKind,
    pub path: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FontAsset {
    pub path: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Provenance {
    pub base_id: String,
    pub base_version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_sha256: Option<String>,
    pub changes: String,
}

/// Structurally parsed draft package manifest. Absent setting values stay absent.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub format: String,
    pub format_version: String,
    pub id: String,
    pub version: String,
    pub name: String,
    pub summary: String,
    pub authors: Vec<Author>,
    pub license: String,
    pub license_files: Vec<String>,
    pub engine: EngineRequirement,
    pub source: Source,
    pub assets: Vec<Asset>,
    pub settings: BTreeMap<String, serde_json::Value>,
    pub capabilities: Capabilities,
    pub tags: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<Preview>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fallback: Option<Fallback>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub font: Option<FontAsset>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provenance: Option<Provenance>,
}

/// Shared scene data remains declarative; graph semantics belong to PKG-003.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Scene {
    pub scene_version: String,
    pub seed: u32,
    pub nodes: Vec<SceneNode>,
    pub edges: Vec<SceneEdge>,
    pub output: String,
    pub controls: Vec<SceneControl>,
    /// Scene 1.4 program sections (`authoring`, `params`, `style`, `programs`), decoded and
    /// validated by `ascii-program` rather than serde. Serialized flattened at the top level,
    /// so a scene 1.4 document round-trips; `None` for every older document.
    #[serde(
        skip_deserializing,
        flatten,
        serialize_with = "serialize_program_sections"
    )]
    pub program: Option<std::sync::Arc<ascii_program::SceneProgram>>,
}

fn serialize_program_sections<S: serde::Serializer>(
    program: &Option<std::sync::Arc<ascii_program::SceneProgram>>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let mut sections = serde_json::Map::new();
    if let Some(program) = program {
        ascii_program::encode::encode_sections(program, &mut sections);
    }
    serde::Serialize::serialize(&sections, serializer)
}

/// Closed built-in node union from the draft scene schema.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "kind", deny_unknown_fields)]
pub enum SceneNode {
    #[serde(rename = "solid")]
    Solid { id: String, params: SolidParams },
    #[serde(rename = "matrix-rain")]
    MatrixRain {
        id: String,
        params: MatrixRainParams,
    },
    #[serde(rename = "starfield")]
    Starfield { id: String, params: StarfieldParams },
    #[serde(rename = "waves")]
    Waves { id: String, params: WavesParams },
    #[serde(rename = "noise-field")]
    NoiseField {
        id: String,
        params: NoiseFieldParams,
    },
    #[serde(rename = "cube-wireframe")]
    CubeWireframe {
        id: String,
        params: CubeWireframeParams,
    },
    #[serde(rename = "image-source")]
    ImageSource { id: String, params: PathParams },
    #[serde(rename = "video-source")]
    VideoSource { id: String, params: PathParams },
    #[serde(rename = "glyph-color")]
    GlyphColor {
        id: String,
        params: GlyphColorParams,
    },
    #[serde(rename = "pointer-force")]
    PointerForce {
        id: String,
        params: PointerForceParams,
    },
    #[serde(rename = "click-ripple")]
    ClickRipple {
        id: String,
        params: ClickRippleParams,
    },
    #[serde(rename = "window-avoid")]
    WindowAvoid {
        id: String,
        params: WindowAvoidParams,
    },
    #[serde(rename = "trails")]
    Trails { id: String, params: TrailsParams },
    #[serde(rename = "composite")]
    Composite { id: String, params: CompositeParams },
    /// Scene 1.1 extension node; requires the `scene-event-horizon-v1` engine feature.
    #[serde(rename = "event-horizon")]
    EventHorizon {
        id: String,
        params: EventHorizonParams,
    },
    /// Scene 1.2 extension node; requires the `scene-event-horizon-v2` engine feature.
    #[serde(rename = "event-horizon-v2")]
    EventHorizonV2 {
        id: String,
        params: EventHorizonV2Params,
    },
    /// Scene 1.4 node: a verified `field` program evaluated per cell; requires
    /// `scene-program-v1`.
    #[serde(rename = "program-field")]
    ProgramField {
        id: String,
        params: ascii_program::ProgramFieldParams,
    },
    /// Scene 1.4 node: a fixed-capacity particle pool driven by spawn/update/draw programs;
    /// requires `scene-program-v1`.
    #[serde(rename = "particle-system")]
    ParticleSystem {
        id: String,
        params: ascii_program::ParticleSystemParams,
    },
    /// Scene 1.4 node: text and clock widgets laid out by the style tables' flex/grid subset;
    /// requires `scene-program-v1`.
    #[serde(rename = "overlay-layout")]
    OverlayLayout {
        id: String,
        params: ascii_program::OverlayLayoutParams,
    },
}

macro_rules! params {
    ($($name:ident { $($field:ident : $ty:ty),+ $(,)? }),+ $(,)?) => {
        $(
            #[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
            #[serde(deny_unknown_fields)]
            pub struct $name { $(pub $field: $ty),+ }
        )+
    };
}

params! {
    SolidParams { color: String },
    MatrixRainParams { density: f64, speed: f64, trail_cells: u32, color: String },
    StarfieldParams { count: u32, speed: f64, depth: f64, color: String },
    WavesParams { amplitude: f64, frequency: f64, speed: f64, color: String },
    NoiseFieldParams { scale: f64, speed: f64, color: String },
    CubeWireframeParams { speed: f64, scale: f64, color: String },
    PathParams { path: String },
    GlyphColorParams { color: String, strength: f64 },
    PointerForceParams { mode: PointerForceMode, radius_cells: f64, strength: f64 },
    ClickRippleParams { radius_cells: f64, duration_ms: u32, strength: f64 },
    WindowAvoidParams { margin_cells: f64, strength: f64 },
    TrailsParams { decay: f64 },
    CompositeParams { mode: CompositeMode, opacity: f64 },
    EventHorizonParams {
        speed: f64,
        inclination: f64,
        roll: f64,
        horizon: f64,
        disk_extent: f64,
        brightness: f64,
        stars: f64,
        twinkle: f64,
        core_color: String,
        rim_color: String,
    },
    EventHorizonV2Params {
        speed: f64,
        inclination: f64,
        roll: f64,
        spin: EventHorizonSpin,
        horizon: f64,
        disk_inner: f64,
        disk_outer: f64,
        temperature: f64,
        beaming: f64,
        exposure: f64,
        stars: f64,
        twinkle: f64,
        quality: EventHorizonQuality,
    },
}

/// Disk rotation of `event-horizon-v2`, seen from above the disk.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EventHorizonSpin {
    Counterclockwise,
    Clockwise,
}

/// Sub-cell sampling tier of `event-horizon-v2`.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EventHorizonQuality {
    Low,
    Standard,
    High,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PointerForceMode {
    Attract,
    Repel,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CompositeMode {
    Over,
    Add,
    Multiply,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SceneEdge {
    pub from: String,
    pub to: String,
    pub slot: u8,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SceneControl {
    pub id: String,
    pub label: String,
    pub setting: String,
}

/// Manifest after structural parsing. Later semantic phases can extend this contract.
#[derive(Clone, Debug, PartialEq)]
pub struct ValidatedManifest {
    pub manifest: Manifest,
}
