#![no_main]
//! SDK-012 `author_css`: CSS front end: diagnostics or canonical style tables, deterministic.
//!
//! The oracle lives in `fuzz/harness/` and is shared with the stable sweeps run by `cargo test`.

#[path = "../harness/mutate.rs"]
mod mutate;
#[path = "../harness/program.rs"]
mod program;
#[path = "../harness/scene.rs"]
mod scene;
#[path = "../harness/frontends.rs"]
mod frontends;

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    frontends::check_css(data);
});
