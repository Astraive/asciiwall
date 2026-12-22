//! SDK-012: stable, deterministic sweep of the program verifier and VM.
//!
//! Runs the `program_vm` cargo-fuzz oracle (`fuzz/harness/program.rs`): structure-aware
//! generation of typed programs, then for every program the verifier accepts, fuel used <=
//! static cost, identical runs on a dirty VM, clean exhaustion under lowered fuel and a
//! canonical encoding round trip. Seeds come from `fuzz/corpus/program_vm/`; the mutation budget
//! is fixed (override with `ASCIIWALL_FUZZ_ITERATIONS`).

#[path = "../../../fuzz/harness/corpus.rs"]
mod corpus;
#[path = "../../../fuzz/harness/mutate.rs"]
mod mutate;
#[path = "../../../fuzz/harness/program.rs"]
mod program;

use ascii_program::limits::MAX_OPS_PER_PROGRAM;
use ascii_program::{VerifyContext, verify};
use mutate::{Sweep, iterations, run};

const MANIFEST: &str = env!("CARGO_MANIFEST_DIR");

#[test]
fn verifier_and_vm_sweep() {
    let stats = run(
        &Sweep {
            max_len: 4 * 1024,
            ..Sweep::new(
                "program_vm",
                corpus::load(MANIFEST, "program_vm"),
                &[],
                iterations(400),
            )
        },
        &program::check_program,
    );
    println!(
        "program_vm executions={} seeds={}",
        stats.executions, stats.seeds
    );
}

/// The generator must actually reach the VM: a sweep where the verifier rejects everything
/// would pass vacuously.
#[test]
fn generator_reaches_the_vm_at_the_limits() {
    let scene = program::scene();
    let mut accepted = 0;
    let mut long_accepted = 0;
    let mut rng = mutate::Rng::new(0x5d4_0121);
    for _ in 0..200 {
        let data: Vec<u8> = (0..64).map(|_| rng.next_u64() as u8).collect();
        let generated = program::generate(&data);
        assert!(generated.program.ops.len() <= MAX_OPS_PER_PROGRAM);
        let context = VerifyContext {
            params: scene.params(),
            properties: &scene.style.as_ref().unwrap().properties,
            state: &generated.state,
            pointer: generated.pointer,
        };
        if verify(&generated.program, &context).is_ok() {
            accepted += 1;
            if generated.program.ops.len() > MAX_OPS_PER_PROGRAM / 2 {
                long_accepted += 1;
            }
        }
    }
    assert!(
        accepted >= 40,
        "only {accepted} of 200 generated programs verified"
    );
    assert!(long_accepted >= 1, "no program near the op limit verified");
}
