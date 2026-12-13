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
