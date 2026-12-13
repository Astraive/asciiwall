//! QA-115: scenario evidence for scene graph edge cases EC-071 through EC-075.
//!
//! Every fixture is an in-source constant or is generated deterministically by the test; no host,
//! GPU or file-system state is read. Each scenario prints one `QA-115 receipt` line carrying the
//! SHA-256 of the exact fixture bytes and the observed outcome, so a run can be turned into an
//! evidence record with `scripts/evidence.py record`. Run:
//! `cargo test -p ascii-package --test scenes_clips -- --nocapture`.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use ascii_config::Registry;
use ascii_core::Budget;
use ascii_package::{
    Capability, Manifest, Scene, SceneFeeds, ScenePolicy, SceneResourceInputs, SceneResourceLimits,
    SceneSemanticError, SourceResource, estimate_scene_resources, validate_graph, validate_scene,
    validate_scene_capabilities, validate_scene_semantics,
};
use serde_json::json;
use sha2::{Digest, Sha256};

const MANIFEST: &str = include_str!("../../crates/ascii-package/tests/fixtures/manifest.json");

fn sha256(parts: &[&[u8]]) -> String {
    let mut digest = Sha256::new();
    for part in parts {
        digest.update((part.len() as u64).to_le_bytes());
        digest.update(part);
    }
    digest
        .finalize()
        .iter()
        .fold(String::new(), |mut out, byte| {
            write!(out, "{byte:02x}").expect("writing to a String cannot fail");
            out
        })
}

fn receipt(ec: &str, fixture_hash: &str, outcome: &str) {
    println!("QA-115 receipt ec={ec} fixture_sha256={fixture_hash} result=pass outcome={outcome}");
}

fn scene_json(nodes: &str, edges: &str, output: &str) -> String {
    format!(
        r#"{{"scene_version":"1.0","seed":1,"nodes":{nodes},"edges":{edges},"output":"{output}","controls":[]}}"#
    )
}

fn scene(nodes: &str, edges: &str, output: &str) -> (Scene, String) {
    let text = scene_json(nodes, edges, output);
    let parsed = validate_scene(text.as_bytes()).expect("fixture is schema-valid");
    (parsed, text)
}

const SOLID_A: &str = r##"{"id":"base","kind":"solid","params":{"color":"#00000000"}}"##;
const SOLID_B: &str = r##"{"id":"overlay","kind":"solid","params":{"color":"#ffffffff"}}"##;
const TRAILS_A: &str = r#"{"id":"a","kind":"trails","params":{"decay":0.5}}"#;
const TRAILS_B: &str = r#"{"id":"b","kind":"trails","params":{"decay":0.5}}"#;
const COMPOSITE: &str = r#"{"id":"mix","kind":"composite","params":{"mode":"over","opacity":1}}"#;

fn graph_reason(scene: &Scene) -> (String, &'static str) {
    match validate_graph(scene) {
        Err(SceneSemanticError::InvalidGraph { location, reason }) => (location, reason),
        other => panic!("graph was not rejected as InvalidGraph: {other:?}"),
    }
}

/// EC-071 (P0): cycles and dangling endpoints yield a semantic rejection, never an order.
#[test]
fn ec_071_graph_cycle_or_missing_node_is_rejected() {
    let mut hashes = Vec::new();
    let mut check = |nodes: &str, edges: &str, output: &str, reason: &str| {
        let (parsed, text) = scene(nodes, edges, output);
        let (_, observed) = graph_reason(&parsed);
        assert_eq!(observed, reason, "fixture {text}");
        hashes.push(text);
    };

    let pair = format!("[{TRAILS_A},{TRAILS_B}]");
    // Two-node cycle and a self-cycle.
    check(
        &pair,
        r#"[{"from":"a","to":"b","slot":0},{"from":"b","to":"a","slot":0}]"#,
        "a",
        "scene graph contains a cycle",
    );
    check(
        &pair,
        r#"[{"from":"a","to":"a","slot":0}]"#,
        "a",
        "self-cycles are not valid",
    );
    // Missing source node, missing destination node, missing selected output.
    check(
        &pair,
        r#"[{"from":"ghost","to":"b","slot":0},{"from":"b","to":"a","slot":0}]"#,
        "a",
        "edge source does not name a node",
    );
    check(
        &pair,
        r#"[{"from":"a","to":"ghost","slot":0}]"#,
        "a",
        "edge destination does not name a node",
    );
    let single = format!("[{SOLID_A}]");
    check(
        &single,
        "[]",
        "missing",
        "selected output does not name a node",
    );
    // Duplicate node IDs are ambiguous identity and also rejected.
    let duplicated = format!("[{SOLID_A},{SOLID_A}]");
    check(&duplicated, "[]", "base", "node IDs must be unique");

    // A valid acyclic chain is still accepted (the rejections are not blanket failures).
    let chain = format!("[{SOLID_A},{TRAILS_A}]");
    let (valid, valid_text) = scene(&chain, r#"[{"from":"base","to":"a","slot":0}]"#, "a");
    assert_eq!(validate_graph(&valid).unwrap(), ["base", "a"]);

    let parts: Vec<&[u8]> = hashes
        .iter()
        .map(String::as_bytes)
        .chain([valid_text.as_bytes()])
        .collect();
    receipt(
        "EC-071",
        &sha256(&parts),
        "cycle-self-cycle-missing-source-destination-output-duplicate-id-all-InvalidGraph",
    );
}

/// EC-072 (P0): duplicate destination slots and wrong arity are rejected, not guessed.
#[test]
fn ec_072_duplicate_slot_and_wrong_arity_are_rejected() {
    let composite = format!("[{SOLID_A},{SOLID_B},{COMPOSITE}]");
    // Composite with a slot beyond its arity is refused already by the closed schema.
    let beyond = scene_json(
        &composite,
        r#"[{"from":"base","to":"mix","slot":0},{"from":"overlay","to":"mix","slot":2}]"#,
        "mix",
    );
    assert!(validate_scene(beyond.as_bytes()).is_err());
    let mut texts = vec![beyond];
    let mut check = |nodes: &str, edges: &str, output: &str, reason: &str| {
        let (parsed, text) = scene(nodes, edges, output);
        let (_, observed) = graph_reason(&parsed);
        assert_eq!(observed, reason, "fixture {text}");
        texts.push(text);
    };

    let unary = format!("[{SOLID_A},{TRAILS_A}]");
    // Same destination slot driven twice.
    check(
        &unary,
        r#"[{"from":"base","to":"a","slot":0},{"from":"base","to":"a","slot":0}]"#,
        "a",
        "duplicate destination input slot",
    );
    // Unary node addressed through a second slot.
    check(
        &unary,
        r#"[{"from":"base","to":"a","slot":1}]"#,
        "a",
        "edge slot is invalid for destination arity",
    );
    // Source node fed an input.
    let generators = format!("[{SOLID_A},{SOLID_B}]");
    check(
        &generators,
        r#"[{"from":"base","to":"overlay","slot":0}]"#,
        "overlay",
        "edge slot is invalid for destination arity",
    );
    // Composite missing its second input.
    check(
        &composite,
        r#"[{"from":"base","to":"mix","slot":0}]"#,
        "mix",
        "node input count does not match its registered arity",
    );
    // Composite with both inputs on slot 0.
    check(
        &composite,
        r#"[{"from":"base","to":"mix","slot":0},{"from":"overlay","to":"mix","slot":0}]"#,
        "mix",
        "duplicate destination input slot",
    );
    // Unary node left without any input.
    check(
        &unary,
        "[]",
        "a",
        "node input count does not match its registered arity",
    );

    let parts: Vec<&[u8]> = texts.iter().map(String::as_bytes).collect();
    receipt(
        "EC-072",
        &sha256(&parts),
        "duplicate-slot-bad-slot-source-input-missing-input-all-rejected-no-order-produced",
    );
}

fn limits(max_particles: u64, max_decoders: u64, max_memory: u64) -> SceneResourceLimits {
    SceneResourceLimits {
        core: Budget::new(1_000_000, 1_000_000, 100_000_000),
        max_particles,
        max_decoders,
        max_aggregate_memory_bytes: max_memory,
    }
}

fn inputs(
    sources: BTreeMap<String, SourceResource>,
    limits: SceneResourceLimits,
) -> SceneResourceInputs {
    SceneResourceInputs {
        columns: 4,
        rows: 4,
        sources,
        limits,
    }
}

fn settings() -> BTreeMap<String, serde_json::Value> {
    [("scene.simulation-hz".to_owned(), json!(60))]
        .into_iter()
        .collect()
}

/// EC-073 (P0): a hidden expensive node that cannot reach the output is rejected by graph
/// validation before the resource estimate, source estimates or any allocation are consulted.
#[test]
fn ec_073_unreachable_hidden_expensive_nodes_are_rejected_before_execution() {
    let hidden = r##"{"id":"hidden","kind":"starfield","params":{"count":20000,"speed":1,"depth":1,"color":"#ffffffff"}}"##;
    let hidden_video =
        r#"{"id":"clip","kind":"video-source","params":{"path":"assets/huge.webm"}}"#;
    let nodes = format!("[{SOLID_A},{hidden},{hidden_video}]");
    let (parsed, text) = scene(&nodes, "[]", "base");

    let (location, reason) = graph_reason(&parsed);
    assert_eq!(location, "$.nodes");
    assert_eq!(reason, "every node must contribute to the selected output");

    // The full semantic entry point stops at the graph: with an empty settings registry and no
    // source estimates it would otherwise fail later with SettingsRegistry or
    // MissingSourceEstimate, which proves the graph gate ran first.
    let manifest: Manifest = serde_json::from_str(MANIFEST).unwrap();
    let result = validate_scene_semantics(
        &parsed,
        &manifest,
        &Registry::empty(),
        &inputs(BTreeMap::new(), limits(u64::MAX, u64::MAX, u64::MAX)),
        1_000,
        SceneFeeds::default(),
        ScenePolicy::default(),
    );
    assert!(
        matches!(
            result,
            Err(SceneSemanticError::InvalidGraph {
                reason: "every node must contribute to the selected output",
                ..
            })
        ),
        "hidden nodes reached later stages: {result:?}"
    );

    // Removing the hidden nodes makes the same selected scene acceptable to the graph gate.
    let (clean, clean_text) = scene(&format!("[{SOLID_A}]"), "[]", "base");
    assert_eq!(validate_graph(&clean).unwrap(), ["base"]);

    receipt(
        "EC-073",
        &sha256(&[text.as_bytes(), clean_text.as_bytes()]),
        "hidden-20000-particle-starfield-and-video-rejected-InvalidGraph-before-registry-and-estimate",
    );
}

fn starfield_fan_in(count: u32, stars: u32) -> (Scene, String) {
    let mut nodes = Vec::new();
    let mut edges = Vec::new();
    for index in 0..count {
        nodes.push(format!(
            r##"{{"id":"s{index}","kind":"starfield","params":{{"count":{stars},"speed":1,"depth":1,"color":"#ffffffff"}}}}"##
        ));
    }
    let mut previous = "s0".to_owned();
    for index in 1..count {
        let id = format!("m{index}");
        nodes.push(format!(
            r#"{{"id":"{id}","kind":"composite","params":{{"mode":"over","opacity":1}}}}"#
        ));
        edges.push(format!(r#"{{"from":"{previous}","to":"{id}","slot":0}}"#));
        edges.push(format!(r#"{{"from":"s{index}","to":"{id}","slot":1}}"#));
        previous = id;
    }
    scene(
        &format!("[{}]", nodes.join(",")),
        &format!("[{}]", edges.join(",")),
        &previous,
    )
}

/// EC-074 (P0): each node is small, but the graph aggregate is rejected from the data-only
/// estimate (no buffers are allocated), and exactly-at-budget graphs are still accepted.
#[test]
fn ec_074_many_small_nodes_exceeding_aggregate_budget_are_rejected_before_allocation() {
    // Nine 100-star fields: every node is individually far below any single-node limit.
    let (parsed, text) = starfield_fan_in(9, 100);
    validate_graph(&parsed).expect("fixture graph is structurally valid");
    let sources = BTreeMap::new();
    let generous = inputs(sources.clone(), limits(1_000_000, 8, 1_000_000_000));
    let estimate = estimate_scene_resources(&parsed, &generous, &settings(), 50).unwrap();
    assert_eq!(estimate.particles, 900);
    assert_eq!(parsed.nodes.len(), 17);

    // Aggregate particle budget: exact boundary accepted, one below rejected.
    let at_limit = inputs(sources.clone(), limits(900, 8, 1_000_000_000));
    assert_eq!(
        estimate_scene_resources(&parsed, &at_limit, &settings(), 50),
        Ok(estimate)
    );
    let below = inputs(sources.clone(), limits(899, 8, 1_000_000_000));
    assert_eq!(
        estimate_scene_resources(&parsed, &below, &settings(), 50),
        Err(SceneSemanticError::ResourceLimitExceeded(
            "aggregate particle budget"
        ))
    );

    // A cheaper effective preset (scene.max-particles) rejects the same graph.
    let mut cheaper = settings();
    cheaper.insert("scene.max-particles".to_owned(), json!(500));
    assert_eq!(
        estimate_scene_resources(&parsed, &generous, &cheaper, 50),
        Err(SceneSemanticError::ResourceLimitExceeded(
            "effective scene.max-particles setting"
        ))
    );

    // Aggregate memory: 17 small frames exceed a budget that one frame fits in.
    let at_memory = inputs(
        sources.clone(),
        limits(1_000_000, 8, estimate.aggregate_memory_bytes),
    );
    assert_eq!(
        estimate_scene_resources(&parsed, &at_memory, &settings(), 50),
        Ok(estimate)
    );
    let per_frame = estimate.aggregate_memory_bytes / 17;
    let one_frame = inputs(sources, limits(1_000_000, 8, per_frame));
    assert_eq!(
        estimate_scene_resources(&parsed, &one_frame, &settings(), 50),
        Err(SceneSemanticError::ResourceLimitExceeded(
            "aggregate memory budget"
        ))
    );

    // Aggregate decoder budget: many small image sources joined by composites.
    let mut nodes = Vec::new();
    let mut edges = Vec::new();
    let mut estimates = BTreeMap::new();
    for index in 0..5 {
        nodes.push(format!(
            r#"{{"id":"i{index}","kind":"image-source","params":{{"path":"assets/i{index}.png"}}}}"#
        ));
        estimates.insert(
            format!("i{index}"),
            SourceResource {
                decoded_pixels: 16,
                decoded_bytes: 64,
            },
        );
    }
    let mut previous = "i0".to_owned();
    for index in 1..5 {
        let id = format!("m{index}");
        nodes.push(format!(
            r#"{{"id":"{id}","kind":"composite","params":{{"mode":"over","opacity":1}}}}"#
        ));
        edges.push(format!(r#"{{"from":"{previous}","to":"{id}","slot":0}}"#));
        edges.push(format!(r#"{{"from":"i{index}","to":"{id}","slot":1}}"#));
        previous = id;
    }
    let (images, image_text) = scene(
        &format!("[{}]", nodes.join(",")),
        &format!("[{}]", edges.join(",")),
        &previous,
    );
    validate_graph(&images).unwrap();
    let decoders_ok = inputs(estimates.clone(), limits(1_000, 5, 1_000_000_000));
    assert_eq!(
        estimate_scene_resources(&images, &decoders_ok, &settings(), 50)
            .unwrap()
            .decoders,
        5
    );
    let decoders_over = inputs(estimates, limits(1_000, 4, 1_000_000_000));
    assert_eq!(
        estimate_scene_resources(&images, &decoders_over, &settings(), 50),
        Err(SceneSemanticError::ResourceLimitExceeded(
            "aggregate decoder budget"
        ))
    );

    receipt(
        "EC-074",
        &sha256(&[text.as_bytes(), image_text.as_bytes()]),
        "17-node-900-particle-graph-rejected-by-aggregate-particle-memory-decoder-and-cheaper-preset-budgets-exact-boundary-accepted",
    );
}

fn observer_scene(node: &str, id: &str) -> (Scene, String) {
    scene(
        &format!("[{SOLID_A},{node}]"),
        &format!(r#"[{{"from":"base","to":"{id}","slot":0}}]"#),
        id,
    )
}

/// EC-075 (P1): an observer node whose capability is not declared by the manifest is rejected
/// as a package semantic error, whatever the live feed state is.
#[test]
fn ec_075_observer_node_missing_capability_declaration_is_rejected() {
    let pointer = r#"{"id":"force","kind":"pointer-force","params":{"mode":"attract","radius_cells":4,"strength":0.5}}"#;
    let window = r#"{"id":"avoid","kind":"window-avoid","params":{"margin_cells":0,"strength":0}}"#;
    let click = r#"{"id":"click","kind":"click-ripple","params":{"radius_cells":1,"duration_ms":50,"strength":0}}"#;
    let mut manifest: Manifest = serde_json::from_str(MANIFEST).unwrap();
    manifest.capabilities.required = Vec::new();
    manifest.capabilities.optional = Vec::new();

    let mut texts = Vec::new();
    for (node, id, capability) in [
        (pointer, "force", Capability::PointerPosition),
        (window, "avoid", Capability::WindowRectangles),
        (click, "click", Capability::PointerButtons),
    ] {
        let (parsed, text) = observer_scene(node, id);
        let result = validate_scene_capabilities(
            &parsed,
            &manifest,
            &SceneFeeds::default(),
            &ScenePolicy::default(),
        );
        // The first undeclared capability (deterministic set order) is reported.
        assert!(
            matches!(
                result,
                Err(SceneSemanticError::InvalidCapability {
                    reason: "node capability is absent from both manifest declarations",
                    ..
                })
            ),
            "{id} ({capability:?}) was not rejected: {result:?}"
        );
        // The rejection is a declaration error, so it precedes registry and resource stages.
        let full = validate_scene_semantics(
            &parsed,
            &manifest,
            &Registry::empty(),
            &inputs(BTreeMap::new(), limits(1_000, 1, 1_000_000)),
            50,
            SceneFeeds::default(),
            ScenePolicy::default(),
        );
        assert!(
            matches!(full, Err(SceneSemanticError::InvalidCapability { .. })),
            "{full:?}"
        );
        texts.push(text);
    }

    // Declaring the capability (optional is enough) lets the same scene pass the declaration gate.
    let (parsed, text) = observer_scene(pointer, "force");
    manifest.capabilities.optional = vec![Capability::PointerPosition];
    let plan = validate_scene_capabilities(
        &parsed,
        &manifest,
        &SceneFeeds::default(),
        &ScenePolicy::default(),
    )
    .expect("declared capability is accepted");
    // Without a usable feed the node degrades to pass-through rather than observing anything.
    assert_eq!(plan.pass_through_nodes, ["force"]);
    texts.push(text);

    let parts: Vec<&[u8]> = texts.iter().map(String::as_bytes).collect();
    receipt(
        "EC-075",
        &sha256(&parts),
        "pointer-window-click-nodes-without-manifest-declaration-InvalidCapability-declared-optional-degrades-to-pass-through",
    );
}
