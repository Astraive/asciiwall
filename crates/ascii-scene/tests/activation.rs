//! SCN-002..SCN-005 registry activation boundary: the shared draft-v1 validator, not a second
//! schema, decides which procedural nodes may reach a generator.

use ascii_package::ErrorKind;
use ascii_scene::{
    ActivationError, MatrixRainConfig, NoiseFieldConfig, ProceduralNodeConfig, StarfieldConfig,
    WaveFieldConfig, activate_procedural_node,
};

fn scene(nodes: &str, edges: &str, output: &str) -> String {
    format!(
        r#"{{"scene_version":"1.0","seed":77,"nodes":{nodes},"edges":{edges},"output":"{output}","controls":[]}}"#
    )
}

fn single(kind: &str, params: &str) -> String {
    scene(
        &format!(r#"[{{"id":"n","kind":"{kind}","params":{params}}}]"#),
        "[]",
        "n",
    )
}

fn activate(kind: &str, params: &str) -> Result<ProceduralNodeConfig, ActivationError> {
    activate_procedural_node(single(kind, params).as_bytes(), "n").map(|node| node.config)
}

#[test]
fn documented_presets_round_trip_through_the_registry() {
    let ambient = activate(
        "matrix-rain",
        r##"{"density":0.2,"speed":0.5,"trail_cells":20,"color":"#00ff66ff"}"##,
    )
    .unwrap();
    assert_eq!(
        ambient,
        ProceduralNodeConfig::MatrixRain(
            MatrixRainConfig::from_hex_rgba(0.2, 0.5, 20, "#00ff66ff").unwrap()
        )
    );
    let warp = activate(
        "starfield",
        r##"{"count":2000,"speed":3,"depth":50,"color":"#ffffffff"}"##,
    )
    .unwrap();
    assert_eq!(
        warp,
        ProceduralNodeConfig::Starfield(StarfieldConfig::warp())
    );
    let calm = activate(
        "waves",
        r##"{"amplitude":0.5,"frequency":2,"speed":0.5,"color":"#66ccffff"}"##,
    )
    .unwrap();
    assert_eq!(calm, ProceduralNodeConfig::Waves(WaveFieldConfig::calm()));
    let cloud = activate(
        "noise-field",
        r##"{"scale":2,"speed":0.2,"color":"#ccccffff"}"##,
    )
    .unwrap();
    assert_eq!(
        cloud,
        ProceduralNodeConfig::NoiseField(NoiseFieldConfig::cloud())
    );
}

#[test]
fn activation_returns_node_identity_and_scene_seed() {
    let node = activate_procedural_node(
        single(
            "noise-field",
            r##"{"scale":2,"speed":0,"color":"#ccccffff"}"##,
        )
        .as_bytes(),
        "n",
    )
    .unwrap();
    assert_eq!((node.node_id.as_str(), node.seed), ("n", 77));
}

#[test]
fn schema_endpoints_are_accepted_and_just_outside_is_rejected() {
    let ok = [
        (
            "matrix-rain",
            r##"{"density":0,"speed":0,"trail_cells":1,"color":"#00000000"}"##,
        ),
        (
            "matrix-rain",
            r##"{"density":1,"speed":10,"trail_cells":200,"color":"#ffffffff"}"##,
        ),
        (
            "starfield",
            r##"{"count":1,"speed":0,"depth":0.1,"color":"#00000000"}"##,
        ),
        (
            "starfield",
            r##"{"count":20000,"speed":10,"depth":100,"color":"#ffffffff"}"##,
        ),
        (
            "waves",
            r##"{"amplitude":0,"frequency":0,"speed":0,"color":"#00000000"}"##,
        ),
        (
            "waves",
            r##"{"amplitude":10,"frequency":20,"speed":10,"color":"#ffffffff"}"##,
        ),
        (
            "noise-field",
            r##"{"scale":0.01,"speed":0,"color":"#00000000"}"##,
        ),
        (
            "noise-field",
            r##"{"scale":100,"speed":10,"color":"#ffffffff"}"##,
        ),
    ];
    for (kind, params) in ok {
        assert!(activate(kind, params).is_ok(), "{kind} {params}");
    }
    let bad = [
        (
            "matrix-rain",
            r##"{"density":1.01,"speed":0,"trail_cells":1,"color":"#00000000"}"##,
        ),
        (
            "matrix-rain",
            r##"{"density":-0.01,"speed":0,"trail_cells":1,"color":"#00000000"}"##,
        ),
        (
            "matrix-rain",
            r##"{"density":0,"speed":10.5,"trail_cells":1,"color":"#00000000"}"##,
        ),
        (
            "matrix-rain",
            r##"{"density":0,"speed":0,"trail_cells":0,"color":"#00000000"}"##,
        ),
        (
            "matrix-rain",
            r##"{"density":0,"speed":0,"trail_cells":201,"color":"#00000000"}"##,
        ),
        (
            "matrix-rain",
            r##"{"density":0,"speed":0,"trail_cells":1.5,"color":"#00000000"}"##,
        ),
        (
            "matrix-rain",
            r##"{"density":0,"speed":0,"trail_cells":1,"color":"#000000"}"##,
        ),
        (
            "starfield",
            r##"{"count":0,"speed":0,"depth":1,"color":"#00000000"}"##,
        ),
        (
            "starfield",
            r##"{"count":20001,"speed":0,"depth":1,"color":"#00000000"}"##,
        ),
        (
            "starfield",
            r##"{"count":1,"speed":0,"depth":0.09,"color":"#00000000"}"##,
        ),
        (
            "starfield",
            r##"{"count":1,"speed":0,"depth":100.1,"color":"#00000000"}"##,
        ),
        (
            "waves",
            r##"{"amplitude":10.1,"frequency":0,"speed":0,"color":"#00000000"}"##,
        ),
        (
            "waves",
            r##"{"amplitude":0,"frequency":20.1,"speed":0,"color":"#00000000"}"##,
        ),
        (
            "waves",
            r##"{"amplitude":0,"frequency":0,"speed":-1,"color":"#00000000"}"##,
        ),
        (
            "noise-field",
            r##"{"scale":0.009,"speed":0,"color":"#00000000"}"##,
        ),
        (
            "noise-field",
            r##"{"scale":100.1,"speed":0,"color":"#00000000"}"##,
        ),
        (
            "noise-field",
            r##"{"scale":1,"speed":10.1,"color":"#00000000"}"##,
        ),
    ];
    for (kind, params) in bad {
        match activate(kind, params) {
            Err(ActivationError::Package(error)) => {
                assert_eq!(error.kind, ErrorKind::Structural, "{kind} {params}");
            }
            other => panic!("{kind} {params}: {other:?}"),
        }
    }
}

#[test]
fn missing_and_unknown_parameters_are_rejected() {
    let missing = [
        (
            "matrix-rain",
            r##"{"density":0.2,"speed":0.5,"color":"#00ff66ff"}"##,
        ),
        ("starfield", r##"{"count":5,"speed":0.5,"depth":2}"##),
        ("waves", r##"{"amplitude":1,"frequency":1,"speed":1}"##),
        ("noise-field", r##"{"scale":1,"color":"#00ff66ff"}"##),
        ("noise-field", "{}"),
    ];
    for (kind, params) in missing {
        assert!(
            matches!(activate(kind, params), Err(ActivationError::Package(_))),
            "{kind} {params}"
        );
    }
    let unknown = [
        (
            "matrix-rain",
            r##"{"density":0.2,"speed":0.5,"trail_cells":20,"color":"#00ff66ff","glow":1}"##,
        ),
        (
            "starfield",
            r##"{"count":5,"speed":0.5,"depth":2,"color":"#00ff66ff","pointer":true}"##,
        ),
        (
            "waves",
            r##"{"amplitude":1,"frequency":1,"speed":1,"color":"#00ff66ff","phase":3}"##,
        ),
        (
            "noise-field",
            r##"{"scale":1,"speed":1,"color":"#00ff66ff","seed":1}"##,
        ),
    ];
    for (kind, params) in unknown {
        assert!(
            matches!(activate(kind, params), Err(ActivationError::Package(_))),
            "{kind} {params}"
        );
    }
}

#[test]
fn terrain_only_controls_cannot_be_smuggled_into_portable_noise_params() {
    for extra in [
        r#""contour_spacing":0.1"#,
        r#""spacing":0.1"#,
        r#""parallax":true"#,
        r#""terrain":true"#,
        r#""seed":1"#,
    ] {
        let params = format!(r##"{{"scale":4,"speed":0,"color":"#ccccffff",{extra}}}"##);
        assert!(
            matches!(
                activate("noise-field", &params),
                Err(ActivationError::Package(_))
            ),
            "{extra}"
        );
    }
    let schema = ascii_package::parameter_schema("noise-field").expect("registry schema");
    let properties = schema
        .pointer("/properties")
        .and_then(|p| p.as_object())
        .unwrap();
    let mut names: Vec<_> = properties.keys().map(String::as_str).collect();
    names.sort_unstable();
    assert_eq!(names, ["color", "scale", "speed"]);
}

#[test]
fn nonfinite_and_non_numeric_values_fail_before_any_generator_exists() {
    for params in [
        r##"{"density":"0.2","speed":0.5,"trail_cells":20,"color":"#00ff66ff"}"##,
        r##"{"density":null,"speed":0.5,"trail_cells":20,"color":"#00ff66ff"}"##,
        r##"{"density":1e999,"speed":0.5,"trail_cells":20,"color":"#00ff66ff"}"##,
        r##"{"density":NaN,"speed":0.5,"trail_cells":20,"color":"#00ff66ff"}"##,
    ] {
        assert!(
            matches!(
                activate("matrix-rain", params),
                Err(ActivationError::Package(_))
            ),
            "{params}"
        );
    }
}

#[test]
fn source_nodes_reject_incoming_edges_and_invalid_graphs() {
    let params = r##"{"scale":1,"speed":1,"color":"#ccccffff"}"##;
    let nodes = format!(
        r#"[{{"id":"a","kind":"noise-field","params":{params}}},{{"id":"b","kind":"noise-field","params":{params}}}]"#
    );
    let with_edge = scene(&nodes, r#"[{"from":"a","to":"b","slot":0}]"#, "b");
    assert!(matches!(
        activate_procedural_node(with_edge.as_bytes(), "b"),
        Err(ActivationError::Graph(_))
    ));
    let missing_output = scene(&nodes, "[]", "ghost");
    assert!(matches!(
        activate_procedural_node(missing_output.as_bytes(), "a"),
        Err(ActivationError::Graph(_) | ActivationError::Package(_))
    ));
    let dangling = scene(&nodes, r#"[{"from":"a","to":"nowhere","slot":0}]"#, "a");
    assert!(matches!(
        activate_procedural_node(dangling.as_bytes(), "a"),
        Err(ActivationError::Graph(_) | ActivationError::Package(_))
    ));
}

#[test]
fn unknown_node_non_procedural_kind_and_unregistered_kinds_are_refused() {
    let valid = single(
        "waves",
        r##"{"amplitude":1,"frequency":1,"speed":1,"color":"#ffffffff"}"##,
    );
    assert_eq!(
        activate_procedural_node(valid.as_bytes(), "missing"),
        Err(ActivationError::UnknownNode)
    );
    let solid = single("solid", r##"{"color":"#000000ff"}"##);
    assert_eq!(
        activate_procedural_node(solid.as_bytes(), "n"),
        Err(ActivationError::NotProcedural("solid"))
    );
    for kind in ["terrain", "digital-rain", "wgsl", "script"] {
        assert!(
            matches!(activate(kind, "{}"), Err(ActivationError::Package(_))),
            "{kind}"
        );
    }
    assert!(matches!(
        activate_procedural_node(b"not json", "n"),
        Err(ActivationError::Package(_))
    ));
}

#[test]
fn display_messages_name_the_failing_layer() {
    let error = activate("waves", "{}").unwrap_err();
    assert!(error.to_string().starts_with("scene document rejected"));
    assert_eq!(
        ActivationError::UnknownNode.to_string(),
        "scene has no node with that identifier"
    );
}
