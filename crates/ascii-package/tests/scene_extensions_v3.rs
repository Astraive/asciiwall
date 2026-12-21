//! Scene 1.4 compiled program format (SDK-001): the closed schema is scene 1.3 plus only the
//! program sections and node kinds, `scene-program-v1` is implied and must be declared, older
//! scene versions keep rejecting everything new, and the full import path (decoder, closed
//! schema, bindings) rejects bad input with a JSON pointer to the offending value.

use std::collections::{BTreeMap, BTreeSet};

use ascii_package::*;
use ascii_program::limits;
use ascii_program::opcodes::{INTRINSICS, OPCODES};
use serde_json::{Value, json};

const FULL: &str = include_str!("../../ascii-program/tests/fixtures/scene-1.4-full.json");
const SCHEMA_1_3: &str = include_str!("../schemas/scene-1.3.json");
const SCHEMA_1_4: &str = include_str!("../schemas/scene-1.4.json");
const SECTIONS: [&str; 4] = ["authoring", "params", "style", "programs"];
const PROGRAM_KINDS: [&str; 3] = ["program-field", "particle-system", "overlay-layout"];

fn bytes(document: &Value) -> Vec<u8> {
    serde_json::to_vec(document).unwrap()
}

fn base(version: &str, nodes: Value) -> Value {
    json!({
        "scene_version": version, "seed": 1, "nodes": nodes, "edges": [],
        "output": "n", "controls": []
    })
}

fn field_program(id: &str, ops: Value) -> Value {
    json!({"id": id, "role": "field", "ir_version": 1,
           "regs": ["fx", "fx", "i32", "bool"], "consts": [65536], "ops": ops})
}

fn simple_ops() -> Value {
    json!([["ld.time", 0, "seconds"], ["st.out", "intensity", 0]])
}

/// Minimal valid scene 1.4 document for one program-field node.
fn field_doc(ops: Value) -> Value {
    let mut doc = base(
        "1.4",
        json!([{"id": "n", "kind": "program-field", "params": {"program": "f"}}]),
    );
    doc["programs"] = json!([field_program("f", ops)]);
    doc
}

fn particle_programs() -> Value {
    json!([
        {"id": "s", "role": "particle-spawn", "ir_version": 1, "regs": ["fx"], "consts": [0],
         "ops": [["ld.const", 0, 0], ["st.state", "x", 0]]},
        {"id": "u", "role": "particle-update", "ir_version": 1, "regs": ["fx", "bool"], "consts": [],
         "ops": [["ld.state", 0, "x"], ["st.state", "x", 0]]},
        {"id": "d", "role": "particle-draw", "ir_version": 1, "regs": ["fx", "vec2"], "consts": [],
         "ops": [["ld.state", 0, "x"], ["vec2", 1, 0, 0], ["st.pos", 1], ["st.out", "intensity", 0]]}
    ])
}

/// Minimal valid scene 1.4 document for one particle-system node.
fn particle_doc(capacity: u32, state: Value) -> Value {
    let mut doc = base(
        "1.4",
        json!([{"id": "n", "kind": "particle-system", "params": {
            "capacity": capacity, "state": state, "spawn": "s", "update": "u", "draw": "d",
            "emit_per_step_max": 1}}]),
    );
    doc["programs"] = particle_programs();
    doc
}

/// Minimal valid scene 1.4 document for one overlay-layout node.
fn overlay_doc() -> Value {
    base(
        "1.4",
        json!([{"id": "n", "kind": "overlay-layout", "params": {"widgets": [
            {"id": "root", "type": "box"},
            {"id": "time", "type": "clock", "parent": 0, "format": "HH:mm"}
        ]}}]),
    )
}

fn minimal_documents() -> [(&'static str, Value); 3] {
    [
        ("program-field", field_doc(simple_ops())),
        ("particle-system", particle_doc(100, json!(["x"]))),
        ("overlay-layout", overlay_doc()),
    ]
}

#[track_caller]
fn accepts(document: &Value) -> Scene {
    match validate_scene(&bytes(document)) {
        Ok(scene) => scene,
        Err(error) => panic!("document must be accepted: {error:?}"),
    }
}

#[track_caller]
fn rejects(document: &Value, kind: ErrorKind, location: &str, code: &str) {
    let error = validate_scene(&bytes(document)).expect_err("document must be rejected");
    assert_eq!(
        (error.kind, error.location.as_str()),
        (kind, location),
        "{error:?}"
    );
    assert!(
        error.message.ends_with(&format!("({code})")),
        "{code}: {error:?}"
    );
}

fn manifest(features: &[&str]) -> Manifest {
    let mut manifest: Manifest =
        serde_json::from_str(include_str!("fixtures/manifest.json")).unwrap();
    manifest.engine.features_required = features.iter().map(|f| (*f).to_owned()).collect();
    manifest
}

#[test]
fn scene_1_4_schema_is_scene_1_3_plus_only_the_program_sections_and_kinds() {
    let base: Value = serde_json::from_str(SCHEMA_1_3).unwrap();
    let mut extended: Value = serde_json::from_str(SCHEMA_1_4).unwrap();
    assert_eq!(extended["$id"], "urn:asciiwall:schema:scene:1.4");
    assert_eq!(extended["properties"]["scene_version"]["const"], "1.4");
    assert_eq!(extended["additionalProperties"], false);
    let properties = extended["properties"].as_object_mut().unwrap();
    for section in SECTIONS {
        let removed = properties.remove(section).expect(section);
        assert!(
            removed["type"] == "object" || removed["type"] == "array",
            "{section}"
        );
    }
    let branches = extended
        .pointer_mut("/properties/nodes/items/oneOf")
        .and_then(Value::as_array_mut)
        .unwrap();
    for kind in PROGRAM_KINDS.iter().rev() {
        let added = branches.pop().unwrap();
        assert_eq!(added["properties"]["kind"]["const"], *kind);
        assert_eq!(added["additionalProperties"], false, "{kind}");
        assert_eq!(
            added["properties"]["params"]["additionalProperties"], false,
            "{kind}"
        );
    }
    for key in ["$id", "title"] {
        extended[key] = base[key].clone();
    }
    extended["properties"]["scene_version"] = base["properties"]["scene_version"].clone();
    assert_eq!(extended, base, "scene 1.4 must not drift from scene 1.3");
    assert!(!SCHEMA_1_4.contains("\"$ref\""));
}

/// Every closed object in a schema subtree, so the test can prove the new sections are closed.
fn objects<'a>(value: &'a Value, path: &str, out: &mut Vec<(String, &'a Value)>) {
    match value {
        Value::Object(map) => {
            if map.get("type") == Some(&json!("object")) {
                out.push((path.to_owned(), value));
            }
            for (key, child) in map {
                objects(child, &format!("{path}/{key}"), out);
            }
        }
        Value::Array(items) => {
            for (index, child) in items.iter().enumerate() {
                objects(child, &format!("{path}/{index}"), out);
            }
        }
        _ => {}
    }
}

#[test]
fn the_program_schema_is_closed_integer_only_and_agrees_with_the_tables_and_limits() {
    let schema: Value = serde_json::from_str(SCHEMA_1_4).unwrap();
    let mut closed = Vec::new();
    for section in SECTIONS {
        objects(&schema["properties"][section], section, &mut closed);
    }
    let branches = schema["properties"]["nodes"]["items"]["oneOf"]
        .as_array()
        .unwrap();
    for branch in &branches[branches.len() - 3..] {
        objects(branch, "node", &mut closed);
    }
    assert!(closed.len() > 20);
    for (path, object) in &closed {
        assert_eq!(
            object["additionalProperties"], false,
            "{path} must be closed"
        );
    }
    // No JSON number (float) type anywhere in the new sections or kinds.
    for section in SECTIONS {
        let text = schema["properties"][section].to_string();
        assert!(!text.contains("\"number\"") || section == "style" || section == "params");
    }
    for branch in &branches[branches.len() - 3..] {
        assert!(!branch.to_string().contains("\"type\":\"number\""));
    }
    for section in SECTIONS {
        assert!(
            !schema["properties"][section]
                .to_string()
                .contains("\"type\":\"number\""),
            "{section} must be integer-only"
        );
    }

    // The mnemonic enum is exactly the IR version 1 opcode table.
    let program = &schema["properties"]["programs"]["items"];
    let mnemonics: BTreeSet<&str> = program["properties"]["ops"]["items"]["prefixItems"][0]["enum"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_str().unwrap())
        .collect();
    let table: BTreeSet<&str> = OPCODES.iter().map(|spec| spec.mnemonic).collect();
    assert_eq!(mnemonics, table);
    assert_eq!(
        program["properties"]["ops"]["items"]["maxItems"],
        json!(1 + ascii_program::opcodes::MAX_OPERANDS)
    );
    // Every intrinsic name fits the operand string pattern the schema admits.
    let pattern = program["properties"]["ops"]["items"]["items"]["anyOf"][1]["pattern"]
        .as_str()
        .unwrap();
    assert_eq!(pattern, "^(--)?[a-z][a-z0-9.-]{0,63}$");
    for intrinsic in INTRINSICS {
        let name = intrinsic.name;
        assert!(
            name.len() <= 64
                && name.starts_with(|c: char| c.is_ascii_lowercase())
                && name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '-'),
            "{name}"
        );
    }

    // The schema repeats the decoder's limits, so a just-inside document passes both layers.
    let max = |pointer: &str| schema.pointer(pointer).cloned().unwrap_or(Value::Null);
    assert_eq!(
        max("/properties/programs/maxItems"),
        json!(limits::MAX_PROGRAMS)
    );
    assert_eq!(
        max("/properties/programs/items/properties/ops/maxItems"),
        json!(limits::MAX_OPS_PER_PROGRAM)
    );
    assert_eq!(
        max("/properties/programs/items/properties/regs/maxItems"),
        json!(limits::MAX_REGISTERS)
    );
    assert_eq!(
        max("/properties/programs/items/properties/consts/maxItems"),
        json!(limits::MAX_CONSTANTS)
    );
    assert_eq!(
        max("/properties/params/maxItems"),
        json!(limits::MAX_PARAMS)
    );
    for (table, limit) in [
        ("properties", limits::MAX_CUSTOM_PROPERTIES),
        ("rules", limits::MAX_STYLE_RULES),
        ("conditions", limits::MAX_CONDITIONS),
        ("keyframes", limits::MAX_KEYFRAMES),
        ("animations", limits::MAX_ANIMATIONS),
        ("transitions", limits::MAX_TRANSITIONS),
    ] {
        assert_eq!(
            max(&format!("/properties/style/properties/{table}/maxItems")),
            json!(limit),
            "{table}"
        );
    }
    let particle = &branches[branches.len() - 2]["properties"]["params"]["properties"];
    assert_eq!(
        particle["capacity"]["maximum"],
        json!(limits::MAX_PARTICLE_CAPACITY)
    );
    assert_eq!(
        particle["state"]["maxItems"],
        json!(limits::MAX_STATE_FIELDS)
    );
    let overlay = &branches[branches.len() - 1]["properties"]["params"]["properties"];
    assert_eq!(overlay["widgets"]["maxItems"], json!(limits::MAX_WIDGETS));
}

#[test]
fn a_minimal_document_per_new_kind_validates_and_implies_the_feature() {
    for (kind, document) in minimal_documents() {
        let scene = accepts(&document);
        assert_eq!(scene.scene_version, "1.4");
        assert_eq!(scene.nodes[0].kind_name(), kind);
        let descriptor = descriptor_for_node(&scene.nodes[0]);
        assert_eq!(descriptor.kind, kind);
        assert_eq!(descriptor.scene_version, SCENE_PROGRAM_VERSION);
        assert_eq!(descriptor.required_feature, Some(SCENE_PROGRAM_FEATURE));
        assert_eq!(descriptor.arity, SceneArity::Source);
        assert_eq!(validate_graph(&scene).unwrap(), ["n"]);
        assert_eq!(
            required_scene_features(&scene),
            BTreeSet::from([SCENE_PROGRAM_FEATURE]),
            "{kind}"
        );
        assert!(parameter_schema(kind).is_some(), "{kind}");
    }
    assert_eq!(SCENE_PROGRAM_FEATURE, "scene-program-v1");
    assert_eq!(
        SCENE_PROGRAM_DESCRIPTORS.map(|descriptor| descriptor.kind),
        PROGRAM_KINDS
    );

    // A program section with only built-in nodes still implies the feature.
    let mut sections_only = base(
        "1.4",
        json!([{"id": "n", "kind": "solid", "params": {"color": "#000000ff"}}]),
    );
    sections_only["params"] = json!([{"id": "p", "type": "bool", "default": false, "label": "P"}]);
    let scene = accepts(&sections_only);
    assert_eq!(
        required_scene_features(&scene),
        BTreeSet::from([SCENE_PROGRAM_FEATURE])
    );
    // A scene 1.4 document without any program content implies nothing new.
    let plain = base(
        "1.4",
        json!([{"id": "n", "kind": "solid", "params": {"color": "#000000ff"}}]),
    );
    let scene = accepts(&plain);
    assert!(scene.program.is_none());
    assert!(required_scene_features(&scene).is_empty());
}

#[test]
fn the_full_fixture_validates_and_round_trips_through_the_package_types() {
    let document: Value = serde_json::from_str(FULL).unwrap();
    let scene = accepts(&document);
    let program = scene.program.as_deref().expect("program sections");
    assert_eq!(program.programs().len(), 4);
    assert_eq!(program.params().len(), 6);
    assert_eq!(
        validate_graph(&scene).unwrap().last().map(String::as_str),
        Some("final")
    );
    // Serializing the package scene writes the sections back at the top level, canonically.
    let encoded = serde_json::to_value(&scene).unwrap();
    for section in SECTIONS {
        assert!(encoded.get(section).is_some(), "{section}");
    }
    let again = accepts(&encoded);
    assert_eq!(again, scene);
    assert_eq!(serde_json::to_value(&again).unwrap(), encoded);
}

#[test]
fn scene_1_0_to_1_3_reject_the_new_kinds_and_sections() {
    for version in ["1.0", "1.1", "1.2", "1.3"] {
        for (kind, document) in minimal_documents() {
            let mut older = document.clone();
            older["scene_version"] = json!(version);
            older.as_object_mut().unwrap().remove("programs");
            let error = validate_scene(&bytes(&older)).unwrap_err();
            assert_eq!(error.kind, ErrorKind::Structural, "{version} {kind}");
        }
        for (section, value) in [
            (
                "authoring",
                json!({"compiler": "ascii-author", "compiler_version": "0.1.0", "ir_version": 1,
                       "input_sha256": "00".repeat(32)}),
            ),
            ("params", json!([])),
            (
                "style",
                json!({"properties": [], "conditions": [], "rules": [], "keyframes": [],
                       "animations": [], "transitions": []}),
            ),
            ("programs", json!([])),
        ] {
            let mut older = base(
                version,
                json!([{"id": "n", "kind": "solid", "params": {"color": "#000000ff"}}]),
            );
            older[section] = value;
            let error = validate_scene(&bytes(&older)).unwrap_err();
            assert_eq!(error.kind, ErrorKind::Structural, "{version} {section}");
        }
    }
    let error = validate_scene(&bytes(&base("1.5", json!([])))).unwrap_err();
    assert_eq!(error.kind, ErrorKind::UnsupportedSceneVersion);
}

#[test]
fn manifests_must_declare_scene_program_v1() {
    for (kind, document) in minimal_documents() {
        let scene = accepts(&document);
        assert_eq!(
            validate_scene_features(&scene, &manifest(&["scene-v1"])),
            Err(SceneSemanticError::UndeclaredExtensionFeature(
                "scene-program-v1"
            )),
            "{kind}"
        );
        assert!(
            validate_scene_features(&scene, &manifest(&["scene-v1", SCENE_PROGRAM_FEATURE]))
                .is_ok(),
            "{kind}"
        );
    }
}

fn host(scene_minor: u32, features: &[&str]) -> HostProfile {
    HostProfile {
        app_version: SemVer::parse("1.4.0").unwrap(),
        package_formats: vec![FormatSupport {
            major: 1,
            max_minor: 0,
        }],
        scene_versions: vec![FormatSupport {
            major: 1,
            max_minor: scene_minor,
        }],
        clip_binary_versions: vec![],
        catalog_schema_version: 1,
        config_version: 1,
        ipc_version: 1,
        features: features.iter().map(|f| (*f).to_owned()).collect(),
        codecs: BTreeSet::new(),
        builtin_fonts: BTreeSet::from(["system-mono".to_owned()]),
        package_font_supported: false,
        budgets: DeviceBudgets {
            max_total_asset_bytes: 1 << 30,
            max_grid_columns: 1_024,
        },
        capabilities: BTreeMap::new(),
        preview_only_on_missing_interaction: false,
    }
}

#[test]
fn hosts_without_the_feature_report_feature_unknown() {
    let scene = accepts(&field_doc(simple_ops()));
    let facts =
        PackageFacts::from_manifest(&manifest(&["scene-v1"]), Some(&scene), &"ab".repeat(32));
    assert!(facts.implied_features.contains(SCENE_PROGRAM_FEATURE));
    assert_eq!(facts.scene_version.as_deref(), Some("1.4"));

    let full = host(4, &["scene-v1", SCENE_PROGRAM_FEATURE]);
    assert!(evaluate_compatibility(&facts, &full, Trust::Unverified).can_apply());

    let no_feature = host(4, &["scene-v1"]);
    assert_eq!(
        evaluate_compatibility(&facts, &no_feature, Trust::Unverified).reason_codes(),
        ["feature-unknown"]
    );
    // A scene 1.3 host refuses both the version and the feature.
    let report = evaluate_compatibility(&facts, &host(3, &["scene-v1"]), Trust::Unverified);
    assert!(!report.can_apply());
    assert!(report.reason_codes().contains(&"feature-unknown"));
    assert!(report.reason_codes().contains(&"scene-version-unsupported"));
}

#[test]
fn rejections_carry_a_json_pointer_to_the_offending_value() {
    use ErrorKind::{Semantic, Structural};
    // Float literals in program constants, operands and parameters.
    let mut doc = field_doc(simple_ops());
    doc["programs"][0]["consts"] = json!([0.5]);
    rejects(&doc, Structural, "/programs/0/consts/0", "float-literal");
    let doc = field_doc(json!([
        ["ld.time", 0.0, "seconds"],
        ["st.out", "intensity", 0]
    ]));
    rejects(&doc, Structural, "/programs/0/ops/0/1", "float-literal");
    let mut doc = field_doc(simple_ops());
    doc["params"] =
        json!([{"id": "p", "type": "number", "default": 0.5, "min": 0, "max": 1, "label": "P"}]);
    rejects(&doc, Structural, "/params/0/default", "float-literal");
    let mut doc = field_doc(simple_ops());
    doc["programs"][0]["consts"] = json!([2_147_483_648_i64]);
    rejects(&doc, Structural, "/programs/0/consts/0", "out-of-range");
    // Unknown mnemonics and intrinsics, and a base64 blob instead of an op array.
    let doc = field_doc(json!([["jmp", 0], ["st.out", "intensity", 0]]));
    rejects(&doc, Structural, "/programs/0/ops/0/0", "unknown-mnemonic");
    let doc = field_doc(json!([["call", 0, "eval", 1], ["st.out", "intensity", 0]]));
    rejects(&doc, Structural, "/programs/0/ops/0/2", "unknown-intrinsic");
    let doc = field_doc(json!("bGQuY29uc3QgMCAw"));
    rejects(&doc, Structural, "/programs/0/ops", "wrong-type");
    // Unbalanced control flow.
    let doc = field_doc(json!([
        ["ld.const", 3, 0],
        ["if", 3],
        ["st.out", "intensity", 0]
    ]));
    rejects(&doc, Structural, "/programs/0/ops/1", "unbalanced-control");
    let doc = field_doc(json!([["end"], ["st.out", "intensity", 0]]));
    rejects(&doc, Structural, "/programs/0/ops/0", "unbalanced-control");
    // Dangling program, parameter and custom property references.
    let mut doc = field_doc(simple_ops());
    doc["nodes"][0]["params"]["program"] = json!("missing");
    rejects(
        &doc,
        Semantic,
        "/nodes/0/params/program",
        "dangling-reference",
    );
    let doc = field_doc(json!([
        ["ld.param", 0, "speed"],
        ["st.out", "intensity", 0]
    ]));
    rejects(&doc, Semantic, "/programs/0/ops/0/2", "dangling-reference");
    let doc = field_doc(json!([["ld.var", 0, "--warp"], ["st.out", "intensity", 0]]));
    rejects(&doc, Semantic, "/programs/0/ops/0/2", "dangling-reference");
    // Duplicate program ids, and a field program referenced as a particle updater.
    let mut doc = field_doc(simple_ops());
    doc["programs"]
        .as_array_mut()
        .unwrap()
        .push(field_program("f", simple_ops()));
    rejects(&doc, Semantic, "/programs/1/id", "duplicate-id");
    let mut doc = particle_doc(100, json!(["x"]));
    doc["programs"]
        .as_array_mut()
        .unwrap()
        .push(field_program("f", simple_ops()));
    doc["nodes"][0]["params"]["update"] = json!("f");
    rejects(&doc, Semantic, "/nodes/0/params/update", "reference-kind");
    // Role-specific outputs.
    let doc = field_doc(json!([["recycle"], ["st.out", "intensity", 0]]));
    rejects(&doc, Structural, "/programs/0/ops/0/0", "role-violation");
}

fn ops(count: usize) -> Value {
    std::iter::repeat_n(json!(["ld.time", 0, "seconds"]), count - 1)
        .chain([json!(["st.out", "intensity", 0])])
        .collect()
}

#[test]
fn limits_are_enforced_just_inside_and_just_outside_through_the_whole_pipeline() {
    use ErrorKind::Structural;
    // Ops per program: 4096 pass the decoder and the schema, 4096 + 1 fail.
    accepts(&field_doc(ops(limits::MAX_OPS_PER_PROGRAM)));
    rejects(
        &field_doc(ops(limits::MAX_OPS_PER_PROGRAM + 1)),
        Structural,
        "/programs/0/ops",
        "limit-exceeded",
    );
    // Programs per scene.
    let many = |count: usize| {
        let nodes: Vec<Value> = (0..count)
            .map(|i| json!({"id": format!("n{i}"), "kind": "program-field", "params": {"program": format!("p{i}")}}))
            .collect();
        let mut doc = base("1.4", Value::Array(nodes));
        doc["output"] = json!("n0");
        doc["programs"] = (0..count)
            .map(|i| field_program(&format!("p{i}"), simple_ops()))
            .collect();
        doc
    };
    let scene = accepts(&many(limits::MAX_PROGRAMS));
    assert_eq!(
        scene.program.unwrap().programs().len(),
        limits::MAX_PROGRAMS
    );
    rejects(
        &many(limits::MAX_PROGRAMS + 1),
        Structural,
        "/programs",
        "limit-exceeded",
    );
    // Registers and constants.
    let mut doc = field_doc(simple_ops());
    doc["programs"][0]["regs"] = json!(vec!["fx"; limits::MAX_REGISTERS]);
    accepts(&doc);
    doc["programs"][0]["regs"] = json!(vec!["fx"; limits::MAX_REGISTERS + 1]);
    rejects(&doc, Structural, "/programs/0/regs", "limit-exceeded");
    let mut doc = field_doc(simple_ops());
    doc["programs"][0]["consts"] = json!(vec![7; limits::MAX_CONSTANTS]);
    accepts(&doc);
    doc["programs"][0]["consts"] = json!(vec![7; limits::MAX_CONSTANTS + 1]);
    rejects(&doc, Structural, "/programs/0/consts", "limit-exceeded");
    // Particle capacity and state fields.
    accepts(&particle_doc(limits::MAX_PARTICLE_CAPACITY, json!(["x"])));
    rejects(
        &particle_doc(limits::MAX_PARTICLE_CAPACITY + 1, json!(["x"])),
        Structural,
        "/nodes/0/params/capacity",
        "out-of-range",
    );
    let mut fields: Vec<String> = (0..limits::MAX_STATE_FIELDS)
        .map(|i| format!("f{i}"))
        .collect();
    fields[0] = "x".into();
    accepts(&particle_doc(100, json!(fields)));
    fields.push("extra".into());
    rejects(
        &particle_doc(100, json!(fields)),
        Structural,
        "/nodes/0/params/state",
        "limit-exceeded",
    );
    // Parameters.
    let params = |count: usize| -> Value {
        (0..count)
            .map(|i| json!({"id": format!("p{i}"), "type": "bool", "default": false, "label": "P"}))
            .collect()
    };
    let mut doc = field_doc(simple_ops());
    doc["params"] = params(limits::MAX_PARAMS);
    accepts(&doc);
    doc["params"] = params(limits::MAX_PARAMS + 1);
    rejects(&doc, Structural, "/params", "limit-exceeded");
    // Loop trip counts.
    let looped = |trips: u32| {
        field_doc(json!([
            ["loop", trips, 2],
            ["ld.time", 0, "seconds"],
            ["end"],
            ["st.out", "intensity", 0]
        ]))
    };
    accepts(&looped(limits::MAX_TRIP_PRODUCT));
    rejects(
        &looped(limits::MAX_TRIP_PRODUCT + 1),
        Structural,
        "/programs/0/ops/0/1",
        "out-of-range",
    );
}

#[test]
fn deeply_nested_json_is_rejected_before_any_decoding() {
    let mut nested = String::from("0");
    for _ in 0..512 {
        nested = format!("[{nested}]");
    }
    let text = format!(
        r#"{{"scene_version":"1.4","seed":1,"nodes":[{{"id":"n","kind":"program-field","params":{{"program":"f"}}}}],"edges":[],"output":"n","controls":[],"programs":[{{"id":"f","role":"field","ir_version":1,"regs":["fx"],"consts":[],"ops":[["ld.time",0,{nested}]]}}]}}"#
    );
    let error = validate_scene(text.as_bytes()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Structural);
}

#[test]
fn program_pools_count_toward_particle_and_memory_budgets() {
    let scene = accepts(&particle_doc(1_000, json!(["x", "y", "z"])));
    let inputs = SceneResourceInputs {
        columns: 16,
        rows: 8,
        sources: BTreeMap::new(),
        limits: SceneResourceLimits {
            core: ascii_core::Budget::new(1_000_000, 1_000_000, 1_000_000),
            max_particles: 20_000,
            max_decoders: 0,
            max_aggregate_memory_bytes: 1_000_000,
        },
    };
    let settings = [("scene.simulation-hz".to_owned(), json!(60))]
        .into_iter()
        .collect();
    let estimate = estimate_scene_resources(&scene, &inputs, &settings, 50).unwrap();
    assert_eq!(estimate.particles, 1_000);
    let frame_bytes = 16 * 8 * std::mem::size_of::<ascii_core::AsciiCell>() as u64;
    assert_eq!(estimate.aggregate_memory_bytes, frame_bytes + 1_000 * 3 * 4);

    let capped: BTreeMap<String, Value> = [
        ("scene.simulation-hz".to_owned(), json!(60)),
        ("scene.max-particles".to_owned(), json!(999)),
    ]
    .into_iter()
    .collect();
    assert_eq!(
        estimate_scene_resources(&scene, &inputs, &capped, 50),
        Err(SceneSemanticError::ResourceLimitExceeded(
            "effective scene.max-particles setting"
        ))
    );
}

#[test]
fn layout_overrides_cannot_retarget_program_node_parameters() {
    let mut doc = particle_doc(100, json!(["x"]));
    doc["layout"] = json!({
        "fit": "contain",
        "breakpoints": [{ "when": { "min_aspect": 2.0 }, "set": { "n.capacity": 10 } }]
    });
    let error = validate_scene_document(&bytes(&doc)).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Semantic);
    assert_eq!(error.location, "$.layout.breakpoints[0].set.n.capacity");
    // The same layout without program-node overrides is accepted.
    doc["layout"] = json!({ "fit": "contain" });
    let parsed = validate_scene_document(&bytes(&doc)).unwrap();
    assert_eq!(parsed.layout.unwrap().fit.as_deref(), Some("contain"));
}

// SDK-002: the program verifier and the grid-independent budget preflight run at import.

#[test]
fn import_runs_the_program_verifier_with_pointers_to_the_offending_op() {
    // A hand-edited program the decoder accepts but the verifier rejects: add.fx on an i32.
    rejects(
        &field_doc(json!([
            ["ld.time", 0, "seconds"],
            ["add.fx", 0, 0, 2],
            ["st.out", "intensity", 0]
        ])),
        ErrorKind::ProgramRejected,
        "/programs/0/ops/1/3",
        "type-mismatch",
    );
    // A field program that never stores a cell output on the else path.
    rejects(
        &field_doc(json!([["if", 3], ["st.out", "intensity", 0], ["end"]])),
        ErrorKind::ProgramRejected,
        "/programs/0",
        "missing-output",
    );
    // A loop of 256 trips around fbm2 with 6 octaves exceeds the static cost.
    rejects(
        &field_doc(json!([
            ["loop", 256, 2],
            ["vec2", 1, 0, 0],
            ["end"],
            ["st.out", "intensity", 0]
        ]))
        .pipe(|mut doc| {
            doc["programs"][0]["regs"] = json!(["fx", "vec2", "i32", "bool"]);
            doc["programs"][0]["ops"][1] = json!(["call", 0, "noise.fbm2", 1, 6]);
            doc
        }),
        ErrorKind::ProgramRejected,
        "/programs/0",
        "cost-exceeded",
    );
    // The reference document verifies.
    let full: Value = serde_json::from_str(FULL).unwrap();
    accepts(&full);
}

#[test]
fn import_rejects_scenes_whose_particle_work_cannot_fit_any_grid() {
    // 20,000 particles whose update costs about 300 units: 8 steps x 20,000 x 300 > 2^25.
    let mut doc = particle_doc(20_000, json!(["x"]));
    let heavy: Vec<Value> = std::iter::once(json!(["ld.state", 0, "x"]))
        .chain(std::iter::repeat_n(json!(["add.fx", 0, 0, 0]), 300))
        .chain(std::iter::once(json!(["st.state", "x", 0])))
        .collect();
    doc["programs"][1]["ops"] = Value::Array(heavy);
    rejects(&doc, ErrorKind::ProgramRejected, "/nodes", "program-budget");
    // The same pool with a light update fits.
    accepts(&particle_doc(20_000, json!(["x"])));
}

#[test]
fn programs_that_read_the_pointer_infer_the_pointer_capability() {
    let full: Value = serde_json::from_str(FULL).unwrap();
    let scene = accepts(&full);
    let mut manifest = manifest(&["scene-program-v1"]);
    manifest.capabilities.required.clear();
    manifest.capabilities.optional.clear();
    let feeds = SceneFeeds::default();
    let error = validate_scene_capabilities(&scene, &manifest, &feeds, &ScenePolicy::default())
        .unwrap_err();
    assert!(
        matches!(
            error,
            SceneSemanticError::InvalidCapability {
                capability: Capability::PointerPosition,
                ..
            }
        ),
        "{error:?}"
    );
    manifest.capabilities.optional = vec![Capability::PointerPosition];
    validate_scene_capabilities(&scene, &manifest, &feeds, &ScenePolicy::default()).unwrap();
    // A scene whose programs never read the pointer infers nothing.
    let quiet = accepts(&field_doc(simple_ops()));
    manifest.capabilities.optional.clear();
    validate_scene_capabilities(&quiet, &manifest, &feeds, &ScenePolicy::default()).unwrap();
}

trait Pipe: Sized {
    fn pipe(self, f: impl FnOnce(Self) -> Self) -> Self {
        f(self)
    }
}

impl Pipe for Value {}
