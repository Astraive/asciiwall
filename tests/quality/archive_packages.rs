//! QA-114: scenario evidence for archive and package edge cases EC-066 through EC-070.
//!
//! Every scenario drives the real import path end to end: `ascii_library::Library::import_archive`
//! runs the shared importer (private staging, streamed extraction that counts actual output,
//! manifest/scene/resource validation, atomic commit) with the library index as its identity
//! guard, then hands the receipt to the index. Each library lives in an isolated directory under
//! Cargo's per-target temporary folder and starts with an installed baseline package plus an
//! assignment pinned to it, so every scenario can prove that existing packages, index entries and
//! assignments are byte-for-byte unchanged.
//!
//! EC-070's crash case re-runs this test binary as a child process that aborts (no destructors,
//! no unwinding) inside the import, then recovers the library in the parent.
//!
//! Each scenario prints one `QA-114 receipt` line carrying the SHA-256 of the exact fixture bytes,
//! the observed outcome and `result=pass|fail`, so a run can be turned into an evidence record with
//! `scripts/evidence.py record`. Run:
//! `cargo test -p ascii-package --test archive_packages -- --nocapture`.

#[path = "../../crates/ascii-package/tests/common/zipbuild.rs"]
mod zipbuild;

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io::{Cursor, Read, Seek, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use ascii_core::{
    AssignmentBinding, AssignmentId, ContentDigest, PackageId, PackageRelease, PackageVersion,
    ReleaseConflict,
};
use ascii_library::{
    Assignment, InstallOptions, Library, LibraryEntry, LibraryImportError, OVERLAY_FILE,
};
use ascii_package::{
    ArchiveErrorCode, AssetInventory, CancelToken, ErrorKind, ExtractErrorCode, ExtractOptions,
    FaultAction, ImportDisposition, ImportErrorCode, ImportOptions, ImportPhase, InventoryEntry,
    LibraryRoot, MAX_ASSET_BYTES, MAX_EXPANDED_BYTES, extract_archive, inspect_archive,
    release_descriptor, validate_manifest, verify_installed,
};
use image::ImageEncoder as _;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use zipbuild::{Rec, build, manifest as zip_manifest};

// ---------------------------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------------------------

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut out, byte| {
        write!(out, "{byte:02x}").expect("writing to a String cannot fail");
        out
    })
}

fn sha(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

/// Length-prefixed digest over several fixture byte strings.
fn fixture_hash(parts: &[&[u8]]) -> String {
    let mut digest = Sha256::new();
    for part in parts {
        digest.update((part.len() as u64).to_le_bytes());
        digest.update(part);
    }
    hex(&digest.finalize())
}

fn receipt(ec: &str, fixture: &str, result: &str, outcome: &str) {
    println!("QA-114 receipt ec={ec} fixture_sha256={fixture} result={result} outcome={outcome}");
}

fn crc(data: &[u8]) -> u32 {
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(data);
    hasher.finalize()
}

fn stored(name: &str, data: &[u8]) -> Rec {
    let mut record = Rec::file(name, data);
    record.crc = crc(data);
    record
}

fn deflated(name: &str, data: &[u8]) -> Rec {
    use flate2::{Compression, write::DeflateEncoder};
    use std::io::Write as _;
    let mut encoder = DeflateEncoder::new(Vec::new(), Compression::best());
    encoder.write_all(data).unwrap();
    let packed = encoder.finish().unwrap();
    let mut record = Rec::file(name, &packed);
    record.method = 8;
    record.declared_usize = Some(u32::try_from(data.len()).unwrap());
    record.crc = crc(data);
    record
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

const LICENSE_TEXT: &[u8] = b"Original QA-114 fixture, CC0-1.0.\n";

/// A valid image package. `edit` may change the manifest; `extra` adds archive records.
fn package(
    id: &str,
    version: &str,
    summary: &str,
    edit: impl FnOnce(&mut Value),
    extra: Vec<Rec>,
) -> Vec<u8> {
    let image = png();
    let mut manifest = json!({
        "format": "asciiwall", "format_version": "1.0", "id": id,
        "version": version, "name": "QA-114 fixture", "summary": summary,
        "authors": [{"name": "Fixture Author"}], "license": "CC0-1.0",
        "license_files": ["licenses/package.txt"],
        "engine": {"min_version": "1.0.0", "features_required": []},
        "source": {"kind": "image", "path": "assets/source.png"},
        "settings": {}, "capabilities": {"required": [], "optional": []}, "tags": [],
        "assets": [
            {"path": "assets/source.png", "media_type": "image/png",
             "sha256": sha(&image), "size": image.len(), "license": "CC0-1.0"},
            {"path": "licenses/package.txt", "media_type": "text/plain",
             "sha256": sha(LICENSE_TEXT), "size": LICENSE_TEXT.len(), "license": "CC0-1.0"},
        ],
    });
    edit(&mut manifest);
    let mut records = vec![
        stored("manifest.json", &serde_json::to_vec(&manifest).unwrap()),
        stored("assets/source.png", &image),
        stored("licenses/package.txt", LICENSE_TEXT),
    ];
    records.extend(extra);
    build(&records)
}

fn valid(id: &str, version: &str, summary: &str) -> Vec<u8> {
    package(id, version, summary, |_| {}, Vec::new())
}

// ---------------------------------------------------------------------------------------------
// Library harness
// ---------------------------------------------------------------------------------------------

const BASELINE_ID: &str = "qa114.baseline";
const BASELINE_VERSION: &str = "1.0.0";
const SLOT: &str = "monitor-1";

/// An isolated library with one installed baseline package and one assignment pinned to it.
struct Fixture {
    dir: PathBuf,
    library: Library,
    baseline_sha: String,
}

impl Fixture {
    fn new(tag: &str) -> Self {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("qa114-{tag}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mut library = Library::open(LibraryRoot::open(&dir).unwrap()).unwrap();
        let baseline = valid(BASELINE_ID, BASELINE_VERSION, "baseline");
        let imported = library
            .import_archive(
                &mut Cursor::new(baseline.clone()),
                &CancelToken::new(),
                &ImportOptions::default(),
                &InstallOptions::default(),
            )
            .expect("baseline imports");
        assert_eq!(imported.disposition, ImportDisposition::Installed);
        library
            .assign(SLOT, BASELINE_ID, BASELINE_VERSION, None)
            .expect("baseline assignment");
        Self {
            dir,
            library,
            baseline_sha: sha(&baseline),
        }
    }

    fn reopen(&mut self) {
        self.library = Library::open(LibraryRoot::open(&self.dir).unwrap()).unwrap();
    }

    fn import(
        &mut self,
        bytes: &[u8],
        options: &ImportOptions,
    ) -> Result<ascii_library::LibraryImport, LibraryImportError> {
        self.library.import_archive(
            &mut Cursor::new(bytes.to_vec()),
            &CancelToken::new(),
            options,
            &InstallOptions::default(),
        )
    }

    fn staging_children(&self) -> Vec<String> {
        list(&self.dir.join(".staging"))
    }

    fn snapshot(&self) -> State {
        let mut files = BTreeMap::new();
        walk(&self.dir.join("packages"), "packages", &mut files);
        for name in ["library-index.json", OVERLAY_FILE] {
            if let Ok(bytes) = fs::read(self.dir.join(".index").join(name)) {
                files.insert(format!(".index/{name}"), sha(&bytes));
            }
        }
        State {
            files,
            entries: self.library.entries(),
            assignments: self.library.assignments().unwrap(),
        }
    }

    /// The baseline tree still verifies and the assignment still pins its exact bytes.
    fn assert_baseline_intact(&self) {
        let root = LibraryRoot::open(&self.dir).unwrap();
        let receipt = verify_installed(&root, &self.baseline_sha).expect("baseline verifies");
        assert_eq!(receipt.pin().2, self.baseline_sha);
        let fresh = Library::open(root).unwrap();
        let pinned = fresh.assignments().unwrap();
        assert_eq!(pinned.len(), 1);
        assert_eq!(pinned[0].archive_sha256, self.baseline_sha);
        fresh
            .verify_entry(BASELINE_ID, BASELINE_VERSION)
            .expect("baseline index entry verifies");
    }
}

#[derive(Debug, PartialEq)]
struct State {
    files: BTreeMap<String, String>,
    entries: Vec<LibraryEntry>,
    assignments: Vec<Assignment>,
}

fn list(dir: &Path) -> Vec<String> {
    fs::read_dir(dir).map_or_else(
        |_| Vec::new(),
        |entries| {
            entries
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect()
        },
    )
}

fn walk(dir: &Path, prefix: &str, out: &mut BTreeMap<String, String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries {
        let entry = entry.unwrap();
        let name = format!("{prefix}/{}", entry.file_name().to_string_lossy());
        if entry.file_type().unwrap().is_dir() {
            out.insert(name.clone(), "dir".to_owned());
            walk(&entry.path(), &name, out);
        } else {
            out.insert(name, sha(&fs::read(entry.path()).unwrap()));
        }
    }
}

/// Reader that records the most private staging entries seen while the importer reads, so a
/// scenario can prove staging existed during the import and was removed afterwards.
struct Observing {
    inner: Cursor<Vec<u8>>,
    staging: PathBuf,
    peak: Arc<AtomicUsize>,
    reads: usize,
    cancel_after_reads: Option<(usize, CancelToken)>,
}

impl Observing {
    fn new(bytes: Vec<u8>, library: &Path) -> Self {
        Self {
            inner: Cursor::new(bytes),
            staging: library.join(".staging"),
            peak: Arc::new(AtomicUsize::new(0)),
            reads: 0,
            cancel_after_reads: None,
        }
    }
}

impl Read for Observing {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.reads += 1;
        self.peak
            .fetch_max(list(&self.staging).len(), Ordering::Relaxed);
        if let Some((after, token)) = &self.cancel_after_reads
            && self.reads >= *after
            && self.peak.load(Ordering::Relaxed) > 0
        {
            token.cancel();
        }
        self.inner.read(buf)
    }
}

impl Seek for Observing {
    fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
        self.inner.seek(position)
    }
}

fn import_observed(
    fixture: &mut Fixture,
    bytes: Vec<u8>,
    options: &ImportOptions,
) -> (
    Result<ascii_library::LibraryImport, LibraryImportError>,
    usize,
) {
    let mut reader = Observing::new(bytes, &fixture.dir);
    let peak = Arc::clone(&reader.peak);
    let result = fixture.library.import_archive(
        &mut reader,
        &CancelToken::new(),
        options,
        &InstallOptions::default(),
    );
    (result, peak.load(Ordering::Relaxed))
}

fn import_code(result: &Result<ascii_library::LibraryImport, LibraryImportError>) -> String {
    match result {
        Ok(_) => "accepted".to_owned(),
        Err(LibraryImportError::Import(error)) => {
            format!("{}@{}", error.code.as_str(), error.location)
        }
        Err(other) => other.code().to_owned(),
    }
}

// ---------------------------------------------------------------------------------------------
// EC-066
// ---------------------------------------------------------------------------------------------

/// EC-066 (P0): an undeclared asset or a declared/actual hash or size mismatch is rejected by
/// the real importer and its private staging tree is deleted; nothing else changes.
#[test]
fn ec_066_undeclared_asset_or_hash_mismatch_rejects_and_deletes_private_staging() {
    let mut fixture = Fixture::new("ec066");
    let before = fixture.snapshot();
    let image = png();

    let cases: Vec<(&str, Vec<u8>)> = vec![
        (
            "undeclared-file",
            package(
                "qa114.ec066",
                "1.0.0",
                "x",
                |_| {},
                vec![stored("assets/extra.bin", b"undeclared bytes")],
            ),
        ),
        (
            "hash-mismatch",
            package(
                "qa114.ec066",
                "1.0.0",
                "x",
                |m| m["assets"][0]["sha256"] = json!(sha(b"other bytes")),
                Vec::new(),
            ),
        ),
        (
            "size-mismatch",
            package(
                "qa114.ec066",
                "1.0.0",
                "x",
                |m| m["assets"][0]["size"] = json!(image.len() + 1),
                Vec::new(),
            ),
        ),
        (
            "declared-asset-absent",
            package(
                "qa114.ec066",
                "1.0.0",
                "x",
                |m| {
                    m["assets"].as_array_mut().unwrap().push(json!({
                        "path": "assets/absent.png", "media_type": "image/png",
                        "sha256": sha(&image), "size": image.len(), "license": "CC0-1.0"
                    }));
                },
                Vec::new(),
            ),
        ),
    ];

    let mut outcomes = Vec::new();
    let mut staged_and_removed = 0;
    let mut digest_parts: Vec<&[u8]> = Vec::new();
    for (name, bytes) in &cases {
        let (result, peak) =
            import_observed(&mut fixture, bytes.clone(), &ImportOptions::default());
        let code = import_code(&result);
        assert!(
            matches!(
                result,
                Err(LibraryImportError::Import(ref e))
                    if matches!(e.code, ImportErrorCode::Manifest | ImportErrorCode::Archive)
            ),
            "{name}: {code}"
        );
        assert!(
            fixture.staging_children().is_empty(),
            "{name}: private staging left behind"
        );
        assert_eq!(fixture.snapshot(), before, "{name}: library changed");
        if peak > 0 {
            staged_and_removed += 1;
        }
        outcomes.push(format!("{name}={code}:staged={}", peak > 0));
        digest_parts.push(bytes);
    }
    // The streamed integrity check runs while extracting into staging, so at least the
    // hash and size mismatches must have created staging that was then deleted.
    assert!(staged_and_removed >= 2, "{outcomes:?}");
    fixture.assert_baseline_intact();

    // Pure validator view of the same rule (inventory mismatch).
    let mut inventory = AssetInventory::default();
    inventory.assets.insert(
        "assets/source.png".to_owned(),
        InventoryEntry {
            size: image.len() as u64,
            sha256: sha(b"other bytes"),
        },
    );
    let manifest = serde_json::to_vec(&json!({"format": "asciiwall"})).unwrap();
    assert!(validate_manifest(&manifest, &inventory).is_err());

    receipt(
        "EC-066",
        &fixture_hash(&digest_parts),
        "pass",
        &format!(
            "rejected-and-private-staging-deleted:{};library-unchanged",
            outcomes.join(",")
        ),
    );
}

// ---------------------------------------------------------------------------------------------
// EC-067
// ---------------------------------------------------------------------------------------------

/// A manifest record with a correct CRC (extraction checks it; inspection does not).
fn manifest_record() -> Rec {
    stored("manifest.json", b"{}")
}

const LIE_DECLARED: u32 = 100_000;

fn bomb_records(cap: u64) -> (Rec, Rec) {
    // Declares 100 000 bytes (more than its ~20 KiB compressed stream, so it is plausible to
    // the planner), really inflates to 20 MiB.
    let mut lying = deflated("assets/lie.bin", &vec![0_u8; 20 << 20]);
    lying.declared_usize = Some(LIE_DECLARED);
    // Declares exactly the cap, really inflates to 64 MiB.
    let mut bomb = deflated("assets/bomb.bin", &vec![0_u8; 64 << 20]);
    bomb.declared_usize = Some(u32::try_from(cap).unwrap());
    (lying, bomb)
}

/// EC-067 (P0): a ZIP bomb or lying size header is stopped by counting actual decompressed
/// output, at the cap, during extraction into private staging. Inspection-time caps reject the
/// declared variants before any extraction.
#[test]
fn ec_067_zip_bomb_and_lying_headers_count_actual_output_and_stop_at_cap() {
    let mut fixture = Fixture::new("ec067");
    let before = fixture.snapshot();
    let cap: u64 = 1 << 20;
    let (lying, bomb) = bomb_records(cap);

    // 1. Extractor level: the counter is exposed in the error.
    let mut options = ExtractOptions::default();
    options.limits.asset_bytes = cap;
    let lie_archive = build(&[manifest_record(), lying.clone()]);
    let error = extract_archive(
        &mut Cursor::new(lie_archive.clone()),
        &fixture.dir,
        &options,
    )
    .expect_err("lying header accepted");
    assert_eq!(error.code, ExtractErrorCode::SizeMismatch);
    // Inflation really ran and stopped at the declared size (plus the 2-byte manifest).
    assert!(error.bytes_counted > 2, "counted {}", error.bytes_counted);
    assert!(
        error.bytes_counted <= u64::from(LIE_DECLARED) + 2,
        "counted {}",
        error.bytes_counted
    );
    let lie_counted = error.bytes_counted;

    let bomb_archive = build(&[manifest_record(), bomb.clone()]);
    let error = extract_archive(
        &mut Cursor::new(bomb_archive.clone()),
        &fixture.dir,
        &options,
    )
    .expect_err("bomb accepted");
    assert_eq!(error.code, ExtractErrorCode::EntryTooLarge);
    // The counter is cumulative over the archive: the 2-byte manifest plus at most the cap.
    assert!(
        error.bytes_counted <= cap + 2,
        "counted {}",
        error.bytes_counted
    );
    let bomb_counted = error.bytes_counted;
    assert!(fixture.staging_children().is_empty());

    // Total cap: each entry is under its own cap, their sum is not; refused from the declared
    // sizes before any output is written.
    let mut total = ExtractOptions::default();
    total.limits.total_expanded_bytes = 3 << 20;
    let parts: Vec<Rec> = (0..4)
        .map(|i| deflated(&format!("assets/part{i}.bin"), &vec![7_u8; 1 << 20]))
        .collect();
    let mut records = vec![manifest_record()];
    records.extend(parts);
    let total_archive = build(&records);
    let error = extract_archive(
        &mut Cursor::new(total_archive.clone()),
        &fixture.dir,
        &total,
    )
    .expect_err("total over cap accepted");
    assert_eq!(error.code, ExtractErrorCode::ExpandedTooLarge);
    assert!(
        error.bytes_counted <= 3 << 20,
        "counted {}",
        error.bytes_counted
    );
    let total_counted = error.bytes_counted;
    assert!(fixture.staging_children().is_empty());

    // 2. Full library import with the same caps: rejected, staging removed, library unchanged.
    let mut import = ImportOptions::default();
    import.extract.limits.asset_bytes = cap;
    let full_bomb = package("qa114.ec067", "1.0.0", "bomb", |_| {}, vec![bomb]);
    let full_lie = package("qa114.ec067", "1.0.0", "lie", |_| {}, vec![lying]);
    let mut import_codes = Vec::new();
    for (name, bytes) in [("bomb", &full_bomb), ("lie", &full_lie)] {
        let (result, peak) = import_observed(&mut fixture, bytes.clone(), &import);
        assert!(
            matches!(result, Err(LibraryImportError::Import(ref e)) if e.code == ImportErrorCode::Archive),
            "{name}: {}",
            import_code(&result)
        );
        assert!(
            fixture.staging_children().is_empty(),
            "{name}: staging left"
        );
        assert_eq!(fixture.snapshot(), before, "{name}: library changed");
        import_codes.push(format!(
            "{name}={}:staged={}",
            import_code(&result),
            peak > 0
        ));
    }

    // 3. Declared sizes are refused at inspection before any staging exists.
    let mut lying_central = Rec::file("assets/a.bin", b"abcd");
    lying_central.usize_central = Some(1_000_000);
    assert_eq!(
        inspect_archive(&mut Cursor::new(build(&[zip_manifest(), lying_central])))
            .unwrap_err()
            .code,
        ArchiveErrorCode::HeaderMismatch
    );
    let mut declared = Rec::file("assets/declared.bin", b"x");
    declared.method = 8;
    declared.declared_usize = Some(u32::try_from(MAX_ASSET_BYTES).unwrap() + 1);
    assert_eq!(
        inspect_archive(&mut Cursor::new(build(&[zip_manifest(), declared])))
            .unwrap_err()
            .code,
        ArchiveErrorCode::EntryTooLarge
    );
    const { assert!(MAX_EXPANDED_BYTES > MAX_ASSET_BYTES) };
    fixture.assert_baseline_intact();

    receipt(
        "EC-067",
        &fixture_hash(&[
            &lie_archive,
            &bomb_archive,
            &total_archive,
            &full_bomb,
            &full_lie,
        ]),
        "pass",
        &format!(
            "actual-output-counted:lie={lie_counted}B<={LIE_DECLARED}+2,bomb={bomb_counted}B<=cap{cap}+2,declared-total-refused-before-output={total_counted}B;import:{};staging-deleted;library-unchanged",
            import_codes.join(",")
        ),
    );
}

// ---------------------------------------------------------------------------------------------
// EC-068
// ---------------------------------------------------------------------------------------------

/// EC-068 (P1): a package missing its license text, font or source asset is rejected as an
/// invalid portable package by the real importer, with nothing installed.
#[test]
fn ec_068_missing_license_font_or_source_asset_is_rejected() {
    let mut fixture = Fixture::new("ec068");
    let before = fixture.snapshot();
    let image = png();
    let drop_record = |path: &'static str| {
        move |m: &mut Value| {
            m["assets"]
                .as_array_mut()
                .unwrap()
                .retain(|asset| asset["path"] != path);
        }
    };
    let cases: Vec<(&str, Vec<u8>)> = vec![
        (
            "license-file-not-declared",
            package(
                "qa114.ec068",
                "1.0.0",
                "x",
                |m| m["license_files"] = json!(["licenses/absent.txt"]),
                Vec::new(),
            ),
        ),
        (
            "licenseref-without-text",
            package(
                "qa114.ec068",
                "1.0.0",
                "x",
                |m| m["license"] = json!("LicenseRef-custom"),
                Vec::new(),
            ),
        ),
        (
            "no-license-field",
            package(
                "qa114.ec068",
                "1.0.0",
                "x",
                |m| {
                    m.as_object_mut().unwrap().remove("license");
                },
                Vec::new(),
            ),
        ),
        (
            "font-not-present",
            package(
                "qa114.ec068",
                "1.0.0",
                "x",
                |m| m["font"] = json!({"path": "fonts/absent.ttf"}),
                Vec::new(),
            ),
        ),
        (
            "source-not-present",
            package(
                "qa114.ec068",
                "1.0.0",
                "x",
                |m| m["source"] = json!({"kind": "image", "path": "assets/absent.png"}),
                Vec::new(),
            ),
        ),
        (
            "source-bytes-and-record-absent",
            build(&[
                stored("manifest.json", &{
                    let mut base: Value =
                        serde_json::from_slice(&package_manifest_only("qa114.ec068", "1.0.0"))
                            .unwrap();
                    drop_record("assets/source.png")(&mut base);
                    serde_json::to_vec(&base).unwrap()
                }),
                stored("licenses/package.txt", LICENSE_TEXT),
            ]),
        ),
        (
            "license-bytes-absent",
            build(&[
                stored(
                    "manifest.json",
                    &package_manifest_only("qa114.ec068", "1.0.0"),
                ),
                stored("assets/source.png", &image),
            ]),
        ),
    ];
    let mut outcomes = Vec::new();
    let mut parts: Vec<&[u8]> = Vec::new();
    for (name, bytes) in &cases {
        let (result, _) = import_observed(&mut fixture, bytes.clone(), &ImportOptions::default());
        let code = import_code(&result);
        assert!(
            matches!(result, Err(LibraryImportError::Import(_))),
            "{name} accepted: {code}"
        );
        assert!(
            fixture.staging_children().is_empty(),
            "{name}: staging left"
        );
        assert_eq!(fixture.snapshot(), before, "{name}: library changed");
        outcomes.push(format!("{name}={code}"));
        parts.push(bytes);
    }
    fixture.assert_baseline_intact();
    receipt(
        "EC-068",
        &fixture_hash(&parts),
        "pass",
        &format!(
            "seven-invalid-portable-packages-rejected-by-importer:{};nothing-installed",
            outcomes.join(",")
        ),
    );
}

/// The manifest bytes of [`valid`] alone.
fn package_manifest_only(id: &str, version: &str) -> Vec<u8> {
    let image = png();
    serde_json::to_vec(&json!({
        "format": "asciiwall", "format_version": "1.0", "id": id,
        "version": version, "name": "QA-114 fixture", "summary": "x",
        "authors": [{"name": "Fixture Author"}], "license": "CC0-1.0",
        "license_files": ["licenses/package.txt"],
        "engine": {"min_version": "1.0.0", "features_required": []},
        "source": {"kind": "image", "path": "assets/source.png"},
        "settings": {}, "capabilities": {"required": [], "optional": []}, "tags": [],
        "assets": [
            {"path": "assets/source.png", "media_type": "image/png",
             "sha256": sha(&image), "size": image.len(), "license": "CC0-1.0"},
            {"path": "licenses/package.txt", "media_type": "text/plain",
             "sha256": sha(LICENSE_TEXT), "size": LICENSE_TEXT.len(), "license": "CC0-1.0"},
        ],
    }))
    .unwrap()
}

// ---------------------------------------------------------------------------------------------
// EC-069
// ---------------------------------------------------------------------------------------------

fn release(package: u8, version: u32, digest: u8) -> PackageRelease {
    PackageRelease::new(
        PackageId::new([package; 16]).unwrap(),
        PackageVersion::new(version).unwrap(),
        ContentDigest::new([digest; 32]),
    )
}

/// EC-069 (P0): the same package ID and version with a different archive hash is a conflict,
/// never a silent replace, at install time in the real store: the importer's committed-tree
/// check and the library index guard both decide through `ascii_core::ReleaseConflict`.
#[test]
fn ec_069_same_id_and_version_different_hash_is_a_conflict_in_the_store() {
    let mut fixture = Fixture::new("ec069");
    let first = valid("qa114.ec069", "2.0.0", "first bytes");
    let installed = fixture.import(&first, &ImportOptions::default()).unwrap();
    assert_eq!(installed.disposition, ImportDisposition::Installed);
    let before = fixture.snapshot();

    // 1. Same identity, different bytes: conflict from the committed tree.
    let second = valid("qa114.ec069", "2.0.0", "second bytes");
    let error = fixture
        .import(&second, &ImportOptions::default())
        .expect_err("silent replace");
    let LibraryImportError::Conflict {
        conflict: Some(conflict),
        stored_sha256,
        proposed_sha256,
    } = error
    else {
        panic!("expected a ReleaseConflict, got {error:?}");
    };
    let ReleaseConflict::ContentDigestChanged {
        stored, proposed, ..
    } = *conflict
    else {
        panic!("expected ContentDigestChanged, got {conflict:?}");
    };
    assert_eq!(hex(stored.as_bytes()), sha(&first));
    assert_eq!(hex(proposed.as_bytes()), sha(&second));
    assert_eq!(stored_sha256.as_deref(), Some(sha(&first).as_str()));
    assert_eq!(proposed_sha256.as_deref(), Some(sha(&second).as_str()));
    assert_eq!(fixture.snapshot(), before, "conflict changed the library");
    assert!(fixture.staging_children().is_empty());

    // 2. Identical re-import deduplicates; a new version coexists.
    let again = fixture.import(&first, &ImportOptions::default()).unwrap();
    assert_eq!(again.disposition, ImportDisposition::Deduplicated);
    assert_eq!(again.receipt, installed.receipt);
    let next = valid("qa114.ec069", "2.0.1", "second bytes");
    fixture.import(&next, &ImportOptions::default()).unwrap();
    assert!(fixture.library.get("qa114.ec069", "2.0.0").is_some());
    assert!(fixture.library.get("qa114.ec069", "2.0.1").is_some());

    // 3. Index guard: the index still lists the release although its tree is gone from
    //    `packages/` (moved aside), so only the store can detect the conflict.
    let tree = fixture.dir.join("packages").join(sha(&first));
    let aside = fixture.dir.join(format!("aside-{}", sha(&first)));
    fs::rename(&tree, &aside).unwrap();
    let error = fixture
        .import(&second, &ImportOptions::default())
        .expect_err("index-only conflict replaced");
    assert!(
        matches!(
            &error,
            LibraryImportError::Conflict {
                conflict: Some(conflict),
                ..
            } if matches!(**conflict, ReleaseConflict::ContentDigestChanged { .. })
        ),
        "{error:?}"
    );
    assert!(!fixture.dir.join("packages").join(sha(&second)).exists());
    fs::rename(&aside, &tree).unwrap();
    assert_eq!(
        fixture
            .library
            .get("qa114.ec069", "2.0.0")
            .map(|entry| entry.archive_sha256.clone()),
        Some(sha(&first))
    );

    // 4. The descriptor mapping is the ascii-core identity rule.
    let a = release_descriptor("qa114.ec069", "2.0.0", &sha(&first)).unwrap();
    let b = release_descriptor("qa114.ec069", "2.0.0", &sha(&second)).unwrap();
    let c = release_descriptor("qa114.ec069", "2.0.1", &sha(&second)).unwrap();
    assert!(matches!(
        a.conflict_with(b),
        Some(ReleaseConflict::ContentDigestChanged { .. })
    ));
    assert_eq!(a.conflict_with(a), None);
    assert_eq!(
        a.conflict_with(c),
        None,
        "other version is a separate record"
    );
    assert_eq!(release(7, 3, 0x11).conflict_with(release(8, 3, 0x22)), None);

    // An existing assignment binding cannot be silently rebound to the changed release.
    let assignment = AssignmentId::new([9; 16]).unwrap();
    let zero = ContentDigest::new([0; 32]);
    let bound = AssignmentBinding::new(assignment, a, zero, zero);
    assert!(
        bound
            .conflict_with(AssignmentBinding::new(assignment, b, zero, zero))
            .is_some()
    );
    fixture.assert_baseline_intact();

    receipt(
        "EC-069",
        &fixture_hash(&[&first, &second, &next]),
        "pass",
        "ReleaseConflict::ContentDigestChanged-from-committed-tree-and-index-guard;dedup-identical;versions-coexist;library-unchanged",
    );
}

// ---------------------------------------------------------------------------------------------
// EC-070
// ---------------------------------------------------------------------------------------------

const CRASH_DIR_ENV: &str = "QA114_CRASH_LIBRARY";
const CRASH_PHASE_ENV: &str = "QA114_CRASH_PHASE";
const CRASH_MARKER: &str = "QA-114 crash hook reached:";

fn phase_named(name: &str) -> ImportPhase {
    match name {
        "preflight" => ImportPhase::Preflight,
        "stage" => ImportPhase::Staged,
        "validate" => ImportPhase::Validated,
        "before-commit" => ImportPhase::BeforeCommit,
        "commit" => ImportPhase::AfterCommit,
        other => panic!("unknown phase {other}"),
    }
}

fn incoming() -> Vec<u8> {
    valid("qa114.incoming", "1.0.0", "incoming package")
}

/// Child half of the EC-070 crash case: aborts the process inside the import. Does nothing
/// unless the parent set the environment.
#[test]
fn ec_070_crash_child() {
    let (Ok(dir), Ok(phase)) = (std::env::var(CRASH_DIR_ENV), std::env::var(CRASH_PHASE_ENV))
    else {
        return;
    };
    let crash_at = phase_named(&phase);
    let mut library = Library::open(LibraryRoot::open(&dir).unwrap()).unwrap();
    let options = ImportOptions {
        hook: Some(Arc::new(move |current| {
            if current == crash_at {
                let mut stderr = std::io::stderr().lock();
                writeln!(stderr, "{CRASH_MARKER} {phase}").unwrap();
                stderr.flush().unwrap();
                // A real crash: no destructors, no unwinding, no cleanup.
                std::process::abort();
            }
            FaultAction::Continue
        })),
        ..ImportOptions::default()
    };
    let _ = library.import_archive(
        &mut Cursor::new(incoming()),
        &CancelToken::new(),
        &options,
        &InstallOptions::default(),
    );
    panic!("the import finished without reaching the crash phase");
}

fn hooked(phase: ImportPhase, action: FaultAction) -> ImportOptions {
    ImportOptions {
        hook: Some(Arc::new(move |current| {
            if current == phase {
                action
            } else {
                FaultAction::Continue
            }
        })),
        ..ImportOptions::default()
    }
}

/// EC-070 (P0): cancel, crash or disk-full during import leave existing packages, index entries
/// and assignments unchanged. Faults are injected at every pre-commit phase, cancellation also
/// mid-stream, disk-full also through the real staging write path (quota), and a crash is a real
/// process abort followed by recovery.
#[test]
fn ec_070_cancel_crash_or_disk_full_during_import_leave_packages_and_assignments_unchanged() {
    let mut fixture = Fixture::new("ec070");
    let before = fixture.snapshot();
    let bytes = incoming();
    let mut outcomes = Vec::new();

    // 1. Injected cancel / disk-full / I/O failure at each pre-commit phase.
    for phase in [
        ImportPhase::Preflight,
        ImportPhase::Staged,
        ImportPhase::Validated,
        ImportPhase::BeforeCommit,
    ] {
        for (action, expected) in [
            (FaultAction::Cancel, ImportErrorCode::Cancelled),
            (FaultAction::DiskFull, ImportErrorCode::DiskFull),
            (FaultAction::Io, ImportErrorCode::Io),
        ] {
            let result = fixture.import(&bytes, &hooked(phase, action));
            assert!(
                matches!(result, Err(LibraryImportError::Import(ref e)) if e.code == expected),
                "{phase:?}/{action:?}: {}",
                import_code(&result)
            );
            assert!(
                fixture.staging_children().is_empty(),
                "{phase:?}/{action:?}"
            );
            assert_eq!(fixture.snapshot(), before, "{phase:?}/{action:?}");
        }
        outcomes.push(format!("{}:cancel+disk-full+io=rejected", phase.as_str()));
    }

    // 2. Real mid-stream cancellation while extracting into staging.
    let cancel = CancelToken::new();
    let mut reader = Observing::new(bytes.clone(), &fixture.dir);
    reader.cancel_after_reads = Some((1, cancel.clone()));
    let peak = Arc::clone(&reader.peak);
    let result = fixture.library.import_archive(
        &mut reader,
        &cancel,
        &ImportOptions::default(),
        &InstallOptions::default(),
    );
    assert!(
        matches!(result, Err(LibraryImportError::Import(ref e)) if e.code == ImportErrorCode::Cancelled),
        "{}",
        import_code(&result)
    );
    assert!(
        peak.load(Ordering::Relaxed) > 0,
        "cancel happened while staged"
    );
    assert!(fixture.staging_children().is_empty());
    assert_eq!(fixture.snapshot(), before);
    outcomes.push("mid-stream-cancel=rejected".to_owned());

    // 3. Disk full through the real staging write path.
    let mut quota = ImportOptions::default();
    quota.extract.staging_quota_bytes = Some(64);
    let result = fixture.import(&bytes, &quota);
    assert!(
        matches!(result, Err(LibraryImportError::Import(ref e)) if e.code == ImportErrorCode::DiskFull),
        "{}",
        import_code(&result)
    );
    assert!(fixture.staging_children().is_empty());
    assert_eq!(fixture.snapshot(), before);
    outcomes.push("staging-quota-disk-full=rejected".to_owned());

    // 4. A real crash (process abort) at each phase, then recovery.
    let exe = std::env::current_exe().unwrap();
    for phase in ["stage", "validate", "before-commit", "commit"] {
        let output = std::process::Command::new(&exe)
            .args([
                "ec_070_crash_child",
                "--exact",
                "--test-threads=1",
                "--nocapture",
            ])
            .env(CRASH_DIR_ENV, &fixture.dir)
            .env(CRASH_PHASE_ENV, phase)
            .stdout(std::process::Stdio::null())
            .output()
            .unwrap();
        assert!(!output.status.success(), "{phase}: child did not crash");
        let stderr = String::from_utf8_lossy(&output.stderr);
        let marker = format!("{CRASH_MARKER} {phase}");
        assert!(
            stderr.lines().any(|line| line == marker),
            "{phase}: child exited with {} without reaching its crash hook: {stderr}",
            output.status
        );

        // Immediately after the crash, before any recovery: existing packages, index
        // entries and assignments are unchanged on disk.
        fixture.reopen();
        let after_crash = fixture.snapshot();
        let incoming_dir = format!("packages/{}", sha(&bytes));
        let new_files: Vec<_> = after_crash
            .files
            .keys()
            .filter(|key| !before.files.contains_key(*key))
            .cloned()
            .collect();
        for (key, hash) in &before.files {
            assert_eq!(
                after_crash.files.get(key),
                Some(hash),
                "{phase}: {key} changed"
            );
        }
        assert_eq!(
            after_crash.entries, before.entries,
            "{phase}: index changed"
        );
        assert_eq!(
            after_crash.assignments, before.assignments,
            "{phase}: assignment changed"
        );
        let committed = phase == "commit";
        assert!(
            new_files.iter().all(|key| key.starts_with(&incoming_dir)),
            "{phase}: {new_files:?}"
        );
        assert_eq!(!new_files.is_empty(), committed, "{phase}: {new_files:?}");
        let leftover = fixture.staging_children().len();

        let recovery = fixture.library.recover().unwrap();
        assert!(
            fixture.staging_children().is_empty(),
            "{phase}: staging survived recovery"
        );
        assert!(
            recovery.packages.damaged.is_empty(),
            "{phase}: {recovery:?}"
        );
        let recovered = fixture.snapshot();
        assert_eq!(recovered.assignments, before.assignments, "{phase}");
        if committed {
            // The rename happened before the crash: the committed tree is indexed on recovery.
            assert!(fixture.library.get("qa114.incoming", "1.0.0").is_some());
            assert!(recovered.entries.len() == before.entries.len() + 1);
        } else {
            assert_eq!(recovered.entries, before.entries, "{phase}");
            assert_eq!(recovered.files, before.files, "{phase}");
        }
        outcomes.push(format!(
            "crash@{phase}:existing-unchanged,staging-left={leftover},abandoned-removed={},committed={committed}",
            recovery.packages.abandoned_staging_removed
        ));
        if committed {
            break;
        }
    }

    // 5. The index write fails after the commit rename (storage failure mid-handoff): the
    //    previous index and assignments stay, the error says the tree is pending, and
    //    recovery indexes the committed tree.
    let late = valid("qa114.late", "1.0.0", "late index failure");
    let index_before = fixture.snapshot();
    let failing: ascii_library::IndexHook = Arc::new(|phase| {
        if phase == ascii_library::IndexPhase::TempWritten {
            ascii_library::IndexFault::Fail
        } else {
            ascii_library::IndexFault::Continue
        }
    });
    let mut broken = Library::open_with(
        LibraryRoot::open(&fixture.dir).unwrap(),
        Some(failing),
        std::time::Duration::from_secs(10),
    )
    .unwrap();
    let error = broken
        .import_archive(
            &mut Cursor::new(late.clone()),
            &CancelToken::new(),
            &ImportOptions::default(),
            &InstallOptions::default(),
        )
        .expect_err("index failure hidden");
    assert!(
        matches!(error, LibraryImportError::IndexPending { ref receipt, .. } if receipt.archive_sha256 == sha(&late)),
        "{error:?}"
    );
    drop(broken);
    fixture.reopen();
    let pending = fixture.snapshot();
    assert_eq!(pending.entries, index_before.entries, "index changed");
    assert_eq!(pending.assignments, index_before.assignments);
    for (key, hash) in &index_before.files {
        assert_eq!(pending.files.get(key), Some(hash), "{key} changed");
    }
    fixture.library.recover().unwrap();
    assert!(fixture.library.get("qa114.late", "1.0.0").is_some());
    assert_eq!(fixture.snapshot().assignments, before.assignments);
    outcomes.push(
        "index-write-failure-after-commit=index-pending,previous-index-kept,recovered".to_owned(),
    );

    // 6. The recovered import still succeeds, and a new package can take the commit lock.
    let done = fixture.import(&bytes, &ImportOptions::default()).unwrap();
    assert_eq!(done.entry.archive_sha256, sha(&bytes));
    let fresh = valid("qa114.fresh", "1.0.0", "ordinary commit after recovery");
    let done = fixture
        .import(&fresh, &ImportOptions::default())
        .expect("new package commits after recovery");
    assert_eq!(done.disposition, ImportDisposition::Installed);
    assert_eq!(done.entry.archive_sha256, sha(&fresh));
    fixture.assert_baseline_intact();
    outcomes.push("new-package-after-recovery=installed".to_owned());

    receipt(
        "EC-070",
        &fixture_hash(&[&bytes, &late, &fresh]),
        "pass",
        &outcomes.join(";"),
    );
}

/// The library index lock and a direct baseline digest check keep the harness honest.
#[test]
fn fixture_baseline_is_indexed_and_assigned() {
    let fixture = Fixture::new("harness");
    let entry = fixture.library.get(BASELINE_ID, BASELINE_VERSION).unwrap();
    assert_eq!(entry.archive_sha256, fixture.baseline_sha);
    let validated = validate_manifest(
        &package_manifest_only("qa114.harness", "1.0.0"),
        &AssetInventory::default(),
    );
    assert!(matches!(validated, Err(ref e) if e.kind == ErrorKind::InventoryMismatch));
    fixture.assert_baseline_intact();
}
