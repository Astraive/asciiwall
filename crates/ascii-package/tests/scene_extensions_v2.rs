//! Scene 1.2 extension contract for the `event-horizon-v2` node (SCN-013).

use std::collections::{BTreeMap, BTreeSet};

use ascii_package::*;
use serde_json::{Value, json};

fn params() -> Value {
    json!({
        "speed": 3,
        "inclination": 6,
        "roll": -4,
        "spin": "counterclockwise",
        "horizon": 0.2,
        "disk_inner": 6,
        "disk_outer": 20,
        "temperature": 5200,
        "beaming": 0.8,
        "exposure": 1,
        "stars": 0.35,
        "twinkle": 0.5,
        "quality": "high"
    })
}

fn scene(version: &str, kind: &str, params: Value) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "scene_version": version,
        "seed": 1,
        "nodes": [{ "id": "hole", "kind": kind, "params": params }],
        "edges": [],
        "output": "hole",
        "controls": []
    }))
    .unwrap()
}

fn v2(version: &str, params: Value) -> Vec<u8> {
    scene(version, "event-horizon-v2", params)
}

fn manifest(features: &[&str]) -> Manifest {
    let mut manifest: Manifest =
        serde_json::from_str(include_str!("fixtures/manifest.json")).unwrap();
    manifest.engine.features_required = features.iter().map(|f| (*f).to_owned()).collect();
    manifest
}

#[test]
fn scene_1_0_and_1_1_reject_the_v2_kind() {
    for version in ["1.0", "1.1"] {
        let error = validate_scene(&v2(version, params())).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Structural, "{version}");
    }
}

#[test]
fn scene_1_2_accepts_v2_and_keeps_the_v1_kind() {
    let parsed = validate_scene(&v2("1.2", params())).unwrap();
    assert_eq!(parsed.scene_version, "1.2");
    let [SceneNode::EventHorizonV2 { id, params }] = parsed.nodes.as_slice() else {
        panic!("expected one event-horizon-v2 node");
    };
    assert_eq!(id, "hole");
    assert_eq!(params.disk_outer, 20.0);
    assert_eq!(params.spin, EventHorizonSpin::Counterclockwise);
    assert_eq!(params.quality, EventHorizonQuality::High);
    assert_eq!(validate_graph(&parsed).unwrap(), ["hole"]);
    assert_eq!(
        required_scene_features(&parsed),
        BTreeSet::from([EVENT_HORIZON_V2_FEATURE])
    );
    // A scene 1.1 document upgraded to 1.2 keeps its v1 node and its v1 feature.
    let v1 = scene(
        "1.2",
        "event-horizon",
        json!({
            "speed": 4, "inclination": 4, "roll": -6, "horizon": 0.17, "disk_extent": 6,
            "brightness": 1, "stars": 0.35, "twinkle": 0.5,
            "core_color": "#fff4e2ff", "rim_color": "#e0782cff"
        }),
    );
    let parsed = validate_scene(&v1).unwrap();
    assert_eq!(
        required_scene_features(&parsed),
        BTreeSet::from([EVENT_HORIZON_FEATURE])
    );
    let fixture = include_str!("fixtures/scene.json").replacen("\"1.0\"", "\"1.2\"", 1);
    assert!(required_scene_features(&validate_scene(fixture.as_bytes()).unwrap()).is_empty());
}

#[test]
fn scene_1_2_rejects_missing_unknown_out_of_range_and_inverted_parameters() {
    let mut missing = params();
    missing.as_object_mut().unwrap().remove("quality");
    assert!(validate_scene(&v2("1.2", missing)).is_err());
    let mut unknown = params();
    unknown["disk_extent"] = json!(6);
    assert!(validate_scene(&v2("1.2", unknown)).is_err());
    for (key, value) in [
        ("speed", json!(10.5)),
        ("inclination", json!(0.5)),
        ("roll", json!(21)),
        ("spin", json!("ccw")),
        ("horizon", json!(0.04)),
        ("disk_inner", json!(5.9)),
        ("disk_outer", json!(61)),
        ("temperature", json!(1_499)),
        ("beaming", json!(1.01)),
        ("exposure", json!(0.09)),
        ("stars", json!(-0.1)),
        ("twinkle", json!(1.1)),
        ("quality", json!("ultra")),
        ("quality", json!(2)),
        ("speed", json!("3")),
    ] {
        let mut bad = params();
        bad[key] = value;
        assert!(validate_scene(&v2("1.2", bad)).is_err(), "{key}");
    }
    // Cross-field: the disk must span at least 4 M.
    let mut narrow = params();
    narrow["disk_inner"] = json!(12);
    narrow["disk_outer"] = json!(15.5);
    let error = validate_scene(&v2("1.2", narrow)).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Structural);
    assert_eq!(error.location, "$.nodes[0].params.disk_outer");
    let mut exact = params();
    exact["disk_inner"] = json!(12);
    exact["disk_outer"] = json!(16);
    assert!(validate_scene(&v2("1.2", exact)).is_ok());
}

#[test]
fn scene_1_2_schema_is_scene_1_1_plus_only_the_v2_branch() {
    let base: Value = serde_json::from_str(include_str!("../schemas/scene-1.1.json")).unwrap();
    let mut extended: Value =
        serde_json::from_str(include_str!("../schemas/scene-1.2.json")).unwrap();
    assert_eq!(extended["$id"], "urn:asciiwall:schema:scene:1.2");
    assert_eq!(extended["properties"]["scene_version"]["const"], "1.2");
    let branches = extended
        .pointer_mut("/properties/nodes/items/oneOf")
        .and_then(Value::as_array_mut)
        .unwrap();
    let added = branches.pop().unwrap();
    assert_eq!(added["properties"]["kind"]["const"], "event-horizon-v2");
    assert_eq!(added["properties"]["params"]["additionalProperties"], false);
    for key in ["$id", "title"] {
        extended[key] = base[key].clone();
    }
    extended["properties"]["scene_version"] = base["properties"]["scene_version"].clone();
    assert_eq!(extended, base, "scene 1.2 must not drift from scene 1.1");
    assert!(!include_str!("../schemas/scene-1.2.json").contains("\"$ref\""));
}

#[test]
fn registry_gates_the_v2_kind_on_its_own_feature() {
    let [v1, extension] = SCENE_EXTENSION_DESCRIPTORS;
    assert_eq!(v1.kind, "event-horizon");
    assert_eq!(extension.kind, "event-horizon-v2");
    assert_eq!(extension.arity, SceneArity::Source);
    assert_eq!(extension.capability, None);
    assert!(extension.additional_capabilities.is_empty());
    assert_eq!(extension.scene_version, SCENE_EXTENSION_V2_VERSION);
    assert_eq!(extension.required_feature, Some("scene-event-horizon-v2"));
    let parsed = validate_scene(&v2("1.2", params())).unwrap();
    assert_eq!(descriptor_for_node(&parsed.nodes[0]), &extension);

    let schema = parameter_schema("event-horizon-v2").unwrap();
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(schema["required"].as_array().unwrap().len(), 13);
    // Every numeric minimum and maximum is accepted (with the widest disk at the extremes).
    for boundary in ["minimum", "maximum"] {
        let mut values = params();
        for (name, property) in schema["properties"].as_object().unwrap() {
            if property["type"] == "number" {
                values[name] = property[boundary].clone();
            }
        }
        values["disk_inner"] = json!(6);
        values["disk_outer"] = json!(60);
        assert!(validate_scene(&v2("1.2", values)).is_ok(), "{boundary}");
    }
    for spin in ["counterclockwise", "clockwise"] {
        for quality in ["low", "standard", "high"] {
            let mut values = params();
            values["spin"] = json!(spin);
            values["quality"] = json!(quality);
            assert!(
                validate_scene(&v2("1.2", values)).is_ok(),
                "{spin} {quality}"
            );
        }
    }
}

#[test]
fn manifests_must_declare_the_v2_feature() {
    let parsed = validate_scene(&v2("1.2", params())).unwrap();
    assert_eq!(
        validate_scene_features(&parsed, &manifest(&["scene-v1", EVENT_HORIZON_FEATURE])),
        Err(SceneSemanticError::UndeclaredExtensionFeature(
            "scene-event-horizon-v2"
        ))
    );
    assert!(
        validate_scene_features(&parsed, &manifest(&["scene-v1", EVENT_HORIZON_V2_FEATURE]))
            .is_ok()
    );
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
fn older_hosts_refuse_v2_cleanly() {
    let parsed = validate_scene(&v2("1.2", params())).unwrap();
    let facts =
        PackageFacts::from_manifest(&manifest(&["scene-v1"]), Some(&parsed), &"ab".repeat(32));
    assert!(facts.implied_features.contains(EVENT_HORIZON_V2_FEATURE));
    assert_eq!(facts.scene_version.as_deref(), Some("1.2"));

    let full = host(2, &["scene-v1", EVENT_HORIZON_V2_FEATURE]);
    assert!(evaluate_compatibility(&facts, &full, Trust::Unverified).can_apply());

    // A scene 1.1 host that knows only the v1 generator.
    let v1_host = host(1, &["scene-v1", EVENT_HORIZON_FEATURE]);
    let report = evaluate_compatibility(&facts, &v1_host, Trust::Unverified);
    assert!(!report.can_apply());
    assert!(report.reason_codes().contains(&"feature-unknown"));
    assert!(report.reason_codes().contains(&"scene-version-unsupported"));

    let no_feature = host(2, &["scene-v1", EVENT_HORIZON_FEATURE]);
    assert_eq!(
        evaluate_compatibility(&facts, &no_feature, Trust::Unverified).reason_codes(),
        ["feature-unknown"]
    );
}
