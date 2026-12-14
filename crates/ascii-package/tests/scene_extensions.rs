//! Scene 1.1 extension contract for the `event-horizon` node (SCN-012).

use std::collections::{BTreeMap, BTreeSet};

use ascii_package::*;
use serde_json::{Value, json};

fn params() -> Value {
    json!({
        "speed": 4,
        "inclination": 4,
        "roll": -6,
        "horizon": 0.17,
        "disk_extent": 6,
        "brightness": 1,
        "stars": 0.35,
        "twinkle": 0.5,
        "core_color": "#fff4e2ff",
        "rim_color": "#e0782cff"
    })
}

fn scene(version: &str, params: Value) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "scene_version": version,
        "seed": 1,
        "nodes": [{ "id": "hole", "kind": "event-horizon", "params": params }],
        "edges": [],
        "output": "hole",
        "controls": []
    }))
    .unwrap()
}

fn manifest(features: &[&str]) -> Manifest {
    let mut manifest: Manifest =
        serde_json::from_str(include_str!("fixtures/manifest.json")).unwrap();
    manifest.engine.features_required = features.iter().map(|f| (*f).to_owned()).collect();
    manifest
}

#[test]
fn scene_1_0_still_rejects_the_extension_kind() {
    let error = validate_scene(&scene("1.0", params())).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Structural);
}

#[test]
fn scene_1_1_accepts_the_extension_with_exact_parameters() {
    let parsed = validate_scene(&scene("1.1", params())).unwrap();
    assert_eq!(parsed.scene_version, "1.1");
    let [SceneNode::EventHorizon { id, params }] = parsed.nodes.as_slice() else {
        panic!("expected one event-horizon node");
    };
    assert_eq!(id, "hole");
    assert_eq!(params.disk_extent, 6.0);
    assert_eq!(params.core_color, "#fff4e2ff");
    assert_eq!(validate_graph(&parsed).unwrap(), ["hole"]);
    assert_eq!(
        required_scene_features(&parsed),
        BTreeSet::from([EVENT_HORIZON_FEATURE])
    );
}

#[test]
fn scene_1_1_rejects_missing_unknown_and_out_of_range_parameters() {
    let mut missing = params();
    missing.as_object_mut().unwrap().remove("twinkle");
    assert!(validate_scene(&scene("1.1", missing)).is_err());
    let mut unknown = params();
    unknown["glow"] = json!(1);
    assert!(validate_scene(&scene("1.1", unknown)).is_err());
    for (key, value) in [
        ("speed", json!(10.5)),
        ("inclination", json!(0.5)),
        ("roll", json!(-21)),
        ("horizon", json!(0.41)),
        ("disk_extent", json!(1)),
        ("brightness", json!(0)),
        ("stars", json!(-0.1)),
        ("twinkle", json!(1.1)),
        ("core_color", json!("#ffffff")),
        ("rim_color", json!("red")),
        ("speed", json!("4")),
    ] {
        let mut bad = params();
        bad[key] = value;
        assert!(validate_scene(&scene("1.1", bad)).is_err(), "{key}");
    }
}

#[test]
fn scene_1_1_keeps_every_1_0_node_and_other_versions_fail() {
    let v1 = include_str!("fixtures/scene.json");
    let upgraded = v1.replacen("\"1.0\"", "\"1.1\"", 1);
    let a = validate_scene(v1.as_bytes()).unwrap();
    let b = validate_scene(upgraded.as_bytes()).unwrap();
    assert_eq!(a.nodes, b.nodes);
    assert!(required_scene_features(&b).is_empty());
    for version in ["1.5", "2.0", "1.10"] {
        let error = validate_scene(&scene(version, params())).unwrap_err();
        assert_eq!(error.kind, ErrorKind::UnsupportedSceneVersion, "{version}");
    }
}

#[test]
fn scene_1_1_schema_is_scene_1_0_plus_only_the_extension_branch() {
    let base: Value = serde_json::from_str(include_str!("../schemas/scene-1.0.json")).unwrap();
    let mut extended: Value =
        serde_json::from_str(include_str!("../schemas/scene-1.1.json")).unwrap();
    assert_eq!(extended["$id"], "urn:asciiwall:schema:scene:1.1");
    assert_eq!(extended["properties"]["scene_version"]["const"], "1.1");
    let branches = extended
        .pointer_mut("/properties/nodes/items/oneOf")
        .and_then(Value::as_array_mut)
        .unwrap();
    let added = branches.pop().unwrap();
    assert_eq!(added["properties"]["kind"]["const"], "event-horizon");
    assert_eq!(added["properties"]["params"]["additionalProperties"], false);
    for key in ["$id", "title"] {
        extended[key] = base[key].clone();
    }
    extended["properties"]["scene_version"] = base["properties"]["scene_version"].clone();
    assert_eq!(extended, base, "scene 1.1 must not drift from scene 1.0");
    assert!(!include_str!("../schemas/scene-1.1.json").contains("\"$ref\""));
}

#[test]
fn registry_keeps_the_v1_set_closed_and_gates_the_extension() {
    assert_eq!(SCENE_NODE_DESCRIPTORS.len(), 14);
    assert!(
        SCENE_NODE_DESCRIPTORS
            .iter()
            .all(|d| d.required_feature.is_none() && d.scene_version == "1.0")
    );
    let [extension, _v2] = SCENE_EXTENSION_DESCRIPTORS;
    assert_eq!(extension.kind, "event-horizon");
    assert_eq!(extension.arity, SceneArity::Source);
    assert_eq!(extension.capability, None);
    assert!(extension.additional_capabilities.is_empty());
    assert_eq!(extension.scene_version, SCENE_EXTENSION_VERSION);
    assert_eq!(extension.required_feature, Some("scene-event-horizon-v1"));
    let parsed = validate_scene(&scene("1.1", params())).unwrap();
    assert_eq!(descriptor_for_node(&parsed.nodes[0]), &extension);

    let schema = parameter_schema("event-horizon").unwrap();
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(schema["required"].as_array().unwrap().len(), 10);
    // Every numeric minimum and maximum is itself accepted.
    for boundary in ["minimum", "maximum"] {
        let mut values = params();
        for (name, property) in schema["properties"].as_object().unwrap() {
            if property["type"] == "number" {
                values[name] = property[boundary].clone();
            }
        }
        assert!(validate_scene(&scene("1.1", values)).is_ok(), "{boundary}");
    }
}

#[test]
fn manifests_must_declare_the_extension_feature() {
    let parsed = validate_scene(&scene("1.1", params())).unwrap();
    assert_eq!(
        validate_scene_features(&parsed, &manifest(&["scene-v1"])),
        Err(SceneSemanticError::UndeclaredExtensionFeature(
            "scene-event-horizon-v1"
        ))
    );
    assert!(
        validate_scene_features(&parsed, &manifest(&["scene-v1", EVENT_HORIZON_FEATURE])).is_ok()
    );
    let v1: Scene = serde_json::from_str(include_str!("fixtures/scene.json")).unwrap();
    assert!(validate_scene_features(&v1, &manifest(&[])).is_ok());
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
fn compatibility_infers_the_feature_and_fails_closed_on_older_hosts() {
    let parsed = validate_scene(&scene("1.1", params())).unwrap();
    // Even a manifest that omits the feature has it implied by the node.
    let facts =
        PackageFacts::from_manifest(&manifest(&["scene-v1"]), Some(&parsed), &"ab".repeat(32));
    assert!(facts.implied_features.contains(EVENT_HORIZON_FEATURE));
    assert_eq!(facts.scene_version.as_deref(), Some("1.1"));

    let full = host(1, &["scene-v1", EVENT_HORIZON_FEATURE]);
    assert!(evaluate_compatibility(&facts, &full, Trust::Unverified).can_apply());

    let no_feature = host(1, &["scene-v1"]);
    assert_eq!(
        evaluate_compatibility(&facts, &no_feature, Trust::Unverified).reason_codes(),
        ["feature-unknown"]
    );
    let v1_only = host(0, &["scene-v1"]);
    let report = evaluate_compatibility(&facts, &v1_only, Trust::Unverified);
    assert!(!report.can_apply());
    assert!(report.reason_codes().contains(&"feature-unknown"));
    assert!(report.reason_codes().contains(&"scene-version-unsupported"));
}
