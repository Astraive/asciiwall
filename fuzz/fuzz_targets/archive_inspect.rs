#![no_main]

use std::io::Cursor;

use ascii_package::{inspect_archive, validate_portable_path};
use libfuzzer_sys::fuzz_target;

const MAX_INPUT_BYTES: usize = 256 * 1024;

fuzz_target!(|input: &[u8]| {
    if input.len() > MAX_INPUT_BYTES {
        return;
    }
    // Archive headers: the inspector reads only central-directory metadata and must never
    // allocate from an attacker-declared size or accept a path the portable policy rejects.
    if let Ok(plan) = inspect_archive(&mut Cursor::new(input)) {
        for entry in &plan.entries {
            assert!(validate_portable_path(entry.path.as_bytes()).is_ok());
        }
    }
    // The path policy is also fuzzed directly as raw bytes.
    let _ = validate_portable_path(input);
});
