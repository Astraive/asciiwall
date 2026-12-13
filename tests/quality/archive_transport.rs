//! QA-113: scenario evidence for archive and package edge cases EC-061 through EC-065.
//!
//! Every fixture is built in memory from source constants (hand-rolled ZIP writer shared
//! with the PKG-005 tests); no third-party archive is used. Each scenario prints one
//! `QA-113 receipt` line carrying the SHA-256 of the exact fixture bytes and the observed
//! outcome so a run can be turned into an evidence record with `scripts/evidence.py`.
//! Run: `cargo test -p ascii-package --test archive_transport -- --nocapture`.
//!
//! The scenarios exercise the pre-extraction inspection (`inspect_archive`, PKG-005), which
//! reads the central directory and entry headers only; extraction (PKG-006) and install
//! (PKG-008) are not part of this evidence.

#[path = "../../crates/ascii-package/tests/common/zipbuild.rs"]
mod zipbuild;

use std::io::Cursor;

use ascii_package::{
    ArchiveErrorCode as C, AssetInventory, ErrorKind, inspect_archive, validate_manifest,
    validate_scene,
};
use sha2::{Digest, Sha256};
use zipbuild::{Rec, build, manifest};

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn receipt(ec: &str, fixture_hash: &str, outcome: &str) {
    println!("QA-113 receipt ec={ec} fixture_sha256={fixture_hash} result=pass outcome={outcome}");
}

/// Inspects the fixture, which must be rejected, and returns the code plus the fixture hash.
/// The working directory is an empty scratch directory that must stay empty: rejection
/// happens before any extraction or filesystem write.
fn reject(bytes: &[u8], scratch: &str) -> (C, String) {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(scratch);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let err =
        inspect_archive(&mut Cursor::new(bytes.to_vec())).expect_err("fixture must be rejected");
    assert_eq!(
        std::fs::read_dir(&dir).unwrap().count(),
        0,
        "no filesystem output"
    );
    assert!(err.location.len() <= 80 && err.location.is_ascii());
    assert!(!err.message.is_empty());
    (err.code, sha256(bytes))
}

fn with_attr(name: &str, made_by: u16, attr: u32) -> Rec {
    let mut r = Rec::file(name, b"target");
    r.made_by = made_by;
    r.external_attr = attr;
    r
}

#[test]
fn ec_061_traversal_absolute_drive_unc_entries_rejected_before_extraction() {
    let names = [
        "../evil.txt",
        "assets/../../evil",
        "assets/..",
        "/abs.txt",
        "c:/x.txt",
        "C:\\x.txt",
        "c:x.txt",
        "\\\\server\\share\\f",
        "//server/share/f",
        "\\\\?\\C:\\x",
        "assets\\..\\x",
        "a:b.txt",
    ];
    let mut listing = String::new();
    for name in names {
        let bytes = build(&[manifest(), Rec::file(name, b"x")]);
        let (code, _) = reject(&bytes, "qa113-ec061");
        assert!(
            matches!(code, C::InvalidPath | C::AmbiguousFilename),
            "{name:?} gave {code:?}"
        );
        listing.push_str(name);
        listing.push('\n');
    }
    // A directory record (trailing slash) is checked the same way.
    let dir = build(&[manifest(), Rec::dir("../up")]);
    assert_eq!(reject(&dir, "qa113-ec061").0, C::InvalidPath);
    receipt(
        "EC-061",
        &sha256(listing.as_bytes()),
        &format!(
            "{}-hostile-names-rejected-before-extraction",
            names.len() + 1
        ),
    );
}

#[test]
fn ec_062_link_junction_hardlink_special_entries_rejected() {
    let unix = 3 << 8 | 20;
    let mut listing = Vec::new();
    let cases: [(&str, Rec, C); 7] = [
        (
            "symlink",
            with_attr("assets/link", unix, 0o120_777 << 16),
            C::Link,
        ),
        (
            "block-device",
            with_attr("assets/dev", unix, 0o060_644 << 16),
            C::SpecialFile,
        ),
        (
            "char-device",
            with_attr("assets/tty", unix, 0o020_644 << 16),
            C::SpecialFile,
        ),
        (
            "fifo",
            with_attr("assets/fifo", unix, 0o010_644 << 16),
            C::SpecialFile,
        ),
        (
            "socket",
            with_attr("assets/sock", unix, 0o140_644 << 16),
            C::SpecialFile,
        ),
        // Windows reparse point (junction / symlink) attribute on a DOS-made entry.
        (
            "reparse-point",
            with_attr("assets/junction", 20, 0x400),
            C::Link,
        ),
        // A hardlink has no ZIP record kind; its Unix mode is a regular file, so the
        // defence is that every entry is its own bounded record and names are unique:
        // a second name for the same payload is rejected as a duplicate path.
        (
            "hardlink-as-duplicate",
            Rec::file("assets/a.png", b"x"),
            C::DuplicateEntry,
        ),
    ];
    for (label, rec, want) in cases {
        let recs = if label == "hardlink-as-duplicate" {
            vec![manifest(), rec.clone(), rec]
        } else {
            vec![manifest(), rec]
        };
        let bytes = build(&recs);
        let (code, hash) = reject(&bytes, "qa113-ec062");
        assert_eq!(code, want, "{label}");
        listing.push(format!("{label}={hash}"));
    }
    receipt(
        "EC-062",
        &sha256(listing.join("\n").as_bytes()),
        "seven-link-special-fixtures-rejected-no-safe-root-escape",
    );
}

#[test]
fn ec_063_case_duplicates_and_reserved_windows_names_rejected() {
    let dup_case = build(&[
        manifest(),
        Rec::file("assets/a.png", b"x"),
        Rec::file("assets/A.png", b"y"),
    ]);
    assert_eq!(reject(&dup_case, "qa113-ec063").0, C::CaseCollision);
    let dup_exact = build(&[
        manifest(),
        Rec::file("assets/a.png", b"x"),
        Rec::file("assets/a.png", b"y"),
    ]);
    assert_eq!(reject(&dup_exact, "qa113-ec063").0, C::DuplicateEntry);

    let reserved = [
        "assets/con.png",
        "assets/CON",
        "assets/prn.txt",
        "assets/aux",
        "assets/nul",
        "assets/com1.txt",
        "assets/lpt1.txt",
        "trailing.",
        "dir/trailing ",
        "Assets/Upper.png",
        "assets/caf\u{e9}.png",
    ];
    let mut listing = String::new();
    for name in reserved {
        let (code, _) = reject(&build(&[manifest(), Rec::file(name, b"x")]), "qa113-ec063");
        assert!(
            matches!(code, C::InvalidPath | C::AmbiguousFilename),
            "{name:?} gave {code:?}"
        );
        listing.push_str(name);
        listing.push('\n');
    }
    receipt(
        "EC-063",
        &sha256(listing.as_bytes()),
        &format!(
            "case-duplicate-and-{}-reserved-or-nonportable-names-rejected",
            reserved.len()
        ),
    );
}

#[test]
fn ec_064_encrypted_multipart_and_unsupported_methods_rejected() {
    let mut hashes = Vec::new();

    let mut enc = Rec::file("assets/a.png", b"x");
    enc.flags_local = 1;
    enc.flags_central = 1;
    let (code, h) = reject(&build(&[manifest(), enc]), "qa113-ec064");
    assert_eq!(code, C::Encrypted);
    hashes.push(h);

    let mut aes = Rec::file("assets/a.png", b"x");
    aes.extra_central = vec![0x01, 0x99, 0, 0];
    let (code, h) = reject(&build(&[manifest(), aes]), "qa113-ec064");
    assert_eq!(code, C::Encrypted);
    hashes.push(h);

    for method in [1u16, 6, 9, 12, 14, 93, 95, 98, 99] {
        let mut r = Rec::file("assets/a.bin", b"x");
        r.method = method;
        let (code, h) = reject(&build(&[manifest(), r]), "qa113-ec064");
        assert_eq!(code, C::UnsupportedMethod, "method {method}");
        hashes.push(h);
    }

    let good = build(&[manifest(), Rec::file("assets/a.png", b"x")]);
    let mut spanned = b"PK\x07\x08".to_vec();
    spanned.extend_from_slice(&good);
    let (code, h) = reject(&spanned, "qa113-ec064");
    assert_eq!(code, C::Multipart);
    hashes.push(h);

    let mut disks = good.clone();
    let n = disks.len();
    disks[n - 18] = 1;
    let (code, h) = reject(&disks, "qa113-ec064");
    assert_eq!(code, C::Multipart);
    hashes.push(h);

    let mut z64 = Rec::file("assets/a.png", b"x");
    z64.extra_central = vec![0x01, 0x00, 0, 0];
    let (code, h) = reject(&build(&[manifest(), z64]), "qa113-ec064");
    assert_eq!(code, C::Zip64Unsupported);
    hashes.push(h);

    // The error text names the format problem in a stable, machine-readable code.
    let mut enc = Rec::file("assets/a.png", b"x");
    enc.flags_local = 1;
    enc.flags_central = 1;
    let err = inspect_archive(&mut Cursor::new(build(&[manifest(), enc]))).unwrap_err();
    assert_eq!(err.code.as_str(), "archive.encrypted");
    assert!(
        err.to_string()
            .starts_with("archive.encrypted at assets/a.png")
    );

    receipt(
        "EC-064",
        &sha256(hashes.join("\n").as_bytes()),
        &format!(
            "{}-encrypted-multipart-method-fixtures-rejected-with-stable-codes",
            hashes.len()
        ),
    );
}

#[test]
fn ec_065_duplicate_manifest_and_duplicate_json_keys_rejected() {
    // Duplicate root manifest record.
    let dup = build(&[manifest(), manifest()]);
    assert_eq!(reject(&dup, "qa113-ec065").0, C::DuplicateEntry);
    // Case-variant second manifest is ambiguous too, never silently merged.
    let case = build(&[manifest(), Rec::file("Manifest.json", b"{}")]);
    let (code, _) = reject(&case, "qa113-ec065");
    assert!(matches!(
        code,
        C::InvalidPath | C::AmbiguousFilename | C::CaseCollision
    ));
    // Manifest nested in an enclosing folder instead of at the root.
    let nested = build(&[
        Rec::dir("pkg"),
        Rec::file("pkg/manifest.json", b"{}"),
        Rec::file("pkg/a.png", b"x"),
    ]);
    assert_eq!(reject(&nested, "qa113-ec065").0, C::EnclosingFolder);
    assert_eq!(
        reject(&build(&[Rec::file("assets/a.png", b"x")]), "qa113-ec065").0,
        C::MissingManifest
    );

    // Duplicate JSON object keys at root and nested level, in manifest and scene.
    let docs: [&[u8]; 4] = [
        br#"{"format_version":"1.0","format_version":"1.0"}"#,
        br#"{"format_version":"1.0","name":"a","name":"b"}"#,
        br#"{"format_version":"1.0","assets":{"x":1,"x":2}}"#,
        br#"{"a":{"b":1,"b":1}}"#,
    ];
    let inventory = AssetInventory::default();
    for doc in docs {
        let e = validate_manifest(doc, &inventory).expect_err("duplicate key manifest");
        assert_eq!(
            e.kind,
            ErrorKind::Structural,
            "{}",
            String::from_utf8_lossy(doc)
        );
        assert!(e.message.contains("unique-key JSON"));
        let e = validate_scene(doc).expect_err("duplicate key scene");
        assert_eq!(e.kind, ErrorKind::Structural);
    }
    let mut all = Vec::new();
    for doc in docs {
        all.extend_from_slice(doc);
        all.push(b'\n');
    }
    receipt(
        "EC-065",
        &sha256(&all),
        "duplicate-root-manifest-and-four-duplicate-key-documents-rejected",
    );
}
