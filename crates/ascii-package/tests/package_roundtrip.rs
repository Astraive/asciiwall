use ascii_package::{
    BakedAlternative, BakedKind, BlockCode, EditabilityLoss, ExportPurpose, Manifest, PackOptions,
    PackageSource, Redistribution, RepairAction, Role, SourceFile, SourceMode, plan_export,
};
use serde_json::json;

fn file(path: &str, size: u64, license: &str) -> SourceFile {
    SourceFile {
        path: path.into(),
        media_type: "application/octet-stream".into(),
        size,
        sha256: "0".repeat(64),
        license: license.into(),
        attribution: None,
        redistribution: Redistribution::Approved,
        available: true,
    }
}

fn manifest() -> Manifest {
    let mut m: Manifest =
        serde_json::from_str(include_str!("fixtures/manifest.json")).expect("fixture");
    m.source = serde_json::from_value(json!({"kind":"video","path":"media/clip.mp4"})).unwrap();
    m.preview = Some(serde_json::from_value(json!({"path":"preview.png"})).unwrap());
    m.font = Some(serde_json::from_value(json!({"path":"fonts/f.ttf"})).unwrap());
    m.authors[0].url = Some("https://example.invalid/me".into());
    m.settings
        .insert("output.device_id".into(), json!("DISPLAY1"));
    m.settings.insert("cache.dir".into(), json!("C:\\cache"));
    m.settings.insert("api.token".into(), json!("secret"));
    m.settings
        .insert("grid.root".into(), json!("C:\\Users\\me\\x"));
    m
}

fn source() -> PackageSource {
    PackageSource {
        manifest: manifest(),
        files: vec![
            file("media/clip.mp4", 1000, "CC0-1.0"),
            file("preview.png", 10, "CC0-1.0"),
            file("fonts/f.ttf", 50, "OFL-1.1"),
            file("licenses/example.txt", 5, "CC0-1.0"),
            // Neighbouring sentinels that nothing references.
            file("secrets/credentials.json", 7, "CC0-1.0"),
            file("neighbor.txt", 7, "CC0-1.0"),
        ],
        scene_refs: vec![],
        baked: Some(BakedAlternative {
            kind: BakedKind::RenderedVideo,
            file: file("media/baked.mp4", 300, "CC0-1.0"),
        }),
        license_texts: Default::default(),
    }
}

#[test]
fn export_plan_dependency_closure_excludes_private_and_neighbors() {
    let plan = plan_export(&source(), &PackOptions::default()).unwrap();
    let paths: Vec<_> = plan.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(
        paths,
        [
            "fonts/f.ttf",
            "licenses/example.txt",
            "media/clip.mp4",
            "preview.png"
        ]
    );
    assert!(plan.settings.contains_key("grid.columns"));
    assert_eq!(
        plan.excluded_settings,
        ["api.token", "cache.dir", "grid.root", "output.device_id"]
    );
    let dump = format!("{plan:?}");
    for leak in [
        "DISPLAY1",
        "C:\\\\cache",
        "secret",
        "credentials",
        "neighbor",
        "example.invalid",
    ] {
        assert!(!dump.contains(leak), "{leak} leaked");
    }
    assert_eq!(plan.review.estimated_size, 1065);
    assert_eq!(
        plan.review.font_ownership,
        Some(("fonts/f.ttf".into(), "OFL-1.1".into()))
    );
    assert_eq!(plan.review.metadata.author_urls_published, 1);
    assert!(plan.review.warnings.iter().any(|w| w.contains("contact")));
    assert!(!plan.uploads_automatically());
    assert!(plan.is_portable_publication());
}

#[test]
fn export_plan_blocks_missing_source_and_unapproved_font_with_repairs() {
    let mut s = source();
    s.files[0].available = false;
    s.files[2].redistribution = Redistribution::NotApproved;
    let blocks = plan_export(&s, &PackOptions::default()).unwrap_err();
    assert!(blocks.iter().any(|b| b.code == BlockCode::MissingFile
        && b.path == "media/clip.mp4"
        && b.repair == RepairAction::UseBakedAlternative));
    assert!(
        blocks
            .iter()
            .any(|b| b.code == BlockCode::FontRedistributionNotApproved
                && b.repair == RepairAction::ReselectFont)
    );
    // Declining the font removes that block.
    let opts = PackOptions {
        include_font: false,
        ..PackOptions::default()
    };
    let blocks = plan_export(&s, &opts).unwrap_err();
    assert!(
        blocks
            .iter()
            .all(|b| b.code != BlockCode::FontRedistributionNotApproved)
    );
    // Absolute creator paths are never stored.
    let mut s = source();
    s.manifest.source =
        serde_json::from_value(json!({"kind":"video","path":"C:/Users/me/clip.mp4"})).unwrap();
    let blocks = plan_export(&s, &PackOptions::default()).unwrap_err();
    assert_eq!(blocks[0].code, BlockCode::InvalidPath);
}

#[test]
fn export_plan_original_versus_baked_changes_plan_and_disclosure() {
    let original = plan_export(&source(), &PackOptions::default()).unwrap();
    let baked_opts = PackOptions {
        source_mode: SourceMode::Baked,
        ..PackOptions::default()
    };
    let baked = plan_export(&source(), &baked_opts).unwrap();
    assert!(original.files.iter().any(|f| f.role == Role::Source));
    assert!(
        baked
            .files
            .iter()
            .any(|f| f.path == "media/baked.mp4" && f.role == Role::BakedSource)
    );
    assert!(baked.files.iter().all(|f| f.path != "media/clip.mp4"));
    assert_eq!(
        baked.review.editability_loss,
        EditabilityLoss::RenderedVideo
    );
    assert_eq!(original.review.editability_loss, EditabilityLoss::None);
    assert_ne!(
        original.review.rights_disclosure,
        baked.review.rights_disclosure
    );
    assert!(baked.review.rights_disclosure.contains("does not erase"));
    assert!(baked.review.estimated_size < original.review.estimated_size);

    let mut none = source();
    none.baked = None;
    let blocks = plan_export(&none, &baked_opts).unwrap_err();
    assert_eq!(blocks[0].code, BlockCode::BakedAlternativeMissing);
}

#[test]
fn export_plan_license_ref_needs_text_and_backup_is_labelled() {
    let mut s = source();
    s.files[2].license = "LicenseRef-custom".into();
    let blocks = plan_export(&s, &PackOptions::default()).unwrap_err();
    assert_eq!(blocks[0].code, BlockCode::LicenseTextMissing);
    s.license_texts
        .insert("LicenseRef-custom".into(), "licenses/example.txt".into());
    assert!(plan_export(&s, &PackOptions::default()).is_ok());

    let opts = PackOptions {
        purpose: ExportPurpose::LocalBackup,
        ..PackOptions::default()
    };
    let plan = plan_export(&source(), &opts).unwrap();
    assert!(!plan.is_portable_publication());
    assert!(plan.label().contains("not a portable package"));

    let tiny = PackOptions {
        max_total_bytes: 10,
        ..PackOptions::default()
    };
    let blocks = plan_export(&source(), &tiny).unwrap_err();
    assert_eq!(blocks[0].code, BlockCode::OverBudget);
}

// ---- PKG-010: deterministic pack, atomic output, post-pack validation ----

mod pack_tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::{Path, PathBuf};

    use ascii_package::{
        CancelToken, ExtractOptions, ImportOptions, LibraryRoot, Manifest, PackControl,
        PackErrorCode, PackOptions, PackageSource, Redistribution, SourceFile, inspect_archive,
        pack, pack_controlled, preview_archive,
    };
    use serde_json::json;
    use sha2::{Digest, Sha256};

    struct Dir(PathBuf);
    impl Dir {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!(
                "aw-pack-{tag}-{}-{:?}",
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
        fn names(&self) -> Vec<String> {
            let mut v: Vec<_> = fs::read_dir(&self.0)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            v.sort();
            v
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
            attribution: None,
            redistribution: Redistribution::Approved,
            available: true,
        }
    }

    fn png() -> Vec<u8> {
        let mut out = Vec::new();
        let img = image::RgbaImage::from_pixel(4, 4, image::Rgba([10, 200, 30, 255]));
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    const LICENSE: &[u8] = b"CC0 1.0 Universal. Public domain dedication for fixtures.\n";

    fn scene_fixture() -> (PackageSource, BTreeMap<String, Vec<u8>>) {
        let scene = include_bytes!("fixtures/scene.json").to_vec();
        let mut manifest: Manifest =
            serde_json::from_str(include_str!("fixtures/manifest.json")).unwrap();
        manifest
            .settings
            .insert("cache.dir".into(), json!("C:\\private"));
        let files = vec![
            sf("scene.json", "application/json", &scene),
            sf("licenses/example.txt", "text/plain", LICENSE),
            sf("neighbor.txt", "text/plain", b"not referenced"),
        ];
        let mut contents = BTreeMap::new();
        contents.insert("scene.json".to_owned(), scene);
        contents.insert("licenses/example.txt".to_owned(), LICENSE.to_vec());
        contents.insert("neighbor.txt".to_owned(), b"not referenced".to_vec());
        (
            PackageSource {
                manifest,
                files,
                scene_refs: vec![],
                baked: None,
                license_texts: BTreeMap::new(),
            },
            contents,
        )
    }

    fn image_fixture() -> (PackageSource, BTreeMap<String, Vec<u8>>) {
        let (mut s, mut contents) = scene_fixture();
        let data = png();
        s.manifest.source =
            serde_json::from_value(json!({"kind":"image","path":"media/pic.png"})).unwrap();
        s.manifest.engine.features_required.clear();
        s.files = vec![
            sf("media/pic.png", "image/png", &data),
            sf("licenses/example.txt", "text/plain", LICENSE),
        ];
        contents.clear();
        contents.insert("media/pic.png".to_owned(), data);
        contents.insert("licenses/example.txt".to_owned(), LICENSE.to_vec());
        (s, contents)
    }

    fn validate(path: &Path, tmp: &Dir) {
        let lib = tmp.path().join("verify-lib");
        fs::create_dir_all(&lib).unwrap();
        let root = LibraryRoot::open(&lib).unwrap();
        let mut f = fs::File::open(path).unwrap();
        preview_archive(
            &mut f,
            &root,
            &CancelToken::new(),
            &ImportOptions::default(),
        )
        .expect("independent validator accepts packed archive");
        let _ = fs::remove_dir_all(&lib);
    }

    #[test]
    fn pack_is_byte_reproducible_and_validated_for_each_source_kind() {
        for (name, (source, contents)) in [("scene", scene_fixture()), ("image", image_fixture())] {
            let dir = Dir::new(&format!("repro-{name}"));
            let a = dir.path().join("a.asciiwall");
            let b = dir.path().join("b.asciiwall");
            let da = pack(&source, &contents, &a, &PackOptions::default()).unwrap();
            let db = pack(&source, &contents, &b, &PackOptions::default()).unwrap();
            let (ba, bb) = (fs::read(&a).unwrap(), fs::read(&b).unwrap());
            assert_eq!(ba, bb, "{name}: archives differ");
            assert_eq!(da, db);
            assert_eq!(da.sha256, sha(&ba), "outer hash covers the closed archive");
            assert_eq!(da.size, ba.len() as u64);
            assert!(da.validated);
            // No self-hash anywhere in the manifest; no private settings, no neighbours.
            let manifest = da
                .entries
                .iter()
                .find(|e| e.path == "manifest.json")
                .unwrap();
            assert!(!String::from_utf8_lossy(&ba).contains(&da.sha256));
            assert!(da.excluded_settings.contains(&"cache.dir".to_owned()));
            assert!(da.entries.iter().all(|e| e.path != "neighbor.txt"));
            assert!(!String::from_utf8_lossy(&ba).contains("C:\\\\private"));
            assert_eq!(manifest.sha256.len(), 64);
            // Sorted, one manifest, fixed timestamps.
            let paths: Vec<_> = da.entries.iter().map(|e| e.path.as_str()).collect();
            let mut sorted = paths.clone();
            sorted.sort_unstable();
            assert_eq!(paths, sorted);
            assert_eq!(paths.iter().filter(|p| **p == "manifest.json").count(), 1);
            let plan = inspect_archive(&mut std::io::Cursor::new(&ba)).unwrap();
            assert_eq!(plan.entries.len(), paths.len());
            // Receipt is machine readable and carries the toolchain profile.
            let receipt: serde_json::Value = serde_json::from_str(&da.to_json()).unwrap();
            assert_eq!(receipt["sha256"], da.sha256);
            assert!(receipt["packer"]["toolchain_profile"].as_str().is_some());
            println!("{name}: sha256={} size={}", da.sha256, da.size);
            // Network-denied / creator-path-free import: only the archive bytes exist.
            let moved = dir.path().join("moved.asciiwall");
            fs::rename(&a, &moved).unwrap();
            validate(&moved, &dir);
        }
    }

    #[test]
    fn pack_preserves_license_inventory_and_attribution() {
        let (mut source, contents) = scene_fixture();
        source.files[1].attribution = Some("Fixture Author".into());
        let dir = Dir::new("lic");
        let out = dir.path().join("p.asciiwall");
        let digest = pack(&source, &contents, &out, &PackOptions::default()).unwrap();
        assert_eq!(digest.licenses, ["CC0-1.0"]);
        assert!(
            digest
                .entries
                .iter()
                .any(|e| e.path == "licenses/example.txt")
        );
        let lib = dir.path().join("lib");
        fs::create_dir_all(&lib).unwrap();
        let staged = ascii_package::extract_archive(
            &mut fs::File::open(&out).unwrap(),
            &lib,
            &ExtractOptions::default(),
        )
        .unwrap();
        let manifest = String::from_utf8(staged.read("manifest.json").unwrap()).unwrap();
        assert!(manifest.contains("Fixture Author"));
        assert!(manifest.contains("licenses/example.txt"));
        assert!(!manifest.contains("cache.dir"));
        staged.discard().unwrap();
    }

    #[test]
    fn pack_reports_blocks_and_missing_content_without_output() {
        let (mut source, contents) = scene_fixture();
        let dir = Dir::new("blocked");
        let out = dir.path().join("p.asciiwall");
        source.files[0].available = false;
        let e = pack(&source, &contents, &out, &PackOptions::default()).unwrap_err();
        assert_eq!(e.code, PackErrorCode::Blocked);
        assert!(!e.blocks.is_empty());
        let (source, mut contents) = scene_fixture();
        contents.remove("scene.json");
        let e = pack(&source, &contents, &out, &PackOptions::default()).unwrap_err();
        assert_eq!(e.code, PackErrorCode::ContentUnavailable);
        assert!(dir.names().is_empty(), "{:?}", dir.names());
    }

    #[test]
    fn atomic_output_overwrite_refused_and_confirmed() {
        let (source, contents) = scene_fixture();
        let dir = Dir::new("overwrite");
        let out = dir.path().join("p.asciiwall");
        fs::write(&out, b"prior target").unwrap();
        let e = pack(&source, &contents, &out, &PackOptions::default()).unwrap_err();
        assert_eq!(e.code, PackErrorCode::OverwriteRefused);
        assert_eq!(fs::read(&out).unwrap(), b"prior target");
        assert_eq!(dir.names(), ["p.asciiwall"], "no temp data left");

        let control = PackControl {
            overwrite: true,
            ..PackControl::default()
        };
        let d =
            pack_controlled(&source, &contents, &out, &PackOptions::default(), &control).unwrap();
        assert_eq!(sha(&fs::read(&out).unwrap()), d.sha256);
        assert_eq!(dir.names(), ["p.asciiwall"], "no temp data left");
    }

    #[test]
    fn atomic_output_cancel_and_disk_full_preserve_prior_target() {
        let (source, contents) = scene_fixture();
        let dir = Dir::new("cancel");
        let out = dir.path().join("p.asciiwall");
        fs::write(&out, b"prior target").unwrap();
        let prior = sha(b"prior target");

        let cancel = CancelToken::new();
        cancel.cancel();
        let control = PackControl {
            overwrite: true,
            cancel,
            ..PackControl::default()
        };
        let e = pack_controlled(&source, &contents, &out, &PackOptions::default(), &control)
            .unwrap_err();
        assert_eq!(e.code, PackErrorCode::Cancelled);

        let control = PackControl {
            overwrite: true,
            quota_bytes: Some(16),
            ..PackControl::default()
        };
        let e = pack_controlled(&source, &contents, &out, &PackOptions::default(), &control)
            .unwrap_err();
        assert_eq!(e.code, PackErrorCode::DiskFull);
        assert_eq!(sha(&fs::read(&out).unwrap()), prior);
        assert_eq!(dir.names(), ["p.asciiwall"], "temp data removed");
    }

    #[test]
    fn atomic_output_invalid_archive_is_never_published() {
        // A scene source whose bytes are not valid scene JSON passes planning but
        // fails the post-pack import validator; the prior target survives.
        let (source, mut contents) = scene_fixture();
        contents.insert("scene.json".to_owned(), b"{\"not\":\"a scene\"}".to_vec());
        let dir = Dir::new("invalid");
        let out = dir.path().join("p.asciiwall");
        fs::write(&out, b"prior target").unwrap();
        let control = PackControl {
            overwrite: true,
            ..PackControl::default()
        };
        let e = pack_controlled(&source, &contents, &out, &PackOptions::default(), &control)
            .unwrap_err();
        assert_eq!(e.code, PackErrorCode::VerificationFailed);
        assert_eq!(fs::read(&out).unwrap(), b"prior target");
        assert_eq!(dir.names(), ["p.asciiwall"]);
        // Missing output directory is refused up front.
        let e = pack(
            &source,
            &contents,
            &dir.path().join("nope").join("p.asciiwall"),
            &PackOptions::default(),
        )
        .unwrap_err();
        assert_eq!(e.code, PackErrorCode::InvalidOutput);
    }

    #[test]
    fn atomic_output_refuses_link_and_directory_targets() {
        let (source, contents) = scene_fixture();
        let dir = Dir::new("link");
        let control = PackControl {
            overwrite: true,
            ..PackControl::default()
        };
        let victim = dir.path().join("victim.txt");
        fs::write(&victim, b"victim").unwrap();
        let link = dir.path().join("link.asciiwall");
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_file(&victim, &link).is_ok();
        #[cfg(not(windows))]
        let made = std::os::unix::fs::symlink(&victim, &link).is_ok();
        if made {
            let e = pack_controlled(&source, &contents, &link, &PackOptions::default(), &control)
                .unwrap_err();
            assert_eq!(e.code, PackErrorCode::UnsafeTarget);
            assert_eq!(fs::read(&victim).unwrap(), b"victim");
        } else {
            println!("symlink creation not permitted on this host; link case skipped");
        }
        let sub = dir.path().join("sub.asciiwall");
        fs::create_dir(&sub).unwrap();
        let e = pack_controlled(&source, &contents, &sub, &PackOptions::default(), &control)
            .unwrap_err();
        assert_eq!(e.code, PackErrorCode::UnsafeTarget);
        assert!(sub.is_dir());
    }
}
