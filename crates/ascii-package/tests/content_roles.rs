//! PKG-002 evidence: exact fixture bytes, published SHA-256 values, inventory
//! mutations, byte-bound equality and content-role evidence gating.

use std::collections::BTreeMap;

use ascii_package::{
    AssetInventory, ContentKind, ErrorKind, InventoryEntry, MAX_MANIFEST_BYTES, RoleEvidence,
    sniff_content, validate_manifest, validate_scene, verify_content_roles,
};
use serde_json::json;
use sha2::{Digest, Sha256};

const MANIFEST: &[u8] = include_bytes!("fixtures/manifest.json");
const SCENE: &[u8] = include_bytes!("fixtures/scene.json");
const LICENSE: &[u8] = b"Documentation fixture only. Original example data dedicated under CC0-1.0. No third-party media included.\n";
const SCENE_SHA256: &str = "b4a12184e6f52544f13d48abe6cce3347b35f027375fa24a6856e0c0196937d3";
const LICENSE_SHA256: &str = "6e208bde6c3e22e5a8c82e8336cf6a1ceec4aa081d673180db38e309efd0104b";

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn inventory_of(files: &[(&str, &[u8])]) -> AssetInventory {
    AssetInventory {
        assets: files
            .iter()
            .map(|(path, bytes)| {
                (
                    (*path).to_owned(),
                    InventoryEntry {
                        size: bytes.len() as u64,
                        sha256: sha256(bytes),
                    },
                )
            })
            .collect(),
        directories: std::collections::BTreeSet::new(),
        duplicate_paths: Vec::new(),
        license_texts: std::collections::BTreeSet::new(),
    }
}

#[test]
fn published_fixture_hashes_match_the_exact_bytes() {
    assert_eq!(sha256(SCENE), SCENE_SHA256);
    assert_eq!(SCENE.len(), 653);
    assert_eq!(sha256(LICENSE), LICENSE_SHA256);
    assert_eq!(LICENSE.len(), 106);
}

#[test]
fn exact_fixture_bytes_validate_and_a_one_byte_mutation_or_undeclared_entry_is_rejected() {
    let files: [(&str, &[u8]); 2] = [("scene.json", SCENE), ("licenses/example.txt", LICENSE)];
    let inventory = inventory_of(&files);
    validate_manifest(MANIFEST, &inventory).expect("exact bytes validate");

    for (index, (path, bytes)) in files.iter().enumerate() {
        let mut mutated = bytes.to_vec();
        mutated[0] ^= 0x01;
        let mut inventory = inventory_of(&files);
        inventory.assets.insert(
            (*path).to_owned(),
            InventoryEntry {
                size: mutated.len() as u64,
                sha256: sha256(&mutated),
            },
        );
        let error = validate_manifest(MANIFEST, &inventory).unwrap_err();
        assert_eq!(error.kind, ErrorKind::InventoryMismatch, "{path}");
        assert_eq!(error.location, format!("$.assets[{index}]"), "{path}");
    }

    // Appending one byte changes size and digest even if the leading bytes agree.
    let mut grown = SCENE.to_vec();
    grown.push(b'\n');
    let mut inventory = inventory_of(&files);
    inventory.assets.insert(
        "scene.json".into(),
        InventoryEntry {
            size: grown.len() as u64,
            sha256: sha256(&grown),
        },
    );
    assert_eq!(
        validate_manifest(MANIFEST, &inventory).unwrap_err().kind,
        ErrorKind::InventoryMismatch
    );

    // Undeclared license or source entries are rejected, never ignored.
    for extra in ["licenses/undeclared.txt", "assets/undeclared.png"] {
        let mut inventory = inventory_of(&files);
        inventory.assets.insert(
            extra.into(),
            InventoryEntry {
                size: 1,
                sha256: sha256(b"x"),
            },
        );
        let error = validate_manifest(MANIFEST, &inventory).unwrap_err();
        assert_eq!(error.kind, ErrorKind::InventoryMismatch, "{extra}");
        assert_eq!(error.location, "$.assets");
    }
}

#[test]
fn manifest_byte_bound_is_exercised_at_equality_and_one_over() {
    let mut at_limit = MANIFEST.to_vec();
    at_limit.resize(MAX_MANIFEST_BYTES, b' ');
    let inventory = inventory_of(&[("scene.json", SCENE), ("licenses/example.txt", LICENSE)]);
    // Trailing whitespace is valid JSON, so exactly the limit parses and validates.
    // The inventory then counts a larger manifest toward the expanded budget only.
    assert!(validate_manifest(&at_limit, &inventory).is_ok());
    at_limit.push(b' ');
    let error = validate_manifest(&at_limit, &inventory).unwrap_err();
    assert_eq!(error.kind, ErrorKind::TooLarge);
}

fn image_package(png_bytes: &[u8]) -> (Vec<u8>, AssetInventory) {
    let manifest = json!({
        "format": "asciiwall", "format_version": "1.0", "id": "example.package",
        "version": "1.2.3", "name": "Example", "summary": "Test package",
        "authors": [{"name": "Fixture Author"}], "license": "CC0-1.0",
        "license_files": ["licenses/example.txt"],
        "engine": {"min_version": "1.0.0", "features_required": []},
        "source": {"kind": "image", "path": "assets/source.png"},
        "settings": {}, "capabilities": {"required": [], "optional": []}, "tags": [],
        "assets": [
            {"path": "assets/source.png", "media_type": "image/png",
             "sha256": sha256(png_bytes), "size": png_bytes.len(), "license": "CC0-1.0"},
            {"path": "licenses/example.txt", "media_type": "text/plain",
             "sha256": LICENSE_SHA256, "size": LICENSE.len(), "license": "CC0-1.0"}
        ]
    });
    let inventory = inventory_of(&[
        ("assets/source.png", png_bytes),
        ("licenses/example.txt", LICENSE),
    ]);
    (serde_json::to_vec(&manifest).unwrap(), inventory)
}

const PNG_HEAD: &[u8] = &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 0];

fn evidence_for(png: &[u8]) -> RoleEvidence {
    let mut evidence = RoleEvidence::default();
    evidence.record_sniffed("assets/source.png", png);
    evidence.record_sniffed("licenses/example.txt", LICENSE);
    evidence
}

#[test]
fn real_png_bytes_with_matching_evidence_become_activation_ready() {
    let (bytes, inventory) = image_package(PNG_HEAD);
    let validated = validate_manifest(&bytes, &inventory).unwrap();
    let ready = verify_content_roles(validated, None, &evidence_for(PNG_HEAD)).unwrap();
    assert_eq!(ready.manifest().id, "example.package");
}

#[test]
fn executable_bytes_labelled_png_never_become_activation_ready() {
    for payload in [
        &b"MZ\x90\x00\x03\x00\x00\x00"[..],
        b"\x7FELF\x02\x01\x01\x00",
        b"#!/bin/sh\nrm -rf /\n",
        b"\0asm\x01\0\0\0",
        b"PK\x03\x04\x14\x00\x00\x00",
        b"plain text pretending to be an image",
    ] {
        let (bytes, inventory) = image_package(payload);
        // Metadata validation cannot see the bytes: the digest and size agree.
        let validated = validate_manifest(&bytes, &inventory).unwrap();
        let error = verify_content_roles(validated, None, &evidence_for(payload)).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Semantic);
        assert_eq!(error.location, "$.assets[0]");
        assert!(!error.message.contains("source.png"), "no path in messages");
    }
}

#[test]
fn missing_evidence_blocks_activation_readiness() {
    let (bytes, inventory) = image_package(PNG_HEAD);
    let validated = validate_manifest(&bytes, &inventory).unwrap();
    let mut evidence = RoleEvidence::default();
    evidence.record_sniffed("assets/source.png", PNG_HEAD);
    let error = verify_content_roles(validated, None, &evidence).unwrap_err();
    assert_eq!(error.location, "$.assets[1]");
    assert!(error.message.contains("evidence is required"));
}

/// A package with a PNG source plus optional preview, fallback and font assets, whose
/// declared media types all agree with `observed` except where a test overrides them.
fn rich_package() -> (Vec<u8>, AssetInventory, BTreeMap<&'static str, ContentKind>) {
    let ttf: &[u8] = &[0x00, 0x01, 0x00, 0x00, 0x00, 0x10];
    let files: [(&str, &str, &[u8], ContentKind); 5] = [
        ("assets/source.png", "image/png", PNG_HEAD, ContentKind::Png),
        (
            "assets/preview.png",
            "image/png",
            PNG_HEAD,
            ContentKind::Png,
        ),
        (
            "assets/fallback.png",
            "image/png",
            PNG_HEAD,
            ContentKind::Png,
        ),
        ("fonts/face.ttf", "font/ttf", ttf, ContentKind::Ttf),
        (
            "licenses/example.txt",
            "text/plain",
            LICENSE,
            ContentKind::Text,
        ),
    ];
    let manifest = json!({
        "format": "asciiwall", "format_version": "1.0", "id": "example.package",
        "version": "1.2.3", "name": "Example", "summary": "Test package",
        "authors": [{"name": "Fixture Author"}], "license": "CC0-1.0",
        "license_files": ["licenses/example.txt"],
        "engine": {"min_version": "1.0.0", "features_required": []},
        "source": {"kind": "image", "path": "assets/source.png"},
        "preview": {"path": "assets/preview.png"},
        "fallback": {"kind": "image", "path": "assets/fallback.png"},
        "font": {"path": "fonts/face.ttf"},
        "settings": {}, "capabilities": {"required": [], "optional": []}, "tags": [],
        "assets": files.iter().map(|(path, media, bytes, _)| json!({
            "path": path, "media_type": media, "sha256": sha256(bytes),
            "size": bytes.len(), "license": "CC0-1.0"
        })).collect::<Vec<_>>()
    });
    let inventory = inventory_of(&files.map(|(path, _, bytes, _)| (path, bytes)));
    let kinds = files
        .iter()
        .map(|(path, _, _, kind)| (*path, *kind))
        .collect();
    (serde_json::to_vec(&manifest).unwrap(), inventory, kinds)
}

#[test]
fn role_semantics_reject_wrong_kinds_for_source_preview_fallback_font_and_license() {
    let (bytes, inventory, kinds) = rich_package();
    let baseline = || {
        let mut evidence = RoleEvidence::default();
        for (path, kind) in &kinds {
            evidence.record_kind(*path, *kind);
        }
        evidence
    };
    let validated = validate_manifest(&bytes, &inventory).unwrap();
    assert!(verify_content_roles(validated.clone(), None, &baseline()).is_ok());

    // Evidence that disagrees with the declared media type is caught per asset.
    for (path, wrong, location) in [
        ("assets/source.png", ContentKind::WebM, "$.assets[0]"),
        ("assets/preview.png", ContentKind::WebM, "$.assets[1]"),
        ("assets/fallback.png", ContentKind::Json, "$.assets[2]"),
        ("fonts/face.ttf", ContentKind::Png, "$.assets[3]"),
        ("licenses/example.txt", ContentKind::Png, "$.assets[4]"),
    ] {
        let mut evidence = baseline();
        evidence.record_kind(path, wrong);
        let error = verify_content_roles(validated.clone(), None, &evidence).unwrap_err();
        assert_eq!(
            (error.kind, error.location.as_str()),
            (ErrorKind::Semantic, location),
            "{path}"
        );
    }
}

#[test]
fn preview_fallback_and_source_must_be_static_raster_even_when_the_declared_type_is_not() {
    // The same bytes may legitimately be a video asset, but never serve as a preview,
    // fallback or image source: a role needs raster evidence, not just a matching type.
    let webm: &[u8] = &[0x1A, 0x45, 0xDF, 0xA3, 0x01];
    for (role_key, role_value, location) in [
        (
            "preview",
            json!({"path": "assets/clip.webm"}),
            "$.preview.path",
        ),
        (
            "fallback",
            json!({"kind": "image", "path": "assets/clip.webm"}),
            "$.fallback.path",
        ),
    ] {
        let mut manifest = json!({
            "format": "asciiwall", "format_version": "1.0", "id": "example.package",
            "version": "1.2.3", "name": "Example", "summary": "Test package",
            "authors": [{"name": "Fixture Author"}], "license": "CC0-1.0",
            "license_files": ["licenses/example.txt"],
            "engine": {"min_version": "1.0.0", "features_required": []},
            "source": {"kind": "video", "path": "assets/clip.webm"},
            "settings": {}, "capabilities": {"required": [], "optional": []}, "tags": [],
            "assets": [
                {"path": "assets/clip.webm", "media_type": "video/webm", "sha256": sha256(webm),
                 "size": webm.len(), "license": "CC0-1.0"},
                {"path": "licenses/example.txt", "media_type": "text/plain",
                 "sha256": LICENSE_SHA256, "size": LICENSE.len(), "license": "CC0-1.0"}
            ]
        });
        manifest[role_key] = role_value;
        let inventory = inventory_of(&[
            ("assets/clip.webm", webm),
            ("licenses/example.txt", LICENSE),
        ]);
        let validated =
            validate_manifest(&serde_json::to_vec(&manifest).unwrap(), &inventory).unwrap();
        let mut evidence = RoleEvidence::default();
        evidence.record_sniffed("assets/clip.webm", webm);
        evidence.record_sniffed("licenses/example.txt", LICENSE);
        let error = verify_content_roles(validated, None, &evidence).unwrap_err();
        assert_eq!(
            (error.kind, error.location.as_str()),
            (ErrorKind::Semantic, location)
        );
        assert!(error.message.contains("static raster"), "{}", error.message);
    }
}

#[test]
fn scene_documents_are_role_checked_and_scene_media_nodes_require_raster_or_webm() {
    let files: [(&str, &[u8]); 2] = [("scene.json", SCENE), ("licenses/example.txt", LICENSE)];
    let inventory = inventory_of(&files);
    let validated = validate_manifest(MANIFEST, &inventory).unwrap();
    let scene = validate_scene(SCENE).unwrap();
    let mut evidence = RoleEvidence::default();
    evidence.record_sniffed("scene.json", SCENE);
    evidence.record_sniffed("licenses/example.txt", LICENSE);
    assert!(verify_content_roles(validated.clone(), Some(&scene), &evidence).is_ok());

    // A scene source whose bytes are a PNG is rejected by its declared type first.
    let mut wrong = evidence.clone();
    wrong.record_kind("scene.json", ContentKind::Png);
    assert!(verify_content_roles(validated, Some(&scene), &wrong).is_err());
}

#[test]
fn content_sniffing_classifies_known_containers_and_never_decodes() {
    let cases: [(&[u8], ContentKind); 14] = [
        (PNG_HEAD, ContentKind::Png),
        (&[0xFF, 0xD8, 0xFF, 0xE0], ContentKind::Jpeg),
        (&[0x1A, 0x45, 0xDF, 0xA3, 0x01], ContentKind::WebM),
        (&[0x00, 0x01, 0x00, 0x00, 0x00], ContentKind::Ttf),
        (b"ASCIICL1\x01\x00", ContentKind::AsciiClip),
        (b"{\"a\":1}", ContentKind::Json),
        (b"  [1,2]", ContentKind::Json),
        (b"Hello\nworld\t.", ContentKind::Text),
        (b"MZ\x90\x00", ContentKind::Executable),
        (b"#!/bin/sh", ContentKind::Executable),
        (b"PK\x03\x04", ContentKind::Archive),
        (&[0x1F, 0x8B, 0x08], ContentKind::Archive),
        (b"\x00\x01binary\xff\xfe", ContentKind::Unknown),
        (b"", ContentKind::Unknown),
    ];
    for (head, expected) in cases {
        assert_eq!(sniff_content(head), expected, "{head:?}");
    }
    // A multi-byte character cut at the head boundary is still text.
    let cut = "caf\u{e9}".as_bytes();
    assert_eq!(sniff_content(&cut[..cut.len() - 1]), ContentKind::Text);
}
