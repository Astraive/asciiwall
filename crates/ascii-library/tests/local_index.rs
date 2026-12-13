//! LIBAPP-001/LIBAPP-002: local immutable library index, variants and pins. Trees are committed the way
//! `ascii-package` commits them (`packages/<sha256>` plus the receipt), without a
//! network, account or catalog host anywhere in the test.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    thread,
    time::Duration,
};

use ascii_library::{
    Dependency, ErrorCode, INDEX_DIR, INDEX_FILE, IndexFault, IndexHook, IndexPhase,
    InstallOptions, Library, LibraryQuery, Ownership, RebuildStatus, RemoveOptions, RemoveOutcome,
    RepairAction, SortKey, Validity,
};
use ascii_package::{
    CompatibilitySummary, ImportReceipt, ImportTrust, LibraryRoot, PackageMetadata, RECEIPT_FILE,
    ReceiptFile,
};
use sha2::{Digest, Sha256};

static NEXT: AtomicU32 = AtomicU32::new(0);

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn sha(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn scratch(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "ascii-library-{label}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn receipt(id: &str, version: &str, seed: &str, kind: &str, activation: &str) -> ImportReceipt {
    let archive = sha(format!("{id}@{version}#{seed}").as_bytes());
    let manifest = format!("{{\"id\":\"{id}\",\"seed\":\"{seed}\"}}").into_bytes();
    ImportReceipt {
        receipt_version: 1,
        archive_sha256: archive.clone(),
        metadata: PackageMetadata {
            id: id.to_owned(),
            version: version.to_owned(),
            name: format!("Pack {id}"),
            claimed_authors: vec!["someone".to_owned()],
            source_origin: "local-file".to_owned(),
            source_kind: kind.to_owned(),
            archive_size: 10,
            license: "MIT".to_owned(),
            required_capabilities: vec![],
            optional_capabilities: vec![],
            compatibility: CompatibilitySummary {
                evaluated: true,
                stored: "valid".to_owned(),
                activation: activation.to_owned(),
                reasons: vec![],
            },
            trust: ImportTrust::Unverified,
            provenance_claimed: false,
        },
        location: format!("packages/{archive}"),
        files: vec![ReceiptFile {
            path: "manifest.json".to_owned(),
            size: manifest.len() as u64,
            sha256: sha(&manifest),
        }],
        resource_isolation: "confined".to_owned(),
        decoded_bytes: 0,
        worker_calls: 0,
        confinement: "test".to_owned(),
        phase_trace: vec!["commit".to_owned()],
    }
}

/// Writes the committed tree for a receipt (what `import_archive` leaves behind).
fn commit(root: &Path, receipt: &ImportReceipt) {
    let dir = root.join(&receipt.location);
    fs::create_dir_all(&dir).unwrap();
    let seed = format!(
        "{{\"id\":\"{}\",\"seed\":\"{}\"}}",
        receipt.metadata.id,
        // recover the seed from the receipt's file hash by regenerating deterministically
        seed_of(receipt)
    );
    fs::write(dir.join("manifest.json"), seed).unwrap();
    fs::write(dir.join(RECEIPT_FILE), serde_json::to_vec(receipt).unwrap()).unwrap();
}

fn seed_of(receipt: &ImportReceipt) -> String {
    for seed in ["a", "b", "c", "d", "e", "f"] {
        let manifest =
            format!("{{\"id\":\"{}\",\"seed\":\"{seed}\"}}", receipt.metadata.id).into_bytes();
        if sha(&manifest) == receipt.files[0].sha256 {
            return seed.to_owned();
        }
    }
    panic!("unknown seed");
}

fn open(root: &Path) -> Library {
    Library::open(LibraryRoot::open(root).unwrap()).unwrap()
}

fn index_file(root: &Path) -> PathBuf {
    root.join(INDEX_DIR).join(INDEX_FILE)
}

#[test]
fn receipt_index_deduplicates_and_searches_offline() {
    let root = scratch("receipt");
    let mut library = open(&root);
    let a = receipt("org.demo.aurora", "1.0.0", "a", "scene", "supported");
    let b = receipt("org.demo.cubes", "1.0.0", "b", "image", "unsupported");
    commit(&root, &a);
    commit(&root, &b);

    let entry = library.install_receipt(a.clone()).unwrap();
    assert_eq!(entry.pin(), a.pin());
    assert_eq!(entry.location, a.location);
    assert_eq!(entry.ownership, Ownership::ManagedCopy);
    assert_eq!(entry.validity, Validity::SafetyValid);
    assert_eq!(entry.trust, ImportTrust::Unverified);
    // Idempotent replay: same entry, one record, index bytes unchanged.
    let before = fs::read(index_file(&root)).unwrap();
    assert_eq!(library.install_receipt(a.clone()).unwrap(), entry);
    assert_eq!(fs::read(index_file(&root)).unwrap(), before);

    let tagged = InstallOptions {
        tags: vec!["Space".to_lowercase(), "calm".to_owned(), "calm".to_owned()],
        ..InstallOptions::default()
    };
    library.install_receipt_with(b.clone(), &tagged).unwrap();
    assert_eq!(library.len(), 2);
    assert_eq!(
        library.get("org.demo.cubes", "1.0.0").unwrap().tags,
        ["calm", "space"]
    );

    // Unsupported packages stay listed and inspectable; stored validity, activation
    // compatibility and trust are separate fields.
    let unsupported = library
        .search(&LibraryQuery {
            activation: Some("unsupported".to_owned()),
            ..LibraryQuery::default()
        })
        .unwrap();
    assert_eq!(unsupported.len(), 1);
    assert_eq!(unsupported[0].compatibility.stored, "valid");
    assert_eq!(unsupported[0].trust, ImportTrust::Unverified);

    let by_text = library
        .search(&LibraryQuery {
            text: Some("AURORA".to_owned()),
            ..LibraryQuery::default()
        })
        .unwrap();
    assert_eq!(by_text.len(), 1);
    let by_tag = library
        .search(&LibraryQuery {
            tags: vec!["space".to_owned()],
            sort: SortKey::Id,
            descending: true,
            ..LibraryQuery::default()
        })
        .unwrap();
    assert_eq!(by_tag[0].id, "org.demo.cubes");

    // A new process sees the same exact hashes from the file alone.
    let reopened = open(&root);
    assert!(!reopened.rebuilt_on_open());
    assert_eq!(reopened.entries(), library.entries());
    assert_eq!(
        reopened
            .get("org.demo.aurora", "1.0.0")
            .unwrap()
            .archive_sha256,
        a.archive_sha256
    );
    reopened.verify_entry("org.demo.aurora", "1.0.0").unwrap();
}

#[test]
fn receipt_index_never_merges_conflicting_hashes() {
    let root = scratch("conflict");
    let mut library = open(&root);
    let first = receipt("org.demo.same", "1.0.0", "a", "scene", "supported");
    let other = receipt("org.demo.same", "1.0.0", "b", "scene", "supported");
    let next = receipt("org.demo.same", "1.1.0", "c", "scene", "supported");
    for r in [&first, &other, &next] {
        commit(&root, r);
    }
    library.install_receipt(first.clone()).unwrap();
    let error = library.install_receipt(other.clone()).unwrap_err();
    assert_eq!(error.code, ErrorCode::IdentityConflict);
    // The original stays indexed and its bytes are untouched; distinct versions coexist.
    assert_eq!(
        library
            .get("org.demo.same", "1.0.0")
            .unwrap()
            .archive_sha256,
        first.archive_sha256
    );
    library.install_receipt(next).unwrap();
    assert_eq!(library.len(), 2);
    assert!(root.join(&other.location).join("manifest.json").is_file());
}

#[test]
fn receipt_index_refuses_staged_and_uncommitted_receipts() {
    let root = scratch("staged");
    let mut library = open(&root);
    let mut staged = receipt("org.demo.staged", "1.0.0", "a", "scene", "supported");
    staged.location = ".staging/abc".to_owned();
    assert_eq!(
        library.install_receipt(staged).unwrap_err().code,
        ErrorCode::StagedReceipt
    );

    // Valid-looking receipt whose tree was never committed.
    let ghost = receipt("org.demo.ghost", "1.0.0", "a", "scene", "supported");
    assert_eq!(
        library.install_receipt(ghost).unwrap_err().code,
        ErrorCode::ReceiptNotCommitted
    );

    // Receipt that disagrees with the committed one.
    let real = receipt("org.demo.real", "1.0.0", "a", "scene", "supported");
    commit(&root, &real);
    let mut forged = real.clone();
    forged.metadata.name = "Forged".to_owned();
    assert_eq!(
        library.install_receipt(forged).unwrap_err().code,
        ErrorCode::ReceiptNotCommitted
    );
    let mut bad_location = real.clone();
    bad_location.location = "packages/elsewhere".to_owned();
    assert_eq!(
        library.install_receipt(bad_location).unwrap_err().code,
        ErrorCode::ReceiptInvalid
    );
    assert!(library.is_empty());
}

#[test]
fn receipt_index_rebuilds_missing_and_corrupt_index() {
    let root = scratch("rebuild");
    let a = receipt("org.demo.a", "1.0.0", "a", "scene", "supported");
    let b = receipt("org.demo.b", "1.0.0", "b", "scene", "supported");
    commit(&root, &a);
    commit(&root, &b);
    // Crash between tree commit and index update: no index file at all.
    let library = open(&root);
    assert!(library.rebuilt_on_open());
    assert_eq!(library.len(), 2);
    drop(library);

    // Corrupt search metadata is set aside and rebuilt; package bytes are untouched.
    fs::write(index_file(&root), b"{ not json").unwrap();
    let library = open(&root);
    assert!(library.rebuilt_on_open());
    assert_eq!(library.len(), 2);
    assert!(
        root.join(INDEX_DIR)
            .join("library-index.json.corrupt")
            .is_file()
    );
    assert!(root.join(&a.location).join("manifest.json").is_file());

    // A newer schema is refused and left alone, never rebuilt over.
    drop(library);
    fs::write(index_file(&root), br#"{"schema_version":99,"entries":[]}"#).unwrap();
    let error = Library::open(LibraryRoot::open(&root).unwrap()).unwrap_err();
    assert_eq!(error.code, ErrorCode::IndexVersion);
    assert_eq!(
        fs::read(index_file(&root)).unwrap(),
        br#"{"schema_version":99,"entries":[]}"#
    );
}

#[test]
fn receipt_index_rebuild_preserves_user_metadata_and_flags_damage() {
    let root = scratch("preserve");
    let mut library = open(&root);
    let a = receipt("org.demo.a", "1.0.0", "a", "scene", "supported");
    let b = receipt("org.demo.b", "1.0.0", "b", "scene", "supported");
    commit(&root, &a);
    commit(&root, &b);
    library.install_receipt(a.clone()).unwrap();
    library.install_receipt(b.clone()).unwrap();
    library
        .set_tags("org.demo.a", "1.0.0", &["keep".to_owned()])
        .unwrap();
    library.mark_used("org.demo.a", "1.0.0", 20_000).unwrap();
    library.mark_used("org.demo.a", "1.0.0", 10).unwrap();
    assert_eq!(
        library.get("org.demo.a", "1.0.0").unwrap().last_used_day,
        Some(20_000)
    );

    // A user-edited tree is reported damaged, never repaired, deleted or indexed.
    fs::write(root.join(&b.location).join("manifest.json"), b"edited").unwrap();
    assert!(library.verify_entry("org.demo.b", "1.0.0").is_err());
    let report = library.rebuild().unwrap();
    assert_eq!((report.indexed, report.damaged), (1, 1));
    let kept = library.get("org.demo.a", "1.0.0").unwrap();
    assert_eq!(kept.tags, ["keep"]);
    assert_eq!(kept.last_used_day, Some(20_000));
    assert_eq!(
        fs::read(root.join(&b.location).join("manifest.json")).unwrap(),
        b"edited"
    );
}

#[test]
fn receipt_index_tracks_referenced_originals_and_missing_sources() {
    let root = scratch("refs");
    let original = scratch("orig").join("source.asciiwall");
    fs::write(&original, b"zip").unwrap();
    let mut library = open(&root);
    let a = receipt("org.demo.ref", "1.0.0", "a", "scene", "supported");
    commit(&root, &a);
    let options = InstallOptions {
        ownership: Ownership::ReferencedOriginal,
        original_path: Some(original.to_string_lossy().into_owned()),
        ..InstallOptions::default()
    };
    library.install_receipt_with(a.clone(), &options).unwrap();
    assert_eq!(library.refresh_sources().unwrap(), 0);

    fs::remove_file(&original).unwrap();
    assert_eq!(library.refresh_sources().unwrap(), 1);
    let entry = library.get("org.demo.ref", "1.0.0").unwrap();
    assert!(entry.source_missing);
    // Missing is surfaced, the managed bytes are not touched, and it can be hidden.
    assert!(root.join(&a.location).join("manifest.json").is_file());
    let visible = library
        .search(&LibraryQuery {
            hide_missing: true,
            ..LibraryQuery::default()
        })
        .unwrap();
    assert!(visible.is_empty());
    assert_eq!(library.search(&LibraryQuery::default()).unwrap().len(), 1);

    // A managed copy with an original path (or vice versa) is refused.
    let bad = InstallOptions {
        original_path: Some("x".to_owned()),
        ..InstallOptions::default()
    };
    let b = receipt("org.demo.bad", "1.0.0", "b", "scene", "supported");
    commit(&root, &b);
    assert_eq!(
        library.install_receipt_with(b, &bad).unwrap_err().code,
        ErrorCode::ReceiptInvalid
    );
    let bad_tag = InstallOptions {
        tags: vec!["Bad Tag".to_owned()],
        ..InstallOptions::default()
    };
    let c = receipt("org.demo.tag", "1.0.0", "c", "scene", "supported");
    commit(&root, &c);
    assert_eq!(
        library.install_receipt_with(c, &bad_tag).unwrap_err().code,
        ErrorCode::TagInvalid
    );
}

#[test]
fn atomic_index_concurrent_writers_keep_one_entry_per_identity() {
    let root = scratch("concurrent");
    drop(open(&root));
    let shared = receipt("org.demo.shared", "1.0.0", "a", "scene", "supported");
    commit(&root, &shared);
    let mut unique = Vec::new();
    for n in 0..6 {
        let r = receipt(
            &format!("org.demo.u{n}"),
            "1.0.0",
            "b",
            "scene",
            "supported",
        );
        commit(&root, &r);
        unique.push(r);
    }
    let mut handles = Vec::new();
    for r in unique.iter().cloned() {
        let shared = shared.clone();
        let root = root.clone();
        handles.push(thread::spawn(move || {
            // Each writer is its own Library with its own stale in-memory view.
            let mut library = open(&root);
            library.install_receipt(shared).unwrap();
            library.install_receipt(r).unwrap();
        }));
    }
    for handle in handles {
        handle.join().unwrap();
    }
    let library = open(&root);
    assert!(!library.rebuilt_on_open());
    assert_eq!(library.len(), 7);
    for r in unique.iter().chain([&shared]) {
        assert_eq!(
            library.get(&r.metadata.id, "1.0.0").unwrap().archive_sha256,
            r.archive_sha256
        );
    }
    let leftovers: Vec<_> = fs::read_dir(root.join(INDEX_DIR))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(leftovers, [INDEX_FILE], "no temp or lock file may remain");
}

#[test]
fn atomic_index_faulted_write_keeps_prior_index_and_packages() {
    for phase in [IndexPhase::Serialized, IndexPhase::TempWritten] {
        let root = scratch("fault");
        let fail = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&fail);
        let hook: IndexHook = Arc::new(move |p| {
            if p == phase && flag.load(Ordering::SeqCst) {
                IndexFault::Fail
            } else {
                IndexFault::Continue
            }
        });
        let mut library = Library::open_with(
            LibraryRoot::open(&root).unwrap(),
            Some(hook),
            Duration::from_secs(5),
        )
        .unwrap();
        let first = receipt("org.demo.first", "1.0.0", "a", "scene", "supported");
        let second = receipt("org.demo.second", "1.0.0", "b", "scene", "supported");
        commit(&root, &first);
        commit(&root, &second);
        library.install_receipt(first.clone()).unwrap();
        let prior = fs::read(index_file(&root)).unwrap();
        let package = fs::read(root.join(&second.location).join("manifest.json")).unwrap();

        fail.store(true, Ordering::SeqCst);
        let error = library.install_receipt(second.clone()).unwrap_err();
        assert_eq!(error.code, ErrorCode::IndexIo);
        // Prior index byte-identical, no temp/lock left, in-memory view unchanged, source untouched.
        assert_eq!(fs::read(index_file(&root)).unwrap(), prior);
        assert_eq!(fs::read_dir(root.join(INDEX_DIR)).unwrap().count(), 1);
        assert_eq!(library.len(), 1);
        assert_eq!(
            fs::read(root.join(&second.location).join("manifest.json")).unwrap(),
            package
        );

        // Receipt replay after the failure succeeds.
        fail.store(false, Ordering::SeqCst);
        library.install_receipt(second).unwrap();
        assert_eq!(open(&root).len(), 2);
    }
}

#[test]
fn atomic_index_ignores_stray_temp_and_stale_lock_is_bounded() {
    let root = scratch("stray");
    let mut library = open(&root);
    let a = receipt("org.demo.a", "1.0.0", "a", "scene", "supported");
    commit(&root, &a);
    library.install_receipt(a).unwrap();
    // A crash mid-write leaves a partial temp file; the real index is still valid.
    fs::write(
        root.join(INDEX_DIR).join("library-index.json.tmp-1-1"),
        b"{\"schema_ver",
    )
    .unwrap();
    let reopened = open(&root);
    assert!(!reopened.rebuilt_on_open());
    assert_eq!(reopened.len(), 1);

    // A live lock held by another writer times out with a typed error, not a hang.
    fs::write(root.join(INDEX_DIR).join("index.lock"), b"").unwrap();
    let mut impatient = Library::open_with(
        LibraryRoot::open(&root).unwrap(),
        None,
        Duration::from_millis(50),
    );
    assert_eq!(
        impatient.as_mut().err().map(|e| e.code),
        Some(ErrorCode::IndexLocked)
    );
}

// ---- LIBAPP-002: variants, exact version pins and safe deletion ----

/// Sorted `(relative path, size)` inventory of a directory tree (files only).
fn inventory(dir: &Path) -> Vec<(String, u64)> {
    fn walk(base: &Path, dir: &Path, out: &mut Vec<(String, u64)>) {
        let Ok(read) = fs::read_dir(dir) else { return };
        for entry in read.flatten() {
            let path = entry.path();
            let meta = fs::symlink_metadata(&path).unwrap();
            if meta.is_dir() {
                walk(base, &path, out);
            } else {
                let rel = path.strip_prefix(base).unwrap();
                out.push((rel.to_string_lossy().replace('\\', "/"), meta.len()));
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

fn install(
    library: &mut Library,
    root: &Path,
    id: &str,
    version: &str,
    seed: &str,
) -> ImportReceipt {
    let r = receipt(id, version, seed, "scene", "supported");
    commit(root, &r);
    library.install_receipt(r.clone()).unwrap();
    r
}

fn overlay_of(pairs: &[(&str, &str)]) -> std::collections::BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

fn removed(outcome: RemoveOutcome) -> ascii_library::RemovalReport {
    match outcome {
        RemoveOutcome::Removed(report) => *report,
        RemoveOutcome::Refused { dependencies } => panic!("unexpected refusal: {dependencies:?}"),
    }
}

#[test]
fn lifecycle_versions_coexist_and_pins_keep_their_hash() {
    let root = scratch("lifecycle-pins");
    let mut library = open(&root);
    let v1 = install(&mut library, &root, "org.demo.wall", "1.0.0", "a");
    let pin = library
        .assign("desktop:main", "org.demo.wall", "1.0.0", None)
        .unwrap();
    assert_eq!(pin.archive_sha256, v1.archive_sha256);
    let before = inventory(&root.join(&v1.location));

    // A newer version (and a refreshed catalog) arrives: nothing re-pins.
    let v2 = install(&mut library, &root, "org.demo.wall", "2.0.0", "b");
    library.refresh_sources().unwrap();
    library.rebuild().unwrap();
    assert_eq!(library.len(), 2);
    assert_ne!(v1.archive_sha256, v2.archive_sha256);
    let pins = library.assignments().unwrap();
    assert_eq!(pins, vec![pin.clone()]);
    assert_eq!(pins[0].version, "1.0.0");
    assert_eq!(pins[0].archive_sha256, v1.archive_sha256);
    assert_eq!(inventory(&root.join(&v1.location)), before);

    // The pin survives a reopen and still addresses the exact old version.
    let reopened = open(&root);
    assert_eq!(reopened.assignments().unwrap(), vec![pin]);
    assert!(reopened.get("org.demo.wall", "1.0.0").is_some());

    // A slot may only be pinned to an installed exact version.
    let mut library = reopened;
    let err = library
        .assign("desktop:main", "org.demo.wall", "9.9.9", None)
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::EntryNotFound);
    assert_eq!(library.assignments().unwrap()[0].version, "1.0.0");
}

#[test]
fn lifecycle_variant_edit_changes_overlay_only() {
    let root = scratch("lifecycle-variant");
    let mut library = open(&root);
    let base = install(&mut library, &root, "org.demo.wall", "1.0.0", "a");
    let entry_before = library.get("org.demo.wall", "1.0.0").unwrap().clone();
    let tree_before = inventory(&root.join(&base.location));
    let manifest_before = fs::read(root.join(&base.location).join("manifest.json")).unwrap();

    let variant = library
        .create_variant(
            "org.demo.wall",
            "1.0.0",
            "my-wall",
            "My wall",
            overlay_of(&[("speed", "2")]),
        )
        .unwrap();
    assert_eq!(variant.base_sha256, base.archive_sha256);
    assert_eq!(variant.provenance.base_source_kind, "scene");
    assert_eq!(variant.revision, 1);

    let edited = library
        .update_variant("my-wall", overlay_of(&[("speed", "3")]))
        .unwrap();
    assert_eq!((edited.revision, edited.backups.len()), (2, 1));
    assert_eq!(edited.backups[0].overlay, overlay_of(&[("speed", "2")]));
    // The variant keeps its exact base; the package itself never changed.
    assert_eq!(edited.base_sha256, base.archive_sha256);
    assert_eq!(
        library.get("org.demo.wall", "1.0.0").unwrap(),
        &entry_before
    );
    assert_eq!(inventory(&root.join(&base.location)), tree_before);
    assert_eq!(
        fs::read(root.join(&base.location).join("manifest.json")).unwrap(),
        manifest_before
    );
    library.verify_entry("org.demo.wall", "1.0.0").unwrap();

    // Rollback restores the earlier state and keeps both as backups.
    let restored = library.restore_variant_backup("my-wall", 1).unwrap();
    assert_eq!(restored.overlay, overlay_of(&[("speed", "2")]));
    assert_eq!(restored.backups.len(), 2);

    // A newer package version does not touch the variant or its backups.
    install(&mut library, &root, "org.demo.wall", "2.0.0", "b");
    let kept = library.variant("my-wall").unwrap().unwrap();
    assert_eq!(kept, restored);

    // Variants never overwrite an ID, grant permissions or derive from nothing.
    assert_eq!(
        library
            .create_variant(
                "org.demo.wall",
                "1.0.0",
                "my-wall",
                "Again",
                overlay_of(&[])
            )
            .unwrap_err()
            .code,
        ErrorCode::VariantExists
    );
    assert_eq!(
        library
            .create_variant(
                "org.demo.wall",
                "1.0.0",
                "evil",
                "Evil",
                overlay_of(&[("permissions", "network")])
            )
            .unwrap_err()
            .code,
        ErrorCode::VariantInvalid
    );
    assert_eq!(
        library
            .create_variant("org.demo.wall", "7.0.0", "ghost", "Ghost", overlay_of(&[]))
            .unwrap_err()
            .code,
        ErrorCode::EntryNotFound
    );
    // Backups are bounded.
    for n in 0..20 {
        library
            .update_variant("my-wall", overlay_of(&[("speed", &n.to_string())]))
            .unwrap();
    }
    assert!(library.variant("my-wall").unwrap().unwrap().backups.len() <= 8);
    // A variant must derive from the same exact version it is assigned with.
    assert_eq!(
        library
            .assign("s", "org.demo.wall", "2.0.0", Some("my-wall"))
            .unwrap_err()
            .code,
        ErrorCode::AssignmentInvalid
    );
}

#[test]
fn lifecycle_dependencies_block_removal_until_safe_reassign() {
    let root = scratch("lifecycle-delete");
    let originals = scratch("lifecycle-originals");
    let sentinel = originals.join("my-photo-wall.aw");
    fs::write(&sentinel, b"user original, never delete").unwrap();

    let mut library = open(&root);
    let v1 = receipt("org.demo.wall", "1.0.0", "a", "scene", "supported");
    commit(&root, &v1);
    library
        .install_receipt_with(
            v1.clone(),
            &InstallOptions {
                ownership: Ownership::ReferencedOriginal,
                original_path: Some(sentinel.to_string_lossy().into_owned()),
                ..InstallOptions::default()
            },
        )
        .unwrap();
    let v2 = install(&mut library, &root, "org.demo.wall", "2.0.0", "b");
    let other = install(&mut library, &root, "org.demo.other", "1.0.0", "c");
    library
        .create_variant(
            "org.demo.wall",
            "1.0.0",
            "tweak",
            "Tweak",
            overlay_of(&[("a", "1")]),
        )
        .unwrap();
    library
        .assign("desktop:main", "org.demo.wall", "1.0.0", Some("tweak"))
        .unwrap();
    library
        .assign("desktop:second", "org.demo.wall", "1.0.0", None)
        .unwrap();

    let managed_before = inventory(&root.join("packages"));
    let originals_before = inventory(&originals);
    let pins_before = library.assignments().unwrap();

    // Active (assignment) and derived (variant) dependencies refuse, with a list.
    let refused = library
        .remove_entry("org.demo.wall", "1.0.0", &RemoveOptions::default())
        .unwrap();
    let RemoveOutcome::Refused { dependencies } = refused else {
        panic!("removal must be refused");
    };
    assert!(dependencies.contains(&Dependency::Assignment {
        slot: "desktop:main".to_owned(),
        variant: Some("tweak".to_owned())
    }));
    assert!(dependencies.contains(&Dependency::Assignment {
        slot: "desktop:second".to_owned(),
        variant: None
    }));
    assert!(dependencies.contains(&Dependency::Variant {
        variant: "tweak".to_owned()
    }));
    // Even choosing to drop variants cannot silently break the active pins.
    let still = library
        .remove_entry(
            "org.demo.wall",
            "1.0.0",
            &RemoveOptions {
                remove_variants: true,
                ..RemoveOptions::default()
            },
        )
        .unwrap();
    assert!(matches!(still, RemoveOutcome::Refused { .. }));
    assert_eq!(inventory(&root.join("packages")), managed_before);
    assert_eq!(inventory(&originals), originals_before);
    assert_eq!(library.assignments().unwrap(), pins_before);
    assert!(library.get("org.demo.wall", "1.0.0").is_some());

    // Explicit reassign/detach through the owner API unblocks it.
    library
        .assign("desktop:main", "org.demo.wall", "2.0.0", None)
        .unwrap();
    library.detach("desktop:second").unwrap();
    assert_eq!(
        library.dependencies("org.demo.wall", "1.0.0").unwrap(),
        vec![Dependency::Variant {
            variant: "tweak".to_owned()
        }]
    );
    // Separate choices: variants are a dependency unless removal is chosen.
    assert!(matches!(
        library
            .remove_entry("org.demo.wall", "1.0.0", &RemoveOptions::default())
            .unwrap(),
        RemoveOutcome::Refused { .. }
    ));
    let report = removed(
        library
            .remove_entry(
                "org.demo.wall",
                "1.0.0",
                &RemoveOptions {
                    remove_variants: true,
                    ..RemoveOptions::default()
                },
            )
            .unwrap(),
    );
    assert_eq!(report.tree, ascii_library::TreeDisposition::Deleted);
    assert_eq!(report.variants_removed, ["tweak"]);

    // Only the managed target went away; originals and siblings are intact.
    assert!(!root.join(&v1.location).exists());
    assert!(root.join(&v2.location).is_dir());
    assert!(root.join(&other.location).is_dir());
    assert_eq!(inventory(&originals), originals_before);
    assert_eq!(fs::read(&sentinel).unwrap(), b"user original, never delete");
    assert!(library.get("org.demo.wall", "1.0.0").is_none());
    assert!(library.variants().unwrap().is_empty());
    let pins = library.assignments().unwrap();
    assert_eq!(pins.len(), 1);
    assert_eq!(pins[0].archive_sha256, v2.archive_sha256);
    // The change is durable and the tree is not resurrected by a reopen.
    let reopened = open(&root);
    assert!(reopened.get("org.demo.wall", "1.0.0").is_none());
    assert!(!reopened.rebuilt_on_open());

    // Keeping the tree is its own choice.
    let mut library = reopened;
    library.detach("desktop:main").unwrap();
    let kept = removed(
        library
            .remove_entry(
                "org.demo.wall",
                "2.0.0",
                &RemoveOptions {
                    delete_managed_tree: false,
                    ..RemoveOptions::default()
                },
            )
            .unwrap(),
    );
    assert_eq!(kept.tree, ascii_library::TreeDisposition::Kept);
    assert!(root.join(&v2.location).is_dir());
}

#[test]
fn lifecycle_activation_owner_query_blocks_removal() {
    let root = scratch("lifecycle-guard");
    let mut library = open(&root);
    let r = install(&mut library, &root, "org.demo.wall", "1.0.0", "a");
    let hash = r.archive_sha256.clone();
    let active = Arc::new(AtomicBool::new(true));
    let flag = Arc::clone(&active);
    library.set_activation_guard(Some(Arc::new(move |id, version, sha| {
        if flag.load(Ordering::SeqCst) && id == "org.demo.wall" && version == "1.0.0" && sha == hash
        {
            vec!["running on monitor 1".to_owned()]
        } else {
            vec![]
        }
    })));
    let RemoveOutcome::Refused { dependencies } = library
        .remove_entry("org.demo.wall", "1.0.0", &RemoveOptions::default())
        .unwrap()
    else {
        panic!("the activation owner reports it in use");
    };
    assert_eq!(
        dependencies,
        vec![Dependency::External {
            reason: "running on monitor 1".to_owned()
        }]
    );
    assert!(root.join(&r.location).is_dir());
    active.store(false, Ordering::SeqCst);
    removed(
        library
            .remove_entry("org.demo.wall", "1.0.0", &RemoveOptions::default())
            .unwrap(),
    );
    assert!(!root.join(&r.location).exists());
}

#[test]
fn lifecycle_refuses_to_delete_through_links() {
    let root = scratch("lifecycle-links");
    let outside = scratch("lifecycle-outside");
    fs::write(outside.join("precious.txt"), b"not ours").unwrap();
    let mut library = open(&root);
    let r = install(&mut library, &root, "org.demo.wall", "1.0.0", "a");
    let link = root.join(&r.location).join("escape");
    #[cfg(windows)]
    let made = std::os::windows::fs::symlink_dir(&outside, &link);
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(&outside, &link);
    if made.is_err() {
        return; // symlinks need a privilege on this host; nothing to test
    }
    let err = library
        .remove_entry("org.demo.wall", "1.0.0", &RemoveOptions::default())
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::UnsafeDeletion);
    assert!(library.get("org.demo.wall", "1.0.0").is_some());
    assert_eq!(fs::read(outside.join("precious.txt")).unwrap(), b"not ours");
    assert!(root.join(&r.location).is_dir());
}

#[test]
fn lifecycle_missing_original_is_flagged_with_repair_and_never_refetched() {
    let root = scratch("lifecycle-missing");
    let originals = scratch("lifecycle-missing-originals");
    let original = originals.join("wall.aw");
    fs::write(&original, b"x").unwrap();
    let mut library = open(&root);
    let r = receipt("org.demo.wall", "1.0.0", "a", "scene", "supported");
    commit(&root, &r);
    library
        .install_receipt_with(
            r.clone(),
            &InstallOptions {
                ownership: Ownership::ReferencedOriginal,
                original_path: Some(original.to_string_lossy().into_owned()),
                ..InstallOptions::default()
            },
        )
        .unwrap();
    let managed = install(&mut library, &root, "org.demo.managed", "1.0.0", "b");
    library
        .assign("desktop:main", "org.demo.wall", "1.0.0", None)
        .unwrap();
    fs::remove_file(&original).unwrap();
    fs::remove_dir_all(root.join(&managed.location)).unwrap();
    assert_eq!(library.refresh_sources().unwrap(), 2);
    let mut missing = library.missing_sources();
    missing.sort_by(|a, b| a.id.cmp(&b.id));
    assert_eq!(missing[0].repair, RepairAction::ReimportPackage);
    assert_eq!(missing[1].repair, RepairAction::RelocateOriginal);
    // The pin is kept as is; nothing is downloaded or re-created.
    assert_eq!(library.assignments().unwrap().len(), 1);
    assert!(!original.exists());

    // Repair is an explicit user action pointing at a file that exists.
    assert_eq!(
        library
            .relocate_original(
                "org.demo.wall",
                "1.0.0",
                &originals.join("nope.aw").to_string_lossy()
            )
            .unwrap_err()
            .code,
        ErrorCode::ReceiptInvalid
    );
    let moved = originals.join("moved.aw");
    fs::write(&moved, b"x").unwrap();
    let fixed = library
        .relocate_original("org.demo.wall", "1.0.0", &moved.to_string_lossy())
        .unwrap();
    assert!(!fixed.source_missing);
    assert_eq!(library.missing_sources().len(), 1);
    // Removing a managed entry whose tree is already gone is a clean record removal.
    let report = removed(
        library
            .remove_entry("org.demo.managed", "1.0.0", &RemoveOptions::default())
            .unwrap(),
    );
    assert_eq!(report.tree, ascii_library::TreeDisposition::Absent);
}

#[test]
fn lifecycle_races_delete_vs_apply_never_leave_a_dangling_pin() {
    for round in 0..8 {
        let root = scratch("lifecycle-race");
        let mut setup = open(&root);
        let r = install(&mut setup, &root, "org.demo.wall", "1.0.0", "a");
        install(&mut setup, &root, "org.demo.wall", "2.0.0", "b");
        drop(setup);
        let barrier = Arc::new(std::sync::Barrier::new(3));
        let mut handles = Vec::new();
        {
            let (root, barrier) = (root.clone(), Arc::clone(&barrier));
            handles.push(thread::spawn(move || {
                let mut library = open(&root);
                barrier.wait();
                // Apply: either pins the exact version or finds it gone.
                match library.assign("desktop:main", "org.demo.wall", "1.0.0", None) {
                    Ok(_) | Err(_) => {}
                }
            }));
        }
        {
            let (root, barrier) = (root.clone(), Arc::clone(&barrier));
            handles.push(thread::spawn(move || {
                let mut library = open(&root);
                barrier.wait();
                let _ = library.remove_entry("org.demo.wall", "1.0.0", &RemoveOptions::default());
            }));
        }
        {
            let (root, barrier) = (root.clone(), Arc::clone(&barrier));
            handles.push(thread::spawn(move || {
                let mut library = open(&root);
                barrier.wait();
                // A concurrent import of an unrelated version must survive both.
                let extra = receipt("org.demo.late", "1.0.0", "c", "scene", "supported");
                commit(&root, &extra);
                library.install_receipt(extra).unwrap();
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        let library = open(&root);
        assert!(
            library.get("org.demo.late", "1.0.0").is_some(),
            "round {round}: import lost"
        );
        let pins = library.assignments().unwrap();
        let entry = library.get("org.demo.wall", "1.0.0");
        match (pins.as_slice(), entry) {
            // Apply won: removal was refused and everything is intact.
            ([pin], Some(entry)) => {
                assert_eq!(pin.archive_sha256, entry.archive_sha256);
                assert!(root.join(&r.location).is_dir());
            }
            // Delete won: the pin was never created; only owned data is gone.
            ([], None) => assert!(!root.join(&r.location).exists()),
            other => panic!("round {round}: incoherent state {other:?}"),
        }
        assert!(library.get("org.demo.wall", "2.0.0").is_some());
    }
}

#[test]
fn lifecycle_races_cancelled_delete_keeps_entries_pins_and_trees() {
    for failing_write in [1_u32, 2] {
        let root = scratch("lifecycle-cancel");
        let mut setup = open(&root);
        let r = install(&mut setup, &root, "org.demo.wall", "1.0.0", "a");
        setup
            .create_variant(
                "org.demo.wall",
                "1.0.0",
                "tweak",
                "Tweak",
                overlay_of(&[("a", "1")]),
            )
            .unwrap();
        drop(setup);
        let seen = Arc::new(AtomicU32::new(0));
        let counter = Arc::clone(&seen);
        let armed = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&armed);
        let hook: IndexHook = Arc::new(move |phase| {
            if phase == IndexPhase::TempWritten
                && flag.load(Ordering::SeqCst)
                && counter.fetch_add(1, Ordering::SeqCst) + 1 == failing_write
            {
                IndexFault::Fail
            } else {
                IndexFault::Continue
            }
        });
        let mut library = Library::open_with(
            LibraryRoot::open(&root).unwrap(),
            Some(hook),
            Duration::from_secs(5),
        )
        .unwrap();
        armed.store(true, Ordering::SeqCst);
        let result = library.remove_entry(
            "org.demo.wall",
            "1.0.0",
            &RemoveOptions {
                remove_variants: true,
                ..RemoveOptions::default()
            },
        );
        assert!(result.is_err());
        // The owned tree is only deleted after both records are durable.
        assert!(root.join(&r.location).is_dir());
        let reopened = open(&root);
        if failing_write == 1 {
            // Nothing was written: entry and variant both survive.
            assert!(reopened.get("org.demo.wall", "1.0.0").is_some());
            assert_eq!(reopened.variants().unwrap().len(), 1);
        } else {
            // Index was written, overlay write failed: the variant still exists and the
            // kept tree lets a rebuild restore the entry.
            assert_eq!(reopened.variants().unwrap().len(), 1);
            let mut reopened = reopened;
            reopened.rebuild().unwrap();
            assert!(reopened.get("org.demo.wall", "1.0.0").is_some());
        }
    }
}

#[test]
fn lifecycle_corrupt_overlay_is_refused_not_discarded() {
    let root = scratch("lifecycle-corrupt");
    let mut library = open(&root);
    install(&mut library, &root, "org.demo.wall", "1.0.0", "a");
    library
        .assign("desktop:main", "org.demo.wall", "1.0.0", None)
        .unwrap();
    let path = root.join(INDEX_DIR).join(ascii_library::OVERLAY_FILE);
    fs::write(&path, b"{ not json").unwrap();
    assert_eq!(
        library.assignments().unwrap_err().code,
        ErrorCode::OverlayCorrupt
    );
    assert_eq!(
        library
            .remove_entry("org.demo.wall", "1.0.0", &RemoveOptions::default())
            .unwrap_err()
            .code,
        ErrorCode::OverlayCorrupt
    );
    assert_eq!(fs::read(&path).unwrap(), b"{ not json");
    assert!(library.get("org.demo.wall", "1.0.0").is_some());
}

// ---- LIBAPP-003: rebuild corrupt local indexes without losing packages or overrides ----

fn identities(library: &Library) -> Vec<(String, String, String)> {
    library
        .entries()
        .iter()
        .map(|e| (e.id.clone(), e.version.clone(), e.archive_sha256.clone()))
        .collect()
}

fn overlay_hash(root: &Path) -> String {
    sha(&fs::read(root.join(INDEX_DIR).join(ascii_library::OVERLAY_FILE)).unwrap())
}

#[test]
fn rebuild_recovers_identities_and_keeps_overrides_after_index_loss() {
    let root = scratch("rebuild-loss");
    let mut library = open(&root);
    install(&mut library, &root, "org.demo.wall", "1.0.0", "a");
    install(&mut library, &root, "org.demo.wall", "2.0.0", "b");
    install(&mut library, &root, "org.demo.other", "1.0.0", "c");
    library
        .create_variant(
            "org.demo.wall",
            "1.0.0",
            "my-wall",
            "My wall",
            overlay_of(&[("speed", "2")]),
        )
        .unwrap();
    let pin = library
        .assign("desktop:main", "org.demo.wall", "1.0.0", None)
        .unwrap();
    let before = identities(&library);
    let overlay_before = overlay_hash(&root);
    let trees = inventory(&root.join("packages"));
    drop(library);

    for damage in [None, Some(&b"{ not json"[..]), Some(&b""[..])] {
        match damage {
            None => fs::remove_file(index_file(&root)).unwrap(),
            Some(bytes) => fs::write(index_file(&root), bytes).unwrap(),
        }
        let mut library = open(&root);
        assert!(library.rebuilt_on_open());
        assert_eq!(identities(&library), before);
        assert_eq!(overlay_hash(&root), overlay_before);
        assert_eq!(library.assignments().unwrap(), vec![pin.clone()]);
        assert!(library.variant("my-wall").unwrap().is_some());
        assert_eq!(inventory(&root.join("packages")), trees);
        let report = library.rebuild().unwrap();
        assert_eq!((report.indexed, report.damaged, report.missing), (3, 0, 0));
        assert!(
            report
                .items
                .iter()
                .all(|i| i.status == RebuildStatus::Recovered)
        );
    }
}

#[test]
fn rebuild_excludes_staging_links_and_corrupt_packages_with_report() {
    let root = scratch("rebuild-exclude");
    let outside = scratch("rebuild-outside");
    fs::write(outside.join("precious.txt"), b"not ours").unwrap();
    let mut library = open(&root);
    install(&mut library, &root, "org.demo.good", "1.0.0", "a");
    let bad = install(&mut library, &root, "org.demo.bad", "1.0.0", "b");
    let gone = install(&mut library, &root, "org.demo.gone", "1.0.0", "c");
    fs::write(root.join(&bad.location).join("manifest.json"), b"edited").unwrap();
    fs::remove_dir_all(root.join(&gone.location)).unwrap();
    fs::create_dir_all(root.join(".staging").join("half-imported")).unwrap();
    fs::write(root.join("packages").join("notes.txt"), b"stray").unwrap();
    // A link named like a package digest that points outside the managed root.
    let link = root.join("packages").join("e".repeat(64));
    #[cfg(windows)]
    let made = std::os::windows::fs::symlink_dir(&outside, &link);
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(&outside, &link);
    let linked = made.is_ok();

    let report = library.rebuild().unwrap();
    assert_eq!(report.indexed, 1);
    assert_eq!(
        (report.damaged, report.missing, report.ignored_staging),
        (1, 1, 1)
    );
    assert_eq!(report.ignored_unrelated, 1 + usize::from(linked));
    assert!(library.get("org.demo.good", "1.0.0").is_some());
    assert!(library.get("org.demo.bad", "1.0.0").is_none());
    let line = |status: RebuildStatus| {
        report
            .items
            .iter()
            .filter(|i| i.status == status)
            .collect::<Vec<_>>()
    };
    assert_eq!(line(RebuildStatus::Recovered).len(), 1);
    assert_eq!(line(RebuildStatus::Skipped)[0].path, bad.location);
    assert_eq!(
        line(RebuildStatus::Skipped)[0].code,
        "import.installed_corrupt"
    );
    assert_eq!(line(RebuildStatus::Missing)[0].path, "org.demo.gone@1.0.0");
    for item in &report.items {
        assert!(
            !item.path.contains(':') || item.path.contains('@'),
            "no absolute paths"
        );
        assert!(!item.path.contains(root.to_str().unwrap()));
    }
    // Nothing outside the managed trees was read or removed; nothing was repaired.
    assert_eq!(fs::read(outside.join("precious.txt")).unwrap(), b"not ours");
    assert_eq!(
        fs::read(root.join(&bad.location).join("manifest.json")).unwrap(),
        b"edited"
    );
    assert!(root.join(".staging").join("half-imported").is_dir());
}

#[test]
fn rebuild_recovery_failed_rebuild_keeps_prior_index_and_all_content() {
    for phase in [IndexPhase::Serialized, IndexPhase::TempWritten] {
        let root = scratch("rebuild-recovery");
        let fail = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&fail);
        let hook: IndexHook = Arc::new(move |p| {
            if p == phase && flag.load(Ordering::SeqCst) {
                IndexFault::Fail
            } else {
                IndexFault::Continue
            }
        });
        let mut library = Library::open_with(
            LibraryRoot::open(&root).unwrap(),
            Some(hook),
            Duration::from_secs(5),
        )
        .unwrap();
        install(&mut library, &root, "org.demo.a", "1.0.0", "a");
        library
            .assign("desktop:main", "org.demo.a", "1.0.0", None)
            .unwrap();
        // A newly committed tree (crash before indexing) that a rebuild would add.
        let late = receipt("org.demo.late", "1.0.0", "b", "scene", "supported");
        commit(&root, &late);
        let prior = fs::read(index_file(&root)).unwrap();
        let overlay = overlay_hash(&root);
        let trees = inventory(&root.join("packages"));

        fail.store(true, Ordering::SeqCst);
        assert_eq!(library.rebuild().unwrap_err().code, ErrorCode::IndexIo);
        assert_eq!(fs::read(index_file(&root)).unwrap(), prior);
        assert_eq!(library.len(), 1);
        assert_eq!(
            fs::read_dir(root.join(INDEX_DIR)).unwrap().count(),
            2,
            "index + overlay only"
        );
        assert_eq!(overlay_hash(&root), overlay);
        assert_eq!(inventory(&root.join("packages")), trees);

        // Retry (disk freed / not cancelled) reconciles the newly committed package.
        fail.store(false, Ordering::SeqCst);
        let report = library.rebuild().unwrap();
        assert_eq!(report.indexed, 2);
        assert_eq!(open(&root).len(), 2);
        assert_eq!(library.assignments().unwrap().len(), 1);
    }
}

#[test]
fn rebuild_recovery_concurrent_installs_are_never_lost() {
    let root = scratch("rebuild-concurrent");
    let mut library = open(&root);
    install(&mut library, &root, "org.demo.base", "1.0.0", "a");
    let writer_root = root.clone();
    let writer = thread::spawn(move || {
        let mut other = open(&writer_root);
        for n in 0..6 {
            let r = receipt(
                &format!("org.demo.n{n}"),
                "1.0.0",
                "b",
                "scene",
                "supported",
            );
            commit(&writer_root, &r);
            other.install_receipt(r).unwrap();
        }
    });
    for _ in 0..6 {
        library.rebuild().unwrap();
    }
    writer.join().unwrap();
    // After the race one more rebuild and a cold open agree and hold every committed package.
    let report = library.rebuild().unwrap();
    assert_eq!((report.indexed, report.damaged), (7, 0));
    assert_eq!(open(&root).len(), 7);
}
