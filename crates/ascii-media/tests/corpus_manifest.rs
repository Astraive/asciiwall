//! Retained fuzz/admission corpus: provenance, digests, build identity and typed outcomes.
//!
//! Every seed under `fuzz/corpus/image_decode` is listed in `MANIFEST.json` with its SHA-256,
//! provenance and the exact outcome category of both decode entry points under the libFuzzer
//! harness limits. Generated seeds are rebuilt deterministically here and compared byte-for-byte
//! with the checked-in files, so neither the files nor the manifest can drift silently.
//!
//! Regenerate after an intentional change with
//! `ASCIIWALL_REGENERATE_CORPUS=1 cargo test -p ascii-media --test corpus_manifest`.

use std::collections::BTreeMap;
use std::fs;
use std::io::Cursor;
use std::path::PathBuf;

use ascii_core::{Budget, BudgetKind, CancellationToken, Error};
use ascii_media::{DecodeLimits, DecodeResources, decode_animation, decode_image};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

// Must mirror `fuzz/fuzz_targets/image_decode.rs`.
const MAX_INPUT_BYTES: u64 = 64 * 1024;
const MAX_DIMENSION: u32 = 128;
const MAX_DECODER_BYTES: u64 = 2 * 1024 * 1024;
const MAX_CPU_BYTES: u64 = 4 * 1024 * 1024;

const GENERATED_PROVENANCE: &str = "generated deterministically by tests/corpus_manifest.rs";

fn corpus_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fuzz/corpus/image_decode")
}

fn harness_limits(resources: DecodeResources) -> DecodeLimits {
    DecodeLimits::new(
        Budget::new(2 * 1024 * 1024, 2 * 1024 * 1024, 1 << 20),
        resources,
        MAX_DIMENSION,
        MAX_DIMENSION,
        MAX_INPUT_BYTES,
        MAX_DECODER_BYTES,
    )
}

fn category<T>(result: &Result<T, Error>) -> &'static str {
    match result {
        Ok(_) => "ok",
        Err(Error::Cancelled) => "cancelled",
        Err(Error::Malformed(_)) => "malformed",
        Err(Error::Unsupported(_)) => "unsupported",
        Err(Error::BudgetExceeded(BudgetKind::DecodeConcurrency)) => "admission",
        Err(Error::BudgetExceeded(_)) => "budget",
        Err(Error::SizeOverflow) => "size_overflow",
        Err(_) => "other",
    }
}

/// Decodes through both entry points; returns (still, animation) categories and asserts that
/// every reservation returns to baseline afterwards.
fn outcomes(bytes: &[u8]) -> (&'static str, &'static str) {
    let resources = DecodeResources::new(1, MAX_CPU_BYTES);
    let limits = harness_limits(resources.clone());
    let still = decode_image(&mut Cursor::new(bytes), &limits, &CancellationToken::new());
    let still_category = category(&still);
    drop(still);
    assert_eq!(resources.cpu_bytes_in_use(), 0);
    assert_eq!(resources.active_decodes(), 0);
    let animation = decode_animation(&mut Cursor::new(bytes), &limits, &CancellationToken::new());
    let animation_category = category(&animation);
    drop(animation);
    assert_eq!(resources.cpu_bytes_in_use(), 0);
    assert_eq!(resources.active_decodes(), 0);
    (still_category, animation_category)
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0_u32;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&u32::try_from(data.len()).unwrap().to_be_bytes());
    let start = out.len();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let crc = crc32(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

/// Rewrites every PNG chunk CRC so a patched field still passes container validation.
fn fix_png_crcs(bytes: &mut [u8]) {
    let mut at = 8;
    while at + 12 <= bytes.len() {
        let length = u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
        let end = at + 8 + length;
        if end + 4 > bytes.len() {
            break;
        }
        let crc = crc32(&bytes[at + 4..end]).to_be_bytes();
        bytes[end..end + 4].copy_from_slice(&crc);
        at = end + 4;
    }
}

fn find(bytes: &[u8], needle: &[u8]) -> usize {
    bytes
        .windows(needle.len())
        .position(|window| window == needle)
        .expect("fixture chunk present")
}

fn base(name: &str) -> Vec<u8> {
    fs::read(corpus_dir().join(name)).unwrap_or_else(|error| panic!("{name}: {error}"))
}

fn riff_webp(chunks: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
    let mut body = b"WEBP".to_vec();
    for (kind, data) in chunks {
        body.extend_from_slice(*kind);
        body.extend_from_slice(&u32::try_from(data.len()).unwrap().to_le_bytes());
        body.extend_from_slice(data);
        if data.len() % 2 == 1 {
            body.push(0);
        }
    }
    let mut out = b"RIFF".to_vec();
    out.extend_from_slice(&u32::try_from(body.len()).unwrap().to_le_bytes());
    out.extend_from_slice(&body);
    out
}

struct Seed {
    name: &'static str,
    format: &'static str,
    provenance: String,
    bytes: Vec<u8>,
    /// Pre-existing hand-authored seeds are verified, never regenerated.
    generated: bool,
}

fn generated(name: &'static str, format: &'static str, what: &str, bytes: Vec<u8>) -> Seed {
    Seed {
        name,
        format,
        provenance: format!("{GENERATED_PROVENANCE}: {what}"),
        bytes,
        generated: true,
    }
}

fn existing(name: &'static str, format: &'static str, provenance: &str) -> Seed {
    Seed {
        name,
        format,
        provenance: provenance.to_owned(),
        bytes: base(name),
        generated: false,
    }
}

fn seeds() -> Vec<Seed> {
    let mut seeds = vec![
        existing(
            "jpeg-markers",
            "jpeg",
            "original minimal marker bytes authored in this repository",
        ),
        existing(
            "png-signature",
            "png",
            "original PNG signature-only bytes authored in this repository",
        ),
        existing(
            "repo-apng-1x1",
            "apng",
            "original 1x1 APNG generated by repository tests with png 0.18.0",
        ),
        existing(
            "repo-gif-1x1",
            "gif",
            "original 1x1 GIF generated by repository tests with gif 0.14.0",
        ),
        existing(
            "repo-jpeg-2x1",
            "jpeg",
            "original 2x1 JPEG generated by repository tests with mozjpeg 0.10.13",
        ),
        existing(
            "repo-png-1x1",
            "png",
            "original 1x1 PNG generated by repository tests with image 0.25.10",
        ),
        existing(
            "tiny-gif",
            "gif",
            "original minimal GIF89a byte string authored in this repository",
        ),
        existing(
            "webp-lossy-rgb-still",
            "webp",
            "original lossy RGB still WebP; the same bytes as the pinned fixture in tests/image_capabilities.rs",
        ),
        existing(
            "webp-lossless-rgb-still",
            "webp",
            "original lossless RGB still WebP; the same bytes as the pinned fixture in tests/image_capabilities.rs",
        ),
        existing(
            "webp-lossy-rgba-still",
            "webp",
            "original lossy RGBA still WebP; the same bytes as the pinned fixture in tests/image_capabilities.rs",
        ),
        existing(
            "webp-lossless-rgba-still",
            "webp",
            "original lossless RGBA still WebP; the same bytes as the pinned fixture in tests/image_capabilities.rs",
        ),
        existing(
            "truncated-gif",
            "gif",
            "original truncated GIF header authored in this repository",
        ),
    ];

    // PNG: absurd declared dimensions with valid CRCs (2^31-1 x 2^31-1, RGBA8).
    let mut huge_png = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&0x7fff_ffff_u32.to_be_bytes());
    ihdr.extend_from_slice(&0x7fff_ffff_u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    png_chunk(&mut huge_png, b"IHDR", &ihdr);
    png_chunk(&mut huge_png, b"IEND", &[]);
    seeds.push(generated(
        "png-huge-ihdr-2147483647",
        "png",
        "IHDR 2^31-1 x 2^31-1 RGBA8",
        huge_png,
    ));

    // PNG: ~1 KiB of deflate that expands to 1 MiB (allocation-heavy compressed input).
    let mut bomb = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bomb, 1024, 1024);
        encoder.set_color(png::ColorType::Grayscale);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::High);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&vec![0; 1024 * 1024]).unwrap();
        writer.finish().unwrap();
    }
    assert!(
        bomb.len() < 4096,
        "bomb seed must stay tiny: {}",
        bomb.len()
    );
    seeds.push(generated(
        "png-deflate-bomb-1024x1024",
        "png",
        "png 0.18.0 1024x1024 all-zero grayscale",
        bomb,
    ));

    let png = base("repo-png-1x1");
    seeds.push(generated(
        "png-truncated-idat",
        "png",
        "repo-png-1x1 cut inside IDAT",
        png[..png.len() - 20].to_vec(),
    ));

    // JPEG: SOF0 declares 65535 x 65535.
    let mut jpeg = base("repo-jpeg-2x1");
    let sof = find(&jpeg, &[0xff, 0xc0]);
    jpeg[sof + 5..sof + 9].copy_from_slice(&[0xff, 0xff, 0xff, 0xff]);
    seeds.push(generated(
        "jpeg-huge-sof-65535",
        "jpeg",
        "repo-jpeg-2x1 with SOF0 65535 x 65535",
        jpeg,
    ));

    // GIF: 65535 x 65535 logical screen with one 1x1 frame.
    let mut gif_screen = Vec::new();
    {
        let mut encoder = gif::Encoder::new(
            &mut gif_screen,
            u16::MAX,
            u16::MAX,
            &[0, 0, 0, 255, 255, 255],
        )
        .unwrap();
        encoder
            .write_frame(&gif::Frame::from_indexed_pixels(1, 1, vec![1], None))
            .unwrap();
    }
    seeds.push(generated(
        "gif-huge-logical-screen",
        "gif",
        "gif 0.14.0 65535x65535 screen, one 1x1 frame",
        gif_screen,
    ));

    // GIF: 300 zero-delay 1x1 frames (over the 256-frame bound).
    let mut gif_frames = Vec::new();
    {
        let mut encoder =
            gif::Encoder::new(&mut gif_frames, 1, 1, &[0, 0, 0, 255, 255, 255]).unwrap();
        for index in 0..300_u32 {
            let mut frame =
                gif::Frame::from_indexed_pixels(1, 1, vec![u8::from(index % 2 == 1)], None);
            frame.delay = 0;
            encoder.write_frame(&frame).unwrap();
        }
    }
    seeds.push(generated(
        "gif-300-tiny-frames",
        "gif",
        "gif 0.14.0 300 zero-delay 1x1 frames",
        gif_frames,
    ));

    // APNG: acTL declares 16,777,215 frames for a one-frame body.
    let mut apng = base("repo-apng-1x1");
    let actl = find(&apng, b"acTL");
    apng[actl + 4..actl + 8].copy_from_slice(&0x00ff_ffff_u32.to_be_bytes());
    fix_png_crcs(&mut apng);
    seeds.push(generated(
        "apng-declared-16m-frames",
        "apng",
        "repo-apng-1x1 with acTL num_frames=16777215",
        apng,
    ));

    // APNG: first fcTL places a 1x1 frame at x=5 on a 1x1 canvas.
    let mut apng = base("repo-apng-1x1");
    let fctl = find(&apng, b"fcTL");
    apng[fctl + 16..fctl + 20].copy_from_slice(&5_u32.to_be_bytes());
    fix_png_crcs(&mut apng);
    seeds.push(generated(
        "apng-subframe-out-of-canvas",
        "apng",
        "repo-apng-1x1 with fcTL x_offset=5",
        apng,
    ));

    // WebP: animated VP8X claiming a 16,777,215 x 16,777,215 canvas and no frames.
    let mut vp8x = vec![0x02, 0, 0, 0];
    vp8x.extend_from_slice(&[0xff, 0xff, 0xff]);
    vp8x.extend_from_slice(&[0xff, 0xff, 0xff]);
    seeds.push(generated(
        "webp-animated-max-canvas",
        "webp",
        "VP8X animated 2^24-1 square canvas, ANIM only",
        riff_webp(&[(b"VP8X", vp8x), (b"ANIM", vec![0; 6])]),
    ));
    // WebP: minimal lossy still header (pixel decode is disabled by IMG-002 policy).
    let vp8 = vec![
        0x10, 0x02, 0x00, 0x9d, 0x01, 0x2a, 0x01, 0x00, 0x01, 0x00, 0, 0,
    ];
    seeds.push(generated(
        "webp-lossy-still-1x1-header",
        "webp",
        "RIFF VP8 chunk with a 1x1 keyframe header only",
        riff_webp(&[(b"VP8 ", vp8)]),
    ));

    seeds.sort_by_key(|seed| seed.name);
    seeds
}

fn lock_version(lock: &str, package: &str) -> String {
    let marker = format!("name = \"{package}\"\nversion = \"");
    let start = lock
        .find(&marker)
        .unwrap_or_else(|| panic!("{package} missing from Cargo.lock"))
        + marker.len();
    lock[start..start + lock[start..].find('"').unwrap()].to_owned()
}

fn build_identity() -> Value {
    let lock =
        fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.lock"))
            .unwrap();
    let mut dependencies = BTreeMap::new();
    for package in [
        "gif",
        "png",
        "image",
        "zune-jpeg",
        "zune-core",
        "mozjpeg",
        "sha2",
    ] {
        dependencies.insert(package, lock_version(&lock, package));
    }
    json!({
        "crate": "ascii-media",
        "crate_version": env!("CARGO_PKG_VERSION"),
        "decoder_features": {
            "image": ["png", "jpeg"],
            "gif": ["std"],
            "png": [],
            "zune-jpeg": ["std"],
            "ascii-media": ["clip-zstd (dev only; not used by image decoding)"],
        },
        "dependencies": dependencies,
        "webp_pixel_decode": "disabled by IMG-002 policy; container classification only",
        "ffmpeg": "not built",
    })
}

fn manifest() -> Value {
    let entries: Vec<Value> = seeds()
        .into_iter()
        .map(|seed| {
            let (still, animation) = outcomes(&seed.bytes);
            json!({
                "name": seed.name,
                "format": seed.format,
                "bytes": seed.bytes.len(),
                "sha256": format!("{:x}", Sha256::digest(&seed.bytes)),
                "provenance": seed.provenance,
                "generated": seed.generated,
                "decode_image": still,
                "decode_animation": animation,
            })
        })
        .collect();
    json!({
        "schema_version": 1,
        "target": "fuzz/fuzz_targets/image_decode.rs",
        "rights": "Original synthetic bytes produced by this repository; no third-party content.",
        "harness_limits": {
            "max_input_bytes": MAX_INPUT_BYTES,
            "max_dimension": MAX_DIMENSION,
            "max_decoder_bytes": MAX_DECODER_BYTES,
            "max_cpu_bytes": MAX_CPU_BYTES,
            "raster_budget_bytes": 2 * 1024 * 1024,
        },
        "build": build_identity(),
        "seeds": entries,
    })
}

#[test]
fn corpus_files_digests_and_outcomes_match_the_manifest() {
    let path = corpus_dir().join("MANIFEST.json");
    let expected = manifest();
    let rendered = format!("{}\n", serde_json::to_string_pretty(&expected).unwrap());
    if std::env::var_os("ASCIIWALL_REGENERATE_CORPUS").is_some() {
        for seed in seeds().iter().filter(|seed| seed.generated) {
            fs::write(corpus_dir().join(seed.name), &seed.bytes).unwrap();
        }
        fs::write(&path, rendered).unwrap();
        return;
    }

    for seed in seeds().iter().filter(|seed| seed.generated) {
        let on_disk = fs::read(corpus_dir().join(seed.name))
            .unwrap_or_else(|_| panic!("{} missing; regenerate the corpus", seed.name));
        assert_eq!(
            on_disk, seed.bytes,
            "{} drifted from its generator",
            seed.name
        );
    }
    let on_disk: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        on_disk, expected,
        "MANIFEST.json is stale; regenerate the corpus"
    );
}

#[test]
fn every_corpus_file_is_listed_and_no_listed_file_is_missing() {
    let manifest: Value =
        serde_json::from_str(&fs::read_to_string(corpus_dir().join("MANIFEST.json")).unwrap())
            .unwrap();
    let mut listed: Vec<String> = manifest["seeds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|seed| seed["name"].as_str().unwrap().to_owned())
        .collect();
    listed.sort();
    let mut present: Vec<String> = fs::read_dir(corpus_dir())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name != "MANIFEST.json")
        .collect();
    present.sort();
    assert_eq!(listed, present, "corpus directory and manifest disagree");
}

#[test]
fn hostile_seeds_never_succeed_and_a_valid_decode_follows_each() {
    let resources = DecodeResources::new(1, MAX_CPU_BYTES);
    let limits = harness_limits(resources.clone());
    let valid = base("repo-png-1x1");
    for seed in seeds().into_iter().filter(|seed| seed.generated) {
        let (still, animation) = outcomes(&seed.bytes);
        assert_ne!(still, "ok", "{} must not decode as a still", seed.name);
        assert_ne!(
            animation, "ok",
            "{} must not decode as an animation",
            seed.name
        );
        assert!(
            !matches!(still, "other" | "admission" | "cancelled"),
            "{}: untyped still failure {still}",
            seed.name
        );
        assert!(
            !matches!(animation, "other" | "admission" | "cancelled"),
            "{}: untyped animation failure {animation}",
            seed.name
        );
        let ok = decode_image(&mut Cursor::new(&valid), &limits, &CancellationToken::new());
        assert!(ok.is_ok(), "valid decode must follow {}", seed.name);
        drop(ok);
        assert_eq!(resources.cpu_bytes_in_use(), 0);
        assert_eq!(resources.active_decodes(), 0);
    }
}

fn xorshift(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

/// Bounded in-process mutation pass over the whole retained corpus (the Windows-runnable
/// counterpart of the libFuzzer target): bit flips, boundary-value overwrites of the leading
/// header region (dimensions, strides, chunk and frame counts) and truncations at every depth.
#[test]
fn bounded_corpus_mutation_has_typed_failures_no_unsupported_success_and_reclaims() {
    const MUTATIONS_PER_SEED: usize = 160;
    const BOUNDARY: [u8; 6] = [0x00, 0x01, 0x7f, 0x80, 0xfe, 0xff];
    let started = std::time::Instant::now();
    let resources = DecodeResources::new(1, MAX_CPU_BYTES);
    let limits = harness_limits(resources.clone());
    let mut executions = 0_u64;
    for seed in seeds() {
        let mut state = 0x9e37_79b9_7f4a_7c15_u64 ^ crc32(seed.name.as_bytes()) as u64;
        for iteration in 0..MUTATIONS_PER_SEED {
            let mut bytes = seed.bytes.clone();
            let header = bytes.len().min(64);
            match iteration % 4 {
                0 => {
                    let at = (xorshift(&mut state) as usize) % bytes.len();
                    bytes[at] ^= 1 << (xorshift(&mut state) % 8);
                }
                1 => {
                    let at = (xorshift(&mut state) as usize) % header;
                    bytes[at] = BOUNDARY[(xorshift(&mut state) as usize) % BOUNDARY.len()];
                }
                2 => {
                    let cut = (xorshift(&mut state) as usize) % bytes.len();
                    bytes.truncate(cut);
                }
                _ => {
                    let at = (xorshift(&mut state) as usize) % header;
                    let run = 1 + (xorshift(&mut state) as usize) % 4;
                    for offset in at..(at + run).min(bytes.len()) {
                        bytes[offset] = 0xff;
                    }
                }
            }
            for animated in [false, true] {
                let cancel = CancellationToken::new();
                let verdict = if animated {
                    decode_animation(&mut Cursor::new(&bytes), &limits, &cancel).map(|animation| {
                        assert!(!animation.frames().is_empty() && animation.frames().len() <= 256);
                        for frame in animation.frames() {
                            assert!(frame.image().width() <= MAX_DIMENSION);
                            assert!(frame.image().height() <= MAX_DIMENSION);
                        }
                    })
                } else {
                    decode_image(&mut Cursor::new(&bytes), &limits, &cancel).map(|frame| {
                        assert!(frame.width() <= MAX_DIMENSION && frame.height() <= MAX_DIMENSION);
                    })
                };
                // Pixel decoding of WebP is disabled; success would claim unsupported support.
                if seed.format == "webp" {
                    assert!(verdict.is_err(), "{}: WebP mutation decoded", seed.name);
                }
                assert!(
                    !matches!(category(&verdict), "other" | "admission" | "cancelled"),
                    "{} iteration {iteration}: untyped failure {verdict:?}",
                    seed.name
                );
                assert_eq!(
                    resources.cpu_bytes_in_use(),
                    0,
                    "{} iteration {iteration}",
                    seed.name
                );
                assert_eq!(resources.active_decodes(), 0);
                executions += 1;
            }
        }
    }
    assert!(executions >= 20 * 2 * MUTATIONS_PER_SEED as u64 - 1);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(60),
        "mutation pass exceeded its time harness"
    );
}
