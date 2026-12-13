use ascii_media::{
    ClipCell, ClipFrame, ClipFrameError, ClipReadError, ClipReadLimits, DecodeResources,
    parse_ascii_clip, parse_ascii_clip_with_limits,
};

const HEADER_LEN: usize = 64;
const INDEX_LEN: usize = 40;
const PAYLOAD_LEN: usize = 24;
const GLYPH_OFFSET: usize = HEADER_LEN;
const GLYPH_TABLE_LEN: usize = 6;
const INDEX_OFFSET: usize = GLYPH_OFFSET + GLYPH_TABLE_LEN;
const PAYLOAD_OFFSET: usize = INDEX_OFFSET + INDEX_LEN;

fn valid_clip() -> Vec<u8> {
    let mut bytes = vec![0; PAYLOAD_OFFSET + PAYLOAD_LEN];
    bytes[0..8].copy_from_slice(b"ASCIICL1");
    bytes[8..10].copy_from_slice(&1u16.to_le_bytes());
    bytes[12..16].copy_from_slice(&(HEADER_LEN as u32).to_le_bytes());
    bytes[16..20].copy_from_slice(&2u32.to_le_bytes());
    bytes[20..24].copy_from_slice(&1u32.to_le_bytes());
    bytes[24..28].copy_from_slice(&2u32.to_le_bytes());
    bytes[28..32].copy_from_slice(&1u32.to_le_bytes());
    bytes[32..36].copy_from_slice(&1_000_000u32.to_le_bytes());
    bytes[36..44].copy_from_slice(&1u64.to_le_bytes());
    bytes[44..52].copy_from_slice(&(GLYPH_OFFSET as u64).to_le_bytes());
    bytes[52..60].copy_from_slice(&(INDEX_OFFSET as u64).to_le_bytes());

    bytes[GLYPH_OFFSET..GLYPH_OFFSET + GLYPH_TABLE_LEN].copy_from_slice(&[1, 0, b'A', 1, 0, b' ']);
    bytes[PAYLOAD_OFFSET..PAYLOAD_OFFSET + 4].copy_from_slice(&0u32.to_le_bytes());
    bytes[PAYLOAD_OFFSET + 4..PAYLOAD_OFFSET + 8].copy_from_slice(&[255, 0, 0, 255]);
    bytes[PAYLOAD_OFFSET + 8..PAYLOAD_OFFSET + 12].copy_from_slice(&[0, 0, 0, 0]);
    bytes[PAYLOAD_OFFSET + 12..PAYLOAD_OFFSET + 16].copy_from_slice(&1u32.to_le_bytes());
    bytes[PAYLOAD_OFFSET + 16..PAYLOAD_OFFSET + 20].copy_from_slice(&[0, 255, 0, 255]);
    bytes[PAYLOAD_OFFSET + 20..PAYLOAD_OFFSET + 24].copy_from_slice(&[255, 255, 255, 255]);

    bytes[INDEX_OFFSET..INDEX_OFFSET + 8].copy_from_slice(&(-10i64).to_le_bytes());
    bytes[INDEX_OFFSET + 8..INDEX_OFFSET + 16].copy_from_slice(&10_000u64.to_le_bytes());
    bytes[INDEX_OFFSET + 16..INDEX_OFFSET + 24]
        .copy_from_slice(&(PAYLOAD_OFFSET as u64).to_le_bytes());
    bytes[INDEX_OFFSET + 24..INDEX_OFFSET + 28]
        .copy_from_slice(&(PAYLOAD_LEN as u32).to_le_bytes());
    bytes[INDEX_OFFSET + 28..INDEX_OFFSET + 32]
        .copy_from_slice(&(PAYLOAD_LEN as u32).to_le_bytes());
    let checksum = crc32(&bytes[PAYLOAD_OFFSET..PAYLOAD_OFFSET + PAYLOAD_LEN]);
    bytes[INDEX_OFFSET + 36..INDEX_OFFSET + 40].copy_from_slice(&checksum.to_le_bytes());
    bytes
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = 0u32.wrapping_sub(crc & 1);
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}
fn two_frame_clip() -> Vec<u8> {
    let single = valid_clip();
    let second_index = INDEX_OFFSET + INDEX_LEN;
    let first_payload = second_index + INDEX_LEN;
    let second_payload = first_payload + PAYLOAD_LEN;
    let mut bytes = vec![0; second_payload + PAYLOAD_LEN];
    bytes[..HEADER_LEN].copy_from_slice(&single[..HEADER_LEN]);
    bytes[36..44].copy_from_slice(&2u64.to_le_bytes());
    bytes[GLYPH_OFFSET..GLYPH_OFFSET + GLYPH_TABLE_LEN]
        .copy_from_slice(&single[GLYPH_OFFSET..GLYPH_OFFSET + GLYPH_TABLE_LEN]);
    bytes[INDEX_OFFSET..INDEX_OFFSET + INDEX_LEN]
        .copy_from_slice(&single[INDEX_OFFSET..INDEX_OFFSET + INDEX_LEN]);
    bytes[INDEX_OFFSET + 16..INDEX_OFFSET + 24]
        .copy_from_slice(&(first_payload as u64).to_le_bytes());
    bytes[first_payload..first_payload + PAYLOAD_LEN]
        .copy_from_slice(&single[PAYLOAD_OFFSET..PAYLOAD_OFFSET + PAYLOAD_LEN]);

    bytes.copy_within(first_payload..first_payload + PAYLOAD_LEN, second_payload);
    bytes[second_payload..second_payload + 4].copy_from_slice(&1u32.to_le_bytes());
    bytes[second_payload + 4..second_payload + 8].copy_from_slice(&[0, 255, 0, 255]);
    bytes[second_payload + 8..second_payload + 12].copy_from_slice(&[8, 7, 6, 255]);
    let checksum = crc32(&bytes[second_payload..second_payload + PAYLOAD_LEN]);
    let second = &mut bytes[second_index..second_index + INDEX_LEN];
    second[0..8].copy_from_slice(&10i64.to_le_bytes());
    second[8..16].copy_from_slice(&20_000u64.to_le_bytes());
    second[16..24].copy_from_slice(&(second_payload as u64).to_le_bytes());
    second[24..28].copy_from_slice(&(PAYLOAD_LEN as u32).to_le_bytes());
    second[28..32].copy_from_slice(&(PAYLOAD_LEN as u32).to_le_bytes());
    second[36..40].copy_from_slice(&checksum.to_le_bytes());
    bytes
}

#[test]
fn imports_complete_frame_and_preserves_valid_glyph_table_order() {
    let clip = parse_ascii_clip(&valid_clip()).expect("valid v1 clip imports");

    assert_eq!(clip.columns(), 2);
    assert_eq!(clip.rows(), 1);
    assert_eq!(clip.glyphs(), &['A', ' ']);
    assert_eq!(clip.frames().len(), 1);
    let frame = &clip.frames()[0];
    assert_eq!(frame.pts_us(), -10);
    assert_eq!(frame.duration_us(), 10_000);
    assert_eq!(frame.cells().len(), 2);
    assert_eq!(frame.cells()[0].glyph_index(), 0);
    assert_eq!(frame.cells()[0].foreground(), [255, 0, 0, 255]);
    assert_eq!(frame.cells()[0].background(), [0, 0, 0, 0]);
    assert_eq!(frame.cells()[1].glyph_index(), 1);
    assert_eq!(frame.cells()[1].foreground(), [0, 255, 0, 255]);
    assert_eq!(frame.cells()[1].background(), [255, 255, 255, 255]);
}

#[test]
fn empty_sections_do_not_overlap_nonempty_sections() {
    let mut no_frames = valid_clip();
    no_frames[36..44].copy_from_slice(&0u64.to_le_bytes());
    no_frames[52..60].copy_from_slice(&((GLYPH_OFFSET + 1) as u64).to_le_bytes());
    let clip = parse_ascii_clip(&no_frames).expect("empty index occupies no bytes");
    assert!(clip.frames().is_empty());
    assert_eq!(clip.glyphs(), &['A', ' ']);

    let mut no_glyphs = valid_clip();
    no_glyphs[24..28].copy_from_slice(&0u32.to_le_bytes());
    no_glyphs[44..52].copy_from_slice(&((INDEX_OFFSET + 1) as u64).to_le_bytes());
    assert_eq!(
        parse_ascii_clip(&no_glyphs),
        Err(ClipReadError::InvalidFrame {
            index: 0,
            reason: ClipFrameError::GlyphIndexOutOfBounds {
                cell: 0,
                glyph_index: 0,
            },
        })
    );
}

#[test]
fn rejects_invalid_container_header_and_offsets() {
    assert_eq!(
        parse_ascii_clip(&[0; 63]),
        Err(ClipReadError::TruncatedHeader { available: 63 })
    );

    let mut invalid = valid_clip();
    invalid[0] = b'X';
    assert_eq!(parse_ascii_clip(&invalid), Err(ClipReadError::InvalidMagic));

    let mut invalid = valid_clip();
    invalid[8..10].copy_from_slice(&2u16.to_le_bytes());
    assert_eq!(
        parse_ascii_clip(&invalid),
        Err(ClipReadError::UnsupportedVersion { version: 2 })
    );

    let mut invalid = valid_clip();
    invalid[10..12].copy_from_slice(&1u16.to_le_bytes());
    assert_eq!(
        parse_ascii_clip(&invalid),
        Err(ClipReadError::UnsupportedFlags { flags: 1 })
    );

    let mut invalid = valid_clip();
    invalid[52..60].copy_from_slice(&64u64.to_le_bytes());
    assert_eq!(
        parse_ascii_clip(&invalid),
        Err(ClipReadError::OverlappingSections {
            first: "glyph table",
            second: "frame index"
        })
    );
}

#[test]
fn rejects_unsupported_glyph_table_entries_through_shared_predicate() {
    let mut invalid = valid_clip();
    invalid[GLYPH_OFFSET + 2] = 0x1b;
    assert!(matches!(
        parse_ascii_clip(&invalid),
        Err(ClipReadError::InvalidGlyphTable(
            ascii_media::ClipGlyphTableError::UnsupportedScalar {
                index: 0,
                character: '\u{1b}'
            }
        ))
    ));
}

#[test]
fn rejects_corrupt_payloads_and_invalid_glyph_references() {
    let mut invalid = valid_clip();
    invalid[PAYLOAD_OFFSET + 4] ^= 1;
    assert!(matches!(
        parse_ascii_clip(&invalid),
        Err(ClipReadError::InvalidFrame {
            index: 0,
            reason: ClipFrameError::ChecksumMismatch { .. }
        })
    ));

    let mut invalid = valid_clip();
    invalid[PAYLOAD_OFFSET..PAYLOAD_OFFSET + 4].copy_from_slice(&2u32.to_le_bytes());
    let checksum = crc32(&invalid[PAYLOAD_OFFSET..PAYLOAD_OFFSET + PAYLOAD_LEN]);
    invalid[INDEX_OFFSET + 36..INDEX_OFFSET + 40].copy_from_slice(&checksum.to_le_bytes());
    assert!(matches!(
        parse_ascii_clip(&invalid),
        Err(ClipReadError::InvalidFrame {
            index: 0,
            reason: ClipFrameError::GlyphIndexOutOfBounds {
                cell: 0,
                glyph_index: 2
            }
        })
    ));
}

#[test]
fn rejects_invalid_frame_metadata_and_payload_overlaps() {
    let mut invalid = valid_clip();
    invalid[INDEX_OFFSET + 8..INDEX_OFFSET + 16].copy_from_slice(&0u64.to_le_bytes());
    assert_eq!(
        parse_ascii_clip(&invalid),
        Err(ClipReadError::InvalidFrame {
            index: 0,
            reason: ClipFrameError::ZeroDuration
        })
    );

    let mut invalid = valid_clip();
    invalid[INDEX_OFFSET + 32] = 1;
    assert_eq!(
        parse_ascii_clip(&invalid),
        Err(ClipReadError::InvalidFrame {
            index: 0,
            reason: ClipFrameError::UnsupportedCodec { codec: 1 }
        })
    );

    let mut invalid = valid_clip();
    invalid[INDEX_OFFSET + 16..INDEX_OFFSET + 24]
        .copy_from_slice(&(INDEX_OFFSET as u64).to_le_bytes());
    assert_eq!(
        parse_ascii_clip(&invalid),
        Err(ClipReadError::InvalidFrame {
            index: 0,
            reason: ClipFrameError::PayloadOverlap
        })
    );
}

#[test]
fn accepts_adjacent_frame_payloads_and_rejects_cross_frame_aliasing() {
    let adjacent = two_frame_clip();
    let clip = parse_ascii_clip(&adjacent).expect("adjacent payloads are valid");
    assert_eq!(clip.frames().len(), 2);
    let first = &clip.frames()[0];
    assert_eq!(first.pts_us(), -10);
    assert_eq!(first.duration_us(), 10_000);
    assert_eq!(first.cells()[0].glyph_index(), 0);
    assert_eq!(first.cells()[0].foreground(), [255, 0, 0, 255]);
    let second = &clip.frames()[1];
    assert_eq!(second.pts_us(), 10);
    assert_eq!(second.duration_us(), 20_000);
    assert_eq!(second.cells()[0].glyph_index(), 1);
    assert_eq!(second.cells()[0].foreground(), [0, 255, 0, 255]);
    assert_eq!(second.cells()[0].background(), [8, 7, 6, 255]);

    let mut aliased = adjacent;
    aliased[INDEX_OFFSET + INDEX_LEN + 16..INDEX_OFFSET + INDEX_LEN + 24]
        .copy_from_slice(&((INDEX_OFFSET + 2 * INDEX_LEN) as u64).to_le_bytes());
    let mut first_checksum = [0; 4];
    first_checksum.copy_from_slice(&aliased[INDEX_OFFSET + 36..INDEX_OFFSET + 40]);
    aliased[INDEX_OFFSET + INDEX_LEN + 36..INDEX_OFFSET + INDEX_LEN + 40]
        .copy_from_slice(&first_checksum);
    assert_eq!(
        parse_ascii_clip(&aliased),
        Err(ClipReadError::OverlappingSections {
            first: "frame payload",
            second: "another frame payload"
        })
    );
}

#[test]
fn duplicate_and_decreasing_timestamps_are_rejected_without_retained_storage() {
    let limits = ClipReadLimits::default();
    for timestamp in [-10i64, -11] {
        let mut clip = two_frame_clip();
        let second_index = INDEX_OFFSET + INDEX_LEN;
        clip[second_index..second_index + 8].copy_from_slice(&timestamp.to_le_bytes());
        assert_eq!(
            parse_ascii_clip_with_limits(&clip, &limits),
            Err(ClipReadError::InvalidFrame {
                index: 1,
                reason: ClipFrameError::NonIncreasingTimestamp,
            })
        );
        assert_eq!(limits.resources.cpu_bytes_in_use(), 0);
    }
    drop(parse_ascii_clip_with_limits(&two_frame_clip(), &limits).unwrap());
    assert_eq!(limits.resources.cpu_bytes_in_use(), 0);
}

#[test]
fn rejects_late_invalid_glyph_after_valid_frame_with_valid_checksum() {
    let mut clip = two_frame_clip();
    let second_index = INDEX_OFFSET + INDEX_LEN;
    let second_payload = INDEX_OFFSET + 2 * INDEX_LEN + PAYLOAD_LEN;
    clip[second_payload + 12..second_payload + 16].copy_from_slice(&2u32.to_le_bytes());
    let checksum = crc32(&clip[second_payload..second_payload + PAYLOAD_LEN]);
    clip[second_index + 36..second_index + 40].copy_from_slice(&checksum.to_le_bytes());
    assert_eq!(
        parse_ascii_clip(&clip),
        Err(ClipReadError::InvalidFrame {
            index: 1,
            reason: ClipFrameError::GlyphIndexOutOfBounds {
                cell: 1,
                glyph_index: 2,
            },
        })
    );
    assert!(parse_ascii_clip(&two_frame_clip()).is_ok());
}

#[test]
fn rejects_oversized_dimensions_and_frame_counts_before_allocation() {
    let mut invalid = valid_clip();
    invalid[16..20].copy_from_slice(&1_048_577u32.to_le_bytes());
    assert!(matches!(
        parse_ascii_clip(&invalid),
        Err(ClipReadError::DecodedLimitExceeded { .. })
    ));

    let mut invalid = valid_clip();
    invalid[36..44].copy_from_slice(&65_537u64.to_le_bytes());
    assert!(matches!(
        parse_ascii_clip(&invalid),
        Err(ClipReadError::FrameCountLimitExceeded { .. })
    ));

    let mut invalid = valid_clip();
    invalid[24..28].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(matches!(
        parse_ascii_clip(&invalid),
        Err(ClipReadError::InvalidGlyphTable(_))
    ));
}

fn storage_sizes() -> (u64, u64) {
    let retained = (2 * std::mem::size_of::<char>()
        + std::mem::size_of::<ClipFrame>()
        + 2 * std::mem::size_of::<ClipCell>()) as u64;
    let scratch =
        (std::mem::size_of::<(i64, u64, usize)>() + std::mem::size_of::<(usize, usize)>()) as u64;
    (retained, retained + scratch)
}

#[test]
fn retained_capacity_blocks_reuse_until_clip_is_dropped() {
    let (retained, working) = storage_sizes();
    let limits = ClipReadLimits {
        resources: DecodeResources::new(1, working),
        ..ClipReadLimits::default()
    };
    let bytes = valid_clip();
    let clip = parse_ascii_clip_with_limits(&bytes, &limits).unwrap();
    assert_eq!(clip.frames()[0].cells().len(), 2);
    assert_eq!(limits.resources.cpu_bytes_in_use(), retained);
    assert!(matches!(
        parse_ascii_clip_with_limits(&bytes, &limits),
        Err(ClipReadError::SharedBudgetExceeded)
    ));
    drop(clip);
    assert_eq!(limits.resources.cpu_bytes_in_use(), 0);
    let clip = parse_ascii_clip_with_limits(&bytes, &limits).unwrap();
    drop(clip);
    assert_eq!(limits.resources.cpu_bytes_in_use(), 0);
}

#[test]
fn concurrent_parses_share_atomic_whole_job_admission() {
    use std::sync::{Arc, Barrier};

    let (retained, working) = storage_sizes();
    let limits = ClipReadLimits {
        resources: DecodeResources::new(1, working),
        ..ClipReadLimits::default()
    };
    let barrier = Arc::new(Barrier::new(3));
    let mut workers = Vec::new();
    for _ in 0..2 {
        let limits = limits.clone();
        let barrier = Arc::clone(&barrier);
        workers.push(std::thread::spawn(move || {
            let bytes = valid_clip();
            barrier.wait();
            let result = parse_ascii_clip_with_limits(&bytes, &limits);
            barrier.wait();
            barrier.wait();
            result
        }));
    }
    barrier.wait();
    barrier.wait();
    assert_eq!(limits.resources.cpu_bytes_in_use(), retained);
    barrier.wait();
    let results: Vec<_> = workers
        .into_iter()
        .map(|worker| worker.join().unwrap())
        .collect();
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    assert_eq!(
        results
            .iter()
            .filter(|result| matches!(result, Err(ClipReadError::SharedBudgetExceeded)))
            .count(),
        1
    );
    drop(results);
    assert_eq!(limits.resources.cpu_bytes_in_use(), 0);
}

#[test]
fn malformed_input_rolls_back_and_borrowed_input_is_not_charged() {
    let (_, working) = storage_sizes();
    let mut limits = ClipReadLimits {
        resources: DecodeResources::new(1, working),
        ..ClipReadLimits::default()
    };
    let mut bytes = valid_clip();
    bytes[GLYPH_OFFSET + 2] = b'\n';
    assert!(matches!(
        parse_ascii_clip_with_limits(&bytes, &limits),
        Err(ClipReadError::InvalidGlyphTable(_))
    ));
    assert_eq!(limits.resources.cpu_bytes_in_use(), 0);
    bytes = valid_clip();
    limits.max_input_bytes = bytes.len() as u64 - 1;
    assert!(matches!(
        parse_ascii_clip_with_limits(&bytes, &limits),
        Err(ClipReadError::InputLimitExceeded { .. })
    ));
    assert_eq!(limits.resources.cpu_bytes_in_use(), 0);
    limits.max_input_bytes += 1;
    drop(parse_ascii_clip_with_limits(&bytes, &limits).unwrap());
    assert_eq!(limits.resources.cpu_bytes_in_use(), 0);
}

#[test]
fn image_and_clip_share_retained_capacity_in_both_directions() {
    use ascii_core::{Budget, BudgetKind, CancellationToken, Error};
    use ascii_media::{DecodeLimits, decode_image};
    use image::ImageEncoder;
    use std::io::Cursor;

    let cell_count = 81_920usize;
    let mut bytes = valid_clip();
    bytes.resize(PAYLOAD_OFFSET + cell_count * 12, 0);
    bytes[PAYLOAD_OFFSET..].fill(0);
    bytes[16..20].copy_from_slice(&(cell_count as u32).to_le_bytes());
    let payload_len = (cell_count * 12) as u32;
    bytes[INDEX_OFFSET + 24..INDEX_OFFSET + 28].copy_from_slice(&payload_len.to_le_bytes());
    bytes[INDEX_OFFSET + 28..INDEX_OFFSET + 32].copy_from_slice(&payload_len.to_le_bytes());
    let checksum = crc32(&bytes[PAYLOAD_OFFSET..]);
    bytes[INDEX_OFFSET + 36..INDEX_OFFSET + 40].copy_from_slice(&checksum.to_le_bytes());

    let working = (2 * std::mem::size_of::<char>()
        + std::mem::size_of::<ClipFrame>()
        + cell_count * std::mem::size_of::<ClipCell>()
        + std::mem::size_of::<(i64, u64, usize)>()
        + std::mem::size_of::<(usize, usize)>()) as u64;
    let resources = DecodeResources::new(1, working);
    let clip_limits = ClipReadLimits {
        resources: resources.clone(),
        ..ClipReadLimits::default()
    };
    let image_limits = DecodeLimits::new(
        Budget::new(1 << 20, 1 << 20, 1 << 20),
        resources.clone(),
        1024,
        1024,
        1 << 20,
        1 << 20,
    );
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png)
        .write_image(&[10, 20, 30], 1, 1, image::ColorType::Rgb8.into())
        .unwrap();
    let cancel = CancellationToken::new();
    let frame = decode_image(&mut Cursor::new(&png), &image_limits, &cancel).unwrap();
    assert_eq!(frame.pixels(), &[10, 20, 30]);
    assert_eq!(resources.cpu_bytes_in_use(), 3);
    assert!(matches!(
        parse_ascii_clip_with_limits(&bytes, &clip_limits),
        Err(ClipReadError::SharedBudgetExceeded)
    ));
    drop(frame);
    let clip = parse_ascii_clip_with_limits(&bytes, &clip_limits).unwrap();
    assert_eq!(clip.frames()[0].cells().len(), cell_count);
    assert!(matches!(
        decode_image(&mut Cursor::new(&png), &image_limits, &cancel),
        Err(Error::BudgetExceeded(BudgetKind::RasterBytes))
    ));
    drop(clip);
    assert_eq!(resources.cpu_bytes_in_use(), 0);
    drop(decode_image(&mut Cursor::new(&png), &image_limits, &cancel).unwrap());
    assert_eq!(resources.cpu_bytes_in_use(), 0);
}
