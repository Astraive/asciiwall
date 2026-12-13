//! Seekable raw and zstd clip frame reader tests. Fixtures are generated in-process from the
//! literal cell values below, so there are no external assets or fonts.

use ascii_core::{
    AsciiCell, Budget, BudgetKind, CancellationToken, Error, GridSize, MalformedReason,
    UnsupportedReason,
};
use ascii_media::{
    CLIP_FLAG_ZSTD, ClipFrameError, ClipFrameRate, ClipReadError, ClipReadFailure, ClipReadLimits,
    ClipReader, ClipWriteCodec, ClipWriteError, ClipWriteLimits, ClipWriter, ClipWriterConfig,
    DecodeResources,
};
use std::io::{Cursor, Read, Seek, SeekFrom, Write};
use std::sync::Arc;

const HEADER: usize = 64;
const ENTRY: usize = 40;

#[derive(Clone)]
struct FrameSpec {
    pts_us: i64,
    duration_us: u64,
    /// glyph, fg, bg for each cell
    cells: Vec<(u32, [u8; 4], [u8; 4])>,
    zstd: bool,
    /// Replaces the generated stored payload (the index still describes `cells`).
    stored: Option<Vec<u8>>,
}

fn crc32(bytes: &[u8]) -> u32 {
    // CRC-32/ISO-HDLC: reflected poly 0xEDB88320, init/xor-out 0xFFFFFFFF.
    let mut crc = !0u32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}

fn raw_bytes(cells: &[(u32, [u8; 4], [u8; 4])]) -> Vec<u8> {
    let mut raw = Vec::new();
    for (glyph, fg, bg) in cells {
        raw.extend_from_slice(&glyph.to_le_bytes());
        raw.extend_from_slice(fg);
        raw.extend_from_slice(bg);
    }
    raw
}

/// Builds a clip. Returns the bytes plus each frame's (offset, stored length).
fn build(
    columns: u32,
    rows: u32,
    glyphs: &[char],
    frames: &[FrameSpec],
    flags: u16,
) -> (Vec<u8>, Vec<(usize, usize)>) {
    let mut table = Vec::new();
    for glyph in glyphs {
        let mut buffer = [0u8; 4];
        let text = glyph.encode_utf8(&mut buffer);
        table.extend_from_slice(&(text.len() as u16).to_le_bytes());
        table.extend_from_slice(text.as_bytes());
    }
    let glyph_offset = HEADER;
    let index_offset = glyph_offset + table.len();
    let mut payload_offset = index_offset + ENTRY * frames.len();
    let mut index = Vec::new();
    let mut payloads = Vec::new();
    let mut locations = Vec::new();
    for frame in frames {
        let raw = raw_bytes(&frame.cells);
        let stored = if let Some(stored) = &frame.stored {
            stored.clone()
        } else if frame.zstd {
            ruzstd::encoding::compress_to_vec(&raw[..], ruzstd::encoding::CompressionLevel::Fastest)
        } else {
            raw.clone()
        };
        index.extend_from_slice(&frame.pts_us.to_le_bytes());
        index.extend_from_slice(&frame.duration_us.to_le_bytes());
        index.extend_from_slice(&(payload_offset as u64).to_le_bytes());
        index.extend_from_slice(&(stored.len() as u32).to_le_bytes());
        index.extend_from_slice(&(raw.len() as u32).to_le_bytes());
        index.push(u8::from(frame.zstd));
        index.push(0);
        index.extend_from_slice(&0u16.to_le_bytes());
        index.extend_from_slice(&crc32(&stored).to_le_bytes());
        locations.push((payload_offset, stored.len()));
        payload_offset += stored.len();
        payloads.extend_from_slice(&stored);
    }
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"ASCIICL1");
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&flags.to_le_bytes());
    bytes.extend_from_slice(&(HEADER as u32).to_le_bytes());
    bytes.extend_from_slice(&columns.to_le_bytes());
    bytes.extend_from_slice(&rows.to_le_bytes());
    bytes.extend_from_slice(&(glyphs.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&1u32.to_le_bytes());
    bytes.extend_from_slice(&1_000_000u32.to_le_bytes());
    bytes.extend_from_slice(&(frames.len() as u64).to_le_bytes());
    bytes.extend_from_slice(&(glyph_offset as u64).to_le_bytes());
    bytes.extend_from_slice(&(index_offset as u64).to_le_bytes());
    bytes.extend_from_slice(&0u32.to_le_bytes());
    bytes.extend_from_slice(&table);
    bytes.extend_from_slice(&index);
    bytes.extend_from_slice(&payloads);
    (bytes, locations)
}

fn cells_a() -> Vec<(u32, [u8; 4], [u8; 4])> {
    vec![
        (0, [255, 0, 0, 255], [0, 0, 0, 0]),
        (1, [0, 255, 0, 255], [1, 2, 3, 4]),
        (2, [0, 0, 255, 128], [9, 8, 7, 6]),
        (1, [10, 20, 30, 40], [50, 60, 70, 80]),
    ]
}

fn cells_b() -> Vec<(u32, [u8; 4], [u8; 4])> {
    vec![(2, [1, 1, 1, 1], [2, 2, 2, 2]); 4]
}

fn frame(
    pts_us: i64,
    duration_us: u64,
    cells: Vec<(u32, [u8; 4], [u8; 4])>,
    zstd: bool,
) -> FrameSpec {
    FrameSpec {
        pts_us,
        duration_us,
        cells,
        zstd,
        stored: None,
    }
}

fn budget() -> Budget {
    Budget::new(1 << 20, 1 << 20, 1 << 20)
}

fn assert_cells(actual: &ascii_core::AsciiFrame, expected: &[(u32, [u8; 4], [u8; 4])]) {
    assert_eq!(actual.cells().len(), expected.len());
    for (cell, (glyph, fg, bg)) in actual.cells().iter().zip(expected) {
        assert_eq!(
            (cell.glyph(), cell.fg_srgba8(), cell.bg_srgba8()),
            (*glyph, *fg, *bg)
        );
    }
}

#[test]
fn payload_roundtrip() {
    let glyphs = ['A', 'B', 'C'];
    let specs = [
        frame(-5, 1_000, cells_a(), false),
        frame(995, 2_000, cells_b(), true),
        frame(10_000, 33_333, cells_a(), true),
    ];
    let (bytes, _) = build(2, 2, &glyphs, &specs, CLIP_FLAG_ZSTD);
    let mut reader = ClipReader::open(&bytes, &ClipReadLimits::default(), 7).unwrap();
    assert_eq!(reader.frame_count(), 3);
    assert_eq!(reader.grid_size(), GridSize::new(2, 2));
    assert_eq!(reader.glyphs(), &glyphs);
    assert!(reader.zstd_declared());

    // Out-of-order seeks require no earlier decode.
    for index in [2u64, 0, 1, 2] {
        let spec = &specs[index as usize];
        let frame = reader.read_frame(index, &budget()).unwrap();
        assert_eq!(frame.frame_id(), index);
        assert_eq!(frame.generation(), 7);
        assert_eq!(
            (frame.pts_us(), frame.duration_us()),
            (spec.pts_us, spec.duration_us)
        );
        assert_eq!(frame.size(), GridSize::new(2, 2));
        assert_eq!(frame.glyph_table_id(), reader.glyph_table_id());
        assert_cells(&frame, &spec.cells);
    }

    // Raw and zstd encodings of the same cells decode identically.
    let a = reader.read_frame(0, &budget()).unwrap();
    let c = reader.read_frame(2, &budget()).unwrap();
    assert_eq!(a.cells(), c.cells());
}

#[test]
fn glyph_table_identity_depends_on_glyph_order() {
    let specs = [frame(0, 1, vec![(0, [0; 4], [0; 4]); 4], false)];
    let (one, _) = build(2, 2, &['A', 'B'], &specs, 0);
    let (two, _) = build(2, 2, &['B', 'A'], &specs, 0);
    let (same, _) = build(2, 2, &['A', 'B'], &specs, 0);
    let id = |bytes: &[u8]| {
        ClipReader::open(bytes, &ClipReadLimits::default(), 0)
            .unwrap()
            .glyph_table_id()
    };
    assert_eq!(id(&one), id(&same));
    assert_ne!(id(&one), id(&two));
}

#[test]
fn corruption_isolation() {
    let glyphs = ['A', 'B', 'C'];
    let specs = [
        frame(0, 10, cells_a(), false),
        frame(10, 10, cells_a(), false),
        frame(20, 10, cells_b(), true),
        frame(30, 10, cells_b(), true),
        frame(40, 10, cells_a(), false),
    ];
    let (clean, locations) = build(2, 2, &glyphs, &specs, CLIP_FLAG_ZSTD);
    let mut bytes = clean.clone();
    // Frame 0: flip a payload bit so the CRC fails.
    bytes[locations[0].0] ^= 0x01;
    // Frame 1: invalid glyph index with a matching CRC.
    let start = locations[1].0;
    bytes[start..start + 4].copy_from_slice(&3u32.to_le_bytes());
    let crc = crc32(&bytes[start..start + locations[1].1]);
    let index_offset = HEADER + 3 * 3;
    let entry = index_offset + ENTRY;
    bytes[entry + 36..entry + 40].copy_from_slice(&crc.to_le_bytes());
    // Frame 2: corrupt compressed bytes (CRC mismatch).
    let last = locations[2].0 + locations[2].1 - 1;
    bytes[last] ^= 0xff;

    let mut reader = ClipReader::open(&bytes, &ClipReadLimits::default(), 1).unwrap();
    assert!(matches!(
        reader.read_frame_detailed(0, &budget()),
        Err(ClipReadFailure::Clip(ClipReadError::InvalidFrame {
            index: 0,
            reason: ClipFrameError::ChecksumMismatch { .. }
        }))
    ));
    assert_eq!(
        reader.read_frame_detailed(1, &budget()).unwrap_err(),
        ClipReadFailure::Clip(ClipReadError::InvalidFrame {
            index: 1,
            reason: ClipFrameError::GlyphIndexOutOfBounds {
                cell: 0,
                glyph_index: 3
            }
        })
    );
    assert_eq!(
        reader.read_frame(1, &budget()),
        Err(Error::Malformed(MalformedReason::GlyphIndexOutOfRange))
    );
    assert!(matches!(
        reader.read_frame_detailed(2, &budget()),
        Err(ClipReadFailure::Clip(ClipReadError::InvalidFrame {
            index: 2,
            reason: ClipFrameError::ChecksumMismatch { .. }
        }))
    ));
    // Later independent frames, raw and zstd, still read after the failures above.
    assert_cells(&reader.read_frame(3, &budget()).unwrap(), &specs[3].cells);
    assert_cells(&reader.read_frame(4, &budget()).unwrap(), &specs[4].cells);
    assert!(reader.read_frame(0, &budget()).is_err());
    assert_eq!(
        reader.read_frame_detailed(5, &budget()).unwrap_err(),
        ClipReadFailure::Clip(ClipReadError::FrameOutOfRange { index: 5, count: 5 })
    );
}

#[test]
fn failed_and_successful_reads_release_scratch_reservations() {
    let specs = [
        frame(0, 10, cells_a(), true),
        frame(10, 10, cells_a(), false),
    ];
    let (mut bytes, locations) = build(2, 2, &['A', 'B', 'C'], &specs, CLIP_FLAG_ZSTD);
    bytes[locations[0].0] ^= 1;
    let resources = DecodeResources::new(1, 1 << 20);
    let limits = ClipReadLimits {
        resources: resources.clone(),
        ..ClipReadLimits::default()
    };
    let mut reader = ClipReader::open(&bytes, &limits, 0).unwrap();
    let retained = resources.cpu_bytes_in_use();
    assert!(retained > 0);
    assert!(reader.read_frame(0, &budget()).is_err());
    assert_eq!(resources.cpu_bytes_in_use(), retained);
    reader.read_frame(1, &budget()).unwrap();
    assert_eq!(resources.cpu_bytes_in_use(), retained);
    drop(reader);
    assert_eq!(resources.cpu_bytes_in_use(), 0);
}

/// Compresses `cells`, then rewrites the 2-byte header tail (descriptor and window byte) into a
/// single-segment descriptor declaring `declared` bytes of content.
fn lying_zstd(cells: &[(u32, [u8; 4], [u8; 4])], declared: u8) -> Vec<u8> {
    let mut stored = ruzstd::encoding::compress_to_vec(
        &raw_bytes(cells)[..],
        ruzstd::encoding::CompressionLevel::Fastest,
    );
    assert_eq!(&stored[..4], &[0x28, 0xb5, 0x2f, 0xfd]);
    // Descriptor 0x20 = single segment with a one-byte frame content size, no window byte.
    assert_eq!(
        stored[4], 0x00,
        "encoder is expected to omit the content size"
    );
    stored[4] = 0x20;
    stored[5] = declared;
    stored
}

fn with_stored(stored: Vec<u8>) -> Vec<u8> {
    let mut bad = frame(0, 10, cells_a(), true);
    bad.stored = Some(stored);
    let good = frame(10, 10, cells_a(), false);
    build(2, 2, &['A', 'B', 'C'], &[bad, good], CLIP_FLAG_ZSTD).0
}

#[test]
fn zstd_bombs_and_length_lies_are_bounded() {
    let good_cells = cells_a();
    let big: Vec<(u32, [u8; 4], [u8; 4])> = vec![(0, [0; 4], [0; 4]); 4096];
    let limits = ClipReadLimits::default();

    // Honest bomb: 48 KiB of content for a 48-byte frame, no declared size.
    let honest = ruzstd::encoding::compress_to_vec(
        &raw_bytes(&big)[..],
        ruzstd::encoding::CompressionLevel::Fastest,
    );
    assert!(honest.len() < 1024, "highly compressible input");
    let bytes = with_stored(honest);
    let mut reader = ClipReader::open(&bytes, &limits, 0).unwrap();
    assert_eq!(
        reader.read_frame_detailed(0, &budget()).unwrap_err(),
        ClipReadFailure::Clip(ClipReadError::InvalidFrame {
            index: 0,
            reason: ClipFrameError::DecompressionOverrun { expected: 48 }
        })
    );
    assert_cells(&reader.read_frame(1, &budget()).unwrap(), &good_cells);

    // The header claims exactly the clip's raw length but the stream produces more.
    let bytes = with_stored(lying_zstd(&big, 48));
    let mut reader = ClipReader::open(&bytes, &limits, 0).unwrap();
    // The decoder itself may refuse the over-long stream first; either way nothing is published
    // and no more than the declared length is ever buffered.
    assert!(matches!(
        reader.read_frame_detailed(0, &budget()),
        Err(ClipReadFailure::Clip(ClipReadError::InvalidFrame {
            reason: ClipFrameError::DecompressionOverrun { expected: 48 }
                | ClipFrameError::ZstdInvalid,
            ..
        }))
    ));
    assert_cells(&reader.read_frame(1, &budget()).unwrap(), &good_cells);

    // A declared content size different from the raw length is refused from its header.
    let bytes = with_stored(lying_zstd(&good_cells, 200));
    let mut reader = ClipReader::open(&bytes, &limits, 0).unwrap();
    assert!(matches!(
        reader.read_frame_detailed(0, &budget()),
        Err(ClipReadFailure::Clip(ClipReadError::InvalidFrame {
            reason: ClipFrameError::DecompressedLengthMismatch {
                expected: 48,
                actual: 200
            },
            ..
        }))
    ));

    // Undersized content (no declared size) is a length mismatch, not a short frame.
    let short = ruzstd::encoding::compress_to_vec(
        &raw_bytes(&good_cells[..2])[..],
        ruzstd::encoding::CompressionLevel::Fastest,
    );
    let bytes = with_stored(short);
    let mut reader = ClipReader::open(&bytes, &limits, 0).unwrap();
    assert!(matches!(
        reader.read_frame_detailed(0, &budget()),
        Err(ClipReadFailure::Clip(ClipReadError::InvalidFrame {
            reason: ClipFrameError::DecompressedLengthMismatch {
                expected: 48,
                actual: 24
            },
            ..
        }))
    ));

    // A window beyond the bound (header-declared 4 GiB-class window) is refused before allocation.
    // Descriptor 0x00 + window byte 0xF8: exponent 31 -> 2 TiB.
    let mut huge = ruzstd::encoding::compress_to_vec(
        &raw_bytes(&good_cells)[..],
        ruzstd::encoding::CompressionLevel::Fastest,
    );
    huge[5] = 0xf8;
    let bytes = with_stored(huge);
    let resources = DecodeResources::new(1, 1 << 24);
    let limits = ClipReadLimits {
        resources: resources.clone(),
        ..ClipReadLimits::default()
    };
    let mut reader = ClipReader::open(&bytes, &limits, 0).unwrap();
    let retained = resources.cpu_bytes_in_use();
    assert!(matches!(
        reader.read_frame_detailed(0, &budget()),
        Err(ClipReadFailure::Clip(ClipReadError::InvalidFrame {
            reason: ClipFrameError::ZstdWindowTooLarge { .. },
            ..
        }))
    ));
    assert_eq!(resources.cpu_bytes_in_use(), retained);

    // Trailing bytes after a valid zstd frame (covered by the CRC) are rejected.
    let mut stored = ruzstd::encoding::compress_to_vec(
        &raw_bytes(&good_cells)[..],
        ruzstd::encoding::CompressionLevel::Fastest,
    );
    stored.push(0);
    let bytes = with_stored(stored);
    let mut reader = ClipReader::open(&bytes, &ClipReadLimits::default(), 0).unwrap();
    assert!(matches!(
        reader.read_frame_detailed(0, &budget()),
        Err(ClipReadFailure::Clip(ClipReadError::InvalidFrame {
            reason: ClipFrameError::TrailingPayloadBytes,
            ..
        }))
    ));
    assert_cells(&reader.read_frame(1, &budget()).unwrap(), &good_cells);

    // Arbitrary non-zstd bytes with a valid CRC are invalid, not a panic.
    let bytes = with_stored(vec![1, 2, 3, 4, 5, 6, 7, 8]);
    let mut reader = ClipReader::open(&bytes, &ClipReadLimits::default(), 0).unwrap();
    assert!(matches!(
        reader.read_frame_detailed(0, &budget()),
        Err(ClipReadFailure::Clip(ClipReadError::InvalidFrame {
            reason: ClipFrameError::ZstdInvalid,
            ..
        }))
    ));
}

#[test]
fn codec_declaration_and_kind_rejections() {
    let raw_spec = [frame(0, 10, cells_a(), false)];
    let zstd_spec = [frame(0, 10, cells_a(), true)];
    // zstd frames without the header declaration.
    let (undeclared, _) = build(2, 2, &['A', 'B', 'C'], &zstd_spec, 0);
    assert_eq!(
        ClipReader::open(&undeclared, &ClipReadLimits::default(), 0).unwrap_err(),
        ClipReadError::InvalidFrame {
            index: 0,
            reason: ClipFrameError::FeatureNotDeclared
        }
    );
    assert_eq!(
        ClipReader::open(&undeclared, &ClipReadLimits::default(), 0)
            .map(|_| ())
            .unwrap_err()
            .to_string(),
        "invalid ASCII clip frame 0: codec 1 (zstd) is used without the clip declaring it"
    );
    // Unknown flag bits, unknown codec, delta frame kind.
    let (mut bytes, _) = build(2, 2, &['A', 'B', 'C'], &raw_spec, 0);
    bytes[10] = 2;
    assert_eq!(
        ClipReader::open(&bytes, &ClipReadLimits::default(), 0).unwrap_err(),
        ClipReadError::UnsupportedFlags { flags: 2 }
    );
    let (mut bytes, _) = build(2, 2, &['A', 'B', 'C'], &raw_spec, 0);
    let entry = HEADER + 9;
    bytes[entry + 32] = 2;
    assert_eq!(
        ClipReader::open(&bytes, &ClipReadLimits::default(), 0).unwrap_err(),
        ClipReadError::InvalidFrame {
            index: 0,
            reason: ClipFrameError::UnsupportedCodec { codec: 2 }
        }
    );
    let (mut bytes, _) = build(2, 2, &['A', 'B', 'C'], &raw_spec, 0);
    bytes[entry + 33] = 1;
    assert_eq!(
        ClipReader::open(&bytes, &ClipReadLimits::default(), 0).unwrap_err(),
        ClipReadError::InvalidFrame {
            index: 0,
            reason: ClipFrameError::UnsupportedFrameKind { kind: 1 }
        }
    );
    assert_eq!(
        Error::from(ClipReadFailure::Clip(ClipReadError::InvalidFrame {
            index: 0,
            reason: ClipFrameError::UnsupportedFrameKind { kind: 1 }
        })),
        Error::Unsupported(UnsupportedReason::UnsupportedFormat)
    );
}

#[test]
fn raw_length_crc_and_truncation_are_explicit() {
    let specs = [frame(0, 10, cells_a(), false)];
    let (clean, locations) = build(2, 2, &['A', 'B', 'C'], &specs, 0);
    let entry = HEADER + 9;
    for (offset, value, expected) in [
        (
            28usize,
            47u32,
            ClipFrameError::RawLengthMismatch {
                declared: 47,
                expected: 48,
            },
        ),
        (
            24,
            47,
            ClipFrameError::StoredLengthMismatch {
                declared: 47,
                expected: 48,
            },
        ),
    ] {
        let mut bytes = clean.clone();
        bytes[entry + offset..entry + offset + 4].copy_from_slice(&value.to_le_bytes());
        assert_eq!(
            ClipReader::open(&bytes, &ClipReadLimits::default(), 0).unwrap_err(),
            ClipReadError::InvalidFrame {
                index: 0,
                reason: expected
            }
        );
    }
    // Truncated payload region.
    let truncated = &clean[..locations[0].0 + locations[0].1 - 1];
    assert_eq!(
        ClipReader::open(truncated, &ClipReadLimits::default(), 0).unwrap_err(),
        ClipReadError::InvalidFrame {
            index: 0,
            reason: ClipFrameError::PayloadOutOfBounds
        }
    );
    // Header truncations never panic.
    for length in 0..HEADER {
        assert!(ClipReader::open(&clean[..length], &ClipReadLimits::default(), 0).is_err());
    }
}

#[test]
fn budget_and_cancellation_refuse_before_publishing() {
    let specs = [
        frame(0, 10, cells_a(), true),
        frame(10, 10, cells_b(), false),
    ];
    let (bytes, _) = build(2, 2, &['A', 'B', 'C'], &specs, CLIP_FLAG_ZSTD);
    let mut reader = ClipReader::open(&bytes, &ClipReadLimits::default(), 0).unwrap();
    assert_eq!(
        reader
            .read_frame(0, &Budget::new(47, 1 << 20, 1 << 20))
            .unwrap_err(),
        Error::BudgetExceeded(BudgetKind::FrameBytes)
    );
    assert_eq!(
        reader
            .read_frame(0, &Budget::new(48, 1 << 20, 3))
            .unwrap_err(),
        Error::BudgetExceeded(BudgetKind::WorkUnits)
    );
    reader.read_frame(0, &Budget::new(48, 0, 4)).unwrap();

    // The shared whole-job ledger refuses a frame whose scratch no longer fits.
    let probe = DecodeResources::new(1, u64::MAX);
    let limits = ClipReadLimits {
        resources: probe.clone(),
        ..ClipReadLimits::default()
    };
    let retained = {
        let _reader = ClipReader::open(&bytes, &limits, 0).unwrap();
        probe.cpu_bytes_in_use()
    };
    let tight = DecodeResources::new(1, retained + 64);
    let limits = ClipReadLimits {
        resources: tight.clone(),
        ..ClipReadLimits::default()
    };
    let mut reader = ClipReader::open(&bytes, &limits, 0).unwrap();
    assert_eq!(
        reader.read_frame(0, &budget()).unwrap_err(),
        Error::BudgetExceeded(BudgetKind::RasterBytes)
    );
    assert_eq!(tight.cpu_bytes_in_use(), retained);
    // The raw frame needs only its 48 cell bytes.
    reader.read_frame(1, &budget()).unwrap();

    // Cancellation is explicit and releases storage.
    let token = Arc::new(ascii_core::CancellationToken::new());
    let limits = ClipReadLimits {
        cancellation: Arc::clone(&token),
        ..ClipReadLimits::default()
    };
    let mut reader = ClipReader::open(&bytes, &limits, 0).unwrap();
    token.cancel();
    assert_eq!(
        reader.read_frame(1, &budget()).unwrap_err(),
        Error::Cancelled
    );
}

#[test]
fn open_limits_are_independent_of_stored_bytes() {
    let specs = [frame(0, 10, cells_a(), false)];
    let (bytes, _) = build(2, 2, &['A', 'B', 'C'], &specs, 0);
    let limits = ClipReadLimits {
        max_decoded_bytes: 47,
        ..ClipReadLimits::default()
    };
    assert!(matches!(
        ClipReader::open(&bytes, &limits, 0),
        Err(ClipReadError::DecodedLimitExceeded { .. })
    ));
    let limits = ClipReadLimits {
        max_frames: 0,
        ..ClipReadLimits::default()
    };
    assert!(matches!(
        ClipReader::open(&bytes, &limits, 0),
        Err(ClipReadError::FrameCountLimitExceeded { .. })
    ));
    let limits = ClipReadLimits {
        max_working_bytes: 0,
        ..ClipReadLimits::default()
    };
    assert!(matches!(
        ClipReader::open(&bytes, &limits, 0),
        Err(ClipReadError::WorkingLimitExceeded { .. })
    ));
}

fn mixed_clip() -> Vec<u8> {
    let specs = [
        frame(-5, 1_000, cells_a(), false),
        frame(995, 2_000, cells_b(), true),
    ];
    build(2, 2, &['A', 'B', 'C'], &specs, CLIP_FLAG_ZSTD).0
}

fn read_everything(bytes: &[u8]) {
    let resources = DecodeResources::new(1, 1 << 20);
    let limits = ClipReadLimits {
        resources: resources.clone(),
        max_decoded_bytes: 1 << 16,
        ..ClipReadLimits::default()
    };
    if let Ok(mut reader) = ClipReader::open(bytes, &limits, 0) {
        let tight = Budget::new(1 << 16, 1 << 16, 1 << 16);
        for index in 0..=reader.frame_count() {
            let _ = reader.read_frame(index, &tight);
            assert!(resources.cpu_bytes_in_use() <= 1 << 20);
        }
    }
    assert_eq!(resources.cpu_bytes_in_use(), 0);
}

/// Deterministic stand-in for a short fuzz run: every single-bit mutation and every truncation of
/// a mixed raw/zstd clip is opened and fully read without a panic or leaked reservation.
#[test]
fn mutation_and_truncation_sweeps_never_panic() {
    let clip = mixed_clip();
    for length in 0..clip.len() {
        read_everything(&clip[..length]);
    }
    for position in 0..clip.len() {
        for bit in 0..8 {
            let mut mutated = clip.clone();
            mutated[position] ^= 1 << bit;
            read_everything(&mutated);
        }
    }
    read_everything(&clip);
}

/// Regenerates the committed fuzz seeds: `cargo test -p ascii-media --test clip_codec
/// write_fuzz_seed_corpus -- --ignored`.
#[test]
#[ignore = "writes fuzz/corpus/clip_reader seed files"]
fn write_fuzz_seed_corpus() {
    let directory =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fuzz/corpus/clip_reader");
    std::fs::create_dir_all(&directory).unwrap();
    let raw = [
        frame(0, 10, cells_a(), false),
        frame(10, 10, cells_b(), false),
    ];
    let zstd = [
        frame(0, 10, cells_a(), true),
        frame(10, 10, cells_b(), true),
    ];
    let seeds = [
        (
            "raw-2x2-two-frames",
            build(2, 2, &['A', 'B', 'C'], &raw, 0).0,
        ),
        (
            "zstd-2x2-two-frames",
            build(2, 2, &['A', 'B', 'C'], &zstd, CLIP_FLAG_ZSTD).0,
        ),
        ("mixed-2x2", mixed_clip()),
    ];
    for (name, bytes) in seeds {
        std::fs::write(directory.join(name), bytes).unwrap();
    }
}

// ---- Writer (VID-009) -------------------------------------------------------------------------

fn config(
    columns: u32,
    rows: u32,
    glyphs: &[char],
    rate: (u32, u32),
    frame_count: u64,
    codec: ClipWriteCodec,
) -> ClipWriterConfig {
    ClipWriterConfig {
        columns,
        rows,
        glyphs: glyphs.to_vec(),
        frame_rate: ClipFrameRate {
            numerator: rate.0,
            denominator: rate.1,
        },
        frame_count,
        codec,
        font_identity: Some("fixture-font".to_owned()),
        limits: ClipWriteLimits::default(),
    }
}

fn to_cells(cells: &[(u32, [u8; 4], [u8; 4])]) -> Vec<AsciiCell> {
    cells
        .iter()
        .map(|(glyph, fg, bg)| AsciiCell::new(*glyph, *fg, *bg))
        .collect()
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// A sink that shares its bytes so they stay inspectable after the writer is consumed.
#[derive(Clone)]
struct SharedSink {
    bytes: Arc<std::sync::Mutex<Cursor<Vec<u8>>>>,
    /// Fail every write once this many bytes have been accepted in total.
    limit: Option<usize>,
    /// Accept at most this many bytes per write call (short writes) when set.
    chunk: Option<usize>,
    accepted: Arc<std::sync::atomic::AtomicUsize>,
}

impl SharedSink {
    fn new() -> Self {
        Self {
            bytes: Arc::new(std::sync::Mutex::new(Cursor::new(Vec::new()))),
            limit: None,
            chunk: None,
            accepted: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        }
    }

    fn contents(&self) -> Vec<u8> {
        self.bytes.lock().unwrap().get_ref().clone()
    }
}

impl Write for SharedSink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        use std::sync::atomic::Ordering;
        let mut take = self.chunk.map_or(buf.len(), |chunk| chunk.min(buf.len()));
        if let Some(limit) = self.limit {
            let used = self.accepted.load(Ordering::SeqCst);
            if used >= limit {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::StorageFull,
                    "disk full",
                ));
            }
            take = take.min(limit - used);
        }
        self.accepted.fetch_add(take, Ordering::SeqCst);
        self.bytes.lock().unwrap().write(&buf[..take])
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Read for SharedSink {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.bytes.lock().unwrap().read(buf)
    }
}

impl Seek for SharedSink {
    fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
        self.bytes.lock().unwrap().seek(position)
    }
}

fn independent_two_frame_clip(zstd: bool, rate_pts: [(i64, u64); 2]) -> Vec<u8> {
    let specs = [
        frame(rate_pts[0].0, rate_pts[0].1, cells_a(), zstd),
        frame(rate_pts[1].0, rate_pts[1].1, cells_b(), zstd),
    ];
    build(
        2,
        2,
        &['A', 'B', 'C'],
        &specs,
        if zstd { CLIP_FLAG_ZSTD } else { 0 },
    )
    .0
}

#[test]
fn writer_golden() {
    // 2 fps: frame 0 at 0 us, frame 1 at 500000 us, each 500000 us long.
    let expected = independent_two_frame_clip(false, [(0, 500_000), (500_000, 500_000)]);
    let frames = [to_cells(&cells_a()), to_cells(&cells_b())];
    let sink = SharedSink::new();
    let mut writer = ClipWriter::new(
        sink.clone(),
        config(2, 2, &['A', 'B', 'C'], (2, 1), 2, ClipWriteCodec::Raw),
    )
    .unwrap();
    for frame in &frames {
        writer.push_cells(frame).unwrap();
    }
    let receipt = writer.finish().unwrap();
    let bytes = sink.contents();
    assert_eq!(
        bytes, expected,
        "writer output equals the independent builder"
    );
    assert_eq!(receipt.total_bytes, bytes.len() as u64);
    assert_eq!(receipt.frame_count, 2);
    assert_eq!(
        receipt
            .sha256
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>(),
        sha256_hex(&bytes)
    );
    assert_eq!(receipt.font_identity.as_deref(), Some("fixture-font"));
    assert_eq!(receipt.glyphs, vec!['A', 'B', 'C']);

    // Literal header bytes, independent of both writer and test builder.
    assert_eq!(&bytes[..8], b"ASCIICL1");
    assert_eq!(&bytes[8..16], &[1, 0, 0, 0, 64, 0, 0, 0]);
    assert_eq!(&bytes[16..28], &[2, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0]);
    assert_eq!(&bytes[28..36], &[1, 0, 0, 0, 0x40, 0x42, 0x0f, 0]);
    assert_eq!(&bytes[36..44], &[2, 0, 0, 0, 0, 0, 0, 0]);
    // Three one-byte glyphs: 3 * (2 + 1) = 9 table bytes; index starts at 64 + 9 = 73.
    assert_eq!(&bytes[44..52], &64u64.to_le_bytes());
    assert_eq!(&bytes[52..60], &73u64.to_le_bytes());
    assert_eq!(&bytes[60..64], &[0, 0, 0, 0]);
    // First index entry: pts 0, duration 500000, payload at 73 + 80 = 153, 48 raw bytes, codec 0.
    let entry = &bytes[73..113];
    assert_eq!(&entry[0..8], &0i64.to_le_bytes());
    assert_eq!(&entry[8..16], &500_000u64.to_le_bytes());
    assert_eq!(&entry[16..24], &153u64.to_le_bytes());
    assert_eq!(&entry[24..32], &[48, 0, 0, 0, 48, 0, 0, 0]);
    assert_eq!(&entry[32..36], &[0, 0, 0, 0]);
    assert_eq!(&entry[36..40], &crc32(&bytes[153..201]).to_le_bytes());
    assert_eq!(bytes.len(), 153 + 96);

    // A fresh reader validates every frame, timestamps included.
    let rate = ClipFrameRate {
        numerator: 2,
        denominator: 1,
    };
    receipt
        .verify_with_reader(&bytes, &ClipReadLimits::default(), rate)
        .unwrap();

    // Zstd clip is declared, deterministic, and equals the independent builder byte for byte.
    let zstd_expected = independent_two_frame_clip(true, [(0, 500_000), (500_000, 500_000)]);
    let zsink = SharedSink::new();
    let mut writer = ClipWriter::new(
        zsink.clone(),
        config(2, 2, &['A', 'B', 'C'], (2, 1), 2, ClipWriteCodec::Zstd),
    )
    .unwrap();
    for frame in &frames {
        writer.push_cells(frame).unwrap();
    }
    let zreceipt = writer.finish().unwrap();
    let zbytes = zsink.contents();
    assert_eq!(zbytes, zstd_expected);
    assert_eq!(&zbytes[10..12], &[1, 0]);
    assert_eq!(zbytes[73 + 32], 1, "codec=1 frame");
    zreceipt
        .verify_with_reader(&zbytes, &ClipReadLimits::default(), rate)
        .unwrap();
    // Same inputs, same bytes: deterministic.
    let again = SharedSink::new();
    let mut writer = ClipWriter::new(
        again.clone(),
        config(2, 2, &['A', 'B', 'C'], (2, 1), 2, ClipWriteCodec::Raw),
    )
    .unwrap();
    for frame in &frames {
        writer.push_cells(frame).unwrap();
    }
    writer.finish().unwrap();
    assert_eq!(again.contents(), bytes);
}

#[test]
fn rational_writer() {
    // Exact reference: pts_i = round_half_up(i * 1e6 * 1001 / 30000), independently by integers.
    let rate = ClipFrameRate::NTSC_30;
    let frame_count = 65_536u64;
    let mut sum = 0u64;
    for index in 0..frame_count {
        let pts = rate.pts_us(index).unwrap();
        let exact_times_30000 = u128::from(index) * 1_000_000 * 1001;
        let distance = (i128::from(pts) * 30_000) - exact_times_30000 as i128;
        assert!(
            distance.unsigned_abs() * 2 <= 30_000,
            "frame {index} pts {pts} drifted from the exact rational"
        );
        sum += rate.duration_us(index).unwrap();
        assert_eq!(
            sum as i64,
            rate.pts_us(index + 1).unwrap(),
            "no cumulative drift"
        );
        assert!((33_366..=33_367).contains(&rate.duration_us(index).unwrap()));
    }
    // Hour-scale spot checks against hand-computed exact values.
    assert_eq!(rate.pts_us(30_000).unwrap(), 1_001_000_000);
    assert_eq!(rate.pts_us(1).unwrap(), 33_367); // 33366.67 rounds up
    assert_eq!(rate.pts_us(3).unwrap(), 100_100);

    // The writer emits those timestamps for a long clip and the reader agrees on every frame.
    let glyphs = ['A'];
    let sink = SharedSink::new();
    let mut writer = ClipWriter::new(
        sink.clone(),
        config(
            1,
            1,
            &glyphs,
            (30_000, 1001),
            frame_count,
            ClipWriteCodec::Raw,
        ),
    )
    .unwrap();
    let cell = [AsciiCell::new(0, [1, 2, 3, 255], [0, 0, 0, 255])];
    for _ in 0..frame_count {
        writer.push_cells(&cell).unwrap();
    }
    let receipt = writer.finish().unwrap();
    receipt
        .verify_with_reader(&sink.contents(), &ClipReadLimits::default(), rate)
        .unwrap();

    // Unrepresentable rates and counts fail before any byte is written.
    let refused = |rate: (u32, u32), count: u64| {
        let sink = SharedSink::new();
        let result = ClipWriter::new(
            sink.clone(),
            config(1, 1, &glyphs, rate, count, ClipWriteCodec::Raw),
        );
        assert!(sink.contents().is_empty(), "nothing written for {rate:?}");
        result.err().unwrap()
    };
    assert!(matches!(
        refused((0, 1), 1),
        ClipWriteError::InvalidFrameRate { .. }
    ));
    assert!(matches!(
        refused((30, 0), 1),
        ClipWriteError::InvalidFrameRate { .. }
    ));
    // 3,000,000 fps gives sub-microsecond intervals: a zero duration.
    assert!(matches!(
        refused((3_000_000, 1), 4),
        ClipWriteError::UnrepresentableRate { .. }
    ));
    // 1 frame per 4.29e9 seconds over 65,536 frames overflows the i64 microsecond range.
    assert!(matches!(
        refused((1, u32::MAX), 65_536),
        ClipWriteError::TimestampOverflow { .. }
    ));
    assert!(matches!(
        refused((30, 1), 65_537),
        ClipWriteError::FrameCountLimitExceeded { .. }
    ));
    // The widest representable single-frame timeline still works: 1 frame, 1/u32::MAX fps.
    assert!(
        ClipFrameRate {
            numerator: 1,
            denominator: u32::MAX
        }
        .pts_us(1)
        .is_ok()
    );
    assert!(
        ClipFrameRate {
            numerator: 1,
            denominator: u32::MAX
        }
        .pts_us(65_536)
        .is_err()
    );
}

struct Held {
    resources: DecodeResources,
}

fn limits_with(resources: &DecodeResources, token: &Arc<CancellationToken>) -> ClipWriteLimits {
    ClipWriteLimits {
        max_working_bytes: 1 << 20,
        resources: resources.clone(),
        cancellation: Arc::clone(token),
    }
}

#[test]
fn writer_failures() {
    let glyphs = ['A', 'B'];
    let good = vec![AsciiCell::new(1, [1, 1, 1, 1], [2, 2, 2, 2]); 4];
    let held = Held {
        resources: DecodeResources::new(4, 1 << 20),
    };
    let token = Arc::new(CancellationToken::new());
    let make = |sink: SharedSink, frames: u64, codec| {
        let mut cfg = config(2, 2, &glyphs, (24, 1), frames, codec);
        cfg.limits = limits_with(&held.resources, &token);
        ClipWriter::new(sink, cfg)
    };

    // Invalid glyph during streaming: refused before a byte of that frame is written, then the
    // writer is still usable and the clip completes only with valid frames.
    let sink = SharedSink::new();
    let mut writer = make(sink.clone(), 2, ClipWriteCodec::Raw).unwrap();
    writer.push_cells(&good).unwrap();
    let before = sink.accepted.load(std::sync::atomic::Ordering::SeqCst);
    let mut bad = good.clone();
    bad[3] = AsciiCell::new(2, [0; 4], [0; 4]);
    assert_eq!(
        writer.push_cells(&bad),
        Err(ClipWriteError::GlyphIndexOutOfRange {
            frame: 1,
            cell: 3,
            glyph: 2,
            glyph_count: 2
        })
    );
    assert_eq!(
        sink.accepted.load(std::sync::atomic::Ordering::SeqCst),
        before
    );
    assert!(matches!(
        writer.push_cells(&good[..3]),
        Err(ClipWriteError::FrameShapeMismatch {
            expected: 4,
            actual: 3
        })
    ));
    // Finishing early yields no receipt.
    assert_eq!(
        writer.finish().unwrap_err(),
        ClipWriteError::IncompleteClip {
            declared: 2,
            written: 1
        }
    );
    assert_eq!(held.resources.cpu_bytes_in_use(), 0, "reservation released");

    // Too many frames.
    let mut writer = make(SharedSink::new(), 1, ClipWriteCodec::Raw).unwrap();
    writer.push_cells(&good).unwrap();
    assert_eq!(
        writer.push_cells(&good),
        Err(ClipWriteError::TooManyFrames { declared: 1 })
    );
    writer.finish().unwrap();
    assert_eq!(held.resources.cpu_bytes_in_use(), 0);

    // Disk full midway through a frame poisons the writer; no receipt.
    let mut sink = SharedSink::new();
    sink.limit = Some(64 + 6 + 40 * 2 + 48 + 10);
    let mut writer = make(sink.clone(), 2, ClipWriteCodec::Raw).unwrap();
    writer.push_cells(&good).unwrap();
    let error = writer.push_cells(&good).unwrap_err();
    assert!(
        matches!(
            error,
            ClipWriteError::Io {
                kind: std::io::ErrorKind::StorageFull,
                ..
            }
        ),
        "{error:?}"
    );
    assert_eq!(writer.push_cells(&good), Err(ClipWriteError::Failed));
    assert_eq!(writer.finish().unwrap_err(), ClipWriteError::Failed);
    assert_eq!(held.resources.cpu_bytes_in_use(), 0);

    // Disk full while writing the header/index region fails construction.
    let mut sink = SharedSink::new();
    sink.limit = Some(30);
    assert!(matches!(
        make(sink, 2, ClipWriteCodec::Raw),
        Err(ClipWriteError::Io { .. })
    ));
    assert_eq!(held.resources.cpu_bytes_in_use(), 0);

    // Disk full during the final index write: no receipt.
    let mut sink = SharedSink::new();
    sink.limit = Some(64 + 6 + 40 + 48);
    // Header, table, index reservation and payload exhaust the budget, so the final index
    // write is refused.
    let mut writer = make(sink.clone(), 1, ClipWriteCodec::Raw).unwrap();
    writer.push_cells(&good).unwrap();
    let error = writer.finish().unwrap_err();
    assert!(matches!(error, ClipWriteError::Io { .. }), "{error:?}");

    // Short writes are retried by write_all and still produce a valid clip.
    let mut sink = SharedSink::new();
    sink.chunk = Some(7);
    let mut writer = make(sink.clone(), 2, ClipWriteCodec::Raw).unwrap();
    writer.push_cells(&good).unwrap();
    writer.push_cells(&good).unwrap();
    let receipt = writer.finish().unwrap();
    receipt
        .verify_with_reader(
            &sink.contents(),
            &ClipReadLimits::default(),
            ClipFrameRate {
                numerator: 24,
                denominator: 1,
            },
        )
        .unwrap();

    // A write that accepts zero bytes is a hard error, not a silent truncation.
    struct Zero;
    impl Write for Zero {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Ok(0)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    impl Read for Zero {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Ok(0)
        }
    }
    impl Seek for Zero {
        fn seek(&mut self, _: SeekFrom) -> std::io::Result<u64> {
            Ok(0)
        }
    }
    let mut cfg = config(2, 2, &glyphs, (24, 1), 1, ClipWriteCodec::Raw);
    cfg.limits = limits_with(&held.resources, &token);
    assert!(matches!(
        ClipWriter::new(Zero, cfg),
        Err(ClipWriteError::Io {
            kind: std::io::ErrorKind::WriteZero,
            ..
        })
    ));
    assert_eq!(held.resources.cpu_bytes_in_use(), 0);

    // Cancellation between frames: no receipt, reservation released.
    let sink = SharedSink::new();
    let mut writer = make(sink, 3, ClipWriteCodec::Raw).unwrap();
    assert!(
        held.resources.cpu_bytes_in_use() > 0,
        "scratch is reserved while writing"
    );
    writer.push_cells(&good).unwrap();
    token.cancel();
    assert_eq!(writer.push_cells(&good), Err(ClipWriteError::Cancelled));
    assert_eq!(writer.finish().unwrap_err(), ClipWriteError::Failed);
    assert_eq!(held.resources.cpu_bytes_in_use(), 0);
    // A cancelled token refuses new writers too.
    assert!(matches!(
        make(SharedSink::new(), 1, ClipWriteCodec::Raw),
        Err(ClipWriteError::Cancelled)
    ));

    // Budget refusal: the working limit and the shared ledger both bound reservations.
    let fresh = Arc::new(CancellationToken::new());
    let mut cfg = config(2, 2, &glyphs, (24, 1), 1, ClipWriteCodec::Raw);
    cfg.limits = ClipWriteLimits {
        max_working_bytes: 16,
        resources: held.resources.clone(),
        cancellation: Arc::clone(&fresh),
    };
    assert!(matches!(
        ClipWriter::new(SharedSink::new(), cfg),
        Err(ClipWriteError::BudgetExceeded)
    ));
    let tiny = DecodeResources::new(1, 16);
    let mut cfg = config(2, 2, &glyphs, (24, 1), 1, ClipWriteCodec::Raw);
    cfg.limits = ClipWriteLimits {
        max_working_bytes: 1 << 20,
        resources: tiny.clone(),
        cancellation: fresh,
    };
    assert!(matches!(
        ClipWriter::new(SharedSink::new(), cfg),
        Err(ClipWriteError::BudgetExceeded)
    ));
    assert_eq!(tiny.cpu_bytes_in_use(), 0);

    // Configuration validation.
    let bad_glyph = config(2, 2, &['\u{7}'], (24, 1), 1, ClipWriteCodec::Raw);
    assert!(matches!(
        ClipWriter::new(SharedSink::new(), bad_glyph),
        Err(ClipWriteError::UnsupportedGlyph { index: 0, .. })
    ));
    let zero = config(0, 2, &glyphs, (24, 1), 1, ClipWriteCodec::Raw);
    assert!(matches!(
        ClipWriter::new(SharedSink::new(), zero),
        Err(ClipWriteError::InvalidDimensions { .. })
    ));
    let mut bad_font = config(2, 2, &glyphs, (24, 1), 1, ClipWriteCodec::Raw);
    bad_font.font_identity = Some("a\nb".to_owned());
    assert!(matches!(
        ClipWriter::new(SharedSink::new(), bad_font),
        Err(ClipWriteError::InvalidFontIdentity)
    ));
}
