//! QA-116: scenario evidence for scenes and clips edge cases EC-076 through EC-080.
//!
//! Every fixture is generated in-process from source constants; no personal media, third-party
//! data or fonts are used. Each scenario prints one `QA-116 receipt` line carrying the SHA-256 of
//! its exact fixture bytes and the observed outcome, so a run can be turned into an evidence
//! record with `scripts/evidence.py record`. Run:
//! `cargo test -p ascii-package --test scenes_clips_ec076_080 -- --nocapture`.

use std::fmt::Write as _;

use ascii_core::{Budget, Error, GridSize, MalformedReason, UnsupportedReason};
use ascii_media::{
    CLIP_FLAG_ZSTD, ClipFrameError, ClipReadError, ClipReadFailure, ClipReadLimits, ClipReader,
    DecodeResources, parse_ascii_clip_with_limits,
};
use ascii_package::{ErrorKind, validate_scene};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const HEADER: usize = 64;
const ENTRY: usize = 40;

type Cell = (u32, [u8; 4], [u8; 4]);

fn sha256(parts: &[&[u8]]) -> String {
    let mut digest = Sha256::new();
    for part in parts {
        digest.update((part.len() as u64).to_le_bytes());
        digest.update(part);
    }
    digest
        .finalize()
        .iter()
        .fold(String::new(), |mut out, byte| {
            write!(out, "{byte:02x}").expect("writing to a String cannot fail");
            out
        })
}

fn receipt(ec: &str, fixture_hash: &str, outcome: &str) {
    println!("QA-116 receipt ec={ec} fixture_sha256={fixture_hash} result=pass outcome={outcome}");
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}

fn raw_bytes(cells: &[Cell]) -> Vec<u8> {
    let mut raw = Vec::new();
    for (glyph, fg, bg) in cells {
        raw.extend_from_slice(&glyph.to_le_bytes());
        raw.extend_from_slice(fg);
        raw.extend_from_slice(bg);
    }
    raw
}

/// One frame: its cells, whether it is stored zstd-compressed, and an optional stored payload
/// override (the index still declares the raw length of `cells`).
struct FrameSpec {
    cells: Vec<Cell>,
    zstd: bool,
    stored: Option<Vec<u8>>,
}

fn frame(cells: Vec<Cell>) -> FrameSpec {
    FrameSpec {
        cells,
        zstd: false,
        stored: None,
    }
}

fn build(columns: u32, rows: u32, glyphs: &[char], frames: &[FrameSpec], flags: u16) -> Vec<u8> {
    let mut table = Vec::new();
    for glyph in glyphs {
        let mut buffer = [0u8; 4];
        let text = glyph.encode_utf8(&mut buffer);
        table.extend_from_slice(&(text.len() as u16).to_le_bytes());
        table.extend_from_slice(text.as_bytes());
    }
    let index_offset = HEADER + table.len();
    let mut payload_offset = index_offset + ENTRY * frames.len();
    let mut index = Vec::new();
    let mut payloads = Vec::new();
    for (position, spec) in frames.iter().enumerate() {
        let raw = raw_bytes(&spec.cells);
        let stored = if let Some(stored) = &spec.stored {
            stored.clone()
        } else if spec.zstd {
            ruzstd::encoding::compress_to_vec(&raw[..], ruzstd::encoding::CompressionLevel::Fastest)
        } else {
            raw.clone()
        };
        index.extend_from_slice(&(position as i64 * 10).to_le_bytes());
        index.extend_from_slice(&10u64.to_le_bytes());
        index.extend_from_slice(&(payload_offset as u64).to_le_bytes());
        index.extend_from_slice(&(stored.len() as u32).to_le_bytes());
        index.extend_from_slice(&(raw.len() as u32).to_le_bytes());
        index.push(u8::from(spec.zstd));
        index.push(0);
        index.extend_from_slice(&0u16.to_le_bytes());
        index.extend_from_slice(&crc32(&stored).to_le_bytes());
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
    bytes.extend_from_slice(&(HEADER as u64).to_le_bytes());
    bytes.extend_from_slice(&(index_offset as u64).to_le_bytes());
    bytes.extend_from_slice(&0u32.to_le_bytes());
    bytes.extend_from_slice(&table);
    bytes.extend_from_slice(&index);
    bytes.extend_from_slice(&payloads);
    bytes
}

fn cells_a() -> Vec<Cell> {
    vec![
        (0, [255, 0, 0, 255], [0, 0, 0, 0]),
        (1, [0, 255, 0, 255], [1, 2, 3, 4]),
        (2, [0, 0, 255, 128], [9, 8, 7, 6]),
        (1, [10, 20, 30, 40], [50, 60, 70, 80]),
    ]
}

const GLYPHS: [char; 3] = ['A', 'B', 'C'];

fn good_clip() -> Vec<u8> {
    build(2, 2, &GLYPHS, &[frame(cells_a())], 0)
}

fn budget() -> Budget {
    Budget::new(1 << 24, 1 << 24, 1 << 24)
}

fn open_error(bytes: &[u8]) -> ClipReadError {
    // Both public entry points must refuse the same bytes.
    let limits = ClipReadLimits::default();
    let eager = parse_ascii_clip_with_limits(bytes, &limits).expect_err("eager parse accepted");
    let lazy = ClipReader::open(bytes, &limits, 0).expect_err("seekable open accepted");
    assert_eq!(eager, lazy, "entry points disagree");
    lazy
}

fn put(bytes: &mut [u8], offset: usize, value: &[u8]) {
    bytes[offset..offset + value.len()].copy_from_slice(value);
}

fn scene_with(nodes: Value, output: &str) -> Vec<u8> {
    json!({
        "scene_version": "1.0",
        "seed": 1,
        "nodes": nodes,
        "edges": [],
        "output": output,
        "controls": []
    })
    .to_string()
    .into_bytes()
}

/// EC-076 (P0): unknown node, shader and script payloads are rejected; the v1 node union is
/// closed, so nothing executable or unregistered reaches the scene graph.
#[test]
fn ec_076_unknown_node_shader_script_payload_is_rejected() {
    // Control: a registered built-in node is accepted by the same validator.
    let control = scene_with(
        json!([{ "id": "rain", "kind": "matrix-rain",
                 "params": { "density": 0.5, "speed": 1.2, "trail_cells": 18, "color": "#62dd88ff" } }]),
        "rain",
    );
    assert!(validate_scene(&control).is_ok(), "control scene rejected");

    let mut fixtures: Vec<Vec<u8>> = Vec::new();
    let mut outcomes = Vec::new();
    for (kind, params) in [
        ("future-node", json!({})),
        (
            "shader",
            json!({ "language": "wgsl", "source": "fn main() {}" }),
        ),
        ("custom-shader", json!({ "source": "void main() {}" })),
        ("script", json!({ "source": "while(true){}" })),
        ("lua-script", json!({ "source": "os.execute('x')" })),
    ] {
        let bytes = scene_with(
            json!([{ "id": "payload", "kind": kind, "params": params }]),
            "payload",
        );
        let error = validate_scene(&bytes).expect_err(kind);
        assert_eq!(error.kind, ErrorKind::Structural, "{kind}: {error:?}");
        outcomes.push(format!("{kind}={:?}", error.kind));
        fixtures.push(bytes);
    }

    // Unknown top-level members carrying shader/script payloads are rejected as well.
    for member in ["shaders", "scripts", "plugins"] {
        let mut document: Value = serde_json::from_slice(&control).unwrap();
        document[member] = json!([{ "source": "payload" }]);
        let bytes = document.to_string().into_bytes();
        let error = validate_scene(&bytes).expect_err(member);
        assert_eq!(error.kind, ErrorKind::Structural, "{member}: {error:?}");
        outcomes.push(format!("{member}={:?}", error.kind));
        fixtures.push(bytes);
    }

    // A future scene version is refused as unsupported, not parsed leniently.
    let mut document: Value = serde_json::from_slice(&control).unwrap();
    document["scene_version"] = json!("2.0");
    let bytes = document.to_string().into_bytes();
    assert_eq!(
        validate_scene(&bytes).unwrap_err().kind,
        ErrorKind::UnsupportedSceneVersion
    );
    fixtures.push(bytes);

    let parts: Vec<&[u8]> = fixtures.iter().map(Vec::as_slice).collect();
    receipt("EC-076", &sha256(&parts), &outcomes.join(","));
}

/// EC-077 (P0): bad magic, version, flags and reserved header bytes are rejected from the header
/// alone; the (deliberately corrupt) payload region is never consulted.
#[test]
fn ec_077_invalid_magic_version_reserved_flags_reject_before_payload() {
    let good = good_clip();
    {
        let limits = ClipReadLimits::default();
        let mut reader = ClipReader::open(&good, &limits, 0).expect("control clip opens");
        assert_eq!(reader.frame_count(), 1);
        assert_eq!(reader.grid_size(), GridSize::new(2, 2));
        reader
            .read_frame(0, &budget())
            .expect("control frame reads");
    }

    // Corrupt every byte after the header + glyph table so any payload/index read would fail
    // differently from the header-level error asserted below.
    let corrupt_tail = |mut bytes: Vec<u8>| {
        for byte in &mut bytes[HEADER..] {
            *byte = 0xA5;
        }
        bytes
    };

    let mut fixtures: Vec<Vec<u8>> = Vec::new();
    let mut outcomes = Vec::new();
    let mut check = |name: &str, mutate: &dyn Fn(&mut [u8]), expected: ClipReadError| {
        let mut bytes = corrupt_tail(good_clip());
        mutate(&mut bytes);
        assert_eq!(open_error(&bytes), expected, "{name}");
        outcomes.push(format!("{name}={expected:?}"));
        fixtures.push(bytes);
    };
    check(
        "magic",
        &|b| put(b, 0, b"ASCIICL2"),
        ClipReadError::InvalidMagic,
    );
    check(
        "version",
        &|b| put(b, 8, &2u16.to_le_bytes()),
        ClipReadError::UnsupportedVersion { version: 2 },
    );
    check(
        "version-zero",
        &|b| put(b, 8, &0u16.to_le_bytes()),
        ClipReadError::UnsupportedVersion { version: 0 },
    );
    check(
        "flags-unknown-bit",
        &|b| put(b, 10, &0x8000u16.to_le_bytes()),
        ClipReadError::UnsupportedFlags { flags: 0x8000 },
    );
    check(
        "flags-zstd-plus-unknown",
        &|b| put(b, 10, &(CLIP_FLAG_ZSTD | 0x0002).to_le_bytes()),
        ClipReadError::UnsupportedFlags {
            flags: CLIP_FLAG_ZSTD | 0x0002,
        },
    );
    check(
        "reserved-header",
        &|b| put(b, 60, &1u32.to_le_bytes()),
        ClipReadError::InvalidReservedHeader { value: 1 },
    );

    // A truncated header is refused with its available length.
    let good = good_clip();
    assert_eq!(
        open_error(&good[..HEADER - 1]),
        ClipReadError::TruncatedHeader {
            available: HEADER - 1
        }
    );
    assert_eq!(
        open_error(&[]),
        ClipReadError::TruncatedHeader { available: 0 }
    );
    fixtures.push(good[..HEADER - 1].to_vec());

    // The core error mapping marks bad versions/flags as unsupported formats.
    for failure in [
        ClipReadError::UnsupportedVersion { version: 2 },
        ClipReadError::UnsupportedFlags { flags: 0x8000 },
    ] {
        assert_eq!(
            Error::from(ClipReadFailure::Clip(failure)),
            Error::Unsupported(UnsupportedReason::UnsupportedFormat)
        );
    }

    let parts: Vec<&[u8]> = fixtures.iter().map(Vec::as_slice).collect();
    receipt("EC-077", &sha256(&parts), &outcomes.join(","));
}

/// EC-078 (P0): offset, length and count arithmetic that would overflow is rejected by checked
/// validation instead of wrapping, panicking or allocating.
#[test]
fn ec_078_offset_length_arithmetic_overflow_is_checked() {
    let good = good_clip();
    let mut fixtures: Vec<Vec<u8>> = Vec::new();
    let mut outcomes = Vec::new();
    let mut check = |name: &str, mutate: &dyn Fn(&mut Vec<u8>)| {
        let mut bytes = good.clone();
        mutate(&mut bytes);
        let error = open_error(&bytes);
        assert!(
            matches!(
                error,
                ClipReadError::InvalidOffset { .. }
                    | ClipReadError::TruncatedSection { .. }
                    | ClipReadError::OverlappingSections { .. }
                    | ClipReadError::FrameIndexLengthOverflow
                    | ClipReadError::FrameCountLimitExceeded { .. }
                    | ClipReadError::InvalidGlyphTable(_)
                    | ClipReadError::InvalidFrame { .. }
            ),
            "{name}: unexpected {error:?}"
        );
        outcomes.push(format!("{name}={error:?}"));
        fixtures.push(bytes);
    };
    // Header: glyph table and frame index offsets at the top of the u64 range.
    check("glyph-offset-max", &|b| put(b, 44, &u64::MAX.to_le_bytes()));
    check("index-offset-max", &|b| put(b, 52, &u64::MAX.to_le_bytes()));
    check("index-offset-max-minus-one", &|b| {
        put(b, 52, &(u64::MAX - 1).to_le_bytes());
    });
    // Frame count whose index length (count * 40) overflows u64 / usize.
    check("frame-count-max", &|b| put(b, 36, &u64::MAX.to_le_bytes()));
    check("frame-count-overflow-multiple", &|b| {
        put(b, 36, &(u64::MAX / 40 + 1).to_le_bytes());
    });
    // Glyph count whose table length overflows.
    check("glyph-count-max", &|b| put(b, 24, &u32::MAX.to_le_bytes()));
    // Index entry: payload offset + stored length wraps past u64.
    let entry = HEADER + 3 * 3; // glyph table is 3 entries of 2-byte length + 1 byte text
    check("payload-offset-max", &|b| {
        put(b, entry + 16, &u64::MAX.to_le_bytes())
    });
    check("payload-offset-wrap", &|b| {
        put(b, entry + 16, &(u64::MAX - 10).to_le_bytes());
        put(b, entry + 24, &100u32.to_le_bytes());
    });
    check("stored-length-max", &|b| {
        put(b, entry + 24, &u32::MAX.to_le_bytes())
    });
    check("raw-length-max", &|b| {
        put(b, entry + 28, &u32::MAX.to_le_bytes())
    });

    // Dimensions whose cell count (columns * rows * 12) would overflow 32-bit math.
    let wide = build(u32::MAX, u32::MAX, &GLYPHS, &[frame(cells_a())], 0);
    let error = open_error(&wide);
    assert!(
        matches!(
            error,
            ClipReadError::InvalidDimensions { .. }
                | ClipReadError::InvalidFrame { .. }
                | ClipReadError::DecodedLimitExceeded { .. }
                | ClipReadError::WorkingLimitExceeded { .. }
        ),
        "dimension overflow: {error:?}"
    );
    outcomes.push(format!("dimensions-max={error:?}"));
    fixtures.push(wide);

    let parts: Vec<&[u8]> = fixtures.iter().map(Vec::as_slice).collect();
    receipt("EC-078", &sha256(&parts), &outcomes.join(","));
}

/// EC-079 (P0): a glyph ID outside the glyph table rejects the frame; the atlas is never indexed
/// with it, and other frames of the same clip stay readable.
#[test]
fn ec_079_glyph_id_out_of_range_rejects_frame() {
    let mut fixtures: Vec<Vec<u8>> = Vec::new();
    let mut outcomes = Vec::new();
    let limits = ClipReadLimits::default();
    for (name, glyph) in [
        ("first-past-end", 3u32),
        ("far-past-end", 4096),
        ("u32-max", u32::MAX),
    ] {
        let mut bad_cells = cells_a();
        bad_cells[2].0 = glyph;
        let bytes = build(
            2,
            2,
            &GLYPHS,
            &[frame(cells_a()), frame(bad_cells), frame(cells_a())],
            0,
        );

        // Seekable reader: the bad frame is rejected, the neighbours still decode.
        let mut reader = ClipReader::open(&bytes, &limits, 0).expect("index is valid");
        let failure = reader.read_frame_detailed(1, &budget()).unwrap_err();
        assert_eq!(
            failure,
            ClipReadFailure::Clip(ClipReadError::InvalidFrame {
                index: 1,
                reason: ClipFrameError::GlyphIndexOutOfBounds {
                    cell: 2,
                    glyph_index: glyph
                },
            }),
            "{name}"
        );
        assert_eq!(
            reader.read_frame(1, &budget()).unwrap_err(),
            Error::Malformed(MalformedReason::GlyphIndexOutOfRange)
        );
        reader.read_frame(0, &budget()).expect("frame before reads");
        reader.read_frame(2, &budget()).expect("frame after reads");

        // Eager parser: the whole clip is refused; no partially valid clip is published.
        let error = parse_ascii_clip_with_limits(&bytes, &limits).unwrap_err();
        assert_eq!(
            error,
            ClipReadError::InvalidFrame {
                index: 1,
                reason: ClipFrameError::GlyphIndexOutOfBounds {
                    cell: 2,
                    glyph_index: glyph
                },
            },
            "{name}"
        );
        outcomes.push(format!("{name}=GlyphIndexOutOfBounds"));
        fixtures.push(bytes);
    }

    // Boundary: the last valid glyph index (2) is accepted, proving the check is exact.
    let ok = build(2, 2, &GLYPHS, &[frame(cells_a())], 0);
    ClipReader::open(&ok, &limits, 0)
        .unwrap()
        .read_frame(0, &budget())
        .unwrap();

    let parts: Vec<&[u8]> = fixtures.iter().map(Vec::as_slice).collect();
    receipt("EC-079", &sha256(&parts), &outcomes.join(","));
}

/// EC-080 (P0): a compressed frame that expands past its declared raw length (a zstd bomb) stops
/// decompression, rejects the frame, and leaves the shared memory ledger unchanged.
#[test]
fn ec_080_compressed_clip_expanding_past_cap_stops_and_rejects() {
    // 262,144 zero cells = 3 MiB of content for a 48-byte declared frame.
    let bomb_cells: Vec<Cell> = vec![(0, [0; 4], [0; 4]); 262_144];
    let bomb = ruzstd::encoding::compress_to_vec(
        &raw_bytes(&bomb_cells)[..],
        ruzstd::encoding::CompressionLevel::Fastest,
    );
    assert!(bomb.len() < 4096, "bomb is highly compressible");
    let content = raw_bytes(&bomb_cells).len();

    let bad = FrameSpec {
        cells: cells_a(),
        zstd: true,
        stored: Some(bomb),
    };
    let good = FrameSpec {
        cells: cells_a(),
        zstd: true,
        stored: None,
    };
    let bytes = build(2, 2, &GLYPHS, &[bad, good], CLIP_FLAG_ZSTD);

    let resources = DecodeResources::new(1, 1 << 24);
    let limits = ClipReadLimits {
        resources: resources.clone(),
        ..ClipReadLimits::default()
    };
    let mut reader = ClipReader::open(&bytes, &limits, 0).expect("index is valid");
    let retained = resources.cpu_bytes_in_use();

    let failure = reader.read_frame_detailed(0, &budget()).unwrap_err();
    assert_eq!(
        failure,
        ClipReadFailure::Clip(ClipReadError::InvalidFrame {
            index: 0,
            reason: ClipFrameError::DecompressionOverrun { expected: 48 },
        })
    );
    // Decompression stopped at the declared cap: nothing close to 3 MiB stayed reserved.
    assert_eq!(resources.cpu_bytes_in_use(), retained, "scratch leaked");
    assert!(retained < content as u64);
    assert!(
        reader.read_frame(0, &budget()).is_err(),
        "bad frame stays rejected"
    );
    // The next, honest compressed frame still decodes.
    reader
        .read_frame(1, &budget())
        .expect("honest zstd frame reads");
    drop(reader);
    assert_eq!(resources.cpu_bytes_in_use(), 0);

    // The eager parser has no decompressor: it refuses a clip declaring zstd outright, so a
    // bomb is never expanded there at all.
    assert_eq!(
        parse_ascii_clip_with_limits(&bytes, &ClipReadLimits::default()).unwrap_err(),
        ClipReadError::UnsupportedFlags {
            flags: CLIP_FLAG_ZSTD
        }
    );

    receipt(
        "EC-080",
        &sha256(&[&bytes]),
        "bomb-3MiB-in-48-byte-frame=DecompressionOverrun,ledger-unchanged,next-frame-ok",
    );
}
