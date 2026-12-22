//! SDK-012: stable, deterministic sweep of scene validation and program verification.
//!
//! Runs the `scene13_validate_verify` cargo-fuzz oracle (`fuzz/harness/scene.rs`): arbitrary
//! bytes through `validate_scene_document` (scene 1.0 to 1.4, the 1.3 responsive layout and the
//! 1.4 program sections); an accepted document re-validates to itself, and its programs verify,
//! pass the import preflight and run within their static cost. Seeds come from
//! `fuzz/corpus/scene13_validate_verify/`; the budget is fixed (override with
//! `ASCIIWALL_FUZZ_ITERATIONS`).

#[path = "../../../fuzz/harness/corpus.rs"]
mod corpus;
#[path = "../../../fuzz/harness/mutate.rs"]
mod mutate;
#[path = "../../../fuzz/harness/program.rs"]
mod program;
#[path = "../../../fuzz/harness/scene.rs"]
mod scene;

use mutate::{Sweep, iterations, run};

const MANIFEST: &str = env!("CARGO_MANIFEST_DIR");

#[test]
fn scene_validate_verify_sweep() {
    let stats = run(
        &Sweep {
            max_len: 64 * 1024,
            structural: Some(&scene::mutate_json),
            keep: Some(&scene::accepted),
            ..Sweep::new(
                "scene13_validate_verify",
                corpus::load(MANIFEST, "scene13_validate_verify"),
                scene::SCENE_DICT,
                iterations(1_500),
            )
        },
        &scene::check_scene,
    );
    println!(
        "scene13_validate_verify executions={} seeds={} kept={}",
        stats.executions, stats.seeds, stats.kept
    );
    // At least one in twenty mutated documents must still validate, so the verifier, the
    // preflight and the VM see mutated programs rather than only parse errors.
    assert!(
        stats.kept * 20 >= stats.executions - stats.seeds,
        "too few documents validate"
    );
}

/// Every committed seed must be accepted unmodified: otherwise the mutated inputs never get
/// past the first parse error and the sweep only exercises rejection paths.
#[test]
fn seeds_are_valid_documents() {
    for (name, seed) in corpus::load_named(MANIFEST, "scene13_validate_verify") {
        if name.starts_with("regress-") {
            continue;
        }
        if let Err(error) = ascii_package::validate_scene_document(&seed) {
            panic!("seed {name} is rejected: {error}");
        }
    }
}
