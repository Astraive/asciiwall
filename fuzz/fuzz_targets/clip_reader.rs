#![no_main]

use ascii_core::{Budget, Error};
use ascii_media::{ClipReadLimits, ClipReader, DecodeResources};
use libfuzzer_sys::fuzz_target;

const MAX_INPUT_BYTES: usize = 256 * 1024;
const MAX_CPU_BYTES: u64 = 8 * 1024 * 1024;
const MAX_FRAMES_READ: u64 = 16;

fuzz_target!(|input: &[u8]| {
    if input.len() > MAX_INPUT_BYTES {
        return;
    }
    let resources = DecodeResources::new(1, MAX_CPU_BYTES);
    let limits = ClipReadLimits {
        max_frames: 4096,
        max_decoded_bytes: 4 * 1024 * 1024,
        max_working_bytes: MAX_CPU_BYTES,
        max_input_bytes: MAX_INPUT_BYTES as u64,
        resources: resources.clone(),
        ..ClipReadLimits::default()
    };
    let budget = Budget::new(1024 * 1024, 1024 * 1024, 1 << 16);
    if let Ok(mut reader) = ClipReader::open(input, &limits, 1) {
        let count = reader.frame_count().min(MAX_FRAMES_READ);
        // Read out of order, repeatedly, and one past the end: failures must stay isolated.
        for index in (0..count)
            .rev()
            .chain(0..count)
            .chain([reader.frame_count()])
        {
            match reader.read_frame(index, &budget) {
                Ok(frame) => {
                    assert_eq!(frame.frame_id(), index);
                    assert_eq!(frame.glyph_table_id(), reader.glyph_table_id());
                    let glyphs = reader.glyphs().len() as u32;
                    assert!(frame.cells().iter().all(|cell| cell.glyph() < glyphs));
                }
                Err(Error::Cancelled) => unreachable!("token is never cancelled"),
                Err(_) => {}
            }
            assert!(resources.cpu_bytes_in_use() <= MAX_CPU_BYTES);
        }
    }
    drop(resources);
});
