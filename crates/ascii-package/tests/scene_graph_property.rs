//! PKG-003 evidence: deterministic generated DAGs and mutations, plus scene byte
//! bounds at equality and one over. No external property-testing crate is needed:
//! a fixed xorshift stream keeps every case reproducible from its seed.

use std::collections::{BTreeMap, BTreeSet};

use ascii_package::{
    ErrorKind, MAX_SCENE_BYTES, SceneSemanticError, validate_graph, validate_scene,
};
use serde_json::{Value, json};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }
}

struct Graph {
    nodes: Vec<Value>,
    edges: Vec<Value>,
    output: String,
}

impl Graph {
    fn to_bytes(&self) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "scene_version": "1.0", "seed": 7,
            "nodes": self.nodes, "edges": self.edges,
            "output": self.output, "controls": []
        }))
        .unwrap()
    }
}

fn generator(index: usize, rng: &mut Rng) -> Value {
    let id = format!("g{index}");
    if rng.below(2) == 0 {
        json!({"id": id, "kind": "solid", "params": {"color": "#00000000"}})
    } else {
        json!({"id": id, "kind": "waves", "params":
            {"amplitude": 1, "frequency": 1, "speed": 1, "color": "#00000000"}})
    }
}

/// Builds a random valid DAG whose every node contributes to `output`.
fn generated_dag(seed: u64) -> Graph {
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut nodes = Vec::new();
    let mut edges = Vec::new();
    let mut frontier: Vec<String> = Vec::new();
    for index in 0..=rng.below(4) {
        let node = generator(index, &mut rng);
        frontier.push(node["id"].as_str().unwrap().to_owned());
        nodes.push(node);
    }
    let mut counter = 0;
    for _ in 0..rng.below(12) {
        counter += 1;
        if frontier.len() >= 2 && rng.below(2) == 0 {
            let base = frontier.remove(rng.below(frontier.len()));
            let overlay = frontier.remove(rng.below(frontier.len()));
            let id = format!("c{counter}");
            nodes.push(
                json!({"id": id, "kind": "composite", "params": {"mode": "over", "opacity": 1}}),
            );
            edges.push(json!({"from": base, "to": id, "slot": 0}));
            edges.push(json!({"from": overlay, "to": id, "slot": 1}));
            frontier.push(id);
        } else {
            let input = frontier.remove(rng.below(frontier.len()));
            let id = format!("u{counter}");
            nodes.push(json!({"id": id, "kind": "trails", "params": {"decay": 0.5}}));
            edges.push(json!({"from": input, "to": id, "slot": 0}));
            frontier.push(id);
        }
    }
    while frontier.len() > 1 {
        counter += 1;
        let base = frontier.remove(0);
        let overlay = frontier.remove(0);
        let id = format!("c{counter}");
        nodes
            .push(json!({"id": id, "kind": "composite", "params": {"mode": "over", "opacity": 1}}));
        edges.push(json!({"from": base, "to": id, "slot": 0}));
        edges.push(json!({"from": overlay, "to": id, "slot": 1}));
        frontier.push(id);
    }
    Graph {
        nodes,
        edges,
        output: frontier.remove(0),
    }
}

fn check(graph: &Graph) -> Result<Vec<String>, SceneSemanticError> {
    let scene = validate_scene(&graph.to_bytes()).expect("generated scene is schema-valid");
    validate_graph(&scene)
}

#[test]
fn every_generated_dag_is_accepted_ordered_and_reaches_its_output() {
    for seed in 0..300u64 {
        let graph = generated_dag(seed);
        let order = check(&graph).unwrap_or_else(|error| panic!("seed {seed}: {error:?}"));
        // Every node appears exactly once, and the output comes last among its ancestors.
        assert_eq!(order.len(), graph.nodes.len(), "seed {seed}");
        assert_eq!(
            order.iter().collect::<BTreeSet<_>>().len(),
            order.len(),
            "seed {seed}"
        );
        let position: BTreeMap<&str, usize> = order
            .iter()
            .enumerate()
            .map(|(index, id)| (id.as_str(), index))
            .collect();
        for edge in &graph.edges {
            let (from, to) = (edge["from"].as_str().unwrap(), edge["to"].as_str().unwrap());
            assert!(
                position[from] < position[to],
                "seed {seed}: {from} before {to}"
            );
        }
        assert_eq!(
            order.last().map(String::as_str),
            Some(graph.output.as_str()),
            "seed {seed}"
        );
        // Registry arity: composite has exactly base slot 0 and overlay slot 1.
        for node in graph.nodes.iter().filter(|n| n["kind"] == "composite") {
            let id = node["id"].as_str().unwrap();
            let mut slots: Vec<u64> = graph
                .edges
                .iter()
                .filter(|e| e["to"] == id)
                .map(|e| e["slot"].as_u64().unwrap())
                .collect();
            slots.sort_unstable();
            assert_eq!(slots, [0, 1], "seed {seed}: {id}");
        }
        // Validation is deterministic.
        assert_eq!(check(&graph).unwrap(), order, "seed {seed}");
    }
}

fn expect_graph_error(graph: &Graph, what: &str, seed: u64) {
    let first = check(graph).expect_err(&format!("seed {seed}: {what} must be rejected"));
    let SceneSemanticError::InvalidGraph { location, reason } = &first else {
        panic!("seed {seed}: {what}: unexpected {first:?}");
    };
    assert!(location.starts_with('$'), "seed {seed}: {what}: {location}");
    assert!(!reason.is_empty());
    // Mutations reject deterministically with an identical, bounded error.
    assert_eq!(check(graph).unwrap_err(), first, "seed {seed}: {what}");
    assert!(location.len() < 64, "location stays short and path-safe");
}

#[test]
fn every_generated_mutation_is_rejected_deterministically_with_a_safe_location() {
    for seed in 0..300u64 {
        let base = generated_dag(seed);
        let mut rng = Rng(seed ^ 0xDEAD_BEEF_CAFE_F00D | 1);

        if !base.edges.is_empty() {
            let index = rng.below(base.edges.len());
            let mut dropped = Graph {
                nodes: base.nodes.clone(),
                edges: base.edges.clone(),
                output: base.output.clone(),
            };
            dropped.edges.remove(index);
            expect_graph_error(&dropped, "missing edge", seed);

            let mut duplicated = Graph {
                nodes: base.nodes.clone(),
                edges: base.edges.clone(),
                output: base.output.clone(),
            };
            duplicated.edges.push(base.edges[index].clone());
            expect_graph_error(&duplicated, "duplicate destination slot", seed);

            let mut self_cycle = Graph {
                nodes: base.nodes.clone(),
                edges: base.edges.clone(),
                output: base.output.clone(),
            };
            let target = base.edges[index]["to"].clone();
            self_cycle
                .edges
                .push(json!({"from": target, "to": target, "slot": 0}));
            expect_graph_error(&self_cycle, "self cycle", seed);

            let mut dangling = Graph {
                nodes: base.nodes.clone(),
                edges: base.edges.clone(),
                output: base.output.clone(),
            };
            dangling.edges[index]["from"] = json!("nonexistent");
            expect_graph_error(&dangling, "unknown edge endpoint", seed);
        }

        let mut generator_input = Graph {
            nodes: base.nodes.clone(),
            edges: base.edges.clone(),
            output: base.output.clone(),
        };
        generator_input
            .edges
            .push(json!({"from": base.output, "to": "g0", "slot": 0}));
        expect_graph_error(&generator_input, "input edge into a generator", seed);

        let mut hidden = Graph {
            nodes: base.nodes.clone(),
            edges: base.edges.clone(),
            output: base.output.clone(),
        };
        hidden
            .nodes
            .push(json!({"id": "hidden", "kind": "solid", "params": {"color": "#00000000"}}));
        expect_graph_error(&hidden, "unreachable node", seed);

        let mut missing_output = Graph {
            nodes: base.nodes.clone(),
            edges: base.edges.clone(),
            output: "no-such-node".into(),
        };
        missing_output.output = "no-such-node".into();
        expect_graph_error(&missing_output, "missing output", seed);

        let mut duplicate_id = Graph {
            nodes: base.nodes.clone(),
            edges: base.edges.clone(),
            output: base.output.clone(),
        };
        duplicate_id.nodes.push(base.nodes[0].clone());
        expect_graph_error(&duplicate_id, "duplicate node id", seed);
    }
}

#[test]
fn a_two_node_cycle_is_rejected_with_a_safe_location() {
    let nodes = json!([
        {"id": "a", "kind": "trails", "params": {"decay": 0.5}},
        {"id": "b", "kind": "trails", "params": {"decay": 0.5}}
    ]);
    let graph = Graph {
        nodes: nodes.as_array().unwrap().clone(),
        edges: vec![
            json!({"from": "a", "to": "b", "slot": 0}),
            json!({"from": "b", "to": "a", "slot": 0}),
        ],
        output: "a".into(),
    };
    expect_graph_error(&graph, "cycle", 0);
}

#[test]
fn scene_byte_bound_is_exercised_at_equality_and_one_over() {
    let graph = generated_dag(3);
    let mut bytes = graph.to_bytes();
    bytes.resize(MAX_SCENE_BYTES, b' ');
    assert_eq!(bytes.len(), 4_194_304);
    assert!(validate_scene(&bytes).is_ok(), "exactly the limit parses");
    bytes.push(b' ');
    let error = validate_scene(&bytes).unwrap_err();
    assert_eq!(error.kind, ErrorKind::TooLarge);
}

#[test]
fn scene_nesting_and_duplicate_keys_are_bounded_before_schema_validation() {
    let nested = format!("{}0{}", "[".repeat(33), "]".repeat(33));
    let error = validate_scene(nested.as_bytes()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Structural);
    assert_eq!(error.location, "$");
    let duplicate = br#"{"scene_version":"1.0","seed":1,"seed":2,"nodes":[],"edges":[],"output":"x","controls":[]}"#;
    assert_eq!(
        validate_scene(duplicate).unwrap_err().kind,
        ErrorKind::Structural
    );
}
