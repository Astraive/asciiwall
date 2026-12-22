#![no_main]
//! SDK-012 `program_vm`: Structure-aware verified programs: fuel used <= static cost, dirty-VM determinism, canonical round trip.
//!
//! The oracle lives in `fuzz/harness/` and is shared with the stable sweeps run by `cargo test`.

#[path = "../harness/mutate.rs"]
mod mutate;
#[path = "../harness/program.rs"]
mod program;

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    program::check_program(data);
});
