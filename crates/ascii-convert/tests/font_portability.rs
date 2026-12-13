mod support;

use ascii_convert::{
    ExportAlternative, ExportIssueKind, FontChangeMode, FontDependency, FontLicense, FontProfile,
    FontSource, GlyphConfig, GlyphRepertoire, RedistributionPermission, ReplacementRejection,
    STYLISTIC_REUSE_LABEL, build_glyph_table, plan_font_change, plan_portable_export,
    validate_replacement,
};
use ascii_core::{Budget, CancellationToken};
use support::synthetic_font::synthetic_font;

fn license(permission: RedistributionPermission) -> FontLicense {
    FontLicense {
        identifier: "OFL-1.1".into(),
        text: "SIL Open Font License 1.1 text".into(),
        reserved_names: vec!["Fixture Sans".into()],
        font_redistribution: permission,
        artwork_license: Some("CC-BY-4.0".into()),
    }
}

fn dep(id: &str, source: FontSource, permission: RedistributionPermission) -> FontDependency {
    FontDependency {
        id: id.into(),
        source,
        digest: Some([7; 32]),
        provenance: "fixture-foundry/v1".into(),
        license: Some(license(permission)),
    }
}

fn table_fingerprint(narrow_b: bool) -> [u8; 32] {
    let font = synthetic_font(narrow_b);
    let config = GlyphConfig::new(8.0, 8, 12, 9).unwrap();
    let repertoire = GlyphRepertoire::new("AB ").unwrap();
    let budget = Budget::new(1024, 1_000_000, 1_000_000);
    *build_glyph_table(
        &font,
        &repertoire,
        &config,
        &budget,
        &CancellationToken::new(),
    )
    .unwrap()
    .fingerprint()
}

#[test]
fn portable_manifest_keeps_licenses_and_has_no_system_paths() {
    let deps = [
        dep(
            "a",
            FontSource::Bundled {
                engine_font_id: "engine.mono".into(),
            },
            RedistributionPermission::Permitted,
        ),
        dep(
            "b",
            FontSource::PackageAsset {
                asset_id: "assets/fonts/b".into(),
            },
            RedistributionPermission::Permitted,
        ),
    ];
    let receipt = plan_portable_export(&deps).expect("bundled and licensed assets are portable");
    assert_eq!(receipt.entries().len(), 2);
    let text = receipt.to_manifest_text();
    assert!(text.contains("ref=bundled:engine.mono"));
    assert!(text.contains("ref=package-asset:assets/fonts/b"));
    assert!(text.contains("license=OFL-1.1"));
    assert!(text.contains("reserved=Fixture Sans"));
    assert!(text.contains("artwork-license=CC-BY-4.0"));
    assert!(text.contains("sha256=0707"));
    assert!(!text.contains(":\\") && !text.contains("/usr/") && !text.contains("C:"));
    assert_eq!(
        receipt.entries()[0].license_text,
        "SIL Open Font License 1.1 text"
    );
}

#[test]
fn unresolved_and_restricted_fonts_are_rejected_with_alternatives() {
    let system = r"C:\Windows\Fonts\creator.ttf";
    let deps = [
        dep(
            "sys",
            FontSource::SystemPath {
                path: system.into(),
            },
            RedistributionPermission::Permitted,
        ),
        dep(
            "gone",
            FontSource::Missing {
                reference: "assets/fonts/gone".into(),
            },
            RedistributionPermission::Permitted,
        ),
        dep(
            "locked",
            FontSource::PackageAsset {
                asset_id: "assets/fonts/locked".into(),
            },
            RedistributionPermission::Restricted,
        ),
        dep(
            "unknown",
            FontSource::PackageAsset {
                asset_id: "assets/fonts/unknown".into(),
            },
            RedistributionPermission::Unknown,
        ),
    ];
    let issues = plan_portable_export(&deps).expect_err("no portable output is produced");
    let kinds: Vec<_> = issues
        .iter()
        .map(|i| (i.font_id.as_str(), i.kind.clone()))
        .collect();
    assert_eq!(
        kinds,
        [
            ("sys", ExportIssueKind::SystemPath),
            ("gone", ExportIssueKind::MissingAsset),
            ("locked", ExportIssueKind::NonRedistributable),
            ("unknown", ExportIssueKind::UnknownRedistribution),
        ]
    );
    for issue in &issues {
        assert!(issue.alternatives.contains(&ExportAlternative::ReplaceFont));
        assert!(issue.alternatives.contains(&ExportAlternative::BakedRaster));
    }
}

#[test]
fn artwork_license_never_grants_font_redistribution() {
    let mut d = dep(
        "x",
        FontSource::PackageAsset {
            asset_id: "a".into(),
        },
        RedistributionPermission::Restricted,
    );
    d.license.as_mut().unwrap().artwork_license = Some("CC0-1.0".into());
    assert!(plan_portable_export(&[d]).is_err());
}

#[test]
fn missing_digest_provenance_or_license_text_blocks_export() {
    let base = dep(
        "x",
        FontSource::Bundled {
            engine_font_id: "e".into(),
        },
        RedistributionPermission::Permitted,
    );
    let mut no_digest = base.clone();
    no_digest.digest = None;
    let mut no_prov = base.clone();
    no_prov.provenance = " ".into();
    let mut no_text = base.clone();
    no_text.license.as_mut().unwrap().text.clear();
    let mut no_license = base;
    no_license.license = None;
    let kinds: Vec<_> = [no_digest, no_prov, no_text, no_license]
        .iter()
        .map(|d| {
            plan_portable_export(std::slice::from_ref(d)).unwrap_err()[0]
                .kind
                .clone()
        })
        .collect();
    assert_eq!(
        kinds,
        [
            ExportIssueKind::MissingDigest,
            ExportIssueKind::MissingProvenance,
            ExportIssueKind::MissingLicense,
            ExportIssueKind::MissingLicense,
        ]
    );
}

#[test]
fn replacement_must_cover_repertoire_and_match_cell_metrics() {
    let original = GlyphConfig::new(8.0, 8, 12, 9).unwrap();
    let required = GlyphRepertoire::new("AB ").unwrap();
    let ok = FontProfile {
        covered: GlyphRepertoire::new("AB C").unwrap(),
        config: original,
    };
    assert_eq!(validate_replacement(&required, &original, &ok), Ok(()));

    let partial = FontProfile {
        covered: GlyphRepertoire::new("A ").unwrap(),
        config: original,
    };
    assert_eq!(
        validate_replacement(&required, &original, &partial),
        Err(ReplacementRejection::MissingGlyphs(vec!['B']))
    );

    let wide = FontProfile {
        covered: GlyphRepertoire::new("AB ").unwrap(),
        config: GlyphConfig::new(8.0, 9, 12, 9).unwrap(),
    };
    assert_eq!(
        validate_replacement(&required, &original, &wide),
        Err(ReplacementRejection::CellMetricsDiffer)
    );
}

#[test]
fn equivalence_recomputes_with_new_fingerprint() {
    let old = table_fingerprint(false);
    let new = table_fingerprint(true);
    assert_ne!(old, new, "a font change produces a new grid fingerprint");
    let plan = plan_font_change(&old, &new, FontChangeMode::Equivalent);
    assert!(plan.recompute_grid && plan.invalidate_grid_cache && plan.invalidate_matching_cache);
    assert!(plan.claims_equivalence);
    assert_eq!(plan.stylistic_label, None);
}

#[test]
fn equivalence_stylistic_reuse_is_labelled_and_never_equivalent() {
    let old = table_fingerprint(false);
    let new = table_fingerprint(true);
    let plan = plan_font_change(&old, &new, FontChangeMode::StylisticReuse);
    assert!(!plan.recompute_grid && !plan.invalidate_grid_cache);
    assert!(plan.invalidate_matching_cache);
    assert!(!plan.claims_equivalence);
    assert_eq!(plan.stylistic_label, Some(STYLISTIC_REUSE_LABEL));
}

#[test]
fn unchanged_font_keeps_caches() {
    let fp = table_fingerprint(false);
    let plan = plan_font_change(&fp, &fp, FontChangeMode::Equivalent);
    assert!(!plan.invalidate_matching_cache && !plan.recompute_grid);
}
