//! PKG-011 evidence: provenance-preserving derived variants, honest unsupported results
//! and failure recovery. Every derived variant goes through the real importer.
//!
//! Run: `cargo test -p ascii-package --test package_migrations -- --nocapture`.
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ascii_package::{
    Assessment, CancelToken, FaultAction, ImportDisposition, ImportOptions, ImportPhase,
    LibraryRoot, Manifest, MigrationErrorCode, MigrationHook, MigrationOptions, MigrationPhase,
    MigrationRegistry, MigrationRequest, OverrideSet, PackOptions, PackageSource, Redistribution,
    SourceFile, SourceVersions, UnsupportedReason, VersionAxis, import_archive, inspect_versions,
    migrate_installed, pack, verify_installed,
};
use serde_json::json;
use sha2::{Digest, Sha256};

const LICENSE: &[u8] = b"CC0 1.0 Universal. Public domain dedication for fixtures.\n";

struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!(
            "aw-migrate-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn sf(path: &str, media: &str, data: &[u8]) -> SourceFile {
    SourceFile {
        path: path.into(),
        media_type: media.into(),
        size: data.len() as u64,
        sha256: sha(data),
        license: "CC0-1.0".into(),
        attribution: Some("Fixture Author".into()),
        redistribution: Redistribution::Approved,
        available: true,
    }
}

/// Packs the documentation scene fixture and imports it; returns the base archive hash.
fn install_base(root: &LibraryRoot, work: &Path) -> String {
    let scene = include_bytes!("fixtures/scene.json").to_vec();
    let manifest: Manifest = serde_json::from_str(include_str!("fixtures/manifest.json")).unwrap();
    let source = PackageSource {
        manifest,
        files: vec![
            sf("scene.json", "application/json", &scene),
            sf("licenses/example.txt", "text/plain", LICENSE),
        ],
        scene_refs: vec![],
        baked: None,
        license_texts: BTreeMap::new(),
    };
    let mut contents = BTreeMap::new();
    contents.insert("scene.json".to_owned(), scene);
    contents.insert("licenses/example.txt".to_owned(), LICENSE.to_vec());
    let out = work.join("base.asciiwall");
    pack(&source, &contents, &out, &PackOptions::default()).unwrap();
    let mut file = fs::File::open(&out).unwrap();
    import_archive(&mut file, root, &CancelToken::new())
        .unwrap()
        .archive_sha256
}

/// Relative path to content hash for every file under `dir`.
fn snapshot(dir: &Path) -> BTreeMap<String, String> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        let mut entries: Vec<_> = fs::read_dir(dir).unwrap().flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let path = entry.path();
            if path.is_dir() {
                walk(base, &path, out);
            } else {
                let rel = path
                    .strip_prefix(base)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                out.insert(rel, sha(&fs::read(&path).unwrap()));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

fn overrides() -> OverrideSet {
    OverrideSet(BTreeMap::from([
        ("grid.columns".to_owned(), json!(120)),
        ("color.mode".to_owned(), json!("green")),
    ]))
}

fn setup(tag: &str) -> (Dir, LibraryRoot, String) {
    let dir = Dir::new(tag);
    let lib = dir.path().join("lib");
    fs::create_dir_all(&lib).unwrap();
    let root = LibraryRoot::open(&lib).unwrap();
    let base = install_base(&root, dir.path());
    (dir, root, base)
}

fn package_dirs(root: &LibraryRoot) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(root.path().join("packages"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn hook(phase_to_fail: MigrationPhase, action: FaultAction) -> MigrationHook {
    Arc::new(move |phase| {
        if phase == phase_to_fail {
            action
        } else {
            FaultAction::Continue
        }
    })
}

#[test]
fn derived_variant_preserves_base_bytes_provenance_and_inventories() {
    let (dir, root, base) = setup("derive");
    let base_tree = snapshot(&root.path().join("packages").join(&base));
    let base_receipt = verify_installed(&root, &base).unwrap();
    let options = MigrationOptions {
        overrides: Some(overrides()),
        ..MigrationOptions::default()
    };
    let receipt = migrate_installed(
        &root,
        &base,
        MigrationRequest::Derive,
        &MigrationRegistry::draft(),
        &options,
    )
    .unwrap();

    // The immutable base is byte-for-byte unchanged and still verifies.
    assert_eq!(
        snapshot(&root.path().join("packages").join(&base)),
        base_tree
    );
    verify_installed(&root, &base).unwrap();

    // The variant is separately identified and was installed by the normal importer.
    assert_ne!(receipt.derived.archive_sha256, base);
    assert_eq!(receipt.disposition, ImportDisposition::Installed);
    verify_installed(&root, &receipt.derived.archive_sha256).unwrap();
    assert_eq!(receipt.derived.metadata.id, base_receipt.metadata.id);
    assert!(
        receipt
            .derived
            .metadata
            .version
            .starts_with("1.0.0-migrated.")
    );
    assert_ne!(
        receipt.derived.metadata.version,
        base_receipt.metadata.version
    );
    assert!(receipt.derived.metadata.provenance_claimed);

    // Exact base provenance in the derived manifest.
    let derived_dir = root
        .path()
        .join("packages")
        .join(&receipt.derived.archive_sha256);
    let manifest: Manifest =
        serde_json::from_slice(&fs::read(derived_dir.join("manifest.json")).unwrap()).unwrap();
    let provenance = manifest.provenance.expect("provenance recorded");
    assert_eq!(provenance.base_id, base_receipt.metadata.id);
    assert_eq!(provenance.base_version, base_receipt.metadata.version);
    assert_eq!(provenance.base_sha256.as_deref(), Some(base.as_str()));
    assert!(
        provenance
            .changes
            .contains("no format, scene or clip transform")
    );

    // Assets and licenses keep their hashes; only the manifest differs.
    assert_eq!(
        receipt.unchanged_files,
        ["licenses/example.txt", "scene.json"]
    );
    assert!(receipt.changed_files.contains(&"manifest.json".to_owned()));
    assert_eq!(
        receipt.license_inventory,
        [("licenses/example.txt".to_owned(), sha(LICENSE))]
    );
    assert_eq!(
        fs::read(derived_dir.join("licenses/example.txt")).unwrap(),
        LICENSE
    );

    // No permission or capability change.
    assert_eq!(
        receipt.derived.metadata.required_capabilities,
        base_receipt.metadata.required_capabilities
    );
    assert_eq!(
        receipt.derived.metadata.optional_capabilities,
        base_receipt.metadata.optional_capabilities
    );

    // Overrides live outside the package: backed up and carried over unchanged.
    let backup = receipt.override_backup.as_ref().expect("backup written");
    assert!(backup.starts_with(root.path().join("migrations")));
    let restored: BTreeMap<String, serde_json::Value> =
        serde_json::from_slice(&fs::read(backup).unwrap()).unwrap();
    assert_eq!(restored, overrides().0);
    assert_eq!(receipt.migrated_overrides, Some(overrides()));
    assert!(
        !snapshot(&derived_dir)
            .keys()
            .any(|k| k.contains("override"))
    );
    assert!(receipt.steps.is_empty());
    println!(
        "base={} derived={} version={} unchanged={:?}",
        base,
        receipt.derived.archive_sha256,
        receipt.derived.metadata.version,
        receipt.unchanged_files
    );
    drop(dir);
}

#[test]
fn migration_is_idempotent_and_chains_from_a_derived_base() {
    let (_dir, root, base) = setup("idem");
    let registry = MigrationRegistry::draft();
    let run = |sha: &str| {
        migrate_installed(
            &root,
            sha,
            MigrationRequest::Derive,
            &registry,
            &MigrationOptions::default(),
        )
        .unwrap()
    };
    let first = run(&base);
    let again = run(&base);
    assert_eq!(first.derived.archive_sha256, again.derived.archive_sha256);
    assert_eq!(again.disposition, ImportDisposition::Deduplicated);
    let chained = run(&first.derived.archive_sha256);
    assert_eq!(chained.base_archive_sha256, first.derived.archive_sha256);
    assert_eq!(chained.base_version, first.derived.metadata.version);
    assert!(chained.derived.metadata.version.contains(".migrated."));
    assert_eq!(package_dirs(&root).len(), 3);
}

#[test]
fn unsupported_versions_report_precisely_without_conversion() {
    let registry = MigrationRegistry::draft();
    let manifest = |v: &str| json!({"format_version": v}).to_string().into_bytes();
    let scene = |v: &str| json!({"scene_version": v}).to_string().into_bytes();

    let newer = inspect_versions(&manifest("2.0"), None).unwrap();
    let Assessment::Unsupported(list) = registry.assess(&newer) else {
        panic!("newer format must be unsupported");
    };
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].axis, VersionAxis::Format);
    assert_eq!(list[0].found, "2.0");
    assert_eq!(list[0].reason, UnsupportedReason::NewerThanSupported);
    assert_eq!(list[0].supported, ["1.0"]);

    // Axes are independent: a supported format with a newer scene reports only the scene.
    let versions = inspect_versions(&manifest("1.0"), Some(&scene("1.5"))).unwrap();
    let Assessment::Unsupported(list) = registry.assess(&versions) else {
        panic!("newer scene must be unsupported");
    };
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].axis, VersionAxis::Scene);
    assert_eq!(list[0].reason, UnsupportedReason::NewerThanSupported);

    // Older than anything supported: no imaginary history, no transform is defined.
    let old = SourceVersions {
        format: "0.9".into(),
        ..SourceVersions::default()
    };
    let Assessment::Unsupported(list) = registry.assess(&old) else {
        panic!("0.9 must be unsupported");
    };
    assert_eq!(list[0].reason, UnsupportedReason::NoMigrationDefined);

    let junk = SourceVersions {
        format: "one".into(),
        ..SourceVersions::default()
    };
    let Assessment::Unsupported(list) = registry.assess(&junk) else {
        panic!("malformed must be unsupported");
    };
    assert_eq!(list[0].reason, UnsupportedReason::Malformed);

    let supported = SourceVersions {
        format: "1.0".into(),
        scene: Some("1.2".into()),
        clip: None,
    };
    assert_eq!(registry.assess(&supported), Assessment::Supported);
    assert_eq!(
        inspect_versions(b"{}", None).unwrap_err().code,
        MigrationErrorCode::Malformed
    );
}

#[test]
fn installed_package_in_an_unsupported_registry_is_refused_not_rewritten() {
    let (_dir, root, base) = setup("unsupported");
    let before = snapshot(root.path());
    // The fixture scene is 1.0; a registry that only knows 1.2 has no path for it.
    let none = MigrationRegistry::with_supported(&["1.0"], &["1.2"], &[]);
    let error = migrate_installed(
        &root,
        &base,
        MigrationRequest::Derive,
        &none,
        &MigrationOptions::default(),
    )
    .unwrap_err();
    assert_eq!(error.code, MigrationErrorCode::Unsupported);
    assert_eq!(error.unsupported.len(), 1);
    assert_eq!(error.unsupported[0].axis, VersionAxis::Scene);
    assert_eq!(error.unsupported[0].found, "1.0");
    assert_eq!(
        error.unsupported[0].reason,
        UnsupportedReason::NoMigrationDefined
    );
    assert!(!error.action.is_empty());
    assert_eq!(snapshot(root.path()), before, "nothing written");
}

#[test]
fn baked_to_editable_is_refused_as_destructive_with_no_side_effects() {
    let (_dir, root, base) = setup("baked");
    let before = snapshot(root.path());
    let error = migrate_installed(
        &root,
        &base,
        MigrationRequest::BakedToEditable,
        &MigrationRegistry::draft(),
        &MigrationOptions {
            overrides: Some(overrides()),
            ..MigrationOptions::default()
        },
    )
    .unwrap_err();
    assert_eq!(error.code, MigrationErrorCode::Destructive);
    assert!(error.action.contains("baked"));
    assert_eq!(snapshot(root.path()), before);
}

#[test]
fn recovery_failed_or_cancelled_runs_keep_source_and_backup() {
    for (phase, action, expect, backed_up) in [
        (
            MigrationPhase::Planned,
            FaultAction::Cancel,
            MigrationErrorCode::Cancelled,
            false,
        ),
        (
            MigrationPhase::OverridesBackedUp,
            FaultAction::Cancel,
            MigrationErrorCode::Cancelled,
            true,
        ),
        (
            MigrationPhase::OverridesBackedUp,
            FaultAction::DiskFull,
            MigrationErrorCode::DiskFull,
            true,
        ),
        (
            MigrationPhase::Packed,
            FaultAction::Io,
            MigrationErrorCode::Io,
            true,
        ),
        (
            MigrationPhase::Packed,
            FaultAction::Cancel,
            MigrationErrorCode::Cancelled,
            true,
        ),
    ] {
        let (_dir, root, base) = setup("recovery-hook");
        let packages_before = package_dirs(&root);
        let base_tree = snapshot(&root.path().join("packages").join(&base));
        let options = MigrationOptions {
            hook: Some(hook(phase, action)),
            overrides: Some(overrides()),
            ..MigrationOptions::default()
        };
        let error = migrate_installed(
            &root,
            &base,
            MigrationRequest::Derive,
            &MigrationRegistry::draft(),
            &options,
        )
        .unwrap_err();
        assert_eq!(error.code, expect, "{phase:?}/{action:?}");
        assert_eq!(error.source_intact, Some(true));
        assert_eq!(package_dirs(&root), packages_before, "no partial variant");
        assert_eq!(
            snapshot(&root.path().join("packages").join(&base)),
            base_tree
        );
        assert_eq!(error.override_backup.is_some(), backed_up);
        if let Some(backup) = &error.override_backup {
            let saved: BTreeMap<String, serde_json::Value> =
                serde_json::from_slice(&fs::read(backup).unwrap()).unwrap();
            assert_eq!(saved, overrides().0, "backup survives the failure");
        }
        let work_left = fs::read_dir(root.path().join("migrations"))
            .map(|d| {
                d.flatten()
                    .filter(|e| e.file_name().to_string_lossy().starts_with("work-"))
                    .count()
            })
            .unwrap_or(0);
        assert_eq!(work_left, 0, "private work directory removed");
    }
}

#[test]
fn recovery_pre_cancelled_token_and_importer_faults_install_nothing() {
    let (_dir, root, base) = setup("recovery-import");
    let packages_before = package_dirs(&root);

    let cancel = CancelToken::new();
    cancel.cancel();
    let error = migrate_installed(
        &root,
        &base,
        MigrationRequest::Derive,
        &MigrationRegistry::draft(),
        &MigrationOptions {
            cancel,
            ..MigrationOptions::default()
        },
    )
    .unwrap_err();
    assert_eq!(error.code, MigrationErrorCode::Cancelled);

    // A fault inside the normal importer, just before its atomic commit.
    let import = ImportOptions {
        hook: Some(Arc::new(|phase| {
            if phase == ImportPhase::BeforeCommit {
                FaultAction::Cancel
            } else {
                FaultAction::Continue
            }
        })),
        ..ImportOptions::default()
    };
    let error = migrate_installed(
        &root,
        &base,
        MigrationRequest::Derive,
        &MigrationRegistry::draft(),
        &MigrationOptions {
            import,
            overrides: Some(overrides()),
            ..MigrationOptions::default()
        },
    )
    .unwrap_err();
    assert_eq!(error.code, MigrationErrorCode::Cancelled);
    assert_eq!(error.source_intact, Some(true));
    assert!(error.override_backup.is_some());
    assert_eq!(package_dirs(&root), packages_before);
}

#[test]
fn recovery_unavailable_or_damaged_source_is_reported_and_not_touched() {
    let (_dir, root, base) = setup("recovery-source");
    let missing = "0".repeat(64);
    let error = migrate_installed(
        &root,
        &missing,
        MigrationRequest::Derive,
        &MigrationRegistry::draft(),
        &MigrationOptions::default(),
    )
    .unwrap_err();
    assert_eq!(error.code, MigrationErrorCode::SourceUnavailable);
    assert_eq!(error.source_intact, Some(false));
    assert_eq!(package_dirs(&root), std::slice::from_ref(&base));

    // Damage the installed asset: verification fails, so nothing is derived from it.
    let scene = root.path().join("packages").join(&base).join("scene.json");
    let mut bytes = fs::read(&scene).unwrap();
    bytes.push(b' ');
    fs::write(&scene, &bytes).unwrap();
    let before = snapshot(root.path());
    let error = migrate_installed(
        &root,
        &base,
        MigrationRequest::Derive,
        &MigrationRegistry::draft(),
        &MigrationOptions {
            overrides: Some(overrides()),
            ..MigrationOptions::default()
        },
    )
    .unwrap_err();
    assert_eq!(error.code, MigrationErrorCode::SourceUnavailable);
    assert_eq!(error.source_intact, Some(false));
    assert!(error.override_backup.is_none());
    assert_eq!(snapshot(root.path()), before, "damaged tree left as found");
}
