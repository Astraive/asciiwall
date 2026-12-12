use ascii_media::{
    ClipFrameError, ClipReadError, ClipReadLimits, parse_ascii_clip, parse_ascii_clip_with_limits,
};

// Hand-authored synthetic fixture, original work: no external assets or font data.
// Settings: draft v1, 1x1, glyph A, one complete uncompressed frame, PTS -10 us,
// duration 10000 us, red foreground, transparent background. CRC-32/ISO-HDLC.
// SHA-256 of these 119 bytes: 185735a265f7a9b69c94bde0d6991b2eacb2d9aed1d88d5b67c7007b1f5092bc.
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
        assert!(matches!(parse_ascii_clip(&GOLDEN[..length]), Err(ClipReadError::TruncatedHeader { .. })));
    }
    let mut clip = GOLDEN;
    clip[83..91].copy_from_slice(&u64::MAX.to_le_bytes());
    assert_eq!(parse_ascii_clip(&clip), Err(ClipReadError::InvalidFrame {
        index: 0, reason: ClipFrameError::PayloadOutOfBounds,
    }));
    clip = GOLDEN;
    clip[83..91].copy_from_slice(&67u64.to_le_bytes());
    assert_eq!(parse_ascii_clip(&clip), Err(ClipReadError::InvalidFrame {
        index: 0, reason: ClipFrameError::PayloadOverlap,
    }));
    clip = GOLDEN;
    clip[99] = 1;
    assert_eq!(parse_ascii_clip(&clip), Err(ClipReadError::InvalidFrame {
        index: 0, reason: ClipFrameError::UnsupportedCodec { codec: 1 },
    }));
}

#[test]
fn independent_admission_limits_precede_allocations() {
    let mut limits = ClipReadLimits::default();
    limits.max_frames = 0;
    assert!(matches!(parse_ascii_clip_with_limits(&GOLDEN, &limits), Err(ClipReadError::FrameCountLimitExceeded { .. })));
    limits.max_frames = 1;
    limits.max_decoded_bytes = 11;
    assert!(matches!(parse_ascii_clip_with_limits(&GOLDEN, &limits), Err(ClipReadError::DecodedLimitExceeded { bytes: 12, maximum: 11 })));
    limits.max_decoded_bytes = 12;
    limits.max_working_bytes = 0;
    assert!(matches!(parse_ascii_clip_with_limits(&GOLDEN, &limits), Err(ClipReadError::WorkingLimitExceeded { maximum: 0, .. })));
    assert!(parse_ascii_clip(&GOLDEN).is_ok());
}
