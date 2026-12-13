//! QA-114: scenario evidence for archive and package edge cases EC-066 through EC-070.
//!
//! Every fixture is a source constant or is built in memory by the test; nothing is written to
//! disk except an isolated temporary directory used to prove that validation touches no files.
//! Each scenario prints one `QA-114 receipt` line carrying the SHA-256 of the exact fixture bytes,
//! the observed outcome and `result=pass|fail`, so a run can be turned into an evidence record with
//! `scripts/evidence.py record`. A `fail` receipt means the required outcome could not be
//! demonstrated because the owning implementation (extractor, staging importer, installed-package
//! store) does not exist yet; the assertions here cover only what exists today. Run:
//! `cargo test -p ascii-package --test archive_packages -- --nocapture`.

#[path = "../../crates/ascii-package/tests/common/zipbuild.rs"]
mod zipbuild;

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use ascii_core::{
    AssignmentBinding, AssignmentId, ContentDigest, PackageId, PackageRelease, PackageVersion,
    ReleaseConflict,
};
use ascii_package::{
    ArchiveErrorCode, AssetInventory, ErrorKind, InventoryEntry, MAX_ASSET_BYTES,
    MAX_EXPANDED_BYTES, inspect_archive, validate_manifest,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use zipbuild::{Rec, build, manifest as zip_manifest};

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new() -> Self {
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("qa114-archive-{}-{sequence}", std::process::id()));
        fs::create_dir_all(&path).expect("create isolated test directory");
        Self(path)
    }

    fn entry_count(&self) -> usize {
        fs::read_dir(&self.0).expect("read test directory").count()
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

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

fn receipt(ec: &str, fixture_hash: &str, result: &str, outcome: &str) {
    println!(
        "QA-114 receipt ec={ec} fixture_sha256={fixture_hash} result={result} outcome={outcome}"
    );
}

const ASSET_HASH: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const OTHER_HASH: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn manifest(mutate: impl FnOnce(&mut Value)) -> Vec<u8> {
    let mut manifest = json!({
        "format": "asciiwall",
        "format_version": "1.0",
        "id": "example.package",
        "version": "1.2.3",
        "name": "Example",
        "summary": "Synthetic QA-114 package",
        "authors": [{ "name": "Fixture Author" }],
        "license": "CC0-1.0",
        "license_files": ["licenses/package.txt"],
        "engine": { "min_version": "1.0.0", "features_required": [] },
        "source": { "kind": "image", "path": "assets/source.png" },
        "capabilities": { "required": [], "optional": [] },
        "settings": {},
        "tags": [],
        "assets": [
            {
                "path": "assets/source.png",
                "media_type": "image/png",
                "sha256": ASSET_HASH,
                "size": 0,
                "license": "CC0-1.0"
            },
            {
                "path": "licenses/package.txt",
                "media_type": "text/plain",
                "sha256": ASSET_HASH,
                "size": 0,
                "license": "CC0-1.0"
            }
        ]
    });
    mutate(&mut manifest);
    serde_json::to_vec(&manifest).unwrap()
}

fn entry(hash: &str) -> InventoryEntry {
    InventoryEntry {
        size: 0,
        sha256: hash.to_owned(),
    }
}

fn inventory() -> AssetInventory {
    AssetInventory {
        assets: BTreeMap::from([
            ("assets/source.png".to_owned(), entry(ASSET_HASH)),
            ("licenses/package.txt".to_owned(), entry(ASSET_HASH)),
        ]),
        directories: Default::default(),
        duplicate_paths: Vec::new(),
        license_texts: Default::default(),
    }
}

/// EC-066 (P0): an undeclared asset or a declared/actual hash or size mismatch is rejected.
/// Only the rejection half is demonstrable: there is no staging importer yet, so deletion of
/// private staging cannot be observed and the receipt records `result=fail`.
#[test]
fn ec_066_undeclared_asset_or_hash_mismatch_is_rejected() {
    let directory = TestDirectory::new();
    let baseline = manifest(|_| {});
    validate_manifest(&baseline, &inventory()).expect("baseline synthetic package is valid");

    let mut undeclared = inventory();
    undeclared
        .assets
        .insert("assets/extra.bin".to_owned(), entry(ASSET_HASH));
    let mut mismatched_hash = inventory();
    mismatched_hash
        .assets
        .insert("assets/source.png".to_owned(), entry(OTHER_HASH));
    let mut mismatched_size = inventory();
    mismatched_size.assets.insert(
        "assets/source.png".to_owned(),
        InventoryEntry {
            size: 1,
            sha256: ASSET_HASH.to_owned(),
        },
    );
    let mut missing = inventory();
    missing.assets.remove("assets/source.png");
    let mut duplicate = inventory();
    duplicate
        .duplicate_paths
        .push("assets/source.png".to_owned());

    for (name, inventory) in [
        ("undeclared-file", &undeclared),
        ("hash-mismatch", &mismatched_hash),
        ("size-mismatch", &mismatched_size),
        ("declared-asset-missing", &missing),
        ("duplicate-entry", &duplicate),
    ] {
        let error = validate_manifest(&baseline, inventory)
            .expect_err(&format!("{name} inventory was accepted"));
        assert_eq!(error.kind, ErrorKind::InventoryMismatch, "{name}");
    }
    // Validation is pure over the supplied inventory and creates no files.
    assert_eq!(directory.entry_count(), 0);

    let hash = sha256(&[&baseline, ASSET_HASH.as_bytes(), OTHER_HASH.as_bytes()]);
    receipt(
        "EC-066",
        &hash,
        "fail",
        "reject-verified-5-inventory-mismatches-staging-deletion-not-demonstrable-no-importer",
    );
}

fn zip_codes(recs: &[Rec]) -> ArchiveErrorCode {
    inspect_archive(&mut Cursor::new(build(recs)))
        .expect_err("fixture must be rejected")
        .code
}

/// EC-067 (P0): lying size headers and over-cap declarations are rejected at inspection, before
/// any extraction. Counting actual output while extracting needs an extractor that does not exist
/// yet, so the receipt records `result=fail`.
#[test]
fn ec_067_lying_size_headers_and_caps_are_rejected_at_inspection() {
    let directory = TestDirectory::new();

    // Central directory claims one size, the local header another.
    let mut lying = Rec::file("assets/a.bin", b"abcd");
    lying.usize_central = Some(1_000_000);
    let lying_bytes = build(&[zip_manifest(), lying]);
    assert_eq!(
        inspect_archive(&mut Cursor::new(lying_bytes.clone()))
            .expect_err("lying header accepted")
            .code,
        ArchiveErrorCode::HeaderMismatch
    );

    // A deflate entry declaring more than the per-entry cap.
    let mut bomb = Rec::file("assets/bomb.bin", b"x");
    bomb.method = 8;
    bomb.declared_usize = Some(u32::try_from(MAX_ASSET_BYTES).unwrap() + 1);
    let bomb_bytes = build(&[zip_manifest(), bomb.clone()]);
    assert_eq!(
        zip_codes(&[zip_manifest(), bomb]),
        ArchiveErrorCode::EntryTooLarge
    );

    // Many entries whose declared sizes sum above the expanded cap.
    let claim = |name: &str, size: u64| {
        let mut record = Rec::file(name, b"x");
        record.method = 8;
        record.declared_usize = Some(u32::try_from(size).unwrap());
        record
    };
    let half = MAX_ASSET_BYTES;
    let over = [
        zip_manifest(),
        claim("assets/b0.bin", half),
        claim("assets/b1.bin", MAX_EXPANDED_BYTES - half),
        claim("assets/b2.bin", 1),
    ];
    assert_eq!(zip_codes(&over), ArchiveErrorCode::ExpandedTooLarge);

    // Inspection performs no filesystem writes.
    assert_eq!(directory.entry_count(), 0);

    let hash = sha256(&[&lying_bytes, &bomb_bytes, &build(&over)]);
    receipt(
        "EC-067",
        &hash,
        "fail",
        "HeaderMismatch-EntryTooLarge-ExpandedTooLarge-at-inspection-actual-output-counting-not-demonstrable-no-extractor",
    );
}

/// EC-068 (P1): a package missing its license text, font or source asset is rejected.
#[test]
fn ec_068_missing_license_font_or_source_asset_is_rejected() {
    let baseline = manifest(|_| {});
    validate_manifest(&baseline, &inventory()).expect("baseline synthetic package is valid");

    let missing_license_listing = manifest(|m| m["license_files"] = json!(["licenses/absent.txt"]));
    let licenseref_without_text = manifest(|m| m["license"] = json!("LicenseRef-custom"));
    let missing_font = manifest(|m| m["font"] = json!({ "path": "fonts/absent.ttf" }));
    let missing_source =
        manifest(|m| m["source"] = json!({ "kind": "image", "path": "assets/absent.png" }));
    let missing_preview = manifest(|m| m["preview"] = json!({ "path": "previews/absent.png" }));
    let no_license_at_all = manifest(|m| {
        m.as_object_mut().unwrap().remove("license");
    });

    let mut missing_source_file = inventory();
    missing_source_file.assets.remove("assets/source.png");
    let mut missing_license_file = inventory();
    missing_license_file.assets.remove("licenses/package.txt");

    let mut digest_input: Vec<&[u8]> = vec![&baseline];
    for (name, bytes, inv) in [
        (
            "license-file-not-declared",
            &missing_license_listing,
            inventory(),
        ),
        (
            "licenseref-without-text",
            &licenseref_without_text,
            inventory(),
        ),
        ("font-not-declared", &missing_font, inventory()),
        ("source-not-declared", &missing_source, inventory()),
        ("preview-not-declared", &missing_preview, inventory()),
        ("no-license-field", &no_license_at_all, inventory()),
        ("source-bytes-absent", &baseline, missing_source_file),
        ("license-bytes-absent", &baseline, missing_license_file),
    ] {
        validate_manifest(bytes, &inv).expect_err(&format!("{name} package was accepted"));
        digest_input.push(bytes);
    }
    let hash = sha256(&digest_input);
    receipt(
        "EC-068",
        &hash,
        "pass",
        "eight-invalid-portable-packages-rejected-by-manifest-validator",
    );
}

fn id(byte: u8) -> PackageId {
    PackageId::new([byte; 16]).unwrap()
}

fn release(package: u8, version: u32, digest: u8) -> PackageRelease {
    PackageRelease::new(
        id(package),
        PackageVersion::new(version).unwrap(),
        ContentDigest::new([digest; 32]),
    )
}

/// EC-069 (P0): the same package ID and version with a different content digest is a conflict,
/// never a silent replace. Verified at the core release/assignment identity layer; wiring into an
/// installed-package store awaits an importer, which is noted in the receipt.
#[test]
fn ec_069_same_id_and_version_different_hash_is_a_conflict() {
    let stored = release(7, 3, 0x11);
    assert_eq!(
        stored.conflict_with(stored),
        None,
        "identical re-import is idempotent"
    );

    let changed = release(7, 3, 0x22);
    assert!(matches!(
        stored.conflict_with(changed),
        Some(ReleaseConflict::ContentDigestChanged { stored: s, proposed: p, .. })
            if s != p
    ));
    // Different version or different ID is an independent record, not a conflict.
    assert_eq!(stored.conflict_with(release(7, 4, 0x22)), None);
    assert_eq!(stored.conflict_with(release(8, 3, 0x22)), None);

    // An existing assignment binding cannot be silently rebound to the changed release.
    let assignment = AssignmentId::new([9; 16]).unwrap();
    let zero = ContentDigest::new([0; 32]);
    let bound = AssignmentBinding::new(assignment, stored, zero, zero);
    assert!(
        bound
            .conflict_with(AssignmentBinding::new(assignment, changed, zero, zero))
            .is_some()
    );
    assert!(bound.conflict_with(bound).is_none());

    let hash = sha256(&[&stored.encode(), &changed.encode()]);
    receipt(
        "EC-069",
        &hash,
        "pass",
        "ContentDigestChanged-conflict-and-assignment-rebind-conflict-core-identity-layer-only-no-store-wiring",
    );
}

/// EC-070 (P0): cancel, crash or disk-full during import must leave existing packages and
/// assignments unchanged. No importer, staging area or installed-package store exists, so the
/// scenario cannot be exercised; the receipt records `result=fail` rather than inferring a pass.
#[test]
fn ec_070_import_interruption_not_demonstrable_without_importer() {
    let hash = sha256(&[b"EC-070: no importer, staging or installed store in the workspace"]);
    receipt(
        "EC-070",
        &hash,
        "fail",
        "not-demonstrable-no-importer-staging-or-installed-store-pkg-006-pkg-008-absent",
    );
}
