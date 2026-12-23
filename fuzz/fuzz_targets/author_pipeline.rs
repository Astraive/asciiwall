#![no_main]
//! SDK-012 `author_pipeline`: TS + CSS (split at the first NUL byte) through the whole build: accepted output validates, verifies and runs.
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

fuzz_target!(init: scene::warm_up(), |data: &[u8]| {
    frontends::check_pipeline(data);
});
