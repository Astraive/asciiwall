#![no_main]

use ascii_package::{AssetInventory, validate_graph, validate_manifest, validate_scene};
use libfuzzer_sys::fuzz_target;

const MAX_INPUT_BYTES: usize = 256 * 1024;

fuzz_target!(|input: &[u8]| {
    if input.len() > MAX_INPUT_BYTES {
        return;
    }
    // Manifest parser: duplicate keys, depth and size bounds. Errors are expected, panics are not.
    let _ = validate_manifest(input, &AssetInventory::default());
    // Scene graph: a scene that parses must also survive graph validation without panicking.
    if let Ok(scene) = validate_scene(input) {
        let _ = validate_graph(&scene);
    }
});
