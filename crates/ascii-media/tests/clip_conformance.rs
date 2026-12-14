use ascii_media::{
    ClipFrameError, ClipReadError, ClipReadLimits, parse_ascii_clip, parse_ascii_clip_with_limits,
};
use sha2::{Digest, Sha256};

// Hand-authored synthetic fixture, original work: no external assets or font data.
// Settings: draft v1, 1x1, glyph A, one complete uncompressed frame, PTS -10 us,
// duration 10000 us, red foreground, transparent background. CRC-32/ISO-HDLC.
// SHA-256 of these 119 bytes: 185735a265f7a9b69c94bde0d6991b2eacb2d9aed1d88d5b67c7007b1f5092bc.
// Canonical settings are the ASCII bytes below, without a trailing newline.
// Settings SHA-256: d3219977237ec0cbb22a9ff19b02279f72f508c16ddd0915f3659e106f8792c4.
// Original synthetic bytes are covered by this repository's MIT license. No generator,
// third-party font, codec dependency, or platform-specific setting is needed to create them.
const GOLDEN_SETTINGS: &str = concat!(
    "ascii-clip-v1;grid=1x1;glyph=U+0041;frames=1;codec=0;kind=0;",
    "pts_us=-10;duration_us=10000;foreground=ff0000ff;background=00000000;",
    "crc=CRC-32/ISO-HDLC",
);
const GOLDEN: [u8; 119] = [
    0x41, 0x53, 0x43, 0x49, 0x49, 0x43, 0x4c, 0x31, 0x01, 0x00, 0x00, 0x00, 0x40, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00,
    0x40, 0x42, 0x0f, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x40, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x43, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x41, 0xf6, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x10, 0x27, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x6b, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x0c, 0x00, 0x00, 0x00, 0x0c,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x05, 0x07, 0xfa, 0x97, 0x00, 0x00, 0x00, 0x00, 0xff,
    0x00, 0x00, 0xff, 0x00, 0x00, 0x00, 0x00,
];

#[test]
fn golden_fixture_and_settings_match_recorded_sha256() {
    let fixture_hash = format!("{:x}", Sha256::digest(GOLDEN));
    let settings_hash = format!("{:x}", Sha256::digest(GOLDEN_SETTINGS.as_bytes()));
    println!("clip fixture sha256={fixture_hash}");
    println!("clip settings sha256={settings_hash}");
    assert_eq!(
        fixture_hash,
        "185735a265f7a9b69c94bde0d6991b2eacb2d9aed1d88d5b67c7007b1f5092bc"
    );
    assert_eq!(
        settings_hash,
        "d3219977237ec0cbb22a9ff19b02279f72f508c16ddd0915f3659e106f8792c4"
    );
}

#[test]
fn header_and_index_hand_authored_golden() {
    let clip = parse_ascii_clip(&GOLDEN).unwrap();
    assert_eq!((clip.columns(), clip.rows()), (1, 1));
    assert_eq!(clip.glyphs(), &['A']);
    assert_eq!(clip.frames().len(), 1);
    let frame = &clip.frames()[0];
    assert_eq!((frame.pts_us(), frame.duration_us()), (-10, 10_000));
    assert_eq!(frame.cells()[0].glyph_index(), 0);
    assert_eq!(frame.cells()[0].foreground(), [255, 0, 0, 255]);
    assert_eq!(frame.cells()[0].background(), [0, 0, 0, 0]);
}

#[test]
fn structural_rejection_mutations() {
    for length in 0..64 {
        assert!(matches!(
            parse_ascii_clip(&GOLDEN[..length]),
            Err(ClipReadError::TruncatedHeader { .. })
        ));
    }
    let mut clip = GOLDEN;
    clip[83..91].copy_from_slice(&u64::MAX.to_le_bytes());
    assert_eq!(
        parse_ascii_clip(&clip),
        Err(ClipReadError::InvalidFrame {
            index: 0,
            reason: ClipFrameError::PayloadOutOfBounds,
        })
    );
    clip = GOLDEN;
    clip[83..91].copy_from_slice(&67u64.to_le_bytes());
    assert_eq!(
        parse_ascii_clip(&clip),
        Err(ClipReadError::InvalidFrame {
            index: 0,
            reason: ClipFrameError::PayloadOverlap,
        })
    );
    clip = GOLDEN;
    clip[99] = 1;
    assert_eq!(
        parse_ascii_clip(&clip),
        Err(ClipReadError::InvalidFrame {
            index: 0,
            reason: ClipFrameError::UnsupportedCodec { codec: 1 },
        })
    );
}

#[test]
#[allow(clippy::field_reassign_with_default)]
fn independent_admission_limits_precede_allocations() {
    let mut limits = ClipReadLimits::default();
    limits.max_frames = 0;
    assert!(matches!(
        parse_ascii_clip_with_limits(&GOLDEN, &limits),
        Err(ClipReadError::FrameCountLimitExceeded { .. })
    ));
    limits.max_frames = 1;
    limits.max_decoded_bytes = 11;
    assert!(matches!(
        parse_ascii_clip_with_limits(&GOLDEN, &limits),
        Err(ClipReadError::DecodedLimitExceeded {
            bytes: 12,
            maximum: 11
        })
    ));
    limits.max_decoded_bytes = 12;
    limits.max_working_bytes = 0;
    assert!(matches!(
        parse_ascii_clip_with_limits(&GOLDEN, &limits),
        Err(ClipReadError::WorkingLimitExceeded { maximum: 0, .. })
    ));
    assert!(parse_ascii_clip(&GOLDEN).is_ok());
}

#[test]
fn golden_header_field_mutations_have_explicit_failures() {
    let cases: &[(usize, &[u8], ClipReadError)] = &[
        (0, b"X", ClipReadError::InvalidMagic),
        (8, &[2, 0], ClipReadError::UnsupportedVersion { version: 2 }),
        (10, &[1, 0], ClipReadError::UnsupportedFlags { flags: 1 }),
        (
            12,
            &[63, 0, 0, 0],
            ClipReadError::InvalidHeaderLength { length: 63 },
        ),
        (
            16,
            &[0, 0, 0, 0],
            ClipReadError::InvalidDimensions {
                columns: 0,
                rows: 1,
            },
        ),
        (
            20,
            &[0, 0, 0, 0],
            ClipReadError::InvalidDimensions {
                columns: 1,
                rows: 0,
            },
        ),
        (
            28,
            &[2, 0, 0, 0],
            ClipReadError::InvalidTimeBase {
                numerator: 2,
                denominator: 1_000_000,
            },
        ),
        (
            32,
            &[1, 0, 0, 0],
            ClipReadError::InvalidTimeBase {
                numerator: 1,
                denominator: 1,
            },
        ),
        (
            60,
            &[1, 0, 0, 0],
            ClipReadError::InvalidReservedHeader { value: 1 },
        ),
        (
            52,
            &[63, 0, 0, 0, 0, 0, 0, 0],
            ClipReadError::InvalidOffset {
                section: "frame index",
                offset: 63,
            },
        ),
        (
            52,
            &[119, 0, 0, 0, 0, 0, 0, 0],
            ClipReadError::TruncatedSection {
                section: "frame index",
                offset: 119,
                length: 40,
            },
        ),
        (
            44,
            &[63, 0, 0, 0, 0, 0, 0, 0],
            ClipReadError::InvalidOffset {
                section: "glyph table",
                offset: 63,
            },
        ),
    ];
    for &(offset, replacement, expected) in cases {
        let mut clip = GOLDEN;
        clip[offset..offset + replacement.len()].copy_from_slice(replacement);
        assert_eq!(
            parse_ascii_clip(&clip),
            Err(expected),
            "header offset {offset}"
        );
    }
    let mut no_frames = GOLDEN;
    no_frames[36..44].copy_from_slice(&0u64.to_le_bytes());
    assert_eq!(parse_ascii_clip(&no_frames).unwrap().frames().len(), 0);
    let mut extreme_index = GOLDEN;
    extreme_index[52..60].copy_from_slice(&u64::MAX.to_le_bytes());
    assert!(matches!(
        parse_ascii_clip(&extreme_index),
        Err(ClipReadError::FrameIndexLengthOverflow
            | ClipReadError::InvalidOffset {
                section: "frame index",
                ..
            })
    ));
    let mut extreme_dimensions = GOLDEN;
    extreme_dimensions[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
    extreme_dimensions[20..24].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(matches!(
        parse_ascii_clip(&extreme_dimensions),
        Err(ClipReadError::DecodedLimitExceeded { .. })
    ));
}

#[test]
fn golden_index_field_mutations_have_explicit_failures() {
    let cases: &[(usize, &[u8], ClipFrameError)] = &[
        (75, &[0; 8], ClipFrameError::ZeroDuration),
        (
            91,
            &[11, 0, 0, 0],
            ClipFrameError::StoredLengthMismatch {
                declared: 11,
                expected: 12,
            },
        ),
        (
            95,
            &[13, 0, 0, 0],
            ClipFrameError::RawLengthMismatch {
                declared: 13,
                expected: 12,
            },
        ),
        (99, &[1], ClipFrameError::UnsupportedCodec { codec: 1 }),
        (100, &[1], ClipFrameError::UnsupportedFrameKind { kind: 1 }),
        (101, &[1, 0], ClipFrameError::InvalidReserved),
        (
            103,
            &[4],
            ClipFrameError::ChecksumMismatch {
                expected: 0x97fa0704,
                actual: 0x97fa0705,
            },
        ),
        (83, &[0; 8], ClipFrameError::PayloadOverlap),
        (
            83,
            &[64, 0, 0, 0, 0, 0, 0, 0],
            ClipFrameError::PayloadOverlap,
        ),
        (
            83,
            &[118, 0, 0, 0, 0, 0, 0, 0],
            ClipFrameError::PayloadOutOfBounds,
        ),
    ];
    for &(offset, replacement, reason) in cases {
        let mut clip = GOLDEN;
        clip[offset..offset + replacement.len()].copy_from_slice(replacement);
        assert_eq!(
            parse_ascii_clip(&clip),
            Err(ClipReadError::InvalidFrame { index: 0, reason }),
            "index offset {offset}"
        );
    }
}

#[test]
fn every_index_and_payload_truncation_is_rejected_and_releases_storage() {
    let limits = ClipReadLimits::default();
    for length in 64..107 {
        assert!(
            matches!(
                parse_ascii_clip_with_limits(&GOLDEN[..length], &limits),
                Err(ClipReadError::TruncatedSection {
                    section: "frame index",
                    offset: 67,
                    length: 40
                })
            ),
            "length {length}"
        );
        assert_eq!(limits.resources.cpu_bytes_in_use(), 0);
    }
    for length in 107..119 {
        assert_eq!(
            parse_ascii_clip_with_limits(&GOLDEN[..length], &limits),
            Err(ClipReadError::InvalidFrame {
                index: 0,
                reason: ClipFrameError::PayloadOutOfBounds
            }),
            "length {length}"
        );
        assert_eq!(limits.resources.cpu_bytes_in_use(), 0);
    }
    drop(parse_ascii_clip_with_limits(&GOLDEN, &limits).unwrap());
    assert_eq!(limits.resources.cpu_bytes_in_use(), 0);
}

#[test]
fn golden_section_offsets_are_followed_instead_of_native_layout() {
    let mut relocated_table = GOLDEN.to_vec();
    relocated_table.extend_from_slice(&[1, 0, b'B']);
    relocated_table[44..52].copy_from_slice(&119u64.to_le_bytes());
    let clip = parse_ascii_clip(&relocated_table).unwrap();
    assert_eq!(clip.glyphs(), &['B']);
    assert_eq!(clip.frames()[0].cells()[0].glyph_index(), 0);

    let mut relocated_index = GOLDEN.to_vec();
    relocated_index.extend_from_slice(&GOLDEN[67..107]);
    relocated_index[52..60].copy_from_slice(&119u64.to_le_bytes());
    let clip = parse_ascii_clip(&relocated_index).unwrap();
    assert_eq!(
        (clip.frames()[0].pts_us(), clip.frames()[0].duration_us()),
        (-10, 10_000)
    );
    assert_eq!(clip.frames()[0].cells()[0].foreground(), [255, 0, 0, 255]);

    let mut min_pts = GOLDEN;
    min_pts[67..75].copy_from_slice(&i64::MIN.to_le_bytes());
    assert_eq!(
        parse_ascii_clip(&min_pts).unwrap().frames()[0].pts_us(),
        i64::MIN
    );
}

#[test]
fn glyph_table_extent_errors_are_distinct_from_index_and_payload_errors() {
    use ascii_media::ClipGlyphTableError;
    let mut truncated_prefix = GOLDEN;
    truncated_prefix[44..52].copy_from_slice(&118u64.to_le_bytes());
    assert_eq!(
        parse_ascii_clip(&truncated_prefix),
        Err(ClipReadError::InvalidGlyphTable(
            ClipGlyphTableError::TruncatedLengthPrefix {
                index: 0,
                available: 1
            }
        ))
    );
    let mut truncated_entry = GOLDEN;
    truncated_entry[44..52].copy_from_slice(&117u64.to_le_bytes());
    truncated_entry[117..119].copy_from_slice(&[1, 0]);
    assert_eq!(
        parse_ascii_clip(&truncated_entry),
        Err(ClipReadError::InvalidGlyphTable(
            ClipGlyphTableError::TruncatedGlyphBytes {
                index: 0,
                length: 1,
                available: 0
            }
        ))
    );
    let mut excess_glyph_count = GOLDEN;
    excess_glyph_count[24..28].copy_from_slice(&2u32.to_le_bytes());
    assert!(matches!(
        parse_ascii_clip(&excess_glyph_count),
        Err(ClipReadError::InvalidGlyphTable(
            ClipGlyphTableError::InvalidGlyphLength { index: 1, .. }
        ))
    ));
}
