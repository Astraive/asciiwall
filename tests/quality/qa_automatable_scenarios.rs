//! QA-102 EC-009 and QA-124 EC-119: scenarios that can run unattended, through the real code.
//!
//! * EC-009 (P0, malformed or truncated image): the package goes through the real library
//!   import (`ascii_library::Library::import_archive`) with the PKG-007 `ProcessResourceWorker`
//!   as the resource validator, so every decode happens in the separate `ascii-resource-worker`
//!   process (an AppContainer inside a Job Object on Windows). The controller never decodes.
//!   A rejection or a worker failure must become the fixed, path-free import error (the text the
//!   UI shows), install nothing, leave an installed baseline and its assignment untouched, and
//!   leave the controller able to import a valid package afterwards.
//! * EC-119 (P0, delete a managed entry that references original media): the entry is deleted
//!   through `Library::remove_entry` on a real library that holds a `ReferencedOriginal` entry
//!   and a managed copy. The managed tree goes, the user's original (outside and inside the
//!   library folder) stays byte-identical with the same modification time, and the neighbouring
//!   entry is unharmed.
//!
//! Each scenario prints one `QA-102 receipt` or `QA-124 receipt` line with the SHA-256 of the
//! fixture bytes, so a run can be recorded with `scripts/evidence.py record`. Run:
//! `cargo test -p ascii-package --test qa_automatable_scenarios -- --nocapture`.

#[path = "../../crates/ascii-package/tests/common/zipbuild.rs"]
mod zipbuild;

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use ascii_library::{
    InstallOptions, Library, LibraryImportError, Ownership, RemoveOptions, RemoveOutcome,
    TreeDisposition,
};
use ascii_package::{
    CancelToken, ContentKind, ImportErrorCode, ImportOptions, LibraryRoot, ProcessResourceWorker,
    ProcessWorkerConfig, Rejection, ResourceLimits, ResourceRole, WorkerFailure, WorkerRequest,
    WorkerSandbox,
};
use image::ImageEncoder as _;
use serde_json::json;
use sha2::{Digest, Sha256};
use zipbuild::{Rec, build};

const LICENSE_TEXT: &[u8] = b"Original QA fixture, CC0-1.0.\n";
const BASELINE: (&str, &str) = ("qa102.baseline", "1.0.0");
const SLOT: &str = "monitor-1";

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut out, byte| {
        write!(out, "{byte:02x}").expect("writing to a String cannot fail");
        out
    })
}

fn sha(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn stored(name: &str, data: &[u8]) -> Rec {
    let mut record = Rec::file(name, data);
    record.crc = crc32fast::hash(data);
    record
}

fn png() -> Vec<u8> {
    let mut bytes = Vec::new();
    image::codecs::png::PngEncoder::new(&mut bytes)
        .write_image(
            &[10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120],
            2,
            2,
            image::ColorType::Rgb8.into(),
        )
        .unwrap();
    bytes
}

fn jpeg() -> Vec<u8> {
    let pixels: Vec<u8> = (0..16 * 16 * 3).map(|i| (i * 7 % 251) as u8).collect();
    let mut bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 90)
        .encode(&pixels, 16, 16, image::ColorType::Rgb8.into())
        .unwrap();
    bytes
}

/// A valid image package whose only decoded asset is `asset` (path, media type, bytes).
fn package(id: &str, version: &str, asset: (&str, &str, &[u8])) -> Vec<u8> {
    let (path, media_type, bytes) = asset;
    let manifest = json!({
        "format": "asciiwall", "format_version": "1.0", "id": id,
        "version": version, "name": "QA fixture", "summary": "QA fixture",
        "authors": [{"name": "Fixture Author"}], "license": "CC0-1.0",
        "license_files": ["licenses/package.txt"],
        "engine": {"min_version": "1.0.0", "features_required": []},
        "source": {"kind": "image", "path": path},
        "settings": {}, "capabilities": {"required": [], "optional": []}, "tags": [],
        "assets": [
            {"path": path, "media_type": media_type, "sha256": sha(bytes),
             "size": bytes.len(), "license": "CC0-1.0"},
            {"path": "licenses/package.txt", "media_type": "text/plain",
             "sha256": sha(LICENSE_TEXT), "size": LICENSE_TEXT.len(), "license": "CC0-1.0"},
        ],
    });
    build(&[
        stored("manifest.json", &serde_json::to_vec(&manifest).unwrap()),
        stored(path, bytes),
        stored("licenses/package.txt", LICENSE_TEXT),
    ])
}

fn valid(id: &str, version: &str) -> Vec<u8> {
    package(id, version, ("assets/source.png", "image/png", &png()))
}

fn scratch(tag: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("qa-auto-{tag}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Every file under `dir` with its SHA-256, relative to `dir`.
fn inventory(dir: &Path) -> BTreeMap<String, String> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        let Ok(read) = fs::read_dir(dir) else { return };
        for entry in read {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(base, &path, out);
            } else {
                let relative = path
                    .strip_prefix(base)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                out.insert(relative, sha(&fs::read(&path).unwrap()));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

fn import(
    library: &mut Library,
    archive: &[u8],
    options: &ImportOptions,
    install: &InstallOptions,
) -> Result<ascii_library::LibraryImport, LibraryImportError> {
    library.import_archive(
        &mut Cursor::new(archive),
        &CancelToken::new(),
        options,
        install,
    )
}

// ---------------------------------------------------------------------------------------------
// EC-009
// ---------------------------------------------------------------------------------------------

fn worker_config(sandbox: WorkerSandbox) -> ProcessWorkerConfig {
    ProcessWorkerConfig {
        sandbox,
        ..ProcessWorkerConfig::new(env!("CARGO_BIN_EXE_ascii-resource-worker"))
    }
}

fn options_with(config: ProcessWorkerConfig) -> ImportOptions {
    ImportOptions {
        worker: Arc::new(ProcessResourceWorker::new(config)),
        ..ImportOptions::default()
    }
}

/// An isolated library holding the baseline package, pinned by one assignment.
struct Fixture {
    dir: PathBuf,
    library: Library,
}

impl Fixture {
    fn new(tag: &str, options: &ImportOptions) -> Self {
        let dir = scratch(tag);
        let mut library = Library::open(LibraryRoot::open(&dir).unwrap()).unwrap();
        import(
            &mut library,
            &valid(BASELINE.0, BASELINE.1),
            options,
            &InstallOptions::default(),
        )
        .expect("the baseline imports through the worker process");
        library.assign(SLOT, BASELINE.0, BASELINE.1, None).unwrap();
        Self { dir, library }
    }
}

/// Malformed and truncated encodings of the two still-image formats the worker decodes.
fn malformed_corpus() -> Vec<(&'static str, &'static str, &'static str, Vec<u8>)> {
    let good_png = png();
    let good_jpeg = jpeg();
    let mut bad_crc = good_png.clone();
    // Corrupt one byte inside the IDAT payload (the chunk CRC no longer matches).
    let idat = bad_crc
        .windows(4)
        .position(|window| window == b"IDAT")
        .expect("png has an IDAT chunk");
    bad_crc[idat + 5] ^= 0xFF;
    // A genuine signature and IHDR followed by bytes that are no chunk at all.
    let mut noise = good_png[..33].to_vec();
    noise.extend((0..400_u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8));
    vec![
        (
            "truncated-png",
            "assets/source.png",
            "image/png",
            good_png[..good_png.len() - 12].to_vec(),
        ),
        (
            "png-signature-only",
            "assets/source.png",
            "image/png",
            good_png[..8].to_vec(),
        ),
        (
            "png-corrupt-idat",
            "assets/source.png",
            "image/png",
            bad_crc,
        ),
        (
            "png-header-then-noise",
            "assets/source.png",
            "image/png",
            noise,
        ),
        (
            "truncated-jpeg",
            "assets/source.jpg",
            "image/jpeg",
            good_jpeg[..good_jpeg.len() * 6 / 10].to_vec(),
        ),
        (
            "jpeg-header-only",
            "assets/source.jpg",
            "image/jpeg",
            good_jpeg[..24].to_vec(),
        ),
    ]
}

fn kind_of(media_type: &str) -> ContentKind {
    if media_type == "image/jpeg" {
        ContentKind::Jpeg
    } else {
        ContentKind::Png
    }
}

fn request(kind: ContentKind, bytes: Vec<u8>) -> WorkerRequest {
    WorkerRequest {
        label: "$.assets[0]".into(),
        kind,
        roles: vec![ResourceRole::Source],
        bytes,
        limits: ResourceLimits::default(),
        cancel: CancelToken::new(),
    }
}

#[test]
fn ec_009_malformed_images_fail_in_the_restricted_worker_with_a_safe_import_error() {
    use ascii_package::ResourceWorker as _;

    let mut digest = Sha256::new();
    for sandbox in [
        WorkerSandbox::platform_default(),
        WorkerSandbox::ChildProcess,
    ] {
        let config = worker_config(sandbox);
        let options = options_with(config.clone());
        let mut fixture = Fixture::new(&format!("ec009-{sandbox:?}"), &options);
        let tree_before = inventory(&fixture.dir);
        let pins_before = fixture.library.assignments().unwrap();
        let entries_before = fixture.library.len();
        let worker = ProcessResourceWorker::new(config);

        for (name, path, media_type, bytes) in malformed_corpus() {
            digest.update(name.as_bytes());
            digest.update(sha(&bytes).as_bytes());

            // The worker process itself rejects the bytes with a typed, text-free outcome.
            assert_eq!(
                worker.validate(&request(kind_of(media_type), bytes.clone())),
                Err(WorkerFailure::Rejected(Rejection::Malformed)),
                "{sandbox:?} {name}: the worker must report a malformed image"
            );

            // Through the real import the same bytes become the fixed, path-free UI error.
            let archive = package("qa102.malformed", "1.0.0", (path, media_type, &bytes));
            let error = import(
                &mut fixture.library,
                &archive,
                &options,
                &InstallOptions::default(),
            )
            .expect_err("a malformed image must not install");
            let LibraryImportError::Import(error) = error else {
                panic!("{sandbox:?} {name}: unexpected failure kind {error:?}");
            };
            assert_eq!(error.code, ImportErrorCode::Resources, "{sandbox:?} {name}");
            assert_eq!(error.message, "image-malformed", "{sandbox:?} {name}");
            assert_eq!(error.action, ImportErrorCode::Resources.action());
            let shown = error.to_string();
            let tmp = env!("CARGO_TARGET_TMPDIR");
            assert!(
                !shown.contains(tmp) && !shown.contains(path) && !shown.contains('\\'),
                "{sandbox:?} {name}: error text leaks a path: {shown}"
            );
            assert!(shown.len() < 240, "error text is bounded: {shown}");

            // Nothing was installed, staged or changed.
            assert_eq!(fixture.library.len(), entries_before, "{name}");
            assert!(fixture.library.get("qa102.malformed", "1.0.0").is_none());
            assert_eq!(inventory(&fixture.dir), tree_before, "{sandbox:?} {name}");
            assert_eq!(fixture.library.assignments().unwrap(), pins_before);
        }

        // The controller survived every rejection: a valid package still imports and decodes.
        let after = import(
            &mut fixture.library,
            &valid("qa102.after", "1.0.0"),
            &options,
            &InstallOptions::default(),
        )
        .expect("a valid package imports after the malformed ones");
        assert_eq!(after.receipt.worker_calls, 1);
    }

    // A worker that dies instead of answering (the probe exits without a reply) is the same
    // safe error, never a controller crash and never a partial install.
    let probe = ProcessWorkerConfig::new(env!("CARGO_BIN_EXE_ascii-resource-worker-probe"));
    let options = options_with(probe);
    let mut fixture = Fixture::new_unvalidated("ec009-crash");
    let tree_before = inventory(&fixture.dir);
    let error = import(
        &mut fixture.library,
        &valid("qa102.crash", "1.0.0"),
        &options,
        &InstallOptions::default(),
    )
    .expect_err("a crashed worker must not validate");
    let LibraryImportError::Import(error) = error else {
        panic!("unexpected failure kind {error:?}");
    };
    assert_eq!(error.code, ImportErrorCode::Resources);
    assert_eq!(error.message, "worker-crashed");
    assert_eq!(inventory(&fixture.dir), tree_before);

    println!(
        "QA-102 receipt ec=EC-009 fixture_sha256={} result=pass outcome=6 malformed/truncated \
         images x 2 launch modes rejected by the worker process as image-malformed; import error \
         is path-free, library and assignment unchanged, controller imports a valid package \
         afterwards; dead worker maps to worker-crashed",
        hex(&digest.finalize())
    );
}

impl Fixture {
    /// An isolated library with the baseline imported by the in-process decoder (used when the
    /// worker under test cannot be expected to decode).
    fn new_unvalidated(tag: &str) -> Self {
        let dir = scratch(tag);
        let mut library = Library::open(LibraryRoot::open(&dir).unwrap()).unwrap();
        import(
            &mut library,
            &valid(BASELINE.0, BASELINE.1),
            &ImportOptions::default(),
            &InstallOptions::default(),
        )
        .unwrap();
        Self { dir, library }
    }
}

// ---------------------------------------------------------------------------------------------
// EC-119
// ---------------------------------------------------------------------------------------------

struct Original {
    path: PathBuf,
    bytes: Vec<u8>,
    modified: SystemTime,
}

impl Original {
    fn create(path: PathBuf, bytes: &[u8]) -> Self {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, bytes).unwrap();
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        Self {
            path,
            bytes: bytes.to_vec(),
            modified,
        }
    }

    fn assert_untouched(&self, context: &str) {
        assert_eq!(
            fs::read(&self.path).unwrap(),
            self.bytes,
            "{context}: bytes"
        );
        let meta = fs::metadata(&self.path).unwrap();
        assert_eq!(meta.modified().unwrap(), self.modified, "{context}: mtime");
        assert_eq!(meta.len(), self.bytes.len() as u64, "{context}: length");
    }
}

fn referenced(original: &Original) -> InstallOptions {
    InstallOptions {
        ownership: Ownership::ReferencedOriginal,
        original_path: Some(original.path.to_string_lossy().into_owned()),
        ..InstallOptions::default()
    }
}

#[test]
fn ec_119_deleting_a_managed_entry_leaves_the_referenced_original_untouched() {
    let mut fixtures: Vec<Vec<u8>> = Vec::new();
    // Two placements of the user's original: outside the library, and inside the library folder
    // next to the managed trees (the case a careless recursive delete would hit).
    for placement in ["outside", "inside-library-folder"] {
        let base = scratch(&format!("ec119-{placement}"));
        let library_dir = base.join("library");
        fs::create_dir_all(&library_dir).unwrap();
        let original_dir = if placement == "outside" {
            base.join("Pictures")
        } else {
            library_dir.join("imports")
        };
        let original = Original::create(original_dir.join("holiday.png"), &png());
        let neighbour = Original::create(original_dir.join("holiday-2.png"), &jpeg());

        let mut library = Library::open(LibraryRoot::open(&library_dir).unwrap()).unwrap();
        let options = ImportOptions::default();
        let referenced_entry = import(
            &mut library,
            &valid("qa124.referenced", "1.0.0"),
            &options,
            &referenced(&original),
        )
        .expect("referenced entry imports");
        let managed_entry = import(
            &mut library,
            &package(
                "qa124.managed",
                "1.0.0",
                ("assets/source.jpg", "image/jpeg", &jpeg()),
            ),
            &options,
            &InstallOptions::default(),
        )
        .expect("managed copy imports");
        let tree = library_dir.join(&referenced_entry.entry.location);
        let managed_tree = library_dir.join(&managed_entry.entry.location);
        assert!(tree.is_dir() && managed_tree.is_dir());
        assert_eq!(
            referenced_entry.entry.original_path.as_deref(),
            Some(original.path.to_string_lossy().as_ref())
        );
        let managed_before = inventory(&managed_tree);

        let outcome = library
            .remove_entry("qa124.referenced", "1.0.0", &RemoveOptions::default())
            .expect("removal runs");
        let RemoveOutcome::Removed(report) = outcome else {
            panic!("{placement}: removal was refused: {outcome:?}");
        };
        assert_eq!(report.tree, TreeDisposition::Deleted, "{placement}");

        assert!(!tree.exists(), "{placement}: the managed tree is deleted");
        assert!(library.get("qa124.referenced", "1.0.0").is_none());
        original.assert_untouched(placement);
        neighbour.assert_untouched(placement);
        assert_eq!(inventory(&managed_tree), managed_before, "{placement}");
        assert!(library.get("qa124.managed", "1.0.0").is_some());

        // The deletion is durable: a reopened library agrees, and the original is still there.
        drop(library);
        let reopened = Library::open(LibraryRoot::open(&library_dir).unwrap()).unwrap();
        assert!(reopened.get("qa124.referenced", "1.0.0").is_none());
        assert!(reopened.get("qa124.managed", "1.0.0").is_some());
        original.assert_untouched(&format!("{placement} after reopen"));

        // Deleting the managed copy afterwards also leaves every original in place.
        let mut reopened = reopened;
        let RemoveOutcome::Removed(_) = reopened
            .remove_entry("qa124.managed", "1.0.0", &RemoveOptions::default())
            .unwrap()
        else {
            panic!("{placement}: managed copy removal was refused");
        };
        assert!(!managed_tree.exists());
        original.assert_untouched(&format!("{placement} after second delete"));
        neighbour.assert_untouched(&format!("{placement} after second delete"));

        fixtures.push([original.bytes.as_slice(), neighbour.bytes.as_slice()].concat());
    }
    let fixture = sha(&fixtures.concat());
    println!(
        "QA-124 receipt ec=EC-119 fixture_sha256={fixture} result=pass outcome=real \
         Library::remove_entry deleted the managed tree and index entry; the referenced \
         original (outside and inside the library folder) is byte-identical with the same mtime \
         and its neighbour is untouched; the result is durable across reopen"
    );
}
