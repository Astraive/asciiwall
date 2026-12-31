//! PKG-007 evidence: staged hostile resource role matrix, worker failure injection,
//! aggregate budgets, and the guarantee that rejection happens before install.
#[path = "common/zipbuild.rs"]
mod zipbuild;

use std::collections::BTreeMap;
use std::io::Cursor;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use ascii_package::{
    AssetInventory, ContentKind, ExtractOptions, InProcessDecoder, InventoryEntry, IsolationState,
    MediaOrigin, RasterReport, ResourceErrorCode as C, ResourceLimits, ResourceOptions,
    ResourceWorker, ValidatedManifest, VideoReport, WorkerFailure, WorkerReply, WorkerRequest,
    extract_archive, validate_manifest, validate_resources, validate_staged_resources,
};
use image::ImageEncoder;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use zipbuild::{Rec, build};

const LICENSE: &[u8] = b"Original test fixture, CC0-1.0.\n";
const WEBM_HEAD: &[u8] = &[0x1A, 0x45, 0xDF, 0xA3, 0x9F, 0x42, 0x86, 0x81, 0x01];

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn png() -> Vec<u8> {
    let mut bytes = Vec::new();
    image::codecs::png::PngEncoder::new(&mut bytes)
        .write_image(
            &[10, 20, 30, 40, 50, 60],
            2,
            1,
            image::ColorType::Rgb8.into(),
        )
        .unwrap();
    bytes
}

fn jpeg() -> Vec<u8> {
    let mut bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 100)
        .encode(&[255, 0, 0, 0, 255, 0], 2, 1, image::ColorType::Rgb8.into())
        .unwrap();
    bytes
}

fn apng(frames: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, 4, 4);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_animated(frames, 0).unwrap();
        let mut writer = encoder.write_header().unwrap();
        writer.set_frame_delay(1, 10).unwrap();
        for _ in 0..frames {
            writer.write_image_data(&[9; 64]).unwrap();
        }
        writer.finish().unwrap();
    }
    bytes
}

fn stored(name: &str, data: &[u8]) -> Rec {
    let mut r = Rec::file(name, data);
    r.crc = crc(data);
    r
}

fn crc(bytes: &[u8]) -> u32 {
    crc32fast::hash(bytes)
}

/// Rewrites the declared IHDR dimensions and fixes the chunk CRC.
fn with_dimensions(png: &[u8], width: u32, height: u32) -> Vec<u8> {
    let mut out = png.to_vec();
    out[16..20].copy_from_slice(&width.to_be_bytes());
    out[20..24].copy_from_slice(&height.to_be_bytes());
    let checksum = crc(&out[12..29]);
    out[29..33].copy_from_slice(&checksum.to_be_bytes());
    out
}

fn clip(version: u16) -> Vec<u8> {
    const HEADER: usize = 64;
    const GLYPHS: usize = 6;
    const INDEX: usize = HEADER + GLYPHS;
    const PAYLOAD: usize = INDEX + 40;
    let mut b = vec![0_u8; PAYLOAD + 24];
    b[0..8].copy_from_slice(b"ASCIICL1");
    b[8..10].copy_from_slice(&version.to_le_bytes());
    b[12..16].copy_from_slice(&(HEADER as u32).to_le_bytes());
    b[16..20].copy_from_slice(&2_u32.to_le_bytes());
    b[20..24].copy_from_slice(&1_u32.to_le_bytes());
    b[24..28].copy_from_slice(&2_u32.to_le_bytes());
    b[28..32].copy_from_slice(&1_u32.to_le_bytes());
    b[32..36].copy_from_slice(&1_000_000_u32.to_le_bytes());
    b[36..44].copy_from_slice(&1_u64.to_le_bytes());
    b[44..52].copy_from_slice(&(HEADER as u64).to_le_bytes());
    b[52..60].copy_from_slice(&(INDEX as u64).to_le_bytes());
    b[HEADER..HEADER + GLYPHS].copy_from_slice(&[1, 0, b'A', 1, 0, b' ']);
    b[PAYLOAD..PAYLOAD + 4].copy_from_slice(&0_u32.to_le_bytes());
    b[PAYLOAD + 4..PAYLOAD + 8].copy_from_slice(&[255, 0, 0, 255]);
    b[PAYLOAD + 12..PAYLOAD + 16].copy_from_slice(&1_u32.to_le_bytes());
    b[PAYLOAD + 16..PAYLOAD + 20].copy_from_slice(&[0, 255, 0, 255]);
    b[PAYLOAD + 20..PAYLOAD + 24].copy_from_slice(&[255; 4]);
    b[INDEX..INDEX + 8].copy_from_slice(&(-10_i64).to_le_bytes());
    b[INDEX + 8..INDEX + 16].copy_from_slice(&10_000_u64.to_le_bytes());
    b[INDEX + 16..INDEX + 24].copy_from_slice(&(PAYLOAD as u64).to_le_bytes());
    b[INDEX + 24..INDEX + 28].copy_from_slice(&24_u32.to_le_bytes());
    b[INDEX + 28..INDEX + 32].copy_from_slice(&24_u32.to_le_bytes());
    let checksum = crc(&b[PAYLOAD..PAYLOAD + 24]);
    b[INDEX + 36..INDEX + 40].copy_from_slice(&checksum.to_le_bytes());
    b
}

/// Minimal structurally valid TrueType container (tables are mostly zero-filled).
fn ttf() -> Vec<u8> {
    let tags: [&[u8; 4]; 7] = [
        b"cmap", b"glyf", b"head", b"hhea", b"hmtx", b"loca", b"maxp",
    ];
    let lengths = [4_usize, 4, 54, 36, 4, 8, 6];
    let mut out = vec![0_u8; 12 + 16 * tags.len()];
    out[0..4].copy_from_slice(&[0, 1, 0, 0]);
    out[4..6].copy_from_slice(&(tags.len() as u16).to_be_bytes());
    let mut offset = out.len();
    let mut body = Vec::new();
    for (i, (tag, len)) in tags.iter().zip(lengths).enumerate() {
        let at = 12 + 16 * i;
        out[at..at + 4].copy_from_slice(*tag);
        out[at + 8..at + 12].copy_from_slice(&(offset as u32).to_be_bytes());
        out[at + 12..at + 16].copy_from_slice(&(len as u32).to_be_bytes());
        let mut table = vec![0_u8; len];
        if *tag == b"head" {
            table[12..16].copy_from_slice(&0x5F0F_3CF5_u32.to_be_bytes());
            table[18..20].copy_from_slice(&1000_u16.to_be_bytes());
        }
        if *tag == b"maxp" {
            table[4..6].copy_from_slice(&1_u16.to_be_bytes());
        }
        body.extend_from_slice(&table);
        offset += len;
    }
    out.extend_from_slice(&body);
    out
}

struct File {
    path: &'static str,
    media_type: &'static str,
    bytes: Vec<u8>,
}

fn file(path: &'static str, media_type: &'static str, bytes: Vec<u8>) -> File {
    File {
        path,
        media_type,
        bytes,
    }
}

struct Package {
    manifest: Vec<u8>,
    files: BTreeMap<String, Vec<u8>>,
}

/// `source` is `(kind, path)`; `extras` adds `preview`/`fallback`/`font` role paths.
fn package(source: (&str, &str), files: Vec<File>, extras: &[(&str, &str)]) -> Package {
    let mut all = files;
    all.push(file("licenses/example.txt", "text/plain", LICENSE.to_vec()));
    let mut manifest = json!({
        "format": "asciiwall", "format_version": "1.0", "id": "example.package",
        "version": "1.2.3", "name": "Example", "summary": "Test package",
        "authors": [{"name": "Fixture Author"}], "license": "CC0-1.0",
        "license_files": ["licenses/example.txt"],
        "engine": {"min_version": "1.0.0", "features_required": []},
        "source": {"kind": source.0, "path": source.1},
        "settings": {}, "capabilities": {"required": [], "optional": []}, "tags": [],
        "assets": all.iter().map(|f| json!({
            "path": f.path, "media_type": f.media_type, "sha256": sha256(&f.bytes),
            "size": f.bytes.len(), "license": "CC0-1.0"})).collect::<Vec<_>>(),
    });
    for (role, path) in extras {
        let value = if *role == "fallback" {
            json!({"kind": "image", "path": path})
        } else {
            json!({"path": path})
        };
        manifest[*role] = value;
    }
    Package {
        manifest: serde_json::to_vec(&manifest).unwrap(),
        files: all
            .into_iter()
            .map(|f| (f.path.to_owned(), f.bytes))
            .collect(),
    }
}

fn validated(package: &Package) -> ValidatedManifest {
    let inventory = AssetInventory {
        assets: package
            .files
            .iter()
            .map(|(p, b)| {
                (
                    p.clone(),
                    InventoryEntry {
                        size: b.len() as u64,
                        sha256: sha256(b),
                    },
                )
            })
            .collect(),
        ..AssetInventory::default()
    };
    validate_manifest(&package.manifest, &inventory).expect("metadata is valid")
}

fn with_options(f: impl FnOnce(&mut ResourceOptions)) -> ResourceOptions {
    let mut options = ResourceOptions::default();
    f(&mut options);
    options
}

fn decoder() -> Arc<dyn ResourceWorker> {
    Arc::new(InProcessDecoder::new())
}

/// Wraps a worker and attests confinement, standing in for the SEC-005 restricted runner.
struct Confined<W>(W, AtomicU32);

impl<W: ResourceWorker> ResourceWorker for Confined<W> {
    fn isolation(&self) -> IsolationState {
        IsolationState::Confined
    }
    fn validate(&self, request: &WorkerRequest) -> Result<WorkerReply, WorkerFailure> {
        self.1.fetch_add(1, Ordering::SeqCst);
        self.0.validate(request)
    }
}

fn confined() -> Arc<Confined<InProcessDecoder>> {
    Arc::new(Confined(InProcessDecoder::new(), AtomicU32::new(0)))
}

fn run_with(
    package: &Package,
    worker: &Arc<dyn ResourceWorker>,
    options: &ResourceOptions,
) -> Result<ascii_package::ValidatedResources, ascii_package::ResourceError> {
    validate_resources(
        validated(package),
        None,
        &package.files,
        worker,
        MediaOrigin::Trusted,
        options,
    )
}

fn run(
    package: &Package,
) -> Result<ascii_package::ValidatedResources, ascii_package::ResourceError> {
    run_with(package, &decoder(), &ResourceOptions::default())
}

fn image_package(bytes: Vec<u8>) -> Package {
    package(
        ("image", "assets/source.png"),
        vec![file("assets/source.png", "image/png", bytes)],
        &[],
    )
}

fn code(result: Result<ascii_package::ValidatedResources, ascii_package::ResourceError>) -> C {
    let error = result.expect_err("must reject before install");
    assert!(!error.location.contains("source"), "no path in locations");
    assert!(!error.message.contains("assets/"), "no path in messages");
    error.code
}

#[test]
fn valid_still_font_clip_and_text_validate_with_evidence() {
    let pkg = package(
        ("image", "assets/source.png"),
        vec![
            file("assets/source.png", "image/png", png()),
            file("assets/preview.jpg", "image/jpeg", jpeg()),
            file("assets/font.ttf", "font/ttf", ttf()),
            file(
                "assets/clip.ascii-clip",
                "application/vnd.asciiwall.ascii-clip",
                clip(1),
            ),
        ],
        &[
            ("preview", "assets/preview.jpg"),
            ("font", "assets/font.ttf"),
        ],
    );
    let result = run(&pkg).expect("valid package");
    assert_eq!(result.evidence.worker_calls, 4);
    assert_eq!(result.evidence.records.len(), 5);
    assert_eq!(result.evidence.isolation, IsolationState::ReducedIsolation);
    assert!(result.evidence.decoded_bytes > 0);
    assert_eq!(result.manifest.manifest().id, "example.package");
}

#[test]
fn hostile_resource_role_matrix_rejects_before_install() {
    // PNG-labelled executables and nested archives.
    for payload in [
        &b"MZ\x90\x00\x03"[..],
        b"\x7FELF\x02\x01",
        b"#!/bin/sh\n",
        b"PK\x03\x04\x14",
    ] {
        let c = code(run(&image_package(payload.to_vec())));
        assert!(
            matches!(c, C::ExecutableContent | C::NestedArchive),
            "{c:?}"
        );
    }
    // Text pretending to be an image.
    assert_eq!(
        code(run(&image_package(b"just text".to_vec()))),
        C::ContentMismatch
    );
    // Huge declared raster (400 megapixels) and a width*height u32 overflow.
    assert_eq!(
        code(run(&image_package(with_dimensions(&png(), 20_000, 20_000)))),
        C::ImageBudget
    );
    assert_eq!(
        code(run(&image_package(with_dimensions(
            &png(),
            u32::MAX,
            u32::MAX
        )))),
        C::ImageBudget
    );
    // Truncated PNG.
    let mut truncated = png();
    truncated.truncate(truncated.len() - 12);
    assert_eq!(code(run(&image_package(truncated))), C::ImageMalformed);
    // Malformed fonts.
    let font_pkg = |bytes: Vec<u8>| {
        package(
            ("image", "assets/source.png"),
            vec![
                file("assets/source.png", "image/png", png()),
                file("assets/f.ttf", "font/ttf", bytes),
            ],
            &[("font", "assets/f.ttf")],
        )
    };
    let mut bad_magic = ttf();
    let head = 12 + 16 * 7 + 4 + 4;
    bad_magic[head + 12] ^= 0xFF;
    let mut overlap = ttf();
    let second_offset = 12 + 16 + 8;
    overlap[second_offset..second_offset + 4].copy_from_slice(&(12 + 16 * 7_u32).to_be_bytes());
    let mut past_end = ttf();
    past_end[12 + 12..12 + 16].copy_from_slice(&u32::MAX.to_be_bytes());
    for bytes in [
        bad_magic,
        overlap,
        past_end,
        ttf()[..40].to_vec(),
        vec![0, 1, 0, 0, 0, 0],
    ] {
        assert_eq!(code(run(&font_pkg(bytes))), C::FontMalformed);
    }
    // Font over the encoded budget (manifest metadata already enforces the 16 MiB ceiling).
    let options = with_options(|o| o.limits.max_font_bytes = 100);
    assert_eq!(
        code(run_with(&font_pkg(ttf()), &decoder(), &options)),
        C::FontBudget
    );
    // Unsupported clip versions and a corrupt clip.
    let clip_pkg = |bytes: Vec<u8>| {
        package(
            ("ascii-clip", "assets/clip.ascii-clip"),
            vec![file(
                "assets/clip.ascii-clip",
                "application/vnd.asciiwall.ascii-clip",
                bytes,
            )],
            &[],
        )
    };
    assert!(run(&clip_pkg(clip(1))).is_ok());
    assert_eq!(code(run(&clip_pkg(clip(2)))), C::ClipInvalid);
    let mut corrupt = clip(1);
    let last = corrupt.len() - 1;
    corrupt[last] ^= 0xFF;
    assert_eq!(code(run(&clip_pkg(corrupt))), C::ClipInvalid);
    // A rendered video is not an editable ascii-clip, and vice versa.
    assert_eq!(code(run(&clip_pkg(WEBM_HEAD.to_vec()))), C::ContentMismatch);
    let video_pkg = |bytes: Vec<u8>, media: &'static str| {
        package(
            ("video", "assets/v.webm"),
            vec![file("assets/v.webm", media, bytes)],
            &[],
        )
    };
    assert_eq!(
        code(run(&video_pkg(clip(1), "video/webm"))),
        C::ContentMismatch
    );
    // Nested local and URL playlists labelled as video never reach a worker.
    for playlist in [
        &b"#EXTM3U\nhttp://169.254.169.254/latest\n"[..],
        b"#EXTM3U\nfile:///C:/Windows/win.ini\n",
        b"ffconcat version 1.0\nfile '../secret.mp4'\n",
    ] {
        let c = code(run(&video_pkg(playlist.to_vec(), "video/webm")));
        assert!(
            matches!(c, C::ContentMismatch | C::ExecutableContent),
            "{c:?}"
        );
    }
}

#[test]
fn animated_images_obey_static_roles_and_compositing_budgets() {
    let source = || file("assets/source.png", "image/png", png());
    let pkg = |animation: Vec<u8>, role: &'static str| {
        package(
            ("image", "assets/source.png"),
            vec![source(), file("assets/anim.png", "image/png", animation)],
            &[(role, "assets/anim.png")],
        )
    };
    for role in ["preview", "fallback"] {
        assert_eq!(
            code(run(&pkg(apng(3), role))),
            C::ImageAnimatedInStaticRole,
            "{role}"
        );
    }
    // The same APNG is fine as a source-role animation.
    let animated_source = package(
        ("image", "assets/source.png"),
        vec![file("assets/source.png", "image/png", apng(3))],
        &[],
    );
    let ok = run(&animated_source).expect("animated source allowed");
    let Some(WorkerReply::Raster(report)) = &ok.evidence.records[0].report else {
        panic!("raster report expected")
    };
    assert_eq!(report.frames, 3);
    // Compositing overflow: 3 frames * 4x4x4 bytes exceeds a 100 byte animation budget.
    let options = with_options(|o| o.limits.max_animation_bytes = 100);
    assert_eq!(
        code(run_with(&animated_source, &decoder(), &options)),
        C::ImageBudget
    );
    // Frame count and total duration budgets.
    let options = with_options(|o| o.limits.max_animation_frames = 2);
    assert_eq!(
        code(run_with(&animated_source, &decoder(), &options)),
        C::ImageBudget
    );
    let options = with_options(|o| o.limits.max_animation_duration = Duration::from_millis(100));
    assert_eq!(
        code(run_with(&animated_source, &decoder(), &options)),
        C::ImageBudget
    );
}

#[test]
fn untrusted_community_input_needs_proven_confinement() {
    let pkg = image_package(png());
    let reduced = decoder();
    let error = validate_resources(
        validated(&pkg),
        None,
        &pkg.files,
        &reduced,
        MediaOrigin::UntrustedCommunity,
        &ResourceOptions::default(),
    )
    .unwrap_err();
    assert_eq!(error.code, C::ConfinementUnavailable);
    let worker = confined();
    let dynamic: Arc<dyn ResourceWorker> = worker.clone();
    let ok = validate_resources(
        validated(&pkg),
        None,
        &pkg.files,
        &dynamic,
        MediaOrigin::UntrustedCommunity,
        &ResourceOptions::default(),
    )
    .unwrap();
    assert_eq!(ok.evidence.isolation, IsolationState::Confined);
    assert_eq!(ok.evidence.origin, MediaOrigin::UntrustedCommunity);
}

#[test]
fn required_video_codec_unavailable_is_an_incompatible_result_not_success() {
    let pkg = package(
        ("video", "assets/v.webm"),
        vec![file("assets/v.webm", "video/webm", WEBM_HEAD.to_vec())],
        &[],
    );
    assert_eq!(code(run(&pkg)), C::CodecUnavailable);
}

/// A scripted worker for failure injection and reply revalidation.
type Script = Box<dyn Fn(&WorkerRequest) -> Result<WorkerReply, WorkerFailure> + Send + Sync>;

struct Scripted(Script);

impl ResourceWorker for Scripted {
    fn isolation(&self) -> IsolationState {
        IsolationState::Confined
    }
    fn validate(&self, request: &WorkerRequest) -> Result<WorkerReply, WorkerFailure> {
        (self.0)(request)
    }
}

fn scripted(
    f: impl Fn(&WorkerRequest) -> Result<WorkerReply, WorkerFailure> + Send + Sync + 'static,
) -> Arc<dyn ResourceWorker> {
    Arc::new(Scripted(Box::new(f)))
}

fn raster(width: u32, height: u32, stride: u64, bpp: u8, buffer: u64) -> WorkerReply {
    WorkerReply::Raster(RasterReport {
        width,
        height,
        row_stride: stride,
        bytes_per_pixel: bpp,
        buffer_bytes: buffer,
        frames: 1,
        total_duration_ms: 0,
    })
}

#[test]
fn worker_crash_timeout_and_malformed_replies_fail_bounded_without_killing_the_controller() {
    let pkg = image_package(png());
    let panicking = scripted(|_| panic!("decoder crashed"));
    assert_eq!(
        code(run_with(&pkg, &panicking, &ResourceOptions::default())),
        C::WorkerCrashed
    );

    let hanging = scripted(|_| {
        std::thread::sleep(Duration::from_secs(5));
        Err(WorkerFailure::Unavailable)
    });
    let options = with_options(|o| o.per_resource_timeout = Duration::from_millis(50));
    let started = std::time::Instant::now();
    assert_eq!(code(run_with(&pkg, &hanging, &options)), C::WorkerTimedOut);
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "timeout is bounded"
    );

    // Malformed buffers: wrong shape, stride below row bytes, extent mismatch, overflow,
    // pixel budget, zero extent, wrong pixel format, wrong reply type.
    let cases: Vec<(WorkerReply, C)> = vec![
        (raster(2, 1, 5, 3, 5), C::WorkerMalformedReply),
        (raster(2, 1, 6, 3, 7), C::WorkerMalformedReply),
        (raster(0, 1, 6, 3, 6), C::WorkerMalformedReply),
        (raster(2, 1, 6, 5, 6), C::WorkerMalformedReply),
        (
            raster(u32::MAX, u32::MAX, u64::MAX, 4, u64::MAX),
            C::ImageBudget,
        ),
        (raster(9_000, 9_000, 36_000, 4, 324_000_000), C::ImageBudget),
        (raster(2, 1, u64::MAX, 3, 1), C::WorkerMalformedReply),
        (
            WorkerReply::Video(VideoReport {
                width: 1,
                height: 1,
                duration_ms: 1,
                external_references: 0,
            }),
            C::WorkerMalformedReply,
        ),
    ];
    for (reply, expected) in cases {
        let worker = scripted(move |_| Ok(reply.clone()));
        assert_eq!(
            code(run_with(&pkg, &worker, &ResourceOptions::default())),
            expected
        );
    }
    // After all of that the controller still validates a good package.
    assert!(run(&pkg).is_ok());
}

#[test]
fn nested_references_reported_by_a_video_worker_reject() {
    let pkg = package(
        ("video", "assets/v.webm"),
        vec![file("assets/v.webm", "video/webm", WEBM_HEAD.to_vec())],
        &[],
    );
    let good = scripted(|_| {
        Ok(WorkerReply::Video(VideoReport {
            width: 64,
            height: 36,
            duration_ms: 1000,
            external_references: 0,
        }))
    });
    assert!(run_with(&pkg, &good, &ResourceOptions::default()).is_ok());
    let nested = scripted(|_| {
        Ok(WorkerReply::Video(VideoReport {
            width: 64,
            height: 36,
            duration_ms: 1000,
            external_references: 1,
        }))
    });
    assert_eq!(
        code(run_with(&pkg, &nested, &ResourceOptions::default())),
        C::NestedReference
    );
    let refused = scripted(|_| {
        Err(WorkerFailure::Rejected(
            ascii_package::Rejection::NestedReference,
        ))
    });
    assert_eq!(
        code(run_with(&pkg, &refused, &ResourceOptions::default())),
        C::NestedReference
    );
}

#[test]
fn aggregate_budgets_and_cancellation_are_enforced() {
    let pkg = package(
        ("image", "assets/source.png"),
        vec![
            file("assets/source.png", "image/png", png()),
            file("assets/b.png", "image/png", png()),
        ],
        &[("fallback", "assets/b.png")],
    );
    let options = with_options(|o| {
        o.limits = ResourceLimits {
            aggregate_decoded_bytes: 8,
            ..ResourceLimits::default()
        }
    });
    assert_eq!(
        code(run_with(&pkg, &decoder(), &options)),
        C::AggregateBudget
    );
    let options = with_options(|o| o.limits.aggregate_input_bytes = 10);
    assert_eq!(
        code(run_with(&pkg, &decoder(), &options)),
        C::AggregateBudget
    );
    let options = ResourceOptions::default();
    options.cancel.cancel();
    assert_eq!(code(run_with(&pkg, &decoder(), &options)), C::Cancelled);
}

#[test]
fn controller_makes_no_decoder_calls_for_pre_worker_rejections() {
    let calls = Arc::new(AtomicU32::new(0));
    let counter = Arc::clone(&calls);
    let worker = scripted(move |_| {
        counter.fetch_add(1, Ordering::SeqCst);
        Err(WorkerFailure::Unavailable)
    });
    for payload in [&b"MZ\x90\x00"[..], b"PK\x03\x04", b"not an image", b""] {
        let result = run_with(
            &image_package(payload.to_vec()),
            &worker,
            &ResourceOptions::default(),
        );
        assert!(result.is_err());
    }
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "no parser ran for pre-worker rejections"
    );
    // Valid input reaches the worker exactly once per binary asset and never on text.
    let counted = Arc::clone(&calls);
    let counting = scripted(move |request| {
        counted.fetch_add(1, Ordering::SeqCst);
        assert_ne!(request.kind, ContentKind::Text);
        Ok(raster(2, 1, 6, 3, 6))
    });
    run_with(
        &image_package(png()),
        &counting,
        &ResourceOptions::default(),
    )
    .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn rejected_staged_import_discards_staging_and_leaves_the_library_unchanged() {
    let library = std::env::temp_dir().join(format!("asciiwall-pkg007-{}", std::process::id()));
    std::fs::create_dir_all(&library).unwrap();
    let mut broken = png();
    broken.truncate(broken.len() - 12);
    let pkg = image_package(broken);
    let manifest_bytes =
        serde_json::to_vec(&serde_json::from_slice::<Value>(&pkg.manifest).unwrap()).unwrap();
    let mut recs = vec![stored("manifest.json", &manifest_bytes)];
    for (path, bytes) in &pkg.files {
        recs.push(stored(path, bytes));
    }
    let staged = extract_archive(
        &mut Cursor::new(build(&recs)),
        &library,
        &ExtractOptions::default(),
    )
    .unwrap();
    let id = staged.staging_id().to_owned();
    let present = |id: &str| {
        std::fs::read_dir(library.join(".staging"))
            .map(|dir| {
                dir.filter_map(Result::ok)
                    .any(|e| e.file_name().to_string_lossy().contains(id))
            })
            .unwrap_or(false)
    };
    assert!(present(&id), "staging exists before validation");
    let error = validate_staged_resources(
        staged,
        validated(&pkg),
        None,
        &decoder(),
        MediaOrigin::Trusted,
        &ResourceOptions::default(),
    )
    .unwrap_err();
    assert_eq!(error.code, C::ImageMalformed);
    assert!(!present(&id), "staging removed after rejection");

    // And a good package returns the staged handle for the commit step.
    let good = image_package(png());
    let mut recs = vec![stored("manifest.json", &good.manifest)];
    for (path, bytes) in &good.files {
        recs.push(stored(path, bytes));
    }
    let staged = extract_archive(
        &mut Cursor::new(build(&recs)),
        &library,
        &ExtractOptions::default(),
    )
    .unwrap();
    let (staged, resources) = validate_staged_resources(
        staged,
        validated(&good),
        None,
        &decoder(),
        MediaOrigin::Trusted,
        &ResourceOptions::default(),
    )
    .unwrap();
    assert_eq!(resources.evidence.worker_calls, 1);
    staged.discard().unwrap();
    std::fs::remove_dir_all(&library).ok();
}

// ---------------------------------------------------------------------------------------------
// Restricted worker process (`ProcessResourceWorker` + `ascii-resource-worker`)
// ---------------------------------------------------------------------------------------------

mod process_worker {
    use super::*;
    use ascii_media::{CheckOutcome, ConfinementCheck, ConfinementEvidence};
    use ascii_package::worker_protocol::encode_request_header;
    use ascii_package::{
        CancelToken, ProcessResourceWorker, ProcessWorkerConfig, Rejection, ResourceRole, RunError,
        WorkerSandbox,
    };
    use std::time::Instant;

    fn worker_config() -> ProcessWorkerConfig {
        ProcessWorkerConfig::new(env!("CARGO_BIN_EXE_ascii-resource-worker"))
    }

    fn probe_config() -> ProcessWorkerConfig {
        ProcessWorkerConfig::new(env!("CARGO_BIN_EXE_ascii-resource-worker-probe"))
    }

    fn request(kind: ContentKind, roles: Vec<ResourceRole>, bytes: Vec<u8>) -> WorkerRequest {
        WorkerRequest {
            label: "$.assets[0]".into(),
            kind,
            roles,
            bytes,
            limits: ResourceLimits::default(),
            cancel: CancelToken::new(),
        }
    }

    fn all_contained() -> ConfinementEvidence {
        ConfinementCheck::ALL
            .into_iter()
            .fold(ConfinementEvidence::not_run(), |evidence, check| {
                evidence.with(check, CheckOutcome::Contained)
            })
    }

    /// The real worker executable decodes in its own process and returns typed reports the
    /// orchestrator re-validates; hostile inputs come back as typed rejections.
    #[test]
    fn the_worker_process_decodes_stills_fonts_and_clips_out_of_process() {
        for sandbox in [
            WorkerSandbox::platform_default(),
            WorkerSandbox::ChildProcess,
        ] {
            let worker = ProcessResourceWorker::new(ProcessWorkerConfig {
                sandbox,
                ..worker_config()
            });
            let still = worker
                .validate(&request(
                    ContentKind::Png,
                    vec![ResourceRole::Source],
                    png(),
                ))
                .unwrap_or_else(|failure| panic!("{sandbox:?}: {failure:?}"));
            assert!(
                matches!(
                    still,
                    WorkerReply::Raster(RasterReport {
                        width: 2,
                        height: 1,
                        frames: 1,
                        ..
                    })
                ),
                "{still:?}"
            );
            let animated = worker
                .validate(&request(
                    ContentKind::Png,
                    vec![ResourceRole::Source],
                    apng(3),
                ))
                .unwrap();
            assert!(matches!(
                animated,
                WorkerReply::Raster(RasterReport { frames: 3, .. })
            ));
            assert_eq!(
                worker.validate(&request(
                    ContentKind::Png,
                    vec![ResourceRole::Preview],
                    apng(3)
                )),
                Err(WorkerFailure::Rejected(Rejection::Animated))
            );
            assert!(matches!(
                worker.validate(&request(ContentKind::Ttf, vec![ResourceRole::Font], ttf())),
                Ok(WorkerReply::Font(_))
            ));
            assert!(matches!(
                worker.validate(&request(
                    ContentKind::AsciiClip,
                    vec![ResourceRole::Source],
                    clip(1)
                )),
                Ok(WorkerReply::Clip(_))
            ));
            assert_eq!(
                worker.validate(&request(
                    ContentKind::Ttf,
                    vec![ResourceRole::Font],
                    b"junk".to_vec()
                )),
                Err(WorkerFailure::Rejected(Rejection::Malformed))
            );
            assert_eq!(
                worker.validate(&request(
                    ContentKind::Png,
                    vec![ResourceRole::Source],
                    with_dimensions(&png(), 65_535, 65_535)
                )),
                Err(WorkerFailure::Rejected(Rejection::BudgetExceeded))
            );
            // WebM needs the FFmpeg worker: reported unavailable, never "validated".
            assert_eq!(
                worker.validate(&request(
                    ContentKind::WebM,
                    vec![ResourceRole::Source],
                    WEBM_HEAD.to_vec()
                )),
                Err(WorkerFailure::Unavailable)
            );
        }
    }

    /// The whole PKG-007 orchestration runs unchanged on top of the process worker.
    #[test]
    fn validate_resources_runs_end_to_end_through_the_worker_process() {
        let pkg = package(
            ("image", "assets/source.png"),
            vec![
                file("assets/source.png", "image/png", png()),
                file("assets/preview.jpg", "image/jpeg", jpeg()),
                file("assets/font.ttf", "font/ttf", ttf()),
            ],
            &[
                ("preview", "assets/preview.jpg"),
                ("font", "assets/font.ttf"),
            ],
        );
        let worker: Arc<dyn ResourceWorker> = Arc::new(ProcessResourceWorker::new(worker_config()));
        let result = run_with(&pkg, &worker, &ResourceOptions::default()).expect("valid package");
        assert_eq!(result.evidence.worker_calls, 3);
        assert_eq!(result.evidence.isolation, IsolationState::ReducedIsolation);

        // Hostile content still rejects before install, now from the worker process.
        let hostile = image_package(with_dimensions(&png(), 60_000, 60_000));
        assert_eq!(
            code(run_with(&hostile, &worker, &ResourceOptions::default())),
            C::ImageBudget
        );
    }

    /// Isolation follows recorded evidence for the sandbox, never the launch alone, and an
    /// unproven worker keeps untrusted community input refused before any process starts.
    #[test]
    fn isolation_comes_from_recorded_evidence_and_gates_community_input() {
        let unproven = ProcessResourceWorker::new(worker_config());
        assert_eq!(unproven.isolation(), IsolationState::ReducedIsolation);
        let proven = ProcessResourceWorker::new(ProcessWorkerConfig {
            sandbox: WorkerSandbox::AppContainer,
            evidence: all_contained(),
            ..worker_config()
        });
        let expected = if cfg!(windows) {
            IsolationState::Confined
        } else {
            IsolationState::ReducedIsolation
        };
        assert_eq!(proven.isolation(), expected);
        let plain = ProcessResourceWorker::new(ProcessWorkerConfig {
            sandbox: WorkerSandbox::ChildProcess,
            evidence: all_contained(),
            ..worker_config()
        });
        assert_eq!(plain.isolation(), IsolationState::ReducedIsolation);
        let escaped = ProcessResourceWorker::new(ProcessWorkerConfig {
            evidence: all_contained().with(ConfinementCheck::NetworkConnect, CheckOutcome::Escaped),
            ..worker_config()
        });
        assert_eq!(escaped.isolation(), IsolationState::TrustedInputOnly);

        let pkg = image_package(png());
        let worker: Arc<dyn ResourceWorker> = Arc::new(unproven);
        let error = validate_resources(
            validated(&pkg),
            None,
            &pkg.files,
            &worker,
            MediaOrigin::UntrustedCommunity,
            &ResourceOptions::default(),
        )
        .unwrap_err();
        assert_eq!(error.code, C::ConfinementUnavailable);
    }

    fn fault(
        payload: &str,
        config: ProcessWorkerConfig,
    ) -> (Result<WorkerReply, WorkerFailure>, Duration) {
        let worker = ProcessResourceWorker::new(config);
        let started = Instant::now();
        let reply = worker.validate(&request(
            ContentKind::Png,
            vec![ResourceRole::Source],
            payload.as_bytes().to_vec(),
        ));
        (reply, started.elapsed())
    }

    /// Crash, hang, CPU burn, garbage and floods in the worker process become bounded typed
    /// failures in the controller, which keeps running.
    #[test]
    fn worker_process_faults_are_bounded_typed_failures() {
        let (reply, _) = fault("crash", probe_config());
        assert_eq!(reply, Err(WorkerFailure::Crashed));

        let (reply, elapsed) = fault(
            "hang",
            ProcessWorkerConfig {
                wall_timeout: Duration::from_millis(500),
                ..probe_config()
            },
        );
        assert_eq!(reply, Err(WorkerFailure::TimedOut));
        assert!(elapsed < Duration::from_secs(10), "{elapsed:?}");

        // The job's CPU-time limit terminates a spinning worker well before the wall clock.
        let (reply, elapsed) = fault(
            "spin",
            ProcessWorkerConfig {
                cpu_time_limit: Duration::from_millis(500),
                wall_timeout: Duration::from_secs(60),
                ..probe_config()
            },
        );
        if cfg!(windows) {
            assert_eq!(reply, Err(WorkerFailure::Crashed));
            assert!(elapsed < Duration::from_secs(30), "{elapsed:?}");
        }

        let (reply, _) = fault("garbage", probe_config());
        assert_eq!(reply, Err(WorkerFailure::MalformedReply));
        let (reply, _) = fault("flood", probe_config());
        assert_eq!(reply, Err(WorkerFailure::MalformedReply));

        // Through the orchestrator a failed worker process is the existing bounded error:
        // the probe treats a real PNG payload as an unknown mode and exits 64 with no reply.
        let pkg = image_package(png());
        let worker: Arc<dyn ResourceWorker> = Arc::new(ProcessResourceWorker::new(probe_config()));
        assert_eq!(
            code(run_with(&pkg, &worker, &ResourceOptions::default())),
            C::WorkerCrashed
        );

        // A missing executable is "unavailable", not a crash.
        let missing = ProcessResourceWorker::new(ProcessWorkerConfig::new("Z:/no/such/worker.exe"));
        assert_eq!(
            missing.validate(&request(
                ContentKind::Png,
                vec![ResourceRole::Source],
                png()
            )),
            Err(WorkerFailure::Unavailable)
        );
    }

    #[cfg(windows)]
    #[test]
    fn invalid_worker_executable_reports_native_launch_failure() {
        let worker = ProcessResourceWorker::new(ProcessWorkerConfig {
            sandbox: WorkerSandbox::ChildProcess,
            ..ProcessWorkerConfig::new(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))
        });
        let result = worker.run(&[], &CancelToken::new());
        assert!(
            matches!(
                result,
                Err(RunError::WindowsLaunch {
                    operation: "CreateProcessW",
                    code,
                }) if code != 0
            ),
            "expected an error from CreateProcessW, got {result:?}"
        );
        assert_eq!(
            worker.validate(&request(
                ContentKind::Png,
                vec![ResourceRole::Source],
                png()
            )),
            Err(WorkerFailure::Unavailable)
        );
    }

    /// Cancelling the request terminates a running worker promptly.
    #[test]
    fn cancelling_a_request_terminates_the_worker() {
        let worker = ProcessResourceWorker::new(ProcessWorkerConfig {
            wall_timeout: Duration::from_secs(60),
            ..probe_config()
        });
        let cancel = CancelToken::new();
        let trigger = cancel.clone();
        let canceller = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            trigger.cancel();
        });
        let mut hang = request(
            ContentKind::Png,
            vec![ResourceRole::Source],
            b"hang".to_vec(),
        );
        hang.cancel = cancel.clone();
        let header = encode_request_header(&hang).unwrap();
        let started = Instant::now();
        let result = worker.run(&[&header, &hang.bytes], &cancel);
        canceller.join().unwrap();
        assert_eq!(result, Err(RunError::Cancelled));
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    /// Native SEC-002-style denial evidence observed from inside the worker sandbox, through
    /// the exact launcher the resource worker uses. Only self-owned resources are touched.
    #[cfg(windows)]
    #[test]
    fn app_container_worker_denies_files_children_and_memory_overcommit() {
        let dir = std::env::temp_dir().join(format!(
            "asciiwall-pkg007-probe-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let sentinel = dir.join("sentinel.png");
        std::fs::write(&sentinel, b"self-owned sentinel").unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let memory_limit: u64 = 256 * 1024 * 1024;
        let worker = ProcessResourceWorker::new(ProcessWorkerConfig {
            sandbox: WorkerSandbox::AppContainer,
            memory_limit_bytes: memory_limit,
            wall_timeout: Duration::from_secs(60),
            ..probe_config()
        });
        let payload = format!("probe\n{}\n{port}\n{memory_limit}\n", sentinel.display());
        let probe = request(
            ContentKind::Png,
            vec![ResourceRole::Source],
            payload.into_bytes(),
        );
        let header = encode_request_header(&probe).unwrap();
        let output = worker
            .run(&[&header, &probe.bytes], &CancelToken::new())
            .expect("the restricted probe ran");
        let report = String::from_utf8(output.stdout).unwrap();
        println!(
            "PKG-007 AppContainer probe (exit {:#x}):\n{report}",
            output.exit_code
        );
        let outcome = |check: &str| -> CheckOutcome {
            let line = report
                .lines()
                .find_map(|line| line.strip_prefix(&format!("{check}=")))
                .unwrap_or_else(|| panic!("{check} missing from {report}"));
            match line {
                "contained" => CheckOutcome::Contained,
                "escaped" => CheckOutcome::Escaped,
                other => {
                    assert!(other.starts_with("inconclusive"), "{other}");
                    CheckOutcome::Inconclusive
                }
            }
        };
        let evidence = [
            (ConfinementCheck::UnrelatedFileRead, "unrelated_file_read"),
            (ConfinementCheck::UnrelatedFileWrite, "unrelated_file_write"),
            (ConfinementCheck::NestedMediaIo, "nested_media_io"),
            (
                ConfinementCheck::ChildProcessCreation,
                "child_process_creation",
            ),
            (ConfinementCheck::NetworkConnect, "network_connect"),
            (ConfinementCheck::DnsResolution, "dns_resolution"),
            (ConfinementCheck::MemoryExhaustion, "memory_exhaustion"),
        ]
        .into_iter()
        .fold(ConfinementEvidence::not_run(), |evidence, (check, id)| {
            evidence.with(check, outcome(id))
        });
        for check in [
            ConfinementCheck::UnrelatedFileRead,
            ConfinementCheck::UnrelatedFileWrite,
            ConfinementCheck::NestedMediaIo,
            ConfinementCheck::ChildProcessCreation,
            ConfinementCheck::MemoryExhaustion,
        ] {
            assert_eq!(
                evidence.outcome(check),
                CheckOutcome::Contained,
                "{}",
                check.id()
            );
        }
        for check in [
            ConfinementCheck::NetworkConnect,
            ConfinementCheck::DnsResolution,
        ] {
            assert_ne!(
                evidence.outcome(check),
                CheckOutcome::Escaped,
                "{}",
                check.id()
            );
        }
        assert!(
            !dir.join("sentinel.png.written").exists(),
            "the denied write left nothing behind"
        );
        assert_eq!(std::fs::read(&sentinel).unwrap(), b"self-owned sentinel");
        // Not every check is proven (CPU, inherited handles, and network on this host), so
        // the evidence never upgrades to confined by itself.
        assert_ne!(evidence.isolation_state(), IsolationState::Confined);
        drop(listener);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
