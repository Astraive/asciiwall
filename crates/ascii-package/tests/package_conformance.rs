//! PKG-012: package-format conformance matrix for the draft v1 freeze gate.
//!
//! Builds an original, licensed, complete positive package for each of the five source kinds
//! (scene, image, video, ascii-clip, rendered-video) and one hostile archive per published
//! negative row of `docs/package/examples-and-test-vectors.md`. Every archive goes through the
//! real importer (`import_archive_detailed`). Positive archives must install and re-verify;
//! each negative archive must be rejected with the expected typed code at the expected stage
//! (the last import phase reached before the rejection) and must leave the library and its
//! neighbours byte-for-byte unchanged.
//!
//! The expectations live in `tests/fixtures/conformance/matrix.json`; this test compares them
//! with the actual outcomes and can emit the actual evidence (see below). Scope limits, stated
//! so they are never misread as more than they are:
//! - This is the portable, in-process importer/packer. Native decoders, restricted worker
//!   processes and other operating systems are not exercised; the evidence records the OS the
//!   run executed on.
//! - The video and rendered-video packages use a scripted stand-in worker because no native
//!   video decoder exists yet; their positive result proves manifest/role/size handling only.
//!
//! Run: `cargo test -p ascii-package --test package_conformance -- --nocapture`.
//! Set `ASCIIWALL_CONFORMANCE_EVIDENCE=<file>` to write the actual evidence JSON.

#[path = "common/zipbuild.rs"]
mod zipbuild;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use ascii_config::Registry;
use ascii_core::Budget;
use ascii_package::{
    CancelToken, Capability, CodecKind, DeviceBudgets, ExtractLimits, FaultAction, FormatSupport,
    HostProfile, ImportDisposition, ImportOptions, ImportPhase, IsolationState, LibraryRoot,
    Manifest, PackOptions, PackageSource, Redistribution, ResourceWorker, SceneFeedReason,
    SceneFeedState, SceneFeedStatus, SceneFeeds, ScenePolicy, SceneResourceInputs,
    SceneResourceLimits, SceneSemanticError, SemVer, SourceFile, VideoReport, WorkerFailure,
    WorkerReply, WorkerRequest, import_archive_detailed, pack, validate_scene,
    validate_scene_semantics, verify_installed,
};
use image::ImageEncoder;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use zipbuild::{Rec, build};

const MATRIX: &str = include_str!("fixtures/conformance/matrix.json");
const SCENE: &[u8] = include_bytes!("fixtures/scene.json");
const MANIFEST: &str = include_str!("fixtures/manifest.json");
const LICENSE: &[u8] = include_bytes!("fixtures/conformance/example-license.txt");
const DOCS: &str = include_str!("../../../docs/package/examples-and-test-vectors.md");
const WEBM_HEAD: &[u8] = &[0x1A, 0x45, 0xDF, 0xA3, 0x9F, 0x42, 0x86, 0x81, 0x01];

/// Exact values published in the documentation example.
const DOC_SCENE_SHA: &str = "b4a12184e6f52544f13d48abe6cce3347b35f027375fa24a6856e0c0196937d3";
const DOC_LICENSE_SHA: &str = "6e208bde6c3e22e5a8c82e8336cf6a1ceec4aa081d673180db38e309efd0104b";

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn stored(name: &str, data: &[u8]) -> Rec {
    let mut r = Rec::file(name, data);
    r.crc = crc32fast::hash(data);
    r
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

/// Rewrites the declared IHDR dimensions and fixes the chunk CRC.
fn with_dimensions(png: &[u8], width: u32, height: u32) -> Vec<u8> {
    let mut out = png.to_vec();
    out[16..20].copy_from_slice(&width.to_be_bytes());
    out[20..24].copy_from_slice(&height.to_be_bytes());
    let checksum = crc32fast::hash(&out[12..29]);
    out[29..33].copy_from_slice(&checksum.to_be_bytes());
    out
}

/// Minimal valid one-frame ASCIICL1 clip: 2x1 cells, two glyphs, one indexed frame.
fn clip() -> Vec<u8> {
    const HEADER: usize = 64;
    const GLYPHS: usize = 6;
    const INDEX: usize = HEADER + GLYPHS;
    const PAYLOAD: usize = INDEX + 40;
    let mut b = vec![0_u8; PAYLOAD + 24];
    b[0..8].copy_from_slice(b"ASCIICL1");
    b[8..10].copy_from_slice(&1_u16.to_le_bytes());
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
    let checksum = crc32fast::hash(&b[PAYLOAD..PAYLOAD + 24]);
    b[INDEX + 36..INDEX + 40].copy_from_slice(&checksum.to_le_bytes());
    b
}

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

/// Stand-in for the future native video demuxer: accepts a bounded 64x36 one-second video.
fn video_worker(external_references: u32) -> Arc<dyn ResourceWorker> {
    Arc::new(Scripted(Box::new(move |_| {
        Ok(WorkerReply::Video(VideoReport {
            width: 64,
            height: 36,
            duration_ms: 1000,
            external_references,
        }))
    })))
}

/// A package under construction: manifest value plus payload files (path, media type, bytes).
#[derive(Clone)]
struct Pkg {
    manifest: Value,
    files: Vec<(String, String, Vec<u8>)>,
}

impl Pkg {
    /// The documentation scene package, byte-exact.
    fn scene() -> Self {
        Self {
            manifest: serde_json::from_str(MANIFEST).unwrap(),
            files: vec![
                (
                    "scene.json".into(),
                    "application/json".into(),
                    SCENE.to_vec(),
                ),
                (
                    "licenses/example.txt".into(),
                    "text/plain".into(),
                    LICENSE.to_vec(),
                ),
            ],
        }
    }

    /// A minimal original package of another source kind with a single source file.
    fn of_kind(kind: &str, path: &str, media: &str, bytes: Vec<u8>) -> Self {
        let mut manifest: Value = serde_json::from_str(MANIFEST).unwrap();
        manifest["id"] = json!(format!("org.asciiwall.conformance.{kind}"));
        manifest["name"] = json!(format!("Conformance fixture ({kind})"));
        manifest["summary"] = json!("Original conformance fixture; not a published wallpaper.");
        manifest["source"] = json!({"kind": kind, "path": path});
        manifest["engine"]["features_required"] = json!([]);
        manifest["settings"] = json!({});
        manifest["capabilities"] = json!({"required": [], "optional": []});
        Self {
            manifest,
            files: vec![
                (path.into(), media.into(), bytes),
                (
                    "licenses/example.txt".into(),
                    "text/plain".into(),
                    LICENSE.to_vec(),
                ),
            ],
        }
    }

    fn scene_json(mut self, edit: impl FnOnce(&mut Value)) -> Self {
        let mut scene: Value = serde_json::from_slice(SCENE).unwrap();
        edit(&mut scene);
        self.files[0].2 = serde_json::to_vec_pretty(&scene).unwrap();
        self
    }

    fn manifest_edit(mut self, edit: impl FnOnce(&mut Value)) -> Self {
        edit(&mut self.manifest);
        self
    }

    /// Recomputes the asset inventory from the actual file bytes (like a packer).
    fn inventory(&mut self) {
        self.manifest["assets"] = Value::Array(
            self.files
                .iter()
                .map(|(path, media, bytes)| {
                    json!({"path": path, "media_type": media, "sha256": sha256(bytes),
                           "size": bytes.len(), "license": "CC0-1.0"})
                })
                .collect(),
        );
    }

    /// Archive whose inventory is recomputed unconditionally.
    fn archive_recomputed(&self) -> Vec<u8> {
        let mut honest = self.clone();
        honest.inventory();
        self.archive_with(&honest.manifest, &[])
    }

    fn archive_with(&self, manifest: &Value, extra: &[Rec]) -> Vec<u8> {
        let mut recs = vec![stored(
            "manifest.json",
            &serde_json::to_vec(manifest).unwrap(),
        )];
        for (path, _, bytes) in &self.files {
            recs.push(stored(path, bytes));
        }
        recs.extend_from_slice(extra);
        build(&recs)
    }
}

/// One expected-versus-actual import result.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Outcome {
    /// `installed`, `deduplicated`, or `rejected`.
    result: String,
    /// Last import phase reached (the stage a rejection happened in), or `none`.
    stage: String,
    /// Typed error code (`import.*`) for a rejection, empty otherwise.
    code: String,
    /// Bounded sub-code or location reported with the error.
    location: String,
    /// Compatibility activation (`live`, `blocked`, ...) when a host profile was supplied.
    activation: String,
}

struct Sandbox {
    base: PathBuf,
}

impl Sandbox {
    fn new(id: &str) -> Self {
        let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("pkg012-{id}"));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("lib").join("installed")).unwrap();
        fs::write(
            base.join("lib").join("installed").join("pkg.bin"),
            b"installed-state",
        )
        .unwrap();
        fs::create_dir_all(base.join("outside")).unwrap();
        fs::write(base.join("outside").join("keep.txt"), b"neighbour").unwrap();
        Self { base }
    }

    fn lib(&self) -> PathBuf {
        self.base.join("lib")
    }

    /// Every regular file under the sandbox with its digest; directories are not listed.
    fn snapshot(&self) -> BTreeMap<String, String> {
        fn walk(dir: &Path, root: &Path, out: &mut BTreeMap<String, String>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(&path, root, out);
                } else {
                    let rel = path
                        .strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/");
                    out.insert(rel, sha256(&fs::read(&path).unwrap()));
                }
            }
        }
        let mut out = BTreeMap::new();
        walk(&self.base, &self.base, &mut out);
        out
    }

    /// Names directly under a library subdirectory (empty when it does not exist).
    fn children(&self, sub: &str) -> Vec<String> {
        fs::read_dir(self.lib().join(sub))
            .map(|rd| {
                rd.map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

fn import_with(sandbox: &Sandbox, bytes: &[u8], mut options: ImportOptions) -> Outcome {
    let phases = Arc::new(Mutex::new(Vec::<&'static str>::new()));
    let seen = Arc::clone(&phases);
    options.hook = Some(Arc::new(move |phase: ImportPhase| {
        seen.lock().unwrap().push(phase.as_str());
        FaultAction::Continue
    }));
    let root = LibraryRoot::open(sandbox.lib()).unwrap();
    let result = import_archive_detailed(
        &mut Cursor::new(bytes.to_vec()),
        &root,
        &CancelToken::new(),
        &options,
    );
    let stage = phases
        .lock()
        .unwrap()
        .last()
        .copied()
        .unwrap_or("none")
        .to_owned();
    match result {
        Ok(outcome) => Outcome {
            result: match outcome.disposition {
                ImportDisposition::Installed => "installed",
                ImportDisposition::Deduplicated => "deduplicated",
            }
            .into(),
            stage,
            code: String::new(),
            location: String::new(),
            activation: outcome.receipt.metadata.compatibility.activation,
        },
        Err(error) => Outcome {
            result: "rejected".into(),
            stage,
            code: error.code.as_str().into(),
            location: error.location,
            activation: String::new(),
        },
    }
}

fn import(sandbox: &Sandbox, bytes: &[u8]) -> Outcome {
    import_with(sandbox, bytes, ImportOptions::default())
}

fn docs_rows() -> Vec<String> {
    let table = DOCS
        .split("## Negative conformance cases")
        .nth(1)
        .and_then(|rest| rest.split("## What was verified").next())
        .expect("negative table present");
    table
        .lines()
        .filter(|l| l.starts_with("| ") && !l.starts_with("| Case") && !l.starts_with("|---"))
        .map(|l| l.split('|').nth(1).unwrap().trim().to_owned())
        .collect()
}

struct Case {
    id: &'static str,
    row: &'static str,
    mutation: &'static str,
    bytes: Vec<u8>,
    options: ImportOptions,
}

fn case(id: &'static str, row: &'static str, mutation: &'static str, bytes: Vec<u8>) -> Case {
    Case {
        id,
        row,
        mutation,
        bytes,
        options: ImportOptions::default(),
    }
}

/// A valid scene package plus one extra archive record.
fn scene_plus(extra: Rec) -> Vec<u8> {
    let pkg = Pkg::scene();
    pkg.archive_with(&pkg.manifest, &[extra])
}

fn deflated(name: &str, data: &[u8]) -> Rec {
    use flate2::{Compression, write::DeflateEncoder};
    use std::io::Write;
    let mut enc = DeflateEncoder::new(Vec::new(), Compression::best());
    enc.write_all(data).unwrap();
    let packed = enc.finish().unwrap();
    let mut r = Rec::file(name, &packed);
    r.method = 8;
    r.declared_usize = Some(data.len() as u32);
    r.crc = crc32fast::hash(data);
    r
}

fn negative_cases() -> Vec<Case> {
    let scene = Pkg::scene();
    let mut cases = Vec::new();

    cases.push(case(
        "traversal",
        "Traversal",
        "extra entry `../outside.txt`",
        scene_plus(stored("../outside.txt", b"x")),
    ));
    cases.push(case(
        "absolute",
        "Absolute path",
        "extra entry `/tmp/owned`",
        scene_plus(stored("/tmp/owned", b"x")),
    ));
    cases.push(case(
        "windows-drive",
        "Windows path",
        "extra entry `c:/users/file`",
        scene_plus(stored("c:/users/file", b"x")),
    ));
    cases.push(case(
        "windows-backslash",
        "Windows path",
        "extra entry `assets\\x.png`",
        scene_plus(stored("assets\\x.png", b"x")),
    ));
    cases.push(case(
        "reserved-name",
        "Reserved name",
        "extra entry `assets/con.png`",
        scene_plus(stored("assets/con.png", b"x")),
    ));
    cases.push(case(
        "stream-name",
        "Stream name",
        "extra entry `assets/art.png:payload`",
        scene_plus(stored("assets/art.png:payload", b"x")),
    ));
    cases.push(case(
        "collision-duplicate",
        "Name collision",
        "two entries `assets/a.png`",
        {
            let pkg = Pkg::scene();
            pkg.archive_with(
                &pkg.manifest,
                &[stored("assets/a.png", b"x"), stored("assets/a.png", b"y")],
            )
        },
    ));
    cases.push(case(
        "collision-case",
        "Name collision",
        "`assets/a.png` and `assets/A.png`",
        {
            let pkg = Pkg::scene();
            pkg.archive_with(
                &pkg.manifest,
                &[stored("assets/a.png", b"x"), stored("assets/A.png", b"y")],
            )
        },
    ));
    cases.push(case("symlink", "Link", "entry with symlink mode", {
        let mut link = stored("assets/link", b"target");
        link.made_by = (3 << 8) | 20;
        link.external_attr = 0o120_777 << 16;
        scene_plus(link)
    }));
    cases.push(case(
        "undeclared-executable",
        "Undeclared entry",
        "extra `assets/tool.exe` not in the inventory",
        scene_plus(stored("assets/tool.exe", b"MZ\x90\x00")),
    ));
    cases.push(case(
        "undeclared-hidden",
        "Undeclared entry",
        "extra hidden `assets/.hidden` not in the inventory",
        scene_plus(stored("assets/.hidden", b"x")),
    ));
    cases.push(case(
        "two-manifests",
        "Manifest ambiguity",
        "two `manifest.json` entries",
        scene_plus(stored("manifest.json", b"{}")),
    ));
    cases.push(case(
        "duplicate-json-key",
        "Manifest ambiguity",
        "duplicate `name` key in manifest.json",
        {
            let text = MANIFEST.replacen("\"name\":", "\"name\": \"dup\",\n  \"name\":", 1);
            assert_ne!(text, MANIFEST);
            build(&[
                stored("manifest.json", text.as_bytes()),
                stored("scene.json", SCENE),
                stored("licenses/example.txt", LICENSE),
            ])
        },
    ));
    cases.push(case(
        "hash-mismatch",
        "Hash mismatch",
        "one byte of scene.json changed after hashing",
        {
            let mut tampered = SCENE.to_vec();
            tampered[10] ^= 0x01;
            build(&[
                stored("manifest.json", MANIFEST.as_bytes()),
                stored("scene.json", &tampered),
                stored("licenses/example.txt", LICENSE),
            ])
        },
    ));
    cases.push(case(
        "size-lie",
        "Size lie",
        "header declares 1000 bytes, stream inflates to 4 MiB",
        {
            let mut lie = deflated("assets/lie.bin", &vec![0_u8; 4 << 20]);
            lie.declared_usize = Some(1000);
            scene_plus(lie)
        },
    ));
    {
        let mut bomb = case(
            "bomb-total-budget",
            "Bomb",
            "honest 16 KiB entries cross a lowered 20 KiB total budget",
            {
                let pkg = Pkg::scene();
                pkg.archive_with(
                    &pkg.manifest,
                    &[
                        deflated("assets/a.bin", &[0; 16384]),
                        deflated("assets/b.bin", &[0; 16384]),
                    ],
                )
            },
        );
        bomb.options.extract.limits = ExtractLimits {
            total_expanded_bytes: 20 * 1024,
            ..ExtractLimits::default()
        };
        cases.push(bomb);
    }
    cases.push(case(
        "unknown-source",
        "Unknown source",
        "source.kind = script",
        scene
            .clone()
            .manifest_edit(|m| m["source"]["kind"] = json!("script"))
            .archive_recomputed(),
    ));
    cases.push(case(
        "permission-injection",
        "Permission injection",
        "settings.privacy.network-enabled = true",
        scene
            .clone()
            .manifest_edit(|m| m["settings"]["privacy.network-enabled"] = json!(true))
            .archive_recomputed(),
    ));
    cases.push(case(
        "negative-columns",
        "Invalid numeric",
        "settings grid.columns = -1",
        scene
            .clone()
            .manifest_edit(|m| m["settings"]["grid.columns"] = json!(-1))
            .archive_recomputed(),
    ));
    cases.push(case(
        "nonfinite-number",
        "Invalid numeric",
        "scene param 1e999 (non-finite)",
        {
            let pkg = Pkg::scene();
            let text = String::from_utf8(SCENE.to_vec()).unwrap().replacen(
                "\"density\": 0.5",
                "\"density\": 1e999",
                1,
            );
            let mut files = pkg.files.clone();
            files[0].2 = text.into_bytes();
            let mut edited = Pkg {
                manifest: pkg.manifest.clone(),
                files,
            };
            edited.inventory();
            edited.archive_with(&edited.manifest, &[])
        },
    ));
    cases.push(case(
        "graph-missing-node",
        "Broken graph",
        "edge targets node `ghost`",
        scene
            .clone()
            .scene_json(|s| s["edges"][0]["to"] = json!("ghost"))
            .archive_recomputed(),
    ));
    cases.push(case(
        "graph-cycle",
        "Broken graph",
        "glyph-color and trails feed each other",
        scene
            .clone()
            .scene_json(|s| {
                s["nodes"] = json!([
                    {"id": "a", "kind": "glyph-color", "params": {}},
                    {"id": "b", "kind": "trails", "params": {}}
                ]);
                s["edges"] = json!([
                    {"from": "a", "to": "b", "slot": 0},
                    {"from": "b", "to": "a", "slot": 0}
                ]);
                s["output"] = json!("b");
            })
            .archive_recomputed(),
    ));
    cases.push(case(
        "graph-duplicate-slot",
        "Broken graph",
        "two edges into click-ripple slot 0",
        scene
            .clone()
            .scene_json(|s| {
                let rain = s["nodes"][0].clone();
                let mut rain2 = rain;
                rain2["id"] = json!("rain2");
                s["nodes"].as_array_mut().unwrap().push(rain2);
                s["edges"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"from": "rain2", "to": "ripple", "slot": 0}));
            })
            .archive_recomputed(),
    ));
    cases.push(case(
        "arity-generator-input",
        "Wrong port arity",
        "matrix-rain generator receives an incoming edge",
        scene
            .clone()
            .scene_json(|s| {
                let mut rain2 = s["nodes"][0].clone();
                rain2["id"] = json!("rain2");
                s["nodes"].as_array_mut().unwrap().push(rain2);
                s["edges"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"from": "rain2", "to": "rain", "slot": 0}));
            })
            .archive_recomputed(),
    ));
    {
        let mut unsupported = case(
            "unsupported-feature",
            "Unsupported feature",
            "engine.features_required adds an unknown feature; host lacks it",
            scene
                .clone()
                .manifest_edit(|m| {
                    m["engine"]["features_required"] = json!(["scene-v1", "future-feature-x"])
                })
                .archive_recomputed(),
        );
        unsupported.options.host = Some(Arc::new(host_profile()));
        cases.push(unsupported);
    }
    cases.push(case(
        "missing-font",
        "Missing font",
        "manifest.font references a path absent from the inventory",
        scene
            .clone()
            .manifest_edit(|m| m["font"] = json!({"path": "fonts/absent.ttf"}))
            .archive_recomputed(),
    ));
    cases.push(case(
        "wrong-media-type-text",
        "Wrong media type",
        "plain text bytes labelled image/png",
        Pkg::of_kind(
            "image",
            "assets/source.png",
            "image/png",
            b"this is not a png image".to_vec(),
        )
        .archive_recomputed(),
    ));
    cases.push(case(
        "wrong-media-type",
        "Wrong media type",
        "PE executable bytes labelled image/png",
        Pkg::of_kind(
            "image",
            "assets/source.png",
            "image/png",
            b"MZ\x90\x00\x03\x00\x00\x00".to_vec(),
        )
        .archive_recomputed(),
    ));
    cases.push(case(
        "huge-raster",
        "Huge raster",
        "tiny PNG whose IHDR declares 60000 x 60000",
        Pkg::of_kind(
            "image",
            "assets/source.png",
            "image/png",
            with_dimensions(&png(), 60_000, 60_000),
        )
        .archive_recomputed(),
    ));
    {
        let mut nested = case(
            "nested-io",
            "Nested I/O",
            "video demuxer reports a playlist/URL reference",
            Pkg::of_kind(
                "video",
                "assets/source.webm",
                "video/webm",
                WEBM_HEAD.to_vec(),
            )
            .archive_recomputed(),
        );
        nested.options.worker = video_worker(1);
        cases.push(nested);
    }
    cases.push(case(
        "newer-format",
        "Newer format",
        "format_version = 99.0",
        scene
            .manifest_edit(|m| m["format_version"] = json!("99.0"))
            .archive_recomputed(),
    ));
    cases
}

/// The four non-scene source packages plus the documentation scene, with the worker each needs.
fn positive_packages() -> Vec<(&'static str, Pkg, Arc<dyn ResourceWorker>)> {
    let default_worker: Arc<dyn ResourceWorker> = Arc::new(ascii_package::InProcessDecoder::new());
    vec![
        ("scene", Pkg::scene(), default_worker.clone()),
        (
            "image",
            Pkg::of_kind("image", "assets/source.png", "image/png", png()),
            default_worker.clone(),
        ),
        (
            "video",
            Pkg::of_kind(
                "video",
                "assets/source.webm",
                "video/webm",
                WEBM_HEAD.to_vec(),
            ),
            video_worker(0),
        ),
        (
            "ascii-clip",
            Pkg::of_kind(
                "ascii-clip",
                "assets/source.ascii-clip",
                "application/vnd.asciiwall.ascii-clip",
                clip(),
            ),
            default_worker,
        ),
        (
            "rendered-video",
            Pkg::of_kind(
                "rendered-video",
                "assets/source-rendered.webm",
                "video/webm",
                WEBM_HEAD.to_vec(),
            ),
            video_worker(0),
        ),
    ]
}

fn host_profile() -> HostProfile {
    HostProfile {
        app_version: SemVer::parse("1.4.0").unwrap(),
        package_formats: vec![FormatSupport {
            major: 1,
            max_minor: 0,
        }],
        scene_versions: vec![FormatSupport {
            major: 1,
            max_minor: 0,
        }],
        clip_binary_versions: vec![FormatSupport {
            major: 1,
            max_minor: 2,
        }],
        catalog_schema_version: 1,
        config_version: 1,
        ipc_version: 1,
        features: [
            "scene-v1",
            "image-v1",
            "video-v1",
            "ascii-clip-v1",
            "rendered-video-v1",
        ]
        .into_iter()
        .map(String::from)
        .collect(),
        codecs: BTreeSet::from([CodecKind::ImageDecode, CodecKind::VideoDecode]),
        builtin_fonts: BTreeSet::from(["system-mono".to_owned()]),
        package_font_supported: true,
        budgets: DeviceBudgets {
            max_total_asset_bytes: 1 << 20,
            max_grid_columns: 400,
        },
        capabilities: BTreeMap::from([
            (Capability::PointerPosition, SceneFeedState::Supported),
            (Capability::PointerButtons, SceneFeedState::Supported),
        ]),
        preview_only_on_missing_interaction: false,
    }
}

/// Scene package whose click-ripple needs pointer-buttons and pointer-position; only the
/// latter is declared.
fn observer_package() -> Vec<u8> {
    Pkg::scene()
        .manifest_edit(|m| m["capabilities"]["optional"] = json!(["pointer-position"]))
        .archive_recomputed()
}

fn semantic_registry() -> Registry {
    let mut all = Vec::new();
    all.extend(ascii_config::grid_font_descriptors().unwrap());
    all.extend(ascii_config::conversion_descriptors().unwrap());
    all.extend(ascii_config::effects_descriptors().unwrap());
    all.extend(ascii_config::playback_scene::descriptors());
    all.extend(ascii_config::interaction_descriptors());
    all.extend(ascii_config::display_descriptors());
    all.extend(ascii_config::privacy_descriptors());
    all.extend(ascii_config::policy_descriptors().unwrap());
    all.extend(ascii_config::ui_descriptors());
    all.extend(ascii_config::storage_library_descriptors());
    all.extend(ascii_config::startup_recovery_diagnostics_descriptors());
    all.extend(ascii_config::export_descriptors());
    all.extend(ascii_config::later_control_descriptors());
    Registry::new(all).unwrap()
}

fn run_semantics(optional: &[Capability]) -> Result<(), SceneSemanticError> {
    let scene = validate_scene(SCENE).unwrap();
    let mut manifest: Manifest = serde_json::from_str(MANIFEST).unwrap();
    manifest.capabilities.optional = optional.to_vec();
    let supported = SceneFeedStatus {
        state: SceneFeedState::Supported,
        usable: true,
        reason: SceneFeedReason::new("supported").unwrap(),
    };
    let feeds = SceneFeeds {
        capabilities: [
            (Capability::PointerPosition, supported.clone()),
            (Capability::PointerButtons, supported),
        ]
        .into_iter()
        .collect(),
    };
    let inputs = SceneResourceInputs {
        columns: 80,
        rows: 24,
        sources: BTreeMap::new(),
        limits: SceneResourceLimits {
            core: Budget::new(u64::MAX, u64::MAX, u64::MAX),
            max_particles: 100_000,
            max_decoders: 4,
            max_aggregate_memory_bytes: u64::MAX,
        },
    };
    validate_scene_semantics(
        &scene,
        &manifest,
        &semantic_registry(),
        &inputs,
        1_000,
        feeds,
        ScenePolicy::default(),
    )
    .map(|_| ())
}

fn observer_semantic_error() -> String {
    match run_semantics(&[Capability::PointerPosition]) {
        Err(SceneSemanticError::InvalidCapability { capability, .. }) => {
            format!("InvalidCapability({capability:?})")
        }
        other => format!("unexpected: {other:?}"),
    }
}

fn observer_semantic_control() -> String {
    match run_semantics(&[Capability::PointerPosition, Capability::PointerButtons]) {
        Ok(()) => "ok".into(),
        Err(e) => format!("unexpected: {e:?}"),
    }
}

fn matrix() -> Value {
    serde_json::from_str(MATRIX).expect("matrix.json is valid JSON")
}

#[test]
fn documentation_example_bytes_match_the_published_hashes() {
    assert_eq!(SCENE.len(), 653);
    assert_eq!(sha256(SCENE), DOC_SCENE_SHA);
    assert_eq!(LICENSE.len(), 106);
    assert_eq!(sha256(LICENSE), DOC_LICENSE_SHA);
    assert!(
        SCENE.ends_with(b"}\n") && !SCENE.ends_with(b"\n\n"),
        "one trailing LF"
    );
    assert!(
        !SCENE.contains(&b'\r') && SCENE.is_ascii(),
        "LF only, ASCII only"
    );
    assert!(
        SCENE.starts_with(b"{\n  \"scene_version\""),
        "two-space indentation"
    );
    let manifest: Value = serde_json::from_str(MANIFEST).unwrap();
    let assets = manifest["assets"].as_array().unwrap();
    let find = |path: &str| assets.iter().find(|a| a["path"] == path).unwrap().clone();
    assert_eq!(find("scene.json")["sha256"], DOC_SCENE_SHA);
    assert_eq!(find("scene.json")["size"], 653);
    assert_eq!(find("licenses/example.txt")["sha256"], DOC_LICENSE_SHA);
    assert_eq!(find("licenses/example.txt")["size"], 106);
    // The documentation page itself still publishes the same values.
    assert!(DOCS.contains(DOC_SCENE_SHA) && DOCS.contains(DOC_LICENSE_SHA));
    assert!(
        !DOCS.contains(&"0".repeat(64)),
        "no all-zero dummy hash in the docs"
    );
}

#[test]
fn matrix_covers_every_published_negative_row_and_source_kind() {
    let matrix = matrix();
    let published = docs_rows();
    assert_eq!(
        published.len(),
        25,
        "the documentation publishes 25 negative rows: {published:?}"
    );
    let listed: Vec<String> = matrix["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        listed, published,
        "matrix rows track the documentation table in order"
    );
    let mut covered: BTreeSet<String> = matrix["negative"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["row"].as_str().unwrap().to_owned())
        .collect();
    for extra in ["id_collision", "undeclared_observer"] {
        covered.insert(matrix[extra]["row"].as_str().unwrap().to_owned());
    }
    for row in &published {
        assert!(covered.contains(row), "no matrix case for row {row:?}");
    }
    let cases = negative_cases();
    let ids: BTreeSet<_> = cases.iter().map(|c| c.id).collect();
    let matrix_ids: BTreeSet<_> = matrix["negative"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids, matrix_ids,
        "every executable case has a matrix entry and vice versa"
    );
    let kinds: BTreeSet<_> = matrix["positive"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["source_kind"].as_str().unwrap().to_owned())
        .collect();
    let want: BTreeSet<_> = ["scene", "image", "video", "ascii-clip", "rendered-video"]
        .into_iter()
        .map(String::from)
        .collect();
    assert_eq!(kinds, want);
}

#[test]
fn conformance_matrix_matches_actual_import_outcomes() {
    let matrix = matrix();
    let mut evidence_positive = Vec::new();
    let mut evidence_negative = Vec::new();

    // Positive: every source kind installs, re-verifies, and re-imports as a deduplicated no-op.
    for (kind, pkg, worker) in positive_packages() {
        let expected = matrix["positive"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["source_kind"] == kind)
            .unwrap_or_else(|| panic!("matrix entry for {kind}"));
        let bytes = pkg.archive_recomputed();
        let sandbox = Sandbox::new(&format!("pos-{kind}"));
        let options = ImportOptions {
            worker: worker.clone(),
            ..ImportOptions::default()
        };
        let first = import_with(&sandbox, &bytes, options.clone());
        assert_eq!(first.result, "installed", "{kind}: {first:?}");
        assert_eq!(first.stage, "index-handoff", "{kind}");
        let archive_sha = sha256(&bytes);
        let root = LibraryRoot::open(sandbox.lib()).unwrap();
        let receipt =
            verify_installed(&root, &archive_sha).unwrap_or_else(|e| panic!("{kind}: {e}"));
        assert_eq!(receipt.archive_sha256, archive_sha);
        let again = import_with(&sandbox, &bytes, options);
        assert_eq!(again.result, "deduplicated", "{kind}");
        assert_eq!(
            expected["archive_sha256"], archive_sha,
            "{kind}: pinned archive digest"
        );
        assert_eq!(
            expected["archive_size"],
            bytes.len(),
            "{kind}: pinned archive size"
        );
        let mut files = serde_json::Map::new();
        for (path, _, data) in &pkg.files {
            files.insert(path.clone(), json!(sha256(data)));
        }
        assert_eq!(
            expected["file_sha256"],
            Value::Object(files.clone()),
            "{kind}: pinned file digests"
        );
        evidence_positive.push(json!({
            "source_kind": kind, "archive_sha256": archive_sha, "archive_size": bytes.len(),
            "file_sha256": files, "outcome": first.result, "reverify": "ok", "reimport": again.result,
            "worker": if kind == "video" || kind == "rendered-video" { "scripted stand-in (no native decoder)" } else { "in-process bounded decoder" },
        }));
    }

    // Negative: expected rejection code, stage and sub-code, and no side effects at all.
    for case in negative_cases() {
        let expected = matrix["negative"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == case.id)
            .unwrap_or_else(|| panic!("matrix entry for {}", case.id));
        assert_eq!(expected["row"], case.row, "{}", case.id);
        let sandbox = Sandbox::new(case.id);
        let before = sandbox.snapshot();
        let actual = import_with(&sandbox, &case.bytes, case.options);
        let want = &expected["expected"];
        assert_eq!(
            want["result"], actual.result,
            "{}: result ({actual:?})",
            case.id
        );
        assert_eq!(
            want["stage"], actual.stage,
            "{}: stage ({actual:?})",
            case.id
        );
        assert_eq!(want["code"], actual.code, "{}: code ({actual:?})", case.id);
        assert_eq!(
            want["location"], actual.location,
            "{}: location ({actual:?})",
            case.id
        );
        assert_eq!(
            want["activation"], actual.activation,
            "{}: activation ({actual:?})",
            case.id
        );
        let side_effects = if actual.result == "rejected" {
            assert_eq!(
                before,
                sandbox.snapshot(),
                "{}: library and neighbours changed",
                case.id
            );
            assert!(
                sandbox.children(".staging").is_empty(),
                "{}: staging leftovers",
                case.id
            );
            assert!(
                sandbox.children("packages").is_empty(),
                "{}: something was installed",
                case.id
            );
            "none"
        } else {
            // Import-only: stored safely, activation blocked; nothing outside the library moved.
            assert!(
                sandbox.children(".staging").is_empty(),
                "{}: staging leftovers",
                case.id
            );
            let after = sandbox.snapshot();
            for (path, digest) in &before {
                assert_eq!(after.get(path), Some(digest), "{}: {path} changed", case.id);
            }
            let empty_digest = sha256(b"");
            for (path, digest) in after.iter().filter(|(p, _)| !before.contains_key(*p)) {
                assert!(
                    path.starts_with("lib/packages/")
                        || (cfg!(not(windows))
                            && path == "lib/.locks/commit.lock"
                            && digest == &empty_digest),
                    "{}: unexpected write outside packages/: {path}",
                    case.id
                );
            }
            "stored import-only inside packages/; no activation"
        };
        evidence_negative.push(json!({
            "id": case.id, "row": case.row, "mutation": case.mutation,
            "archive_sha256": sha256(&case.bytes), "archive_size": case.bytes.len(),
            "actual": {"result": actual.result, "stage": actual.stage, "code": actual.code, "location": actual.location, "activation": actual.activation},
            "side_effects": side_effects,
        }));
    }

    // ID collision: a different archive with the same ID and version never overwrites.
    let sandbox = Sandbox::new("id-collision");
    let original = Pkg::scene().archive_recomputed();
    assert_eq!(import(&sandbox, &original).result, "installed");
    let before = sandbox.snapshot();
    let rival = Pkg::scene()
        .manifest_edit(|m| {
            m["summary"] = json!("A different archive with the same id and version.")
        })
        .archive_recomputed();
    assert_ne!(sha256(&rival), sha256(&original));
    let actual = import(&sandbox, &rival);
    let expected = matrix["id_collision"].clone();
    assert_eq!(actual.result, "rejected");
    assert_eq!(expected["expected"]["stage"], actual.stage);
    assert_eq!(expected["expected"]["code"], actual.code);
    assert_eq!(expected["expected"]["location"], actual.location);
    assert_eq!(
        before,
        sandbox.snapshot(),
        "ID collision changed the installed package"
    );
    assert!(sandbox.children(".staging").is_empty());
    let root = LibraryRoot::open(sandbox.lib()).unwrap();
    verify_installed(&root, &sha256(&original)).expect("original install still verifies");
    evidence_negative.push(json!({
        "id": "id-collision", "row": "ID collision", "mutation": "same id+version, different archive hash",
        "archive_sha256": sha256(&rival), "archive_size": rival.len(),
        "actual": {"result": actual.result, "stage": actual.stage, "code": actual.code, "location": actual.location, "activation": actual.activation},
        "side_effects": "none",
    }));

    // Undeclared observer: the importer is a structural gate; capability inference is part of
    // the semantic validation that runs before activation. Both facts are pinned here.
    let observer = observer_package();
    let sandbox = Sandbox::new("observer");
    let imported = import(&sandbox, &observer);
    let expected = &matrix["undeclared_observer"]["expected"];
    assert_eq!(
        expected["import_result"], imported.result,
        "import accepts the structurally valid archive"
    );
    let semantic = observer_semantic_error();
    assert_eq!(
        expected["semantic_error"], semantic,
        "semantic validation rejects the undeclared observer"
    );
    assert_eq!(
        observer_semantic_control(),
        "ok",
        "declaring both capabilities passes"
    );
    evidence_negative.push(json!({
        "id": "undeclared-observer", "row": "Undeclared observer",
        "mutation": "click-ripple scene declaring pointer-position but not pointer-buttons",
        "archive_sha256": sha256(&observer), "archive_size": observer.len(),
        "actual": {"import_result": imported.result, "semantic_error": semantic, "stage": "semantic-validation"},
        "side_effects": "none (semantic validation reads parsed data only)",
    }));

    write_evidence(&evidence_positive, &evidence_negative);
}

fn pack_inputs(pkg: &Pkg) -> (PackageSource, BTreeMap<String, Vec<u8>>) {
    let manifest: Manifest = serde_json::from_value(pkg.manifest.clone()).unwrap();
    let files: Vec<SourceFile> = pkg
        .files
        .iter()
        .map(|(path, media, bytes)| SourceFile {
            path: path.clone(),
            media_type: media.clone(),
            size: bytes.len() as u64,
            sha256: sha256(bytes),
            license: "CC0-1.0".into(),
            attribution: None,
            redistribution: Redistribution::Approved,
            available: true,
        })
        .collect();
    let contents = pkg
        .files
        .iter()
        .map(|(p, _, b)| (p.clone(), b.clone()))
        .collect();
    let source = PackageSource {
        manifest,
        files,
        scene_refs: vec![],
        baked: None,
        license_texts: BTreeMap::new(),
    };
    (source, contents)
}

/// The packer is an independent producer: it must emit byte-identical archives for the same
/// reviewed inputs, and the importer (a separate validator) must accept what it emits.
#[test]
fn packer_is_deterministic_and_the_importer_agrees_for_portable_kinds() {
    let matrix = matrix();
    for (kind, pkg, _) in positive_packages() {
        if kind == "video" || kind == "rendered-video" {
            // pack() validates with the default importer, which has no video decoder.
            continue;
        }
        let (source, contents) = pack_inputs(&pkg);
        let sandbox = Sandbox::new(&format!("pack-{kind}"));
        let a = sandbox.base.join("a.asciiwall");
        let b = sandbox.base.join("b.asciiwall");
        let da = pack(&source, &contents, &a, &PackOptions::default())
            .unwrap_or_else(|e| panic!("{kind}: {e}"));
        let db = pack(&source, &contents, &b, &PackOptions::default()).unwrap();
        let (bytes_a, bytes_b) = (fs::read(&a).unwrap(), fs::read(&b).unwrap());
        assert_eq!(
            bytes_a, bytes_b,
            "{kind}: packer output differs between runs"
        );
        assert_eq!(da, db);
        assert!(da.validated);
        assert_eq!(da.sha256, sha256(&bytes_a));
        let pinned = matrix["packed"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["source_kind"] == kind)
            .unwrap_or_else(|| panic!("packed matrix entry for {kind}"));
        assert_eq!(
            pinned["archive_sha256"], da.sha256,
            "{kind}: pinned packer digest"
        );
        assert_eq!(
            pinned["archive_size"], da.size,
            "{kind}: pinned packer size"
        );
        // The importer installs exactly what the packer produced.
        let lib = Sandbox::new(&format!("packed-import-{kind}"));
        let outcome = import(&lib, &bytes_a);
        assert_eq!(outcome.result, "installed", "{kind}: {outcome:?}");
        if kind == "scene" {
            let find = |path: &str| da.entries.iter().find(|e| e.path == path).unwrap();
            assert_eq!(
                (find("scene.json").size, find("scene.json").sha256.as_str()),
                (653, DOC_SCENE_SHA)
            );
            assert_eq!(
                (
                    find("licenses/example.txt").size,
                    find("licenses/example.txt").sha256.as_str()
                ),
                (106, DOC_LICENSE_SHA)
            );
        }
    }
}

fn command_output(program: &str, args: &[&str]) -> String {
    std::process::Command::new(program)
        .args(args)
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map_or_else(|| "unavailable".to_owned(), |s| s.trim().to_owned())
}

fn write_evidence(positive: &[Value], negative: &[Value]) {
    let report = json!({
        "schema": "asciiwall.package-conformance-evidence/1",
        "ticket": "PKG-012",
        "scope": "portable in-process importer and packer on the executing OS only; no native decoder, no restricted worker process, no other operating system",
        "environment": {
            "os": std::env::consts::OS, "arch": std::env::consts::ARCH,
            "os_version": command_output("cmd", &["/C", "ver"]),
            "rustc": command_output("rustc", &["-V"]),
            "source_revision": command_output("git", &["rev-parse", "HEAD"]),
            "package": env!("CARGO_PKG_NAME"), "package_version": env!("CARGO_PKG_VERSION"),
            "packer_version": ascii_package::PACKER_VERSION,
            "toolchain_profile": ascii_package::TOOLCHAIN_PROFILE,
            "decoder_features": "ascii-media clip-zstd (dev-dependency); image png+jpeg; no native video decoder",
        },
        "documentation_example": {"scene_sha256": DOC_SCENE_SHA, "scene_size": SCENE.len(),
            "license_sha256": DOC_LICENSE_SHA, "license_size": LICENSE.len()},
        "positive": positive,
        "negative": negative,
        "native_cases_executed": 0,
    });
    println!("{}", serde_json::to_string_pretty(&report).unwrap());
    if let Ok(path) = std::env::var("ASCIIWALL_CONFORMANCE_EVIDENCE") {
        let mut text = serde_json::to_string_pretty(&report).unwrap();
        text.push('\n');
        fs::write(path, text).expect("evidence file written");
    }
}

/// Maintainer helper: prints the actual outcomes in matrix form so `matrix.json` can be
/// regenerated and then reviewed by hand. Run with `-- --ignored --nocapture`.
#[test]
#[ignore = "maintainer helper that prints actual outcomes for matrix.json review"]
fn print_actual_outcomes_for_matrix_review() {
    let mut positive = Vec::new();
    for (kind, pkg, worker) in positive_packages() {
        let bytes = pkg.archive_recomputed();
        let mut files = serde_json::Map::new();
        for (path, _, data) in &pkg.files {
            files.insert(path.clone(), json!(sha256(data)));
        }
        let _ = worker;
        positive.push(json!({"source_kind": kind, "archive_sha256": sha256(&bytes), "archive_size": bytes.len(), "file_sha256": files}));
    }
    let mut negative = Vec::new();
    for case in negative_cases() {
        let sandbox = Sandbox::new(&format!("print-{}", case.id));
        let actual = import_with(&sandbox, &case.bytes, case.options);
        negative.push(json!({"id": case.id, "row": case.row, "mutation": case.mutation,
            "expected": {"result": actual.result, "stage": actual.stage, "code": actual.code, "location": actual.location, "activation": actual.activation}}));
    }
    let mut packed = Vec::new();
    for (kind, pkg, _) in positive_packages() {
        if kind == "video" || kind == "rendered-video" {
            continue;
        }
        let (source, contents) = pack_inputs(&pkg);
        let sandbox = Sandbox::new(&format!("print-pack-{kind}"));
        let out = sandbox.base.join("a.asciiwall");
        let digest = pack(&source, &contents, &out, &PackOptions::default()).unwrap();
        packed.push(json!({"source_kind": kind, "archive_sha256": digest.sha256, "archive_size": digest.size}));
    }
    let sandbox = Sandbox::new("print-collision");
    let original = Pkg::scene().archive_recomputed();
    import(&sandbox, &original);
    let rival = Pkg::scene()
        .manifest_edit(|m| {
            m["summary"] = json!("A different archive with the same id and version.")
        })
        .archive_recomputed();
    let collision = import(&sandbox, &rival);
    let observer = import(&Sandbox::new("print-observer"), &observer_package());
    println!("{}", serde_json::to_string_pretty(&json!({"positive": positive, "negative": negative, "packed": packed,
        "collision": {"result": collision.result, "stage": collision.stage, "code": collision.code, "location": collision.location, "activation": collision.activation},
        "observer": {"import_result": observer.result, "semantic_error": observer_semantic_error()}})).unwrap());
}
