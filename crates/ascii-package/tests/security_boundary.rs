//! SEC-007 evidence: stable v1 packages are data only. No executable node kind,
//! smuggled shader/script/command field, developer-mode flag or executable payload
//! can pass the closed validators, and the built-in registry is engine-owned.

use ascii_package::{
    AssetInventory, ErrorKind, SCENE_NODE_DESCRIPTORS, SCENE_PROGRAM_DESCRIPTORS,
    SCENE_REGISTRY_VERSION, parameter_schema, validate_manifest, validate_scene,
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

/// A scene 1.4 document that exercises every program section and new node kind.
fn program_scene() -> Value {
    json!({
        "scene_version": "1.4", "seed": 0,
        "authoring": {"compiler": "ascii-author", "compiler_version": "0.1.0", "ir_version": 1,
                      "input_sha256": "00".repeat(32)},
        "params": [{"id": "speed", "type": "number", "default": 65536, "min": 0, "max": 655360,
                    "label": "Speed"}],
        "style": {
            "properties": [{"name": "--glow", "syntax": "number", "inherits": true,
                            "initial": {"num": 65536}}],
            "conditions": [],
            "rules": [{"node": "field", "decls": [{"prop": "opacity", "value": {"var": "--glow"}}]}],
            "keyframes": [], "animations": [], "transitions": []
        },
        "programs": [{"id": "glow", "role": "field", "ir_version": 1, "regs": ["fx"], "consts": [],
                      "ops": [["ld.param", 0, "speed"], ["st.out", "intensity", 0]]},
                     {"id": "s", "role": "particle-spawn", "ir_version": 1, "regs": ["fx"], "consts": [0],
                      "ops": [["ld.const", 0, 0], ["st.state", "x", 0]]},
                     {"id": "u", "role": "particle-update", "ir_version": 1, "regs": ["fx"], "consts": [],
                      "ops": [["ld.state", 0, "x"], ["st.state", "x", 0]]},
                     {"id": "d", "role": "particle-draw", "ir_version": 1, "regs": ["fx", "vec2"], "consts": [],
                      "ops": [["ld.state", 0, "x"], ["vec2", 1, 0, 0], ["st.pos", 1]]}],
        "nodes": [
            {"id": "field", "kind": "program-field", "params": {"program": "glow"}},
            {"id": "dots", "kind": "particle-system", "params": {"capacity": 10, "state": ["x"],
             "spawn": "s", "update": "u", "draw": "d", "emit_per_step_max": 1}},
            {"id": "hud", "kind": "overlay-layout", "params": {"widgets": [{"id": "root", "type": "box"}]}},
            {"id": "a", "kind": "composite", "params": {"mode": "over", "opacity": 1}},
            {"id": "b", "kind": "composite", "params": {"mode": "over", "opacity": 1}}
        ],
        "edges": [{"from": "field", "to": "a", "slot": 0}, {"from": "dots", "to": "a", "slot": 1},
                  {"from": "a", "to": "b", "slot": 0}, {"from": "hud", "to": "b", "slot": 1}],
        "output": "b", "controls": []
    })
}

#[track_caller]
fn rejected_structurally(document: &Value, what: &str) {
    let error = validate_scene(document.to_string().as_bytes())
        .expect_err(&format!("{what} must be rejected"));
    assert_eq!(error.kind, ErrorKind::Structural, "{what}: {error:?}");
}

/// Selects the object inside a document that a smuggled field is inserted into.
type Target = fn(&mut Value) -> &mut Value;

#[test]
fn scene_1_4_rejects_smuggled_fields_on_every_kind_and_inside_the_program_sections() {
    let control = program_scene();
    validate_scene(control.to_string().as_bytes()).expect("the control scene is valid");
    assert_eq!(
        SCENE_PROGRAM_DESCRIPTORS.map(|descriptor| descriptor.kind),
        ["program-field", "particle-system", "overlay-layout"]
    );
    // Every v1 built-in kind inside a scene 1.4 document.
    for descriptor in SCENE_NODE_DESCRIPTORS {
        let params = valid_params(descriptor.kind);
        let mut scene =
            scene_with(json!({"id": "node", "kind": descriptor.kind, "params": params}));
        let mut document: Value = serde_json::from_slice(&scene).unwrap();
        document["scene_version"] = json!("1.4");
        scene = document.to_string().into_bytes();
        assert!(validate_scene(&scene).is_ok(), "{} in 1.4", descriptor.kind);
        for field in SMUGGLED_FIELDS {
            let mut smuggled = document.clone();
            smuggled["nodes"][0]["params"][field] = json!("fn main() {}");
            rejected_structurally(
                &smuggled,
                &format!("1.4 {}.params.{field}", descriptor.kind),
            );
            let mut beside = document.clone();
            beside["nodes"][0][field] = json!("x");
            rejected_structurally(&beside, &format!("1.4 {}.{field}", descriptor.kind));
        }
    }
    let targets: [(&str, Target); 17] = [
        ("top level", |d| d),
        ("program-field params", |d| &mut d["nodes"][0]["params"]),
        ("program-field node", |d| &mut d["nodes"][0]),
        ("particle-system params", |d| &mut d["nodes"][1]["params"]),
        ("particle-system node", |d| &mut d["nodes"][1]),
        ("overlay-layout params", |d| &mut d["nodes"][2]["params"]),
        ("overlay widget", |d| {
            &mut d["nodes"][2]["params"]["widgets"][0]
        }),
        ("authoring", |d| &mut d["authoring"]),
        ("parameter", |d| &mut d["params"][0]),
        ("program", |d| &mut d["programs"][0]),
        ("style", |d| &mut d["style"]),
        ("custom property", |d| &mut d["style"]["properties"][0]),
        ("custom property initial", |d| {
            &mut d["style"]["properties"][0]["initial"]
        }),
        ("style rule", |d| &mut d["style"]["rules"][0]),
        ("declaration", |d| &mut d["style"]["rules"][0]["decls"][0]),
        ("declaration value", |d| {
            &mut d["style"]["rules"][0]["decls"][0]["value"]
        }),
        ("edge", |d| &mut d["edges"][0]),
    ];
    for field in SMUGGLED_FIELDS {
        for (what, target) in targets {
            let mut document = control.clone();
            target(&mut document)[field] = json!("fn main() {}");
            rejected_structurally(&document, &format!("{what}.{field}"));
        }
        // As a mnemonic, an op operand keyword, a style property and a widget type.
        let mut document = control.clone();
        document["programs"][0]["ops"][0] = json!([field, 0]);
        rejected_structurally(&document, &format!("mnemonic {field}"));
        let mut document = control.clone();
        document["programs"][0]["ops"][0] = json!(["call", 0, field, 0]);
        rejected_structurally(&document, &format!("intrinsic {field}"));
        let mut document = control.clone();
        document["programs"][0]["ops"][0] = json!(["ld.cell", 0, field]);
        rejected_structurally(&document, &format!("cell input {field}"));
        let mut document = control.clone();
        document["style"]["rules"][0]["decls"][0]["prop"] = json!(field);
        rejected_structurally(&document, &format!("style property {field}"));
        let mut document = control.clone();
        document["nodes"][2]["params"]["widgets"][0]["type"] = json!(field);
        rejected_structurally(&document, &format!("widget type {field}"));
        // Executable payloads in place of a program's op array.
        let mut document = control.clone();
        document["programs"][0]["ops"] = json!(format!("{field}:AGFzbQEAAAA="));
        rejected_structurally(&document, &format!("ops blob {field}"));
    }
}

#[test]
fn executable_node_kinds_stay_rejected_in_scene_1_4() {
    for kind in [
        "custom-wgsl",
        "wgsl",
        "wasm",
        "script",
        "javascript",
        "typescript",
        "native-library",
        "command",
        "plugin",
        "shader",
        "program",
        "vm",
    ] {
        let mut document = program_scene();
        document["nodes"][4] = json!({"id": "b", "kind": kind, "params": {}});
        rejected_structurally(&document, kind);
        assert!(parameter_schema(kind).is_none(), "{kind}");
    }
}
