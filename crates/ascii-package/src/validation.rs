use std::{fmt, sync::LazyLock};

use crate::unique_json;
use crate::{AssetInventory, Manifest, Scene, SceneNode, ValidatedManifest};

/// Maximum byte size accepted for an untrusted manifest document.
pub const MAX_MANIFEST_BYTES: usize = 1_048_576;
/// Maximum byte size accepted for an untrusted scene document.
pub const MAX_SCENE_BYTES: usize = 4_194_304;
/// Maximum nested JSON object/array depth accepted by package contracts.
pub const MAX_JSON_DEPTH: usize = 32;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ErrorKind {
    TooLarge,
    Structural,
    UnsupportedFormat,
    UnsupportedSceneVersion,
    SchemaDefinition,
    InventoryMismatch,
    Semantic,
    /// SDK-010: a scene 1.4 program failed the verifier or the import budget preflight. The
    /// message names the program (or the node) and ends with the stable program error code.
    ProgramRejected,
}

/// Highest scene document minor version [`validate_scene_document`] accepts: `1.0..=1.4`.
///
/// Hosts advertise this instead of probing the validator, because probing compiles every
/// embedded schema and the scene 1.4 schema alone costs hundreds of megabytes to compile
/// (APP-001). A test keeps it equal to what the validator really accepts.
pub const MAX_SCENE_MINOR_VERSION: u32 = 4;

/// Validates scene structure and its bounded, declarative parameter values.
///
/// A scene 1.3 `layout` object is validated and then dropped; use
/// [`validate_scene_document`] to keep it.
pub fn validate_scene(bytes: &[u8]) -> Result<Scene, Error> {
    validate_scene_document(bytes).map(|document| document.scene)
}

/// Validates a scene document and returns it with its optional scene 1.3 responsive layout.
pub fn validate_scene_document(
    bytes: &[u8],
) -> Result<crate::scene_layout::ValidatedSceneDocument, Error> {
    if bytes.len() > MAX_SCENE_BYTES {
        return Err(Error {
            kind: ErrorKind::TooLarge,
            location: "$".into(),
            message: format!("scene exceeds {MAX_SCENE_BYTES} bytes"),
        });
    }
    check_json_depth(bytes)?;
    let document = unique_json::parse(bytes).map_err(|error| Error {
        kind: ErrorKind::Structural,
        location: json_location(&error),
        message: "scene document is not valid unique-key JSON".into(),
    })?;
    // Scene 1.1 is scene 1.0 plus reviewed extension nodes, scene 1.2 adds one more, scene 1.3
    // adds the responsive layout and scene 1.4 the compiled program sections and node kinds; an
    // older document still rejects every later kind and section.
    let version = document
        .get("scene_version")
        .and_then(serde_json::Value::as_str);
    let program_document = version == Some(crate::scene_registry::SCENE_PROGRAM_VERSION);
    let validator = match version {
        Some("1.4") => scene_program_validator()?,
        Some("1.3") => scene_layout_validator()?,
        Some("1.2") => scene_extension_v2_validator()?,
        Some("1.1") => scene_extension_validator()?,
        None | Some("1.0") => scene_validator()?,
        Some(_) => {
            return Err(Error {
                kind: ErrorKind::UnsupportedSceneVersion,
                location: "$.scene_version".into(),
                message: "only scene versions 1.0, 1.1, 1.2, 1.3 and 1.4 are supported".into(),
            });
        }
    };
    // Scene 1.4: decode the program node parameters and sections first, so every rejection
    // carries the exact JSON pointer of the offending value; the closed schema then checks
    // the whole document.
    let program = if program_document {
        decode_program_nodes(&document)?;
        ascii_program::decode_sections(&document).map_err(program_error)?
    } else {
        None
    };
    validate_schema(validator, &document, "scene")?;
    let mut document = document;
    if let Some(object) = document.as_object_mut() {
        for key in ascii_program::SECTION_KEYS {
            object.remove(key);
        }
    }
    // Only the 1.3 and 1.4 schemas admit `layout`; older documents were already rejected above.
    let layout = match document
        .as_object_mut()
        .and_then(|object| object.remove("layout"))
    {
        Some(value) => Some(
            serde_json::from_value::<crate::scene_layout::SceneLayout>(value)
                .map_err(|_| structural("$.layout", "layout type conversion failed"))?,
        ),
        None => None,
    };
    let mut scene: Scene = serde_json::from_value(document)
        .map_err(|_| structural("$", "scene type conversion failed"))?;
    if program_document {
        let nodes: Vec<ascii_program::NodeRef<'_>> = scene
            .nodes
            .iter()
            .map(|node| ascii_program::NodeRef {
                id: crate::semantic::node_id(node),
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
        ascii_program::validate_bindings(program.as_ref(), &nodes).map_err(program_error)?;
        if let Some(program) = &program {
            verify_programs(program, &nodes)?;
        }
    }
    scene.program = program.map(std::sync::Arc::new);
    // Cross-field bound the schema cannot express: the disk must span at least 4M.
    for (index, node) in scene.nodes.iter().enumerate() {
        if let SceneNode::EventHorizonV2 { params, .. } = node
            && params.disk_outer < params.disk_inner + 4.0
        {
            return Err(structural(
                &format!("$.nodes[{index}].params.disk_outer"),
                "disk_outer must be at least 4 beyond disk_inner",
            ));
        }
    }
    if let Some(layout) = &layout {
        crate::scene_layout::validate_layout_semantics(&scene, layout)?;
    }
    Ok(crate::scene_layout::ValidatedSceneDocument { scene, layout })
}

/// Decodes the parameters of every scene 1.4 program node with pointers into `/nodes`.
fn decode_program_nodes(document: &serde_json::Value) -> Result<(), Error> {
    use ascii_program::ProgramNodeKind;
    let Some(nodes) = document.get("nodes").and_then(serde_json::Value::as_array) else {
        return Ok(());
    };
    for (index, node) in nodes.iter().enumerate() {
        let (Some(kind), Some(params)) = (
            node.get("kind")
                .and_then(serde_json::Value::as_str)
                .and_then(ProgramNodeKind::parse),
            node.get("params"),
        ) else {
            continue;
        };
        let decoded = match kind {
            ProgramNodeKind::ProgramField => {
                ascii_program::decode_program_field_at(params, Some(index)).map(drop)
            }
            ProgramNodeKind::ParticleSystem => {
                ascii_program::decode_particle_system_at(params, Some(index)).map(drop)
            }
            ProgramNodeKind::OverlayLayout => {
                ascii_program::decode_overlay_layout_at(params, Some(index)).map(drop)
            }
        };
        decoded.map_err(program_error)?;
    }
    Ok(())
}

/// SDK-002: runs the program verifier on every program in the context of each node that runs
/// it, then the grid-independent part of the budget preflight (particle pools, and field
/// layers at zero cells), so a scene that cannot fit at any grid is rejected at import. The
/// pointer is allowed here: whether the package declares it is checked against the manifest by
/// capability inference (`ld.pointer` infers `pointer-position`). Activation re-verifies with the
/// granted capability and preflights the actual grid.
fn verify_programs(
    program: &ascii_program::SceneProgram,
    nodes: &[ascii_program::NodeRef<'_>],
) -> Result<(), Error> {
    let verified = ascii_program::verify_scene(program, nodes, true).map_err(|rejection| {
        let id = program
            .programs()
            .get(rejection.program)
            .map_or("?", |program| program.id.as_str());
        Error {
            kind: ErrorKind::ProgramRejected,
            location: rejection.pointer(),
            message: format!(
                "program `{id}` failed verification: {} ({})",
                rejection.error.detail,
                rejection.error.code.as_str()
            ),
        }
    })?;
    verified
        .preflight(|_| 0, ascii_program::limits::PREFLIGHT_CATCH_UP_STEPS)
        .map_err(|rejection| Error {
            kind: ErrorKind::ProgramRejected,
            location: "/nodes".into(),
            message: format!("programs exceed the import budget: {rejection} (program-budget)"),
        })?;
    Ok(())
}

/// Maps an `ascii-program` rejection. Unresolved, duplicate or inconsistent references are
/// semantic; every other rejection is structural. The location is the RFC 6901 pointer of the
/// offending value and the message ends with the stable program error code.
fn program_error(error: ascii_program::ProgramError) -> Error {
    use ascii_program::ErrorCode;
    let kind = match error.code {
        ErrorCode::DanglingReference
        | ErrorCode::ReferenceKind
        | ErrorCode::Unreferenced
        | ErrorCode::DuplicateId
        | ErrorCode::Inconsistent => ErrorKind::Semantic,
        _ => ErrorKind::Structural,
    };
    Error {
        kind,
        location: if error.pointer.is_empty() {
            "$".into()
        } else {
            error.pointer
        },
        message: format!("{} ({})", error.detail, error.code.as_str()),
    }
}

/// Bounded validation failure. Structural errors include a stable JSON path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Error {
    pub kind: ErrorKind,
    pub location: String,
    pub message: String,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.location, self.message)
    }
}

impl std::error::Error for Error {}

/// Validates a bounded manifest against the local draft schema, then checks declared
/// asset sizes and hashes against the archive/filesystem inventory.
/// This function does not extract archives, resolve URLs, or populate setting defaults.
pub fn validate_manifest(
    bytes: &[u8],
    inventory: &AssetInventory,
) -> Result<ValidatedManifest, Error> {
    if bytes.len() > MAX_MANIFEST_BYTES {
        return Err(Error {
            kind: ErrorKind::TooLarge,
            location: "$".into(),
            message: format!("manifest exceeds {MAX_MANIFEST_BYTES} bytes"),
        });
    }
    check_json_depth(bytes)?;
    let document = crate::unique_json::parse(bytes).map_err(|error| Error {
        kind: ErrorKind::Structural,
        location: json_location(&error),
        message: "manifest document is not valid unique-key JSON".into(),
    })?;
    if document
        .get("format_version")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|version| version != "1.0")
    {
        return Err(Error {
            kind: ErrorKind::UnsupportedFormat,
            location: "$.format_version".into(),
            message: "only format version 1.0 is supported".into(),
        });
    }
    validate_schema(manifest_validator()?, &document, "manifest")?;
    let manifest: Manifest = serde_json::from_value(document)
        .map_err(|_| structural("$", "manifest type conversion failed"))?;
    crate::manifest_semantics::validate_inventory_entry_count(inventory)?;
    crate::manifest_semantics::validate_manifest_semantics(&manifest, inventory)?;
    validate_asset_policy(&manifest)?;
    crate::manifest_semantics::validate_asset_inventory(bytes, &manifest, inventory)?;
    Ok(ValidatedManifest { manifest })
}

fn validate_asset_policy(manifest: &Manifest) -> Result<(), Error> {
    for (index, asset) in manifest.assets.iter().enumerate() {
        let extension = asset.path.rsplit_once('.').map(|(_, extension)| extension);
        let supported = match asset.media_type.as_str() {
            "application/json" => extension == Some("json"),
            "text/plain" => extension == Some("txt"),
            "image/png" => extension == Some("png"),
            "image/jpeg" => matches!(extension, Some("jpg" | "jpeg")),
            "video/webm" => extension == Some("webm"),
            "font/ttf" => extension == Some("ttf"),
            "application/vnd.asciiwall.ascii-clip" => extension == Some("ascii-clip"),
            _ => false,
        };
        if !supported {
            return Err(structural(
                &format!("$.assets[{index}].media_type"),
                "asset media type or path extension is not permitted by package policy",
            ));
        }
    }
    Ok(())
}

fn check_json_depth(bytes: &[u8]) -> Result<(), Error> {
    let mut expected_closers = [0u8; MAX_JSON_DEPTH];
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for byte in bytes {
        if in_string {
            if escaped {
                escaped = false;
            } else if *byte == b'\\' {
                escaped = true;
            } else if *byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match *byte {
            b'"' => in_string = true,
            b'{' | b'[' => {
                if depth == MAX_JSON_DEPTH {
                    return Err(structural(
                        "$",
                        &format!("JSON nesting exceeds {MAX_JSON_DEPTH} levels"),
                    ));
                }
                expected_closers[depth] = if *byte == b'{' { b'}' } else { b']' };
                depth += 1;
            }
            b'}' | b']' => {
                if depth == 0 || expected_closers[depth - 1] != *byte {
                    return Err(structural("$", "JSON delimiters are not properly nested"));
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    if depth != 0 {
        return Err(structural("$", "JSON delimiters are not properly nested"));
    }
    Ok(())
}

fn json_location(error: &serde_json::Error) -> String {
    // serde_json provides line/column but not a JSON pointer; retain a stable root path
    // rather than leaking raw untrusted source text into diagnostics.
    format!("$ (line {}, column {})", error.line(), error.column())
}

fn structural(location: &str, message: &str) -> Error {
    Error {
        kind: ErrorKind::Structural,
        location: location.into(),
        message: message.into(),
    }
}

static MANIFEST_VALIDATOR: LazyLock<Result<jsonschema::Validator, String>> =
    LazyLock::new(|| compile_schema(include_str!("../schemas/manifest-1.0.json")));
static SCENE_VALIDATOR: LazyLock<Result<jsonschema::Validator, String>> =
    LazyLock::new(|| compile_schema(include_str!("../schemas/scene-1.0.json")));
static SCENE_EXTENSION_VALIDATOR: LazyLock<Result<jsonschema::Validator, String>> =
    LazyLock::new(|| compile_schema(include_str!("../schemas/scene-1.1.json")));
static SCENE_EXTENSION_V2_VALIDATOR: LazyLock<Result<jsonschema::Validator, String>> =
    LazyLock::new(|| compile_schema(include_str!("../schemas/scene-1.2.json")));
static SCENE_LAYOUT_VALIDATOR: LazyLock<Result<jsonschema::Validator, String>> =
    LazyLock::new(|| compile_schema(include_str!("../schemas/scene-1.3.json")));
static SCENE_PROGRAM_VALIDATOR: LazyLock<Result<jsonschema::Validator, String>> =
    LazyLock::new(|| compile_schema(include_str!("../schemas/scene-1.4.json")));

fn compile_schema(source: &str) -> Result<jsonschema::Validator, String> {
    let schema: serde_json::Value =
        serde_json::from_str(source).map_err(|_| "invalid embedded JSON Schema".to_owned())?;
    jsonschema::validator_for(&schema).map_err(|_| "unsupported embedded JSON Schema".to_owned())
}

fn manifest_validator() -> Result<&'static jsonschema::Validator, Error> {
    get_validator(&MANIFEST_VALIDATOR)
}

fn scene_validator() -> Result<&'static jsonschema::Validator, Error> {
    get_validator(&SCENE_VALIDATOR)
}

fn scene_extension_validator() -> Result<&'static jsonschema::Validator, Error> {
    get_validator(&SCENE_EXTENSION_VALIDATOR)
}

fn scene_extension_v2_validator() -> Result<&'static jsonschema::Validator, Error> {
    get_validator(&SCENE_EXTENSION_V2_VALIDATOR)
}

fn scene_layout_validator() -> Result<&'static jsonschema::Validator, Error> {
    get_validator(&SCENE_LAYOUT_VALIDATOR)
}

fn scene_program_validator() -> Result<&'static jsonschema::Validator, Error> {
    get_validator(&SCENE_PROGRAM_VALIDATOR)
}

fn get_validator(
    compiled: &'static LazyLock<Result<jsonschema::Validator, String>>,
) -> Result<&'static jsonschema::Validator, Error> {
    compiled.as_ref().map_err(|_| Error {
        kind: ErrorKind::SchemaDefinition,
        location: "$schema".into(),
        message: "embedded draft v1 schema could not be compiled".into(),
    })
}

fn validate_schema(
    validator: &jsonschema::Validator,
    document: &serde_json::Value,
    label: &str,
) -> Result<(), Error> {
    if let Some(error) = validator.iter_errors(document).next() {
        let path = error.instance_path.to_string();
        let location = if path.is_empty() {
            "$".to_owned()
        } else {
            path
        };
        return Err(structural(
            &location,
            &format!("{label} does not match the closed draft v1 schema"),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{AssetInventory, ErrorKind, MAX_JSON_DEPTH, check_json_depth, validate_manifest};

    #[test]
    fn rejects_mismatched_closing_delimiters() {
        for input in [b"{]".as_slice(), b"[}", b"}"] {
            let error = check_json_depth(input).unwrap_err();
            assert_eq!(error.kind, ErrorKind::Structural);
            let error = validate_manifest(input, &AssetInventory::default()).unwrap_err();
            assert_eq!(error.kind, ErrorKind::Structural);
        }
    }

    #[test]
    fn ignores_delimiters_and_escapes_inside_strings() {
        let input = br#"{"text":"delimiters {}[] and escaped quote: \" and backslash \\"}"#;
        assert!(serde_json::from_slice::<serde_json::Value>(input).is_ok());
        assert!(check_json_depth(input).is_ok());
    }

    #[test]
    fn accepts_limit_and_rejects_one_level_over() {
        let at_limit = format!(
            "{}0{}",
            "[".repeat(MAX_JSON_DEPTH),
            "]".repeat(MAX_JSON_DEPTH)
        );
        assert!(check_json_depth(at_limit.as_bytes()).is_ok());

        let over_limit = format!(
            "{}0{}",
            "[".repeat(MAX_JSON_DEPTH + 1),
            "]".repeat(MAX_JSON_DEPTH + 1)
        );
        let error = check_json_depth(over_limit.as_bytes()).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Structural);
        assert_eq!(error.location, "$");
    }
}
