//! SDK-001: scene 1.4 program sections decode canonically, enforce every static limit with a
//! just-inside and just-outside fixture, and reject bad input with a JSON pointer to the
//! offending value.

use ascii_core::CancellationToken;
use ascii_program::limits::*;
use ascii_program::{
    ErrorCode, NodeBinding, NodeRef, OverlayLayoutParams, ParticleSystemParams, ProgramError,
    ProgramFieldParams, SceneProgram, decode_overlay_layout_at, decode_particle_system_at,
    decode_program_field_at, decode_sections, decode_sections_cancellable, encode,
    validate_bindings,
};
use serde_json::{Map, Value, json};

const FULL: &str = include_str!("fixtures/scene-1.4-full.json");

enum Owned {
    Field(ProgramFieldParams),
    Particles(ParticleSystemParams),
    Overlay(OverlayLayoutParams),
    Builtin,
}

/// The ascii-package pipeline minus the JSON schema: node parameters, sections, bindings.
fn check(document: &Value) -> Result<Option<SceneProgram>, ProgramError> {
    let mut owned = Vec::new();
    let mut ids = Vec::new();
    for (index, node) in document["nodes"].as_array().unwrap().iter().enumerate() {
        ids.push(node["id"].as_str().unwrap().to_owned());
        let params = &node["params"];
        owned.push(match node["kind"].as_str().unwrap() {
            "program-field" => Owned::Field(decode_program_field_at(params, Some(index))?),
            "particle-system" => Owned::Particles(decode_particle_system_at(params, Some(index))?),
            "overlay-layout" => Owned::Overlay(decode_overlay_layout_at(params, Some(index))?),
            _ => Owned::Builtin,
        });
    }
    let program = decode_sections(document)?;
    let nodes: Vec<NodeRef<'_>> = owned
        .iter()
        .zip(&ids)
        .map(|(owned, id)| NodeRef {
            id,
            binding: match owned {
                Owned::Field(params) => NodeBinding::ProgramField(params),
                Owned::Particles(params) => NodeBinding::ParticleSystem(params),
                Owned::Overlay(params) => NodeBinding::OverlayLayout(params),
                Owned::Builtin => NodeBinding::Builtin,
            },
        })
        .collect();
    validate_bindings(program.as_ref(), &nodes)?;
    Ok(program)
}

fn full() -> Value {
    serde_json::from_str(FULL).unwrap()
}

#[track_caller]
fn rejects(document: &Value, code: ErrorCode, pointer: &str) {
    let error = check(document).expect_err("document must be rejected");
    assert_eq!(
        (error.code, error.pointer.as_str()),
        (code, pointer),
        "{error}"
    );
}

#[track_caller]
fn accepts(document: &Value) {
    if let Err(error) = check(document) {
        panic!("document must be accepted: {error}");
    }
}

fn base(nodes: Value) -> Value {
    json!({
        "scene_version": "1.4", "seed": 1, "nodes": nodes, "edges": [],
        "output": "n", "controls": []
    })
}

fn field_program(id: &str, ops: Value) -> Value {
    json!({"id": id, "role": "field", "ir_version": 1,
           "regs": ["fx", "fx", "i32", "bool"], "consts": [65536], "ops": ops})
}

/// One program-field node running one field program with `ops`.
fn field_doc(ops: Value) -> Value {
    let mut doc = base(json!([{"id": "n", "kind": "program-field", "params": {"program": "f"}}]));
    doc["programs"] = json!([field_program("f", ops)]);
    doc
}

fn simple_ops() -> Value {
    json!([["ld.time", 0, "seconds"], ["st.out", "intensity", 0]])
}

fn particle_programs(update_ops: Value) -> Value {
    json!([
        {"id": "s", "role": "particle-spawn", "ir_version": 1, "regs": ["fx"], "consts": [0],
         "ops": [["ld.const", 0, 0], ["st.state", "x", 0]]},
        {"id": "u", "role": "particle-update", "ir_version": 1, "regs": ["fx", "bool"], "consts": [],
         "ops": update_ops},
        {"id": "d", "role": "particle-draw", "ir_version": 1, "regs": ["fx", "vec2"], "consts": [],
         "ops": [["ld.state", 0, "x"], ["vec2", 1, 0, 0], ["st.pos", 1], ["st.out", "intensity", 0]]}
    ])
}

fn particle_node(id: &str, capacity: u32, state: Value) -> Value {
    json!({"id": id, "kind": "particle-system", "params": {
        "capacity": capacity, "state": state, "spawn": "s", "update": "u", "draw": "d",
        "emit_per_step_max": 1}})
}

fn particle_doc() -> Value {
    let mut doc = base(json!([particle_node("n", 100, json!(["x"]))]));
    doc["programs"] = particle_programs(json!([["ld.state", 0, "x"], ["st.state", "x", 0]]));
    doc
}

fn overlay_doc(widgets: Value) -> Value {
    base(json!([{"id": "n", "kind": "overlay-layout", "params": {"widgets": widgets}}]))
}

fn style_doc(style: Value) -> Value {
    let mut doc = overlay_doc(json!([{"id": "root", "type": "box"}]));
    let mut tables = json!({"properties": [], "conditions": [], "rules": [], "keyframes": [],
                            "animations": [], "transitions": []});
    for (key, value) in style.as_object().unwrap() {
        tables[key] = value.clone();
    }
    doc["style"] = tables;
    doc
}

#[test]
fn full_fixture_decodes_binds_and_round_trips_canonically() {
    let document = full();
    let program = check(&document).unwrap().expect("sections are present");
    assert!(program.has_sections());
    assert_eq!(program.params().len(), 6);
    assert_eq!(program.programs().len(), 4);
    assert!(program.program("stars-draw").unwrap().reads_pointer());
    assert!(!program.program("aurora").unwrap().reads_pointer());
    let style = program.style.as_ref().unwrap();
    assert_eq!(style.rules.len(), 10);
    assert_eq!(style.conditions.len(), 8);
    assert!(style.property("--warp").is_some());

    // encode(decode(x)) reproduces every section exactly.
    let mut encoded = Map::new();
    encode::encode_sections(&program, &mut encoded);
    for key in ascii_program::SECTION_KEYS {
        assert_eq!(encoded[key], document[key], "{key}");
    }
    // And the node parameters too.
    for (index, node) in document["nodes"].as_array().unwrap().iter().enumerate() {
        let params = &node["params"];
        let reencoded = match node["kind"].as_str().unwrap() {
            "program-field" => {
                encode::encode_program_field(&decode_program_field_at(params, Some(index)).unwrap())
            }
            "particle-system" => encode::encode_particle_system(
                &decode_particle_system_at(params, Some(index)).unwrap(),
            ),
            "overlay-layout" => encode::encode_overlay_layout(
                &decode_overlay_layout_at(params, Some(index)).unwrap(),
            ),
            _ => continue,
        };
        assert_eq!(&reencoded, params, "{}", node["id"]);
    }
    // Decoding the canonical encoding again is the identity.
    let mut again = document.clone();
    for (key, value) in encoded {
        again[key] = value;
    }
    assert_eq!(check(&again).unwrap(), Some(program));
}

#[test]
fn documents_without_sections_decode_to_none_and_each_kind_has_a_minimal_document() {
    assert_eq!(
        decode_sections(&json!({"scene_version": "1.4"})).unwrap(),
        None
    );
    accepts(&field_doc(simple_ops()));
    accepts(&particle_doc());
    accepts(&overlay_doc(json!([{"id": "root", "type": "box"}])));
    // An empty section is still a section.
    let program = decode_sections(&json!({"params": []})).unwrap().unwrap();
    assert!(program.has_sections());
}

#[test]
fn float_literals_and_out_of_range_integers_are_rejected_with_pointers() {
    let mut doc = field_doc(simple_ops());
    doc["programs"][0]["consts"] = json!([0.5]);
    rejects(&doc, ErrorCode::FloatLiteral, "/programs/0/consts/0");
    doc["programs"][0]["consts"] = json!([1.0]);
    rejects(&doc, ErrorCode::FloatLiteral, "/programs/0/consts/0");
    doc["programs"][0]["consts"] = json!([2_147_483_648_i64]);
    rejects(&doc, ErrorCode::OutOfRange, "/programs/0/consts/0");
    doc["programs"][0]["consts"] = json!([u64::MAX]);
    rejects(&doc, ErrorCode::OutOfRange, "/programs/0/consts/0");
    doc["programs"][0]["consts"] = json!(["NaN"]);
    rejects(&doc, ErrorCode::WrongType, "/programs/0/consts/0");
    doc["programs"][0]["consts"] = json!([i32::MIN, i32::MAX]);
    accepts(&doc);

    let doc = field_doc(json!([
        ["ld.time", 0.0, "seconds"],
        ["st.out", "intensity", 0]
    ]));
    rejects(&doc, ErrorCode::FloatLiteral, "/programs/0/ops/0/1");

    let mut doc = field_doc(simple_ops());
    doc["params"] =
        json!([{"id": "p", "type": "number", "default": 0.5, "min": 0, "max": 1, "label": "P"}]);
    rejects(&doc, ErrorCode::FloatLiteral, "/params/0/default");

    let doc = style_doc(
        json!({"rules": [{"decls": [{"prop": "--intensity-gamma", "value": {"num": 1.5}}]}]}),
    );
    rejects(
        &doc,
        ErrorCode::FloatLiteral,
        "/style/rules/0/decls/0/value/num",
    );
    let doc = style_doc(
        json!({"rules": [{"decls": [{"prop": "--intensity-gamma", "value": {"num": 98304}}]}]}),
    );
    accepts(&doc);
}

#[test]
fn unknown_mnemonics_intrinsics_and_operand_shapes_are_rejected() {
    let doc = field_doc(json!([["jmp", 0], ["st.out", "intensity", 0]]));
    rejects(&doc, ErrorCode::UnknownMnemonic, "/programs/0/ops/0/0");
    let doc = field_doc(json!([["call", 0, "eval", 1], ["st.out", "intensity", 0]]));
    rejects(&doc, ErrorCode::UnknownIntrinsic, "/programs/0/ops/0/2");
    let doc = field_doc(json!([["add.fx", 0, 1], ["st.out", "intensity", 0]]));
    rejects(&doc, ErrorCode::OperandCount, "/programs/0/ops/0");
    let doc = field_doc(json!([["call", 0, "atan2", 1], ["st.out", "intensity", 0]]));
    rejects(&doc, ErrorCode::OperandCount, "/programs/0/ops/0");
    let doc = field_doc(json!([["add.fx", 0, "r1", 1], ["st.out", "intensity", 0]]));
    rejects(&doc, ErrorCode::OperandKind, "/programs/0/ops/0/2");
    let doc = field_doc(json!([["ld.cell", 0, 3], ["st.out", "intensity", 0]]));
    rejects(&doc, ErrorCode::OperandKind, "/programs/0/ops/0/2");
    let doc = field_doc(json!([["ld.cell", 0, "mouse"], ["st.out", "intensity", 0]]));
    rejects(&doc, ErrorCode::UnknownKeyword, "/programs/0/ops/0/2");
    let doc = field_doc(json!([["add.fx", 0, 1, 4], ["st.out", "intensity", 0]]));
    rejects(&doc, ErrorCode::OutOfRange, "/programs/0/ops/0/3");
    let doc = field_doc(json!([["ld.const", 0, 1], ["st.out", "intensity", 0]]));
    rejects(&doc, ErrorCode::OutOfRange, "/programs/0/ops/0/2");
    let doc = field_doc(json!([[], ["st.out", "intensity", 0]]));
    rejects(&doc, ErrorCode::OperandCount, "/programs/0/ops/0");
    let doc = field_doc(json!(["ld.time"]));
    rejects(&doc, ErrorCode::WrongType, "/programs/0/ops/0");
    // A smuggled blob instead of an op array.
    let doc = field_doc(json!("bGQuY29uc3QgMCAw"));
    rejects(&doc, ErrorCode::WrongType, "/programs/0/ops");
    let mut doc = field_doc(simple_ops());
    doc["programs"][0]["ir_version"] = json!(2);
    rejects(
        &doc,
        ErrorCode::UnsupportedIrVersion,
        "/programs/0/ir_version",
    );
    doc["programs"][0]["ir_version"] = json!(1);
    doc["programs"][0]["regs"] = json!(["f64"]);
    rejects(&doc, ErrorCode::UnknownKeyword, "/programs/0/regs/0");
}

#[test]
fn control_flow_must_balance_and_loops_need_constant_bounded_trips() {
    let tail = |mut ops: Vec<Value>| {
        ops.push(json!(["st.out", "intensity", 0]));
        field_doc(Value::Array(ops))
    };
    rejects(
        &tail(vec![json!(["if", 3])]),
        ErrorCode::UnbalancedControl,
        "/programs/0/ops/0",
    );
    rejects(
        &tail(vec![json!(["end"])]),
        ErrorCode::UnbalancedControl,
        "/programs/0/ops/0",
    );
    rejects(
        &tail(vec![json!(["else"])]),
        ErrorCode::UnbalancedControl,
        "/programs/0/ops/0",
    );
    rejects(
        &tail(vec![
            json!(["if", 3]),
            json!(["else"]),
            json!(["else"]),
            json!(["end"]),
        ]),
        ErrorCode::UnbalancedControl,
        "/programs/0/ops/2",
    );
    rejects(
        &tail(vec![json!(["break_if", 3])]),
        ErrorCode::UnbalancedControl,
        "/programs/0/ops/0",
    );
    rejects(
        &tail(vec![
            json!(["if", 3]),
            json!(["continue_if", 3]),
            json!(["end"]),
        ]),
        ErrorCode::UnbalancedControl,
        "/programs/0/ops/1",
    );
    rejects(
        &tail(vec![
            json!(["loop", 4, 2]),
            json!(["if", 3]),
            json!(["end"]),
        ]),
        ErrorCode::UnbalancedControl,
        "/programs/0/ops/0",
    );
    accepts(&tail(vec![
        json!(["loop", 4, 2]),
        json!(["if", 3]),
        json!(["continue_if", 3]),
        json!(["else"]),
        json!(["break_if", 3]),
        json!(["end"]),
        json!(["end"]),
    ]));
    // Trip counts: 1..=256, constant integers only.
    for (trip, ok) in [(1, true), (256, true), (0, false), (257, false)] {
        let doc = tail(vec![json!(["loop", trip, 2]), json!(["end"])]);
        if ok {
            accepts(&doc);
        } else {
            rejects(&doc, ErrorCode::OutOfRange, "/programs/0/ops/0/1");
        }
    }
    rejects(
        &tail(vec![json!(["loop", "p", 2]), json!(["end"])]),
        ErrorCode::OperandKind,
        "/programs/0/ops/0/1",
    );
    // Trip product 16 x 16 = 256 is the limit; 16 x 17 is over.
    accepts(&tail(vec![
        json!(["loop", 16, 2]),
        json!(["loop", 16, 2]),
        json!(["end"]),
        json!(["end"]),
    ]));
    rejects(
        &tail(vec![
            json!(["loop", 16, 2]),
            json!(["loop", 17, 2]),
            json!(["end"]),
            json!(["end"]),
        ]),
        ErrorCode::LimitExceeded,
        "/programs/0/ops/1/1",
    );
    // Loop nesting 3 is the limit; the product is checked through intervening ifs.
    let nested = |depth: usize| {
        let mut ops = Vec::new();
        for _ in 0..depth {
            ops.push(json!(["loop", 1, 2]));
            ops.push(json!(["if", 3]));
        }
        for _ in 0..depth {
            ops.push(json!(["end"]));
            ops.push(json!(["end"]));
        }
        tail(ops)
    };
    accepts(&nested(MAX_LOOP_NESTING));
    rejects(
        &nested(MAX_LOOP_NESTING + 1),
        ErrorCode::LimitExceeded,
        "/programs/0/ops/6",
    );
    rejects(
        &tail(vec![
            json!(["loop", 8, 2]),
            json!(["if", 3]),
            json!(["loop", 33, 2]),
            json!(["end"]),
            json!(["end"]),
            json!(["end"]),
        ]),
        ErrorCode::LimitExceeded,
        "/programs/0/ops/2/1",
    );
    // Block nesting of ifs is bounded too.
    let ifs = |depth: usize| {
        let mut ops = vec![json!(["if", 3]); depth];
        ops.extend(vec![json!(["end"]); depth]);
        tail(ops)
    };
    accepts(&ifs(MAX_BLOCK_NESTING));
    rejects(
        &ifs(MAX_BLOCK_NESTING + 1),
        ErrorCode::LimitExceeded,
        "/programs/0/ops/64",
    );
}

#[test]
fn role_specific_loads_and_outputs_are_enforced() {
    let doc = field_doc(json!([["recycle"], ["st.out", "intensity", 0]]));
    rejects(&doc, ErrorCode::RoleViolation, "/programs/0/ops/0/0");
    let doc = field_doc(json!([["ld.slot", 2], ["st.out", "intensity", 0]]));
    rejects(&doc, ErrorCode::RoleViolation, "/programs/0/ops/0/0");
    let doc = field_doc(json!([["st.state", "x", 0]]));
    rejects(&doc, ErrorCode::RoleViolation, "/programs/0/ops/0/0");
    let mut doc = particle_doc();
    doc["programs"][2]["ops"] = json!([["ld.cell", 1, "pos"], ["st.pos", 1]]);
    rejects(&doc, ErrorCode::RoleViolation, "/programs/2/ops/0/0");
    let mut doc = particle_doc();
    doc["programs"][0]["ops"] = json!([["ld.state", 0, "x"], ["st.state", "x", 0]]);
    rejects(&doc, ErrorCode::RoleViolation, "/programs/0/ops/0/0");
    let mut doc = particle_doc();
    doc["programs"][1]["ops"] = json!([["ld.state", 0, "x"], ["st.out", "intensity", 0]]);
    rejects(&doc, ErrorCode::RoleViolation, "/programs/1/ops/1/0");
    let mut doc = particle_doc();
    doc["programs"][1]["ops"] = json!([["ld.slot", 0], ["recycle"]]);
    accepts(&doc);
}

#[test]
fn dangling_and_mistyped_references_are_rejected() {
    // Program -> parameter and custom property.
    let doc = field_doc(json!([
        ["ld.param", 0, "speed"],
        ["st.out", "intensity", 0]
    ]));
    rejects(&doc, ErrorCode::DanglingReference, "/programs/0/ops/0/2");
    let doc = field_doc(json!([["ld.var", 0, "--warp"], ["st.out", "intensity", 0]]));
    rejects(&doc, ErrorCode::DanglingReference, "/programs/0/ops/0/2");
    // Node -> program.
    let mut doc = field_doc(simple_ops());
    doc["nodes"][0]["params"]["program"] = json!("missing");
    rejects(
        &doc,
        ErrorCode::DanglingReference,
        "/nodes/0/params/program",
    );
    // A field program used as a particle updater.
    let mut doc = particle_doc();
    doc["programs"]
        .as_array_mut()
        .unwrap()
        .push(field_program("f", simple_ops()));
    doc["nodes"][0]["params"]["update"] = json!("f");
    rejects(&doc, ErrorCode::ReferenceKind, "/nodes/0/params/update");
    // Program -> state field of the node.
    let mut doc = particle_doc();
    doc["programs"][1]["ops"] = json!([["ld.state", 0, "x"], ["st.state", "vx", 0]]);
    rejects(&doc, ErrorCode::DanglingReference, "/programs/1/ops/1/1");
    // Node -> int parameter.
    let mut doc = particle_doc();
    doc["nodes"][0]["params"]["active_param"] = json!("count");
    rejects(
        &doc,
        ErrorCode::DanglingReference,
        "/nodes/0/params/active_param",
    );
    doc["params"] =
        json!([{"id": "count", "type": "number", "default": 0, "min": 0, "max": 1, "label": "C"}]);
    rejects(
        &doc,
        ErrorCode::ReferenceKind,
        "/nodes/0/params/active_param",
    );
    doc["params"] =
        json!([{"id": "count", "type": "int", "default": 0, "min": 0, "max": 1, "label": "C"}]);
    accepts(&doc);
    // Unreferenced and duplicate programs.
    let mut doc = field_doc(simple_ops());
    doc["programs"]
        .as_array_mut()
        .unwrap()
        .push(field_program("g", simple_ops()));
    rejects(&doc, ErrorCode::Unreferenced, "/programs/1");
    doc["programs"][1]["id"] = json!("f");
    rejects(&doc, ErrorCode::DuplicateId, "/programs/1/id");
    // Style -> node and widget.
    let doc = style_doc(
        json!({"rules": [{"node": "nope", "decls": [{"prop": "opacity", "value": {"num": 0}}]}]}),
    );
    rejects(&doc, ErrorCode::DanglingReference, "/style/rules/0/node");
    let doc = style_doc(
        json!({"rules": [{"node": "n", "widget": "nope", "decls": [{"prop": "gap", "value": {"num": 0}}]}]}),
    );
    rejects(&doc, ErrorCode::DanglingReference, "/style/rules/0/widget");
    let mut doc = field_doc(simple_ops());
    doc["style"] = json!({"properties": [], "conditions": [], "keyframes": [], "animations": [], "transitions": [],
        "rules": [{"node": "n", "widget": "root", "decls": [{"prop": "gap", "value": {"num": 0}}]}]});
    rejects(&doc, ErrorCode::ReferenceKind, "/style/rules/0/node");
    let doc = style_doc(json!({
        "conditions": [{"container": {"node": "n", "widget": "x"}, "feature": "width", "cmp": "lt", "value": {"len": 65536, "unit": "cells"}}],
        "rules": [{"when": 0, "decls": [{"prop": "color", "value": {"color": "#00000000"}}]}]}));
    rejects(
        &doc,
        ErrorCode::DanglingReference,
        "/style/conditions/0/container/widget",
    );
    // Style -> parameters, properties, conditions, animations, transitions.
    let doc =
        style_doc(json!({"rules": [{"decls": [{"prop": "color", "value": {"param": "tint"}}]}]}));
    rejects(
        &doc,
        ErrorCode::DanglingReference,
        "/style/rules/0/decls/0/value/param",
    );
    let doc =
        style_doc(json!({"rules": [{"decls": [{"prop": "color", "value": {"var": "--x"}}]}]}));
    rejects(
        &doc,
        ErrorCode::DanglingReference,
        "/style/rules/0/decls/0/value/var",
    );
    let doc = style_doc(json!({"rules": [{"decls": [{"prop": "--x", "value": {"num": 0}}]}]}));
    rejects(
        &doc,
        ErrorCode::DanglingReference,
        "/style/rules/0/decls/0/prop",
    );
    let doc = style_doc(
        json!({"rules": [{"when": 0, "decls": [{"prop": "color", "value": {"color": "#00000000"}}]}]}),
    );
    rejects(&doc, ErrorCode::DanglingReference, "/style/rules/0/when");
    let doc = style_doc(
        json!({"rules": [{"node": "n", "decls": [{"prop": "animation", "value": {"anims": [0]}}]}]}),
    );
    rejects(
        &doc,
        ErrorCode::DanglingReference,
        "/style/rules/0/decls/0/value/anims/0",
    );
    let doc = style_doc(json!({"conditions": [{"not": 0}]}));
    rejects(
        &doc,
        ErrorCode::DanglingReference,
        "/style/conditions/0/not",
    );
    let doc = style_doc(
        json!({"conditions": [{"feature": "orientation", "cmp": "eq", "value": {"kw": "portrait"}}]}),
    );
    rejects(&doc, ErrorCode::Unreferenced, "/style/conditions/0");
}

#[test]
fn style_tables_reject_misapplied_properties_and_values() {
    let decl = |rule: Value| style_doc(json!({"rules": [rule]}));
    // flex/grid only for overlay widgets; layer box properties only for layers.
    rejects(
        &decl(json!({"node": "n", "decls": [{"prop": "gap", "value": {"num": 0}}]})),
        ErrorCode::Inconsistent,
        "/style/rules/0/decls/0/prop",
    );
    rejects(
        &decl(
            json!({"node": "n", "widget": "root", "decls": [{"prop": "object-fit", "value": {"kw": "cover"}}]}),
        ),
        ErrorCode::Inconsistent,
        "/style/rules/0/decls/0/prop",
    );
    rejects(
        &decl(json!({"decls": [{"prop": "opacity", "value": {"num": 0}}]})),
        ErrorCode::Inconsistent,
        "/style/rules/0/decls/0/prop",
    );
    // object-fit: fill is rejected because the engine never stretches.
    rejects(
        &decl(json!({"node": "n", "decls": [{"prop": "object-fit", "value": {"kw": "fill"}}]})),
        ErrorCode::UnknownKeyword,
        "/style/rules/0/decls/0/value/kw",
    );
    rejects(
        &decl(json!({"node": "n", "decls": [{"prop": "filter", "value": {"kw": "none"}}]})),
        ErrorCode::UnknownKeyword,
        "/style/rules/0/decls/0/prop",
    );
    rejects(
        &decl(json!({"node": "n", "decls": [{"prop": "opacity", "value": {"kw": "important"}}]})),
        ErrorCode::UnknownKeyword,
        "/style/rules/0/decls/0/value/kw",
    );
    rejects(
        &decl(
            json!({"node": "n", "decls": [{"prop": "opacity", "value": {"num": 0}}, {"prop": "opacity", "value": {"num": 1}}]}),
        ),
        ErrorCode::DuplicateId,
        "/style/rules/0/decls/1/prop",
    );
    rejects(
        &decl(json!({"node": "n", "decls": [{"prop": "color", "value": {"color": "#FFFFFFFF"}}]})),
        ErrorCode::InvalidName,
        "/style/rules/0/decls/0/value/color",
    );
    rejects(
        &decl(
            json!({"node": "n", "decls": [{"prop": "color", "value": {"len": 1, "unit": "px"}}]}),
        ),
        ErrorCode::WrongType,
        "/style/rules/0/decls/0/value",
    );
    rejects(
        &decl(
            json!({"node": "n", "decls": [{"prop": "width", "value": {"len": 1, "unit": "furlong"}}]}),
        ),
        ErrorCode::UnknownKeyword,
        "/style/rules/0/decls/0/value/unit",
    );
    rejects(
        &decl(json!({"node": "n", "decls": [{"prop": "width", "value": {"len": 1}}]})),
        ErrorCode::MissingField,
        "/style/rules/0/decls/0/value/unit",
    );
    rejects(
        &decl(
            json!({"node": "n", "decls": [{"prop": "width", "value": {"len": 1, "unit": "px", "num": 2}}]}),
        ),
        ErrorCode::UnknownField,
        "/style/rules/0/decls/0/value/num",
    );
    rejects(
        &decl(
            json!({"node": "n", "decls": [{"prop": "width", "value": {"expr": [{"len": 1, "unit": "px"}, "add"]}}]}),
        ),
        ErrorCode::Inconsistent,
        "/style/rules/0/decls/0/value/expr/1",
    );
    rejects(
        &decl(
            json!({"node": "n", "decls": [{"prop": "width", "value": {"expr": [{"len": 1, "unit": "px"}, {"len": 1, "unit": "px"}]}}]}),
        ),
        ErrorCode::Inconsistent,
        "/style/rules/0/decls/0/value/expr",
    );
    rejects(
        &decl(
            json!({"node": "n", "decls": [{"prop": "transform", "value": {"call": "rotate", "args": [{"len": 1, "unit": "px"}]}}]}),
        ),
        ErrorCode::WrongType,
        "/style/rules/0/decls/0/value/args/0",
    );
    rejects(
        &decl(
            json!({"node": "n", "decls": [{"prop": "transform", "value": {"call": "skew", "args": [{"angle": 1}]}}]}),
        ),
        ErrorCode::UnknownKeyword,
        "/style/rules/0/decls/0/value/call",
    );
    rejects(
        &decl(json!({"node": "n", "decls": [{"prop": "--glyph-ramp", "value": {"glyphs": [10]}}]})),
        ErrorCode::OutOfRange,
        "/style/rules/0/decls/0/value/glyphs/0",
    );
    // var(--param-*) is reserved; parameters are read with `param`.
    let mut doc = decl(json!({"decls": [{"prop": "color", "value": {"var": "--param-tint"}}]}));
    doc["params"] = json!([{"id": "tint", "type": "color", "default": "#00000000", "label": "T"}]);
    rejects(
        &doc,
        ErrorCode::InvalidName,
        "/style/rules/0/decls/0/value/var",
    );
    let doc = style_doc(
        json!({"properties": [{"name": "--param-x", "syntax": "number", "inherits": false, "initial": {"num": 0}}]}),
    );
    rejects(&doc, ErrorCode::InvalidName, "/style/properties/0/name");
    let doc = style_doc(
        json!({"properties": [{"name": "--glyph-ramp", "syntax": "glyphs", "inherits": true, "initial": {"glyphs": [32]}}]}),
    );
    rejects(&doc, ErrorCode::InvalidName, "/style/properties/0/name");
    let doc = style_doc(
        json!({"properties": [{"name": "--x", "syntax": "length", "inherits": false, "initial": {"color": "#00000000"}}]}),
    );
    rejects(&doc, ErrorCode::WrongType, "/style/properties/0/initial");
    let doc = style_doc(json!({"properties": [
        {"name": "--x", "syntax": "number", "inherits": false, "initial": {"num": 0}},
        {"name": "--y", "syntax": "number", "inherits": false, "initial": {"var": "--x"}}]}));
    rejects(&doc, ErrorCode::Inconsistent, "/style/properties/1/initial");
    // Conditions: keyword features compare with eq; lengths must be absolute.
    let cond = |condition: Value| {
        style_doc(
            json!({"conditions": [condition], "rules": [{"when": 0, "decls": [{"prop": "color", "value": {"color": "#00000000"}}]}]}),
        )
    };
    rejects(
        &cond(json!({"feature": "orientation", "cmp": "lt", "value": {"kw": "portrait"}})),
        ErrorCode::Inconsistent,
        "/style/conditions/0/cmp",
    );
    rejects(
        &cond(json!({"feature": "width", "cmp": "lt", "value": {"len": 1, "unit": "%"}})),
        ErrorCode::WrongType,
        "/style/conditions/0/value",
    );
    rejects(
        &cond(json!({"feature": "width", "cmp": "lt", "value": {"var": "--x"}})),
        ErrorCode::Inconsistent,
        "/style/conditions/0/value",
    );
    rejects(
        &cond(
            json!({"container": {"node": "n"}, "feature": "resolution", "cmp": "gt", "value": {"num": 1}}),
        ),
        ErrorCode::Inconsistent,
        "/style/conditions/0/feature",
    );
    rejects(
        &cond(json!({"feature": "hover", "cmp": "eq", "value": {"kw": "none"}})),
        ErrorCode::UnknownKeyword,
        "/style/conditions/0/feature",
    );
    accepts(&cond(
        json!({"feature": "aspect-ratio", "cmp": "gt", "value": {"num": 116508}}),
    ));
    // Keyframe offsets increase strictly; only animatable properties animate.
    let frames = |stops: Value| {
        style_doc(json!({
            "keyframes": [{"name": "k", "stops": stops}],
            "animations": [{"keyframes": 0, "duration_ms": 1000, "delay_ms": 0, "iterations": 65536,
                "direction": "normal", "fill_mode": "both", "play_state": "running", "easing": {"kw": "linear"}}],
            "rules": [{"node": "n", "decls": [{"prop": "animation", "value": {"anims": [0]}}]}]}))
    };
    accepts(&frames(
        json!([{"at": 0, "decls": [{"prop": "opacity", "value": {"num": 0}}]}]),
    ));
    rejects(
        &frames(
            json!([{"at": 0, "decls": [{"prop": "opacity", "value": {"num": 0}}]},
                       {"at": 0, "decls": [{"prop": "opacity", "value": {"num": 1}}]}]),
        ),
        ErrorCode::Inconsistent,
        "/style/keyframes/0/stops/1/at",
    );
    rejects(
        &frames(json!([{"at": 65537, "decls": [{"prop": "opacity", "value": {"num": 0}}]}])),
        ErrorCode::OutOfRange,
        "/style/keyframes/0/stops/0/at",
    );
    rejects(
        &frames(json!([{"at": 0, "decls": [{"prop": "display", "value": {"kw": "none"}}]}])),
        ErrorCode::Inconsistent,
        "/style/keyframes/0/stops/0/decls/0/prop",
    );
    rejects(
        &frames(
            json!([{"at": 0, "easing": {"call": "cubic-bezier", "args": [{"num": 70000}, {"num": 0}, {"num": 0}, {"num": 0}]},
                        "decls": [{"prop": "opacity", "value": {"num": 0}}]}]),
        ),
        ErrorCode::OutOfRange,
        "/style/keyframes/0/stops/0/easing/args/0",
    );
}

#[test]
fn node_parameters_and_widgets_are_closed_and_bounded() {
    let mut doc = particle_doc();
    doc["nodes"][0]["params"]["emit_per_step_max"] = json!(101);
    rejects(
        &doc,
        ErrorCode::OutOfRange,
        "/nodes/0/params/emit_per_step_max",
    );
    let mut doc = particle_doc();
    doc["nodes"][0]["params"]["state"] = json!(["x", "x"]);
    rejects(&doc, ErrorCode::DuplicateId, "/nodes/0/params/state/1");
    let mut doc = particle_doc();
    doc["nodes"][0]["params"]["script"] = json!("x");
    rejects(&doc, ErrorCode::UnknownField, "/nodes/0/params/script");

    rejects(
        &overlay_doc(json!([{"id": "t", "type": "text", "text": "x"}])),
        ErrorCode::Inconsistent,
        "/nodes/0/params/widgets/0/type",
    );
    rejects(
        &overlay_doc(json!([{"id": "r", "type": "box", "parent": 0}])),
        ErrorCode::Inconsistent,
        "/nodes/0/params/widgets/0/parent",
    );
    rejects(
        &overlay_doc(json!([{"id": "r", "type": "box"}, {"id": "t", "type": "text", "text": "a"}])),
        ErrorCode::MissingField,
        "/nodes/0/params/widgets/1/parent",
    );
    rejects(
        &overlay_doc(
            json!([{"id": "r", "type": "box"}, {"id": "t", "type": "text", "parent": 1, "text": "a"}]),
        ),
        ErrorCode::DanglingReference,
        "/nodes/0/params/widgets/1/parent",
    );
    rejects(
        &overlay_doc(
            json!([{"id": "r", "type": "box"}, {"id": "t", "type": "text", "parent": 0, "text": "a"},
                            {"id": "u", "type": "text", "parent": 1, "text": "b"}]),
        ),
        ErrorCode::ReferenceKind,
        "/nodes/0/params/widgets/2/parent",
    );
    rejects(
        &overlay_doc(
            json!([{"id": "r", "type": "box"}, {"id": "c", "type": "clock", "parent": 0, "format": "%H:%M"}]),
        ),
        ErrorCode::UnknownKeyword,
        "/nodes/0/params/widgets/1/format",
    );
    rejects(
        &overlay_doc(
            json!([{"id": "r", "type": "box"}, {"id": "t", "type": "text", "parent": 0, "text": "a\u{202e}b"}]),
        ),
        ErrorCode::InvalidName,
        "/nodes/0/params/widgets/1/text",
    );
    rejects(
        &overlay_doc(json!([{"id": "r", "type": "box"}, {"id": "r", "type": "box", "parent": 0}])),
        ErrorCode::DuplicateId,
        "/nodes/0/params/widgets/1/id",
    );
    rejects(
        &overlay_doc(json!([{"id": "r", "type": "box", "text": "x"}])),
        ErrorCode::UnknownField,
        "/nodes/0/params/widgets/0/text",
    );
}

/// A document with `count` field programs of `ops_each` ops, each run by its own node.
fn many_programs(count: usize, ops_each: usize) -> Value {
    let ops: Vec<Value> =
        std::iter::repeat_n(json!(["ld.time", 0, "seconds"]), ops_each.max(2) - 1)
            .chain([json!(["st.out", "intensity", 0])])
            .collect();
    let nodes: Vec<Value> = (0..count)
        .map(|i| json!({"id": format!("n{i}"), "kind": "program-field", "params": {"program": format!("p{i}")}}))
        .collect();
    let mut doc = base(Value::Array(nodes));
    doc["programs"] = (0..count)
        .map(|i| field_program(&format!("p{i}"), json!(ops.clone())))
        .collect();
    doc
}

#[test]
fn program_limits_have_just_inside_and_just_outside_fixtures() {
    accepts(&many_programs(MAX_PROGRAMS, 2));
    rejects(
        &many_programs(MAX_PROGRAMS + 1, 2),
        ErrorCode::LimitExceeded,
        "/programs",
    );

    accepts(&many_programs(1, MAX_OPS_PER_PROGRAM));
    rejects(
        &many_programs(1, MAX_OPS_PER_PROGRAM + 1),
        ErrorCode::LimitExceeded,
        "/programs/0/ops",
    );

    accepts(&many_programs(4, MAX_OPS_PER_SCENE / 4));
    let mut over = many_programs(5, MAX_OPS_PER_SCENE / 4);
    over["programs"][4]["ops"] = json!([["ld.time", 0, "seconds"]]);
    rejects(&over, ErrorCode::LimitExceeded, "/programs/4/ops");

    let mut doc = field_doc(simple_ops());
    doc["programs"][0]["regs"] = json!(vec!["fx"; MAX_REGISTERS]);
    accepts(&doc);
    doc["programs"][0]["regs"] = json!(vec!["fx"; MAX_REGISTERS + 1]);
    rejects(&doc, ErrorCode::LimitExceeded, "/programs/0/regs");

    let mut doc = field_doc(simple_ops());
    doc["programs"][0]["consts"] = json!(vec![7; MAX_CONSTANTS]);
    accepts(&doc);
    doc["programs"][0]["consts"] = json!(vec![7; MAX_CONSTANTS + 1]);
    rejects(&doc, ErrorCode::LimitExceeded, "/programs/0/consts");

    for (octaves, ok) in [(1, true), (6, true), (0, false), (7, false)] {
        let mut doc = field_doc(json!([
            ["ld.cell", 0, "pos"],
            ["call", 1, "noise.fbm2", 0, octaves],
            ["st.out", "intensity", 1]
        ]));
        doc["programs"][0]["regs"] = json!(["vec2", "fx"]);
        if ok {
            accepts(&doc);
        } else {
            rejects(&doc, ErrorCode::OutOfRange, "/programs/0/ops/1/4");
        }
    }
}

#[test]
fn particle_limits_have_just_inside_and_just_outside_fixtures() {
    for (capacity, ok) in [
        (1, true),
        (MAX_PARTICLE_CAPACITY, true),
        (0, false),
        (MAX_PARTICLE_CAPACITY + 1, false),
    ] {
        let mut doc = particle_doc();
        doc["nodes"][0]["params"]["capacity"] = json!(capacity);
        if ok {
            accepts(&doc);
        } else {
            rejects(&doc, ErrorCode::OutOfRange, "/nodes/0/params/capacity");
        }
    }
    let fields: Vec<String> = (0..=MAX_STATE_FIELDS).map(|i| format!("f{i}")).collect();
    let mut doc = particle_doc();
    let mut inside = fields[..MAX_STATE_FIELDS].to_vec();
    inside[0] = "x".into();
    doc["nodes"][0]["params"]["state"] = json!(inside);
    accepts(&doc);
    let mut outside = fields.clone();
    outside[0] = "x".into();
    doc["nodes"][0]["params"]["state"] = json!(outside);
    rejects(&doc, ErrorCode::LimitExceeded, "/nodes/0/params/state");

    // Scene-wide capacity: 10000 + 10000 fits, 10000 + 10001 does not.
    let mut doc = base(json!([
        particle_node("a", 10_000, json!(["x"])),
        particle_node("b", 10_000, json!(["x"]))
    ]));
    doc["programs"] = particle_programs(json!([["ld.state", 0, "x"], ["st.state", "x", 0]]));
    accepts(&doc);
    doc["nodes"][1]["params"]["capacity"] = json!(10_001);
    rejects(&doc, ErrorCode::LimitExceeded, "/nodes/1/params/capacity");
}

#[test]
fn widget_limits_have_just_inside_and_just_outside_fixtures() {
    let flat = |count: usize| {
        let mut widgets = vec![json!({"id": "root", "type": "box"})];
        widgets.extend(
            (1..count)
                .map(|i| json!({"id": format!("w{i}"), "type": "text", "parent": 0, "text": "x"})),
        );
        overlay_doc(Value::Array(widgets))
    };
    accepts(&flat(MAX_WIDGETS));
    rejects(
        &flat(MAX_WIDGETS + 1),
        ErrorCode::LimitExceeded,
        "/nodes/0/params/widgets",
    );
    let deep = |depth: usize| {
        let widgets: Vec<Value> = (0..depth)
            .map(|i| match i {
                0 => json!({"id": "w0", "type": "box"}),
                _ => json!({"id": format!("w{i}"), "type": "box", "parent": i - 1}),
            })
            .collect();
        overlay_doc(Value::Array(widgets))
    };
    accepts(&deep(MAX_WIDGET_DEPTH));
    rejects(
        &deep(MAX_WIDGET_DEPTH + 1),
        ErrorCode::LimitExceeded,
        "/nodes/0/params/widgets/8/parent",
    );
    let text = |scalars: usize| {
        overlay_doc(
            json!([{"id": "r", "type": "box"}, {"id": "t", "type": "text", "parent": 0, "text": "é".repeat(scalars)}]),
        )
    };
    accepts(&text(MAX_WIDGET_TEXT_SCALARS));
    rejects(
        &text(MAX_WIDGET_TEXT_SCALARS + 1),
        ErrorCode::InvalidName,
        "/nodes/0/params/widgets/1/text",
    );
}

fn rule(decls: Value) -> Value {
    json!({"node": "n", "decls": decls})
}

#[test]
fn param_and_style_limits_have_just_inside_and_just_outside_fixtures() {
    let params = |count: usize| {
        let mut doc = overlay_doc(json!([{"id": "root", "type": "box"}]));
        doc["params"] = (0..count)
            .map(|i| json!({"id": format!("p{i}"), "type": "bool", "default": false, "label": "P"}))
            .collect();
        doc
    };
    accepts(&params(MAX_PARAMS));
    rejects(&params(MAX_PARAMS + 1), ErrorCode::LimitExceeded, "/params");

    let options = |count: usize| {
        let mut doc = overlay_doc(json!([{"id": "root", "type": "box"}]));
        let list: Vec<String> = (0..count).map(|i| format!("o{i}")).collect();
        doc["params"] =
            json!([{"id": "c", "type": "choice", "default": "o0", "options": list, "label": "C"}]);
        doc
    };
    accepts(&options(MAX_CHOICE_OPTIONS));
    rejects(
        &options(MAX_CHOICE_OPTIONS + 1),
        ErrorCode::LimitExceeded,
        "/params/0/options",
    );

    let properties = |count: usize| {
        style_doc(json!({"properties": (0..count)
            .map(|i| json!({"name": format!("--p{i}"), "syntax": "number", "inherits": false, "initial": {"num": 0}}))
            .collect::<Vec<_>>()}))
    };
    accepts(&properties(MAX_CUSTOM_PROPERTIES));
    rejects(
        &properties(MAX_CUSTOM_PROPERTIES + 1),
        ErrorCode::LimitExceeded,
        "/style/properties",
    );

    let opacity = json!([{"prop": "opacity", "value": {"num": 0}}]);
    let rules = |count: usize| style_doc(json!({"rules": vec![rule(opacity.clone()); count]}));
    accepts(&rules(MAX_STYLE_RULES));
    rejects(
        &rules(MAX_STYLE_RULES + 1),
        ErrorCode::LimitExceeded,
        "/style/rules",
    );

    let decls = |count: usize| {
        let properties: Vec<Value> = (0..count)
            .map(|i| json!({"name": format!("--p{i}"), "syntax": "number", "inherits": false, "initial": {"num": 0}}))
            .collect();
        let decls: Vec<Value> = (0..count)
            .map(|i| json!({"prop": format!("--p{i}"), "value": {"num": 1}}))
            .collect();
        style_doc(json!({"properties": properties, "rules": [rule(json!(decls))]}))
    };
    accepts(&decls(MAX_DECLARATIONS));
    rejects(
        &decls(MAX_DECLARATIONS + 1),
        ErrorCode::LimitExceeded,
        "/style/rules/0/decls",
    );

    // Conditions: a chain of `not`s, each referencing the previous one.
    let conditions = |count: usize| {
        let mut list =
            vec![json!({"feature": "orientation", "cmp": "eq", "value": {"kw": "portrait"}})];
        list.extend((1..count).map(|i| json!({"not": i - 1})));
        style_doc(
            json!({"conditions": list, "rules": [{"node": "n", "when": count - 1, "decls": opacity.clone()}]}),
        )
    };
    accepts(&conditions(MAX_CONDITIONS));
    rejects(
        &conditions(MAX_CONDITIONS + 1),
        ErrorCode::LimitExceeded,
        "/style/conditions",
    );

    let children = |count: usize| {
        let mut list: Vec<Value> = (0..count)
            .map(|_| json!({"feature": "orientation", "cmp": "eq", "value": {"kw": "portrait"}}))
            .collect();
        list.push(json!({"any": (0..count).collect::<Vec<_>>()}));
        style_doc(
            json!({"conditions": list, "rules": [{"node": "n", "when": count, "decls": opacity.clone()}]}),
        )
    };
    accepts(&children(MAX_CONDITION_CHILDREN));
    rejects(
        &children(MAX_CONDITION_CHILDREN + 1),
        ErrorCode::LimitExceeded,
        "/style/conditions/17/any",
    );
    rejects(
        &children(1),
        ErrorCode::OutOfRange,
        "/style/conditions/1/any",
    );

    // Keyframes and animations: every block is referenced through rules of 16 animations each.
    let animated = |keyframes: usize, animations: usize, stops: usize| {
        let stop_list: Vec<Value> = (0..stops)
            .map(|i| json!({"at": i, "decls": [{"prop": "opacity", "value": {"num": 0}}]}))
            .collect();
        let blocks: Vec<Value> = (0..keyframes)
            .map(|i| json!({"name": format!("k{i}"), "stops": stop_list}))
            .collect();
        let anims: Vec<Value> = (0..animations)
            .map(|i| json!({"keyframes": i % keyframes, "duration_ms": 1, "delay_ms": 0, "iterations": 0,
                "direction": "normal", "fill_mode": "none", "play_state": "paused", "easing": {"kw": "ease"}}))
            .collect();
        let rules: Vec<Value> = (0..animations)
            .collect::<Vec<_>>()
            .chunks(MAX_LIST_REFERENCES)
            .map(|chunk| rule(json!([{"prop": "animation", "value": {"anims": chunk}}])))
            .collect();
        style_doc(json!({"keyframes": blocks, "animations": anims, "rules": rules}))
    };
    accepts(&animated(MAX_KEYFRAMES, MAX_ANIMATIONS, MAX_KEYFRAME_STOPS));
    rejects(
        &animated(MAX_KEYFRAMES + 1, MAX_ANIMATIONS, 1),
        ErrorCode::LimitExceeded,
        "/style/keyframes",
    );
    rejects(
        &animated(1, MAX_ANIMATIONS + 1, 1),
        ErrorCode::LimitExceeded,
        "/style/animations",
    );
    rejects(
        &animated(1, 1, MAX_KEYFRAME_STOPS + 1),
        ErrorCode::LimitExceeded,
        "/style/keyframes/0/stops",
    );
    rejects(
        &animated(2, 1, 1),
        ErrorCode::Unreferenced,
        "/style/keyframes/1",
    );
    let mut over_list = animated(1, MAX_LIST_REFERENCES + 1, 1);
    over_list["style"]["rules"] = json!([rule(
        json!([{"prop": "animation", "value": {"anims": (0..=MAX_LIST_REFERENCES).collect::<Vec<_>>()}}])
    )]);
    rejects(
        &over_list,
        ErrorCode::LimitExceeded,
        "/style/rules/0/decls/0/value/anims",
    );

    // SDK-004: 64 single-property animations bind 64 properties; one transition more is over.
    assert_eq!(MAX_ANIMATIONS, ascii_program::limits::MAX_ANIMATED_BINDINGS);
    let mut bindings = animated(1, MAX_ANIMATIONS, 1);
    bindings["style"]["transitions"] = json!([
        {"prop": "opacity", "duration_ms": 1, "delay_ms": 0, "easing": {"kw": "linear"}}
    ]);
    bindings["style"]["rules"]
        .as_array_mut()
        .unwrap()
        .push(rule(
            json!([{"prop": "transition", "value": {"transitions": [0]}}]),
        ));
    rejects(&bindings, ErrorCode::LimitExceeded, "/style");

    let transitions = |count: usize| {
        let list: Vec<Value> = (0..count)
            .map(|_| json!({"prop": "opacity", "duration_ms": 1, "delay_ms": 0, "easing": {"kw": "linear"}}))
            .collect();
        let rules: Vec<Value> = (0..count)
            .collect::<Vec<_>>()
            .chunks(MAX_LIST_REFERENCES)
            .map(|chunk| rule(json!([{"prop": "transition", "value": {"transitions": chunk}}])))
            .collect();
        style_doc(json!({"transitions": list, "rules": rules}))
    };
    accepts(&transitions(MAX_TRANSITIONS));
    rejects(
        &transitions(MAX_TRANSITIONS + 1),
        ErrorCode::LimitExceeded,
        "/style/transitions",
    );

    for (duration, ok) in [
        (0, true),
        (MAX_TIME_MS, true),
        (-1, false),
        (MAX_TIME_MS + 1, false),
    ] {
        let mut doc = transitions(1);
        doc["style"]["transitions"][0]["duration_ms"] = json!(duration);
        if ok {
            accepts(&doc);
        } else {
            rejects(
                &doc,
                ErrorCode::OutOfRange,
                "/style/transitions/0/duration_ms",
            );
        }
    }
}

#[test]
fn value_limits_have_just_inside_and_just_outside_fixtures() {
    let width = |value: Value| {
        style_doc(json!({"rules": [rule(json!([{"prop": "width", "value": value}]))]}))
    };
    let px = json!({"len": 65536, "unit": "px"});
    // Expression tokens: 1 leaf + 31 (leaf, add) pairs + neg = 64 (MAX_EXPR_TOKENS); 65 is over.
    let tokens = |pairs: usize, extra: bool| {
        let mut list = vec![px.clone()];
        for _ in 0..pairs {
            list.push(px.clone());
            list.push(json!("add"));
        }
        if extra {
            list.push(json!("neg"));
        }
        width(json!({"expr": list}))
    };
    accepts(&tokens(31, true));
    assert_eq!(1 + 2 * 31 + 1, MAX_EXPR_TOKENS);
    rejects(
        &tokens(32, false),
        ErrorCode::LimitExceeded,
        "/style/rules/0/decls/0/value/expr",
    );
    rejects(
        &tokens(32, true),
        ErrorCode::LimitExceeded,
        "/style/rules/0/decls/0/value/expr",
    );
    // Stack depth 16 is the limit.
    let stack = |depth: usize| {
        let mut list = vec![px.clone(); depth];
        list.extend(vec![json!("add"); depth - 1]);
        width(json!({"expr": list}))
    };
    accepts(&stack(MAX_EXPR_STACK));
    rejects(
        &stack(MAX_EXPR_STACK + 1),
        ErrorCode::LimitExceeded,
        "/style/rules/0/decls/0/value/expr/16",
    );

    let tracks = |count: usize| {
        style_doc(json!({"rules": [{"node": "n", "widget": "root", "decls": [
            {"prop": "grid-template-columns", "value": {"list": vec![json!({"fr": 65536}); count]}}]}]}))
    };
    accepts(&tracks(MAX_VALUE_LIST));
    rejects(
        &tracks(MAX_VALUE_LIST + 1),
        ErrorCode::LimitExceeded,
        "/style/rules/0/decls/0/value/list",
    );

    let transform = |count: usize| {
        style_doc(
            json!({"rules": [rule(json!([{"prop": "transform", "value": {"calls":
            vec![json!({"call": "rotate", "args": [{"angle": 1}]}); count]}}]))]}),
        )
    };
    accepts(&transform(MAX_VALUE_CALLS));
    rejects(
        &transform(MAX_VALUE_CALLS + 1),
        ErrorCode::LimitExceeded,
        "/style/rules/0/decls/0/value/calls",
    );

    let gradient = |stops: usize, positions: bool| {
        let mut args = vec![json!({"angle": 0})];
        for i in 0..stops {
            args.push(json!({"color": "#102030ff"}));
            if positions {
                args.push(json!({"len": i * 4096, "unit": "%"}));
            }
        }
        style_doc(
            json!({"rules": [rule(json!([{"prop": "background-image", "value": {"call": "linear-gradient", "args": args}}]))]}),
        )
    };
    accepts(&gradient(MAX_GRADIENT_STOPS, true));
    rejects(
        &gradient(MAX_GRADIENT_STOPS + 4, true),
        ErrorCode::LimitExceeded,
        "/style/rules/0/decls/0/value/args",
    );
    rejects(
        &gradient(MAX_GRADIENT_STOPS + 1, false),
        ErrorCode::LimitExceeded,
        "/style/rules/0/decls/0/value/args",
    );
    rejects(
        &gradient(1, false),
        ErrorCode::LimitExceeded,
        "/style/rules/0/decls/0/value/args",
    );

    let glyphs = |count: usize| {
        style_doc(
            json!({"rules": [rule(json!([{"prop": "--glyph-ramp", "value": {"glyphs": vec![35; count]}}]))]}),
        )
    };
    accepts(&glyphs(MAX_GLYPHS));
    rejects(
        &glyphs(MAX_GLYPHS + 1),
        ErrorCode::LimitExceeded,
        "/style/rules/0/decls/0/value/glyphs",
    );
}

#[test]
fn cancellation_is_honoured_between_sections_and_ops() {
    let document = many_programs(1, MAX_OPS_PER_PROGRAM);
    let token = CancellationToken::new();
    assert!(decode_sections_cancellable(&document, &token).is_ok());
    token.cancel();
    let error = decode_sections_cancellable(&document, &token).unwrap_err();
    assert_eq!(error.code, ErrorCode::Cancelled);
}

#[test]
fn errors_render_stable_codes_and_pointers() {
    let doc = field_doc(json!([["jmp", 0]]));
    let error = check(&doc).unwrap_err();
    assert_eq!(
        error.to_string(),
        "/programs/0/ops/0/0: mnemonic is not in the IR version 1 table (unknown-mnemonic)"
    );
}
