//! SEC-007 evidence: stable v1 packages are data only. No executable node kind,
//! smuggled shader/script/command field, developer-mode flag or executable payload
//! can pass the closed validators, and the built-in registry is engine-owned.

use ascii_package::{
    AssetInventory, ErrorKind, SCENE_NODE_DESCRIPTORS, SCENE_REGISTRY_VERSION, parameter_schema,
    validate_manifest, validate_scene,
};
use serde_json::{Map, Value, json};

fn valid_params(kind: &str) -> Map<String, Value> {
    let schema = parameter_schema(kind).expect("registered kind has a schema");
    schema["properties"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(name, property)| {
            let value = match property["type"].as_str().unwrap() {
                "integer" | "number" => property["minimum"].clone(),
                "string" if property.get("enum").is_some() => property["enum"][0].clone(),
                "string"
                    if property["pattern"]
                        .as_str()
                        .is_some_and(|p| p.contains('#')) =>
                {
                    json!("#00000000")
                }
                _ => json!("asset.png"),
            };
            (name.clone(), value)
        })
        .collect()
}

fn scene_with(node: Value) -> Vec<u8> {
    json!({
        "scene_version": "1.0", "seed": 0,
        "nodes": [node], "edges": [], "output": "node", "controls": []
    })
    .to_string()
    .into_bytes()
}

const SMUGGLED_FIELDS: [&str; 10] = [
    "wgsl",
    "shader",
    "source",
    "entry_point",
    "command",
    "script",
    "wasm",
    "plugin",
    "code",
    "library",
];

#[test]
fn every_builtin_kind_is_accepted_and_rejects_every_smuggled_executable_field() {
    assert_eq!(SCENE_REGISTRY_VERSION, "1.0");
    let mut kinds = 0;
    for descriptor in SCENE_NODE_DESCRIPTORS {
        let params = valid_params(descriptor.kind);
        let node = json!({"id": "node", "kind": descriptor.kind, "params": params});
        assert!(
            validate_scene(&scene_with(node)).is_ok(),
            "{} must be accepted",
            descriptor.kind
        );
        kinds += 1;
        for field in SMUGGLED_FIELDS {
            // Inside params.
            let mut smuggled = params.clone();
            smuggled.insert(field.into(), json!("fn main() {}"));
            let error = validate_scene(&scene_with(
                json!({"id": "node", "kind": descriptor.kind, "params": smuggled}),
            ))
            .expect_err(&format!("{}: params.{field}", descriptor.kind));
            assert_eq!(error.kind, ErrorKind::Structural);
            // Beside params on the node itself.
            let error = validate_scene(&scene_with(json!({
                "id": "node", "kind": descriptor.kind, "params": params, field: "x"
            })))
            .expect_err(&format!("{}: node.{field}", descriptor.kind));
            assert_eq!(error.kind, ErrorKind::Structural);
        }
    }
    assert_eq!(kinds, 14, "exactly the 14 stable v1 built-in kinds");
}

#[test]
fn executable_node_kinds_are_rejected_without_being_resolved_or_run() {
    for kind in [
        "custom-wgsl",
        "wgsl",
        "wasm",
        "wasm-module",
        "script",
        "javascript",
        "rust",
        "shell",
        "native-library",
        "process",
        "command",
        "exec",
        "plugin",
        "shader",
    ] {
        let error = validate_scene(&scene_with(
            json!({"id": "node", "kind": kind, "params": {}}),
        ))
        .expect_err(kind);
        assert_eq!(error.kind, ErrorKind::Structural, "{kind}");
    }
}

#[test]
fn scene_documents_reject_extension_fields_at_the_top_level_edges_and_controls() {
    let base = json!({
        "scene_version": "1.0", "seed": 0,
        "nodes": [{"id": "node", "kind": "solid", "params": {"color": "#00000000"}}],
        "edges": [], "output": "node", "controls": []
    });
    for field in SMUGGLED_FIELDS {
        let mut top = base.clone();
        top[field] = json!("x");
        assert_eq!(
            validate_scene(top.to_string().as_bytes()).unwrap_err().kind,
            ErrorKind::Structural,
            "top-level {field}"
        );
        let mut control = base.clone();
        control["controls"] =
            json!([{"id": "c", "label": "Rate", "setting": "playback.fps", field: "x"}]);
        assert_eq!(
            validate_scene(control.to_string().as_bytes())
                .unwrap_err()
                .kind,
            ErrorKind::Structural,
            "control {field}"
        );
    }
}

fn manifest(extra_settings: Value, top: Option<(&str, Value)>) -> Vec<u8> {
    let mut manifest = json!({
        "format": "asciiwall", "format_version": "1.0", "id": "example.package",
        "version": "1.2.3", "name": "Example", "summary": "Test package",
        "authors": [{"name": "Fixture Author"}], "license": "CC0-1.0",
        "license_files": ["licenses/a.txt"],
        "engine": {"min_version": "1.0.0", "features_required": []},
        "source": {"kind": "scene", "path": "scene.json"},
        "settings": extra_settings,
        "capabilities": {"required": [], "optional": []}, "tags": [],
        "assets": [
            {"path": "scene.json", "media_type": "application/json", "size": 0,
             "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "license": "CC0-1.0"},
            {"path": "licenses/a.txt", "media_type": "text/plain", "size": 0,
             "sha256": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", "license": "CC0-1.0"}
        ]
    });
    if let Some((key, value)) = top {
        manifest[key] = value;
    }
    serde_json::to_vec(&manifest).unwrap()
}

#[test]
fn packages_cannot_enable_developer_mode_or_executable_extensions_by_any_route() {
    // Control: without the injected field the skeleton passes the closed schema and
    // fails only later, at inventory reconciliation.
    let control = validate_manifest(&manifest(json!({}), None), &AssetInventory::default());
    assert_eq!(control.unwrap_err().kind, ErrorKind::InventoryMismatch);
    for key in [
        "developer-mode",
        "developer_mode",
        "settings.developer-mode",
        "plugins.enabled",
        "dev.mode",
        "privacy.network-enabled",
        "ui.developer-mode",
    ] {
        let bytes = manifest(json!({key: true}), None);
        let error = validate_manifest(&bytes, &AssetInventory::default()).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Structural, "{key}");
        assert!(
            error.location.contains("settings"),
            "{key}: {}",
            error.location
        );
    }
    for (field, value) in [
        ("developer_mode", json!(true)),
        ("scripts", json!(["x.js"])),
        ("plugins", json!([{"wasm": "x.wasm"}])),
        ("shaders", json!(["x.wgsl"])),
        ("hooks", json!({"on_install": "sh install.sh"})),
        (
            "catalog_url",
            json!("https://example.invalid/enable-developer-mode"),
        ),
    ] {
        let bytes = manifest(json!({}), Some((field, value)));
        let error = validate_manifest(&bytes, &AssetInventory::default()).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Structural, "{field}");
    }
}

#[test]
fn the_builtin_registry_is_a_closed_engine_owned_table() {
    // Kinds come from the compiled descriptor table only; a package cannot add one.
    let kinds: Vec<_> = SCENE_NODE_DESCRIPTORS.iter().map(|d| d.kind).collect();
    for expected in [
        "solid",
        "matrix-rain",
        "starfield",
        "waves",
        "noise-field",
        "cube-wireframe",
        "image-source",
        "video-source",
        "glyph-color",
        "pointer-force",
        "click-ripple",
        "window-avoid",
        "trails",
        "composite",
    ] {
        assert!(kinds.contains(&expected), "{expected}");
    }
    assert!(
        SCENE_NODE_DESCRIPTORS
            .iter()
            .all(|d| d.scene_version == "1.0")
    );
    assert!(parameter_schema("custom-wgsl").is_none());
}
