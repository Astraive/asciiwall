#![no_main]
//! SDK-012 `scene13_validate_verify`: Arbitrary scene documents through package validation and program verification; accepted programs run within their static cost.
//!
//! The oracle lives in `fuzz/harness/` and is shared with the stable sweeps run by `cargo test`.

#[path = "../harness/mutate.rs"]
mod mutate;
#[path = "../harness/program.rs"]
mod program;
#[path = "../harness/scene.rs"]
mod scene;

use libfuzzer_sys::fuzz_target;

fuzz_target!(init: scene::warm_up(), |data: &[u8]| {
    scene::check_scene(data);
});
