//! LIBAPP-001: local immutable library index. Trees are committed the way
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
    ErrorCode, INDEX_DIR, INDEX_FILE, IndexFault, IndexHook, IndexPhase, InstallOptions, Library,
    LibraryQuery, Ownership, SortKey, Validity,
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
