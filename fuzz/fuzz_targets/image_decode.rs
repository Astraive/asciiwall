#![no_main]

use std::io::Cursor;

use ascii_core::{Budget, BudgetKind, CancellationToken, Error};
use ascii_media::{DecodeLimits, DecodeResources, decode_animation, decode_image};
use libfuzzer_sys::fuzz_target;

const MAX_INPUT_BYTES: usize = 64 * 1024;
const MAX_DIMENSION: u32 = 128;
const MAX_DECODER_BYTES: u64 = 2 * 1024 * 1024;
const MAX_CPU_BYTES: u64 = 4 * 1024 * 1024;

fuzz_target!(|input: &[u8]| {
    if input.len() > MAX_INPUT_BYTES {
        return;
    }

    fuzz_still(input);
    fuzz_animation(input);
});

fn limits(resources: DecodeResources) -> DecodeLimits {
    DecodeLimits::new(
        Budget::new(2 * 1024 * 1024, 2 * 1024 * 1024, 1 << 20),
        resources,
        MAX_DIMENSION,
        MAX_DIMENSION,
        MAX_INPUT_BYTES as u64,
        MAX_DECODER_BYTES,
    )
}

fn fuzz_still(input: &[u8]) {
    let resources = DecodeResources::new(1, MAX_CPU_BYTES);
    let limits = limits(resources.clone());
    let token = CancellationToken::new();
    let outcome = decode_image(&mut Cursor::new(input), &limits, &token);

    if let Ok(frame) = &outcome {
        assert!(frame.width() <= MAX_DIMENSION);
        assert!(frame.height() <= MAX_DIMENSION);
        assert!(frame.pixels().len() as u64 <= limits.budget.max_raster_bytes());
    }
    assert_local_result(&outcome);
    drop(outcome);
    assert_released(&resources);
}

fn fuzz_animation(input: &[u8]) {
    let resources = DecodeResources::new(1, MAX_CPU_BYTES);
    let limits = limits(resources.clone());
    let token = CancellationToken::new();
    let outcome = decode_animation(&mut Cursor::new(input), &limits, &token);

    if let Ok(animation) = &outcome {
        assert!(!animation.frames().is_empty());
        assert!(animation.frames().len() <= 256);
        for frame in animation.frames() {
            assert!(frame.image().width() <= MAX_DIMENSION);
            assert!(frame.image().height() <= MAX_DIMENSION);
            assert!(frame.image().pixels().len() as u64 <= limits.budget.max_raster_bytes());
        }
    }
    assert_local_result(&outcome);
    drop(outcome);
    assert_released(&resources);
}

fn assert_local_result<T>(result: &Result<T, Error>) {
    if let Err(
        Error::PermissionDenied
        | Error::MissingAsset
        | Error::TemporarilyUnavailable
        | Error::BudgetExceeded(BudgetKind::DecodeConcurrency),
    ) = result
    {
        panic!("in-memory single-threaded decoder returned an impossible external/admission error");
    }
}

fn assert_released(resources: &DecodeResources) {
    assert_eq!(resources.active_decodes(), 0);
    assert_eq!(resources.cpu_bytes_in_use(), 0);
}
