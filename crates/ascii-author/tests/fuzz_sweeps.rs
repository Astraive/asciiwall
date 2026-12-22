//! SDK-012: stable, deterministic mutation sweeps of the CSS and TypeScript front ends and the
//! whole build pipeline.
//!
//! These run the same oracles as the `author_css`, `author_ts` and `author_pipeline` cargo-fuzz
//! targets (`fuzz/harness/`), on every committed seed of `fuzz/corpus/<target>/` and then on a
//! fixed budget of mutated inputs from a fixed RNG seed. Set `ASCIIWALL_FUZZ_ITERATIONS` for a
//! longer local run. A failure prints a minimised reproducer.

#[path = "../../../fuzz/harness/corpus.rs"]
mod corpus;
#[path = "../../../fuzz/harness/frontends.rs"]
mod frontends;
#[path = "../../../fuzz/harness/mutate.rs"]
mod mutate;
#[path = "../../../fuzz/harness/program.rs"]
mod program;
#[path = "../../../fuzz/harness/scene.rs"]
mod scene;

use mutate::{Sweep, SweepStats, iterations, run};

const MANIFEST: &str = env!("CARGO_MANIFEST_DIR");

/// Prints the sweep's statistics and fails a vacuous sweep: when no mutated input gets past
/// the front end, only the rejection paths were exercised.
fn report(name: &str, stats: SweepStats) {
    println!(
        "{name} executions={} seeds={} kept={}",
        stats.executions, stats.seeds, stats.kept
    );
    assert!(stats.kept > 0, "{name}: no mutated input was accepted");
}

#[test]
fn css_front_end_sweep() {
    let stats = run(
        &Sweep {
            max_len: 16 * 1024,
            keep: Some(&frontends::css_accepted),
            ..Sweep::new(
                "author_css",
                corpus::load(MANIFEST, "author_css"),
                frontends::CSS_DICT,
                iterations(2_000),
            )
        },
        &frontends::check_css,
    );
    report("author_css", stats);
}

#[test]
fn ts_front_end_sweep() {
    let stats = run(
        &Sweep {
            max_len: 16 * 1024,
            keep: Some(&frontends::ts_accepted),
            ..Sweep::new(
                "author_ts",
                corpus::load(MANIFEST, "author_ts"),
                frontends::TS_DICT,
                iterations(600),
            )
        },
        &frontends::check_ts,
    );
    report("author_ts", stats);
}

#[test]
fn build_pipeline_sweep() {
    let mut dict: Vec<&str> = frontends::TS_DICT.to_vec();
    dict.extend_from_slice(frontends::CSS_DICT);
    let stats = run(
        &Sweep {
            max_len: 32 * 1024,
            keep: Some(&frontends::pipeline_accepted),
            ..Sweep::new(
                "author_pipeline",
                corpus::load(MANIFEST, "author_pipeline"),
                &dict,
                iterations(300),
            )
        },
        &frontends::check_pipeline,
    );
    report("author_pipeline", stats);
}

/// Inputs at and around the caps the issue names: invalid UTF-8, NUL bytes, deeply nested
/// `calc()`/`var()`/blocks and an input at the target size cap.
#[test]
fn edge_inputs() {
    let deep = |open: &str, close: &str, depth: usize| -> Vec<u8> {
        let mut out = String::from(":root { --warp: ");
        out.push_str(&open.repeat(depth));
        out.push('1');
        out.push_str(&close.repeat(depth));
        out.push_str("; }");
        out.into_bytes()
    };
    let mut inputs: Vec<Vec<u8>> = vec![
        b"\xff\xfe#stars { opacity: 1 }".to_vec(),
        b"#stars { opacity: 1 }\0#hud { }".to_vec(),
        deep("calc(1 + ", ")", 10_000),
        deep("var(--a, ", ")", 10_000),
        deep("(", ")", 50_000),
        "{".repeat(100_000).into_bytes(),
        "@media (min-width: 1px) { ".repeat(5_000).into_bytes(),
    ];
    let mut at_cap = b"#stars { opacity: 1 }\n".repeat(frontends::MAX_INPUT_BYTES / 22);
    at_cap.resize(frontends::MAX_INPUT_BYTES, b' ');
    inputs.push(at_cap);
    for input in &inputs {
        mutate::guarded("author_css edge", input, &frontends::check_css);
    }

    let ts: Vec<Vec<u8>> = vec![
        b"\xc3\x28 export default 1;".to_vec(),
        b"const a = 1;\0".to_vec(),
        format!("const a = {}1{};", "(".repeat(20_000), ")".repeat(20_000)).into_bytes(),
        format!("const a = {}1{};", "[".repeat(20_000), "]".repeat(20_000)).into_bytes(),
        format!("const a = {};", "-".repeat(50_000)).into_bytes(),
        format!("function f() {{ {} }}", "if (1) { ".repeat(10_000)).into_bytes(),
        "`${".repeat(10_000).into_bytes(),
        "x".repeat(frontends::MAX_INPUT_BYTES).into_bytes(),
    ];
    for input in &ts {
        mutate::guarded("author_ts edge", input, &frontends::check_ts);
        mutate::guarded("author_pipeline edge", input, &frontends::check_pipeline);
    }
}
