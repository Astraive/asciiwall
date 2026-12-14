#![no_main]

use ascii_ipc::{Envelope, MAX_CONTROL_BYTES, checked_body_len, decode_body};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|input: &[u8]| {
    // Input is one transport frame: a four-byte little-endian length prefix then the body.
    let Some(prefix) = input.first_chunk::<4>() else {
        return;
    };
    let body = &input[4..];
    match checked_body_len(*prefix) {
        Ok(len) => {
            assert!((1..=MAX_CONTROL_BYTES).contains(&len));
            if len == body.len() {
                let _ = decode_body::<Envelope>(body);
            }
        }
        Err(_) => {}
    }
});
