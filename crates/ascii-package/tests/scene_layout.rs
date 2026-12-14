//! Scene 1.3 declarative responsive layout (MON-004).

use ascii_package::*;
use serde_json::{Value, json};

fn hole_params() -> Value {
    json!({
        "speed": 3, "inclination": 6, "roll": -4, "spin": "counterclockwise", "horizon": 0.2,
        "disk_inner": 6, "disk_outer": 20, "temperature": 5200, "beaming": 0.8, "exposure": 1,
        "stars": 0.35, "twinkle": 0.5, "quality": "high"
    })
}

fn document(version: &str, layout: Option<Value>) -> Value {
    let mut document = json!({
        "scene_version": version,
        "seed": 1,
        "nodes": [
            { "id": "hole", "kind": "event-horizon-v2", "params": hole_params() },
            { "id": "sky", "kind": "starfield",
              "params": { "count": 400, "speed": 1, "depth": 8, "color": "#ffffffff" } }
        ],
        "edges": [],
        "output": "hole",
        "controls": []
    });
    if let Some(layout) = layout {
        document["layout"] = layout;
    }
    document
}

fn bytes(value: &Value) -> Vec<u8> {
    serde_json::to_vec(value).unwrap()
}

fn sample_layout() -> Value {
    json!({
        "fit": "contain",
        "anchor": { "x": "center", "y": "40%" },
        "breakpoints": [
            { "when": { "min_aspect": 2.0 }, "set": { "hole.disk_outer": 26, "sky.count": 900 } },
            { "when": { "orientation": "portrait", "max_width": "1200px" },
              "set": { "hole.horizon": 0.3 } },
            { "when": { "min_scale": 1.5, "min_height": "60rem" }, "set": { "sky.speed": 2 } }
        ]
    })
}

#[test]
fn scene_1_3_accepts_and_returns_a_layout() {
    let parsed = validate_scene_document(&bytes(&document("1.3", Some(sample_layout())))).unwrap();
    assert_eq!(parsed.scene.scene_version, SCENE_LAYOUT_VERSION);
    let layout = parsed.layout.unwrap();
    assert_eq!(layout.fit.as_deref(), Some("contain"));
    assert_eq!(layout.anchor.unwrap().y, "40%");
    assert_eq!(layout.breakpoints.len(), 3);
    assert_eq!(layout.breakpoints[0].set["sky.count"], 900.0);
    // validate_scene keeps returning the plain scene.
    let scene = validate_scene(&bytes(&document("1.3", Some(sample_layout())))).unwrap();
    assert_eq!(scene.nodes.len(), 2);
}

#[test]
fn scene_1_3_without_layout_matches_scene_1_2() {
    let v13 = validate_scene_document(&bytes(&document("1.3", None))).unwrap();
    assert!(v13.layout.is_none());
    let v12 = validate_scene(&bytes(&document("1.2", None))).unwrap();
    assert_eq!(v13.scene.nodes, v12.nodes);
    assert_eq!(v13.scene.output, v12.output);
}

#[test]
fn older_versions_reject_layout_exactly_as_before() {
    for version in ["1.0", "1.1", "1.2"] {
        let mut value = document(version, Some(sample_layout()));
        if version != "1.2" {
            // Older documents cannot contain the v2 node either; keep only the starfield.
            value["nodes"] = json!([value["nodes"][1].clone()]);
            value["output"] = json!("sky");
        }
        let error = validate_scene(&bytes(&value)).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Structural, "{version}");
    }
    let error = validate_scene(&bytes(&document("1.4", None))).unwrap_err();
    assert_eq!(error.kind, ErrorKind::UnsupportedSceneVersion);
}

fn rejects(layout: Value) -> Error {
    validate_scene_document(&bytes(&document("1.3", Some(layout)))).unwrap_err()
}

#[test]
fn schema_rejects_bad_fit_anchor_units_and_bounds() {
    assert_eq!(
        rejects(json!({ "fit": "stretch" })).kind,
        ErrorKind::Structural
    );
    assert_eq!(
        rejects(json!({ "anchor": { "x": "middle", "y": "center" } })).kind,
        ErrorKind::Structural
    );
    assert_eq!(
        rejects(json!({ "anchor": { "x": "101%", "y": "center" } })).kind,
        ErrorKind::Structural
    );
    for unit in [
        "30vw",
        "10vh",
        "5vmin",
        "5vmax",
        "40%",
        "12furlongs",
        "px",
        "-4px",
    ] {
        let error = rejects(json!({ "breakpoints": [
            { "when": { "min_width": unit }, "set": { "sky.count": 10 } }
        ]}));
        assert_eq!(error.kind, ErrorKind::Structural, "{unit}");
    }
    let too_many: Vec<Value> = (0..=MAX_LAYOUT_BREAKPOINTS)
        .map(|_| json!({ "when": { "min_aspect": 1.0 }, "set": { "sky.count": 10 } }))
        .collect();
    assert_eq!(
        rejects(json!({ "breakpoints": too_many })).kind,
        ErrorKind::Structural
    );
    let mut set = serde_json::Map::new();
    for index in 0..=MAX_LAYOUT_OVERRIDES {
        set.insert(format!("sky.p{index}"), json!(1));
    }
    assert_eq!(
        rejects(json!({ "breakpoints": [{ "when": { "min_aspect": 1.0 }, "set": set }] })).kind,
        ErrorKind::Structural
    );
    for bad in [
        json!({ "breakpoints": [{ "when": {}, "set": { "sky.count": 10 } }] }),
        json!({ "breakpoints": [{ "when": { "min_aspect": 1.0 }, "set": {} }] }),
        json!({ "breakpoints": [{ "when": { "min_aspect": 1.0 }, "set": { "sky.count": "10" } }] }),
        json!({ "breakpoints": [{ "when": { "min_aspect": 0 }, "set": { "sky.count": 10 } }] }),
        json!({ "breakpoints": [{ "when": { "min_scale": 9 }, "set": { "sky.count": 10 } }] }),
        json!({ "breakpoints": [{ "when": { "hover": true }, "set": { "sky.count": 10 } }] }),
        json!({ "breakpoints": [{ "when": { "min_aspect": 1.0 }, "set": { "nodot": 10 } }] }),
        json!({ "extra": true }),
    ] {
        assert_eq!(rejects(bad.clone()).kind, ErrorKind::Structural, "{bad}");
    }
}

#[test]
fn semantics_reject_unknown_targets_and_out_of_range_values() {
    let case = |set: Value| {
        rejects(json!({ "breakpoints": [{ "when": { "min_aspect": 1.0 }, "set": set }] }))
    };
    for set in [
        json!({ "moon.count": 10 }),
        json!({ "sky.brightness": 1 }),
        json!({ "sky.color": 1 }),
        json!({ "hole.spin": 1 }),
        json!({ "sky.count": 10.5 }),
        json!({ "sky.count": 1e9 }),
        json!({ "hole.disk_outer": 7 }),
    ] {
        let error = case(set.clone());
        assert_eq!(error.kind, ErrorKind::Semantic, "{set}");
        assert!(error.location.starts_with("$.layout.breakpoints"), "{set}");
    }
    let error = rejects(json!({ "breakpoints": [
        { "when": { "min_aspect": 2.0, "max_aspect": 1.0 }, "set": { "sky.count": 10 } }
    ]}));
    assert_eq!(error.kind, ErrorKind::Semantic);
    // Separate breakpoints whose overrides could cascade into a too-narrow disk.
    let error = rejects(json!({ "breakpoints": [
        { "when": { "min_aspect": 2.0 }, "set": { "hole.disk_inner": 18 } },
        { "when": { "orientation": "portrait" }, "set": { "hole.disk_outer": 20 } }
    ]}));
    assert_eq!(error.kind, ErrorKind::Semantic);
}

#[test]
fn migration_registry_lists_scene_1_3() {
    let registry = MigrationRegistry::draft();
    assert!(
        registry
            .supported(VersionAxis::Scene)
            .iter()
            .any(|version| version == "1.3")
    );
}

#[test]
fn scene_1_3_schema_is_scene_1_2_plus_only_layout() {
    let base: Value = serde_json::from_str(include_str!("../schemas/scene-1.2.json")).unwrap();
    let mut extended: Value =
        serde_json::from_str(include_str!("../schemas/scene-1.3.json")).unwrap();
    assert_eq!(extended["$id"], "urn:asciiwall:schema:scene:1.3");
    assert_eq!(extended["properties"]["scene_version"]["const"], "1.3");
    let layout = extended["properties"]
        .as_object_mut()
        .unwrap()
        .remove("layout")
        .unwrap();
    assert_eq!(layout["additionalProperties"], false);
    assert!(
        !extended["required"]
            .as_array()
            .unwrap()
            .contains(&json!("layout"))
    );
    for key in ["$id", "title"] {
        extended[key] = base[key].clone();
    }
    extended["properties"]["scene_version"] = base["properties"]["scene_version"].clone();
    assert_eq!(extended, base, "scene 1.3 must not drift from scene 1.2");
}
