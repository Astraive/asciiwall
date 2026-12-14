use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use ascii_package::*;

fn v(s: &str) -> SemVer {
    SemVer::parse(s).unwrap()
}

#[test]
fn semver_precedence_boundaries() {
    assert_eq!(v("1.10.0").precedence(&v("1.9.0")), Ordering::Greater);
    // The SemVer 2.0.0 section 11 chain, strictly ascending.
    let chain = [
        "1.0.0-alpha",
        "1.0.0-alpha.1",
        "1.0.0-alpha.beta",
        "1.0.0-beta",
        "1.0.0-beta.2",
        "1.0.0-beta.11",
        "1.0.0-rc.1",
        "1.0.0",
    ];
    for pair in chain.windows(2) {
        assert_eq!(
            v(pair[0]).precedence(&v(pair[1])),
            Ordering::Less,
            "{pair:?}"
        );
        assert_eq!(v(pair[1]).precedence(&v(pair[0])), Ordering::Greater);
    }
    assert_eq!(v("1.0.0+a").precedence(&v("1.0.0+b")), Ordering::Equal);
    assert_eq!(
        v("1.0.0-rc.1+x").precedence(&v("1.0.0-rc.1")),
        Ordering::Equal
    );
    assert_ne!(v("1.0.0+a"), v("1.0.0+b"));
    assert_eq!(v("1.2.3-rc.1+build.5").to_string(), "1.2.3-rc.1+build.5");
}

#[test]
fn semver_rejects_malformed() {
    for bad in [
        "",
        "1",
        "1.2",
        "1.2.3.4",
        "v1.2.3",
        "01.2.3",
        "1.02.3",
        "1.2.3-",
        "1.2.3-01",
        "1.2.3-a..b",
        "1.2.3+",
        "1.2.3 ",
        "1.2.3-a_b",
        "99999999999999999999.0.0",
        "1.2.-3",
    ] {
        assert!(SemVer::parse(bad).is_err(), "{bad:?}");
    }
    assert!(SemVer::parse(&format!("1.0.0-{}", "a".repeat(300))).is_err());
    assert!(SemVer::parse("1.0.0+001").is_ok());
    assert!(SemVer::parse("1.0.0-0.a-b").is_ok());
}

#[test]
fn format_versions() {
    assert_eq!(
        FormatVersion::parse("1.0").unwrap(),
        FormatVersion { major: 1, minor: 0 }
    );
    assert!(FormatVersion::parse("1.10").unwrap() > FormatVersion::parse("1.9").unwrap());
    for bad in ["", "1", "1.0.0", "01.0", "1.x", "-1.0", "4294967296.0"] {
        assert!(FormatVersion::parse(bad).is_err(), "{bad:?}");
    }
}

fn host() -> HostProfile {
    HostProfile {
        app_version: v("1.4.0"),
        package_formats: vec![FormatSupport {
            major: 1,
            max_minor: 0,
        }],
        scene_versions: vec![FormatSupport {
            major: 1,
            max_minor: 0,
        }],
        clip_binary_versions: vec![FormatSupport {
            major: 1,
            max_minor: 2,
        }],
        catalog_schema_version: 3,
        config_version: 2,
        ipc_version: 1,
        features: [
            "scene-v1",
            "image-v1",
            "video-v1",
            "ascii-clip-v1",
            "rendered-video-v1",
        ]
        .into_iter()
        .map(String::from)
        .collect(),
        codecs: BTreeSet::from([CodecKind::ImageDecode, CodecKind::VideoDecode]),
        builtin_fonts: BTreeSet::from(["system-mono".to_owned()]),
        package_font_supported: true,
        budgets: DeviceBudgets {
            max_total_asset_bytes: 1 << 20,
            max_grid_columns: 200,
        },
        capabilities: BTreeMap::from([
            (Capability::PointerPosition, SceneFeedState::Supported),
            (Capability::PointerButtons, SceneFeedState::Supported),
            (Capability::WindowRectangles, SceneFeedState::Supported),
            (Capability::WindowState, SceneFeedState::Supported),
            (Capability::LocalClock, SceneFeedState::Supported),
        ]),
        preview_only_on_missing_interaction: false,
    }
}

fn facts(source: SourceKind) -> PackageFacts {
    PackageFacts {
        pin: PackagePin {
            id: "org.example.p".into(),
            version: "1.0.0".into(),
            sha256: "ab".repeat(32),
        },
        format_version: "1.0".into(),
        min_engine_version: "1.0.0".into(),
        declared_features: vec![],
        source,
        scene_version: (source == SourceKind::Scene).then(|| "1.0".to_owned()),
        clip_binary_version: (source == SourceKind::AsciiClip).then(|| "1.0".to_owned()),
        implied_features: BTreeSet::from([match source {
            SourceKind::Scene => "scene-v1",
            SourceKind::Image => "image-v1",
            SourceKind::Video => "video-v1",
            SourceKind::AsciiClip => "ascii-clip-v1",
            SourceKind::RenderedVideo => "rendered-video-v1",
        }
        .to_owned()]),
        codecs: match source {
            SourceKind::Image => BTreeSet::from([CodecKind::ImageDecode]),
            SourceKind::Video | SourceKind::RenderedVideo => {
                BTreeSet::from([CodecKind::VideoDecode])
            }
            _ => BTreeSet::new(),
        },
        required_capabilities: vec![],
        optional_capabilities: vec![],
        font_face: None,
        total_asset_bytes: 1000,
        requested_grid_columns: Some(120),
        fallback_path: Some("fallback.png".into()),
        fallback_validated: true,
    }
}

#[test]
fn compatible_package_is_live() {
    let r = evaluate_compatibility(&facts(SourceKind::Scene), &host(), Trust::Unverified);
    assert!(r.can_apply());
    assert!(r.reasons.is_empty());
    assert_eq!(r.stored, StoredValidity::Valid);
    assert_eq!(r.trust, Trust::Unverified);
}

#[test]
fn engine_minimum_uses_semver_precedence() {
    let mut h = host();
    let mut f = facts(SourceKind::Scene);
    f.min_engine_version = "1.10.0".into();
    h.app_version = v("1.9.0");
    let r = evaluate_compatibility(&f, &h, Trust::Unverified);
    assert_eq!(r.reason_codes(), ["engine-too-old"]);
    h.app_version = v("1.10.0-rc.1");
    assert!(!evaluate_compatibility(&f, &h, Trust::Unverified).can_apply());
    h.app_version = v("1.10.0+local");
    assert!(evaluate_compatibility(&f, &h, Trust::Unverified).can_apply());
    f.min_engine_version = "1.x".into();
    assert_eq!(
        evaluate_compatibility(&f, &h, Trust::Unverified).reason_codes(),
        ["engine-version-invalid"]
    );
}

#[test]
fn distinct_reasons_for_codec_feature_and_feed() {
    // Newer app, but FFmpeg-style video decode disabled: not automatically compatible.
    let mut h = host();
    h.app_version = v("9.0.0");
    h.codecs.remove(&CodecKind::VideoDecode);
    let r = evaluate_compatibility(&facts(SourceKind::Video), &h, Trust::Unverified);
    assert_eq!(r.reason_codes(), ["codec-disabled"]);
    assert!(!r.can_apply());
    assert_eq!(r.stored, StoredValidity::Valid);

    let mut f = facts(SourceKind::Scene);
    f.declared_features = vec!["scene-v2".into()];
    let r = evaluate_compatibility(&f, &host(), Trust::Unverified);
    assert_eq!(r.reason_codes(), ["feature-unknown"]);
    assert!(!r.can_apply());
    assert_eq!(r.stored, StoredValidity::Valid, "storage stays allowed");

    let mut f = facts(SourceKind::Scene);
    f.required_capabilities = vec![Capability::WindowRectangles];
    let mut h = host();
    h.capabilities
        .insert(Capability::WindowRectangles, SceneFeedState::Unavailable);
    let r = evaluate_compatibility(&f, &h, Trust::Unverified);
    assert_eq!(r.reason_codes(), ["capability-required-unavailable"]);
    assert!(!r.can_apply());
}

#[test]
fn product_matrix_reasons_in_algorithm_order() {
    let mut h = host();
    h.app_version = v("0.5.0");
    h.codecs.clear();
    h.builtin_fonts.clear();
    h.budgets.max_total_asset_bytes = 10;
    h.capabilities.clear();
    let mut f = facts(SourceKind::Video);
    f.declared_features = vec!["future".into()];
    f.font_face = Some("system-mono".into());
    f.required_capabilities = vec![Capability::PointerPosition];
    let r = evaluate_compatibility(&f, &h, Trust::Verified);
    assert_eq!(
        r.reason_codes(),
        [
            "engine-too-old",
            "feature-unknown",
            "codec-disabled",
            "font-unavailable",
            "budget-exceeded",
            "capability-required-unavailable",
        ]
    );
    assert!(matches!(
        r.reasons.last(),
        Some(IncompatibilityReason::RequiredCapabilityUnavailable {
            state: SceneFeedState::Unknown,
            ..
        })
    ));
    assert_eq!(r.trust, Trust::Verified);
}

#[test]
fn implied_features_cannot_be_omitted() {
    let mut h = host();
    h.features.remove("video-v1");
    let r = evaluate_compatibility(&facts(SourceKind::Video), &h, Trust::Unverified);
    assert_eq!(r.reason_codes(), ["feature-unknown"]);
}

#[test]
fn version_tracks_are_independent() {
    let mut f = facts(SourceKind::Scene);
    f.scene_version = Some("1.1".into());
    assert_eq!(
        evaluate_compatibility(&f, &host(), Trust::Unverified).reason_codes(),
        ["scene-version-unsupported"]
    );
    f.scene_version = None;
    assert_eq!(
        evaluate_compatibility(&f, &host(), Trust::Unverified).reason_codes(),
        ["scene-version-unsupported"]
    );
    let mut f = facts(SourceKind::Image);
    f.format_version = "1.1".into();
    assert_eq!(
        evaluate_compatibility(&f, &host(), Trust::Unverified).reason_codes(),
        ["package-format-unsupported"]
    );
    // Bumping unrelated host tracks changes nothing.
    let mut h = host();
    h.catalog_schema_version = 99;
    h.config_version = 99;
    h.ipc_version = 99;
    assert!(evaluate_compatibility(&facts(SourceKind::Image), &h, Trust::Unverified).can_apply());
}

#[test]
fn unknown_capability_is_not_support_and_optional_passes_through() {
    let mut f = facts(SourceKind::Scene);
    f.optional_capabilities = vec![Capability::PointerButtons, Capability::LocalClock];
    let mut h = host();
    h.capabilities.remove(&Capability::PointerButtons);
    h.capabilities
        .insert(Capability::LocalClock, SceneFeedState::Denied);
    let r = evaluate_compatibility(&f, &h, Trust::Unverified);
    assert!(r.can_apply(), "optional effects never block");
    assert_eq!(
        r.notes,
        [
            CompatibilityNote::OptionalEffectPassThrough {
                capability: Capability::PointerButtons
            },
            CompatibilityNote::OptionalEffectPassThrough {
                capability: Capability::LocalClock
            },
        ]
    );
    // Supported optional observers produce no note.
    assert!(
        evaluate_compatibility(&f, &host(), Trust::Unverified)
            .notes
            .is_empty()
    );
}

#[test]
fn required_interaction_is_preview_only_on_limited_hosts() {
    let mut f = facts(SourceKind::Scene);
    f.required_capabilities = vec![Capability::PointerPosition];
    let mut h = host();
    h.capabilities
        .insert(Capability::PointerPosition, SceneFeedState::Unsupported);
    assert_eq!(
        evaluate_compatibility(&f, &h, Trust::Unverified).activation,
        Activation::Blocked
    );
    h.preview_only_on_missing_interaction = true;
    let r = evaluate_compatibility(&f, &h, Trust::Unverified);
    assert_eq!(r.activation, Activation::PreviewOnly);
    assert!(!r.can_apply());
    // Preview-only never excuses a non-interaction failure.
    f.declared_features = vec!["future".into()];
    assert_eq!(
        evaluate_compatibility(&f, &h, Trust::Unverified).activation,
        Activation::Blocked
    );
}

#[test]
fn caps_do_not_overwrite_requested_settings() {
    let mut f = facts(SourceKind::Scene);
    f.requested_grid_columns = Some(500);
    let r = evaluate_compatibility(&f, &host(), Trust::Unverified);
    assert!(r.can_apply());
    assert_eq!(
        r.notes,
        [CompatibilityNote::SettingCapped {
            key: "grid.columns",
            requested: 500,
            effective: 200
        }]
    );
    assert_eq!(f.requested_grid_columns, Some(500));
}

#[test]
fn package_font_needs_the_build() {
    let mut f = facts(SourceKind::Scene);
    f.font_face = Some(PACKAGE_FONT_FACE.into());
    let mut h = host();
    assert!(evaluate_compatibility(&f, &h, Trust::Unverified).can_apply());
    h.package_font_supported = false;
    assert_eq!(
        evaluate_compatibility(&f, &h, Trust::Unverified).reason_codes(),
        ["font-unavailable"]
    );
}

#[test]
fn fallback_and_downgrade() {
    // Fallback: never shown without explicit consent; labelled as not live.
    let mut f = facts(SourceKind::Video);
    let mut h = host();
    h.codecs.clear();
    let r = evaluate_compatibility(&f, &h, Trust::Unverified);
    assert_eq!(
        decide_fallback(&f, &r, FallbackConsent::NotGiven),
        FallbackDecision::ConsentRequired {
            path: "fallback.png".into()
        }
    );
    assert_eq!(
        decide_fallback(&f, &r, FallbackConsent::Given),
        FallbackDecision::ShowStatic {
            path: "fallback.png".into(),
            label: FallbackLabel::StaticFallbackNotLive
        }
    );
    assert!(!r.can_apply(), "consent to fallback is not live activation");
    // Not offered when live works, when unvalidated, or when none declared.
    let live = evaluate_compatibility(&f, &host(), Trust::Unverified);
    assert_eq!(
        decide_fallback(&f, &live, FallbackConsent::Given),
        FallbackDecision::NotOffered
    );
    f.fallback_validated = false;
    assert_eq!(
        decide_fallback(&f, &r, FallbackConsent::Given),
        FallbackDecision::NotOffered
    );
    f.fallback_validated = true;
    f.fallback_path = None;
    assert_eq!(
        decide_fallback(&f, &r, FallbackConsent::Given),
        FallbackDecision::NotOffered
    );

    // Downgrade: a newer clip binary is never handed to the older parser.
    let mut f = facts(SourceKind::AsciiClip);
    f.clip_binary_version = Some("2.0".into());
    let r = evaluate_compatibility(&f, &host(), Trust::Unverified);
    assert_eq!(r.reason_codes(), ["clip-version-unsupported"]);
    assert!(!r.clip_parser_invocable);
    assert!(!r.static_export_safe);
    assert_eq!(r.stored, StoredValidity::Valid);
    f.clip_binary_version = Some("1.2".into());
    let r = evaluate_compatibility(&f, &host(), Trust::Unverified);
    assert!(r.clip_parser_invocable && r.can_apply());
    f.clip_binary_version = Some("1.3".into());
    assert!(!evaluate_compatibility(&f, &host(), Trust::Unverified).clip_parser_invocable);

    // Downgrade: newer package format is metadata-only, pin retained, no fallback.
    let mut f = facts(SourceKind::Scene);
    f.format_version = "2.0".into();
    let r = evaluate_compatibility(&f, &host(), Trust::Unverified);
    assert_eq!(r.stored, StoredValidity::MetadataOnly);
    assert!(!r.static_export_safe && !r.can_apply());
    assert_eq!(r.pin, f.pin);
    assert_eq!(
        decide_fallback(&f, &r, FallbackConsent::Given),
        FallbackDecision::NotOffered
    );
}

#[test]
fn facts_from_validated_manifest() {
    let manifest: Manifest = serde_json::from_str(include_str!("fixtures/manifest.json")).unwrap();
    let scene: Scene = serde_json::from_str(include_str!("fixtures/scene.json")).unwrap();
    let f = PackageFacts::from_manifest(&manifest, Some(&scene), &"cd".repeat(32));
    assert_eq!(f.source, SourceKind::Scene);
    assert_eq!(f.scene_version.as_deref(), Some("1.0"));
    assert_eq!(f.declared_features, ["scene-v1"]);
    assert_eq!(
        f.optional_capabilities,
        [Capability::PointerButtons, Capability::PointerPosition]
    );
    assert_eq!(f.requested_grid_columns, Some(240));
    assert_eq!(f.total_asset_bytes, 653 + 106);
    assert_eq!(f.pin.id, manifest.id);
    let r = evaluate_compatibility(&f, &host(), Trust::Unverified);
    assert_eq!(r.reason_codes(), Vec::<&str>::new());
    assert_eq!(
        r.notes,
        [CompatibilityNote::SettingCapped {
            key: "grid.columns",
            requested: 240,
            effective: 200
        }]
    );
}
