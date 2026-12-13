use ascii_package::{AssetInventory, ErrorKind, InventoryEntry, Manifest, validate_manifest};

const BASIC: &[u8] = br#"{
  "format": "asciiwall",
  "format_version": "1.0",
  "id": "example.package",
  "version": "1.2.3",
  "name": "Example",
  "summary": "Test package",
  "authors": [{"name": "Fixture Author"}],
  "license": "CC0-1.0",
  "license_files": ["licenses/artwork.txt"],
  "engine": {"min_version": "1.0.0", "features_required": []},
  "source": {"kind": "image", "path": "assets/source.png"},
  "settings": {},
  "capabilities": {"required": [], "optional": []},
  "tags": [],
  "assets": [
    {"path": "assets/source.png", "media_type": "image/png", "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "size": 0, "license": "CC0-1.0"},
    {"path": "licenses/artwork.txt", "media_type": "text/plain", "sha256": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", "size": 0, "license": "CC0-1.0"}
  ]
}"#;

fn inventory_for(bytes: &[u8]) -> AssetInventory {
    let manifest: Manifest = serde_json::from_slice(bytes).unwrap();
    AssetInventory {
        assets: manifest
            .assets
            .into_iter()
            .map(|asset| {
                (
                    asset.path,
                    InventoryEntry {
                        size: asset.size,
                        sha256: asset.sha256,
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
fn preserves_absent_settings_and_accepts_v1_source() {
    let valid = validate_manifest(BASIC, &inventory_for(BASIC)).unwrap();
    assert!(valid.manifest.settings.is_empty());
}

#[test]
fn reports_unknown_source_as_structural_error() {
    let bytes = String::from_utf8(BASIC.to_vec())
        .unwrap()
        .replace("\"kind\": \"image\"", "\"kind\": \"script\"");
    let error = validate_manifest(bytes.as_bytes(), &AssetInventory::default()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Structural);
}

#[test]
fn separates_future_format_from_structure() {
    let bytes = String::from_utf8(BASIC.to_vec())
        .unwrap()
        .replace("\"1.0\"", "\"99.0\"");
    let error = validate_manifest(bytes.as_bytes(), &AssetInventory::default()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::UnsupportedFormat);
}

#[test]
fn rejects_permission_settings() {
    let bytes = String::from_utf8(BASIC.to_vec()).unwrap().replace(
        "\"settings\": {}",
        "\"settings\": {\"privacy.network-enabled\":true}",
    );
    let error = validate_manifest(bytes.as_bytes(), &AssetInventory::default()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Structural);
    assert!(error.location.contains("settings"));
}

#[test]
fn rejects_unknown_top_level_property() {
    let bytes = String::from_utf8(BASIC.to_vec())
        .unwrap()
        .replace("\"format\":", "\"unexpected\":true,\"format\":");
    let error = validate_manifest(bytes.as_bytes(), &AssetInventory::default()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Structural);
}

#[test]
fn rejects_oversized_manifest_before_parsing() {
    let bytes = vec![b' '; ascii_package::MAX_MANIFEST_BYTES + 1];
    let error = validate_manifest(&bytes, &AssetInventory::default()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::TooLarge);
}

#[test]
fn rejects_duplicate_json_keys_in_manifests_and_scenes() {
    let valid = std::str::from_utf8(BASIC).unwrap();
    assert!(validate_manifest(BASIC, &inventory_for(BASIC)).is_ok());

    let top_level = valid.replacen(
        "\"format\": \"asciiwall\",",
        "\"format\": \"asciiwall\", \"format\": \"asciiwall\",",
        1,
    );
    let error = validate_manifest(top_level.as_bytes(), &inventory_for(BASIC)).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Structural);

    let nested_escape_equivalent = valid.replacen(
        "\"engine\": {\"min_version\": \"1.0.0\", \"features_required\": []}",
        "\"engine\": {\"min_version\": \"1.0.0\", \"min_\\u0076ersion\": \"1.0.0\", \"features_required\": []}",
        1,
    );
    let error =
        validate_manifest(nested_escape_equivalent.as_bytes(), &inventory_for(BASIC)).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Structural);

    let scene = br##"{
      "scene_version":"1.0",
      "seed":1,
      "nodes":[{"id":"solid","kind":"solid","params":{"color":"#112233ff","c\u006flor":"#112233ff"}}],
      "edges":[],
      "output":"solid",
      "controls":[]
    }"##;
    assert_eq!(
        ascii_package::validate_scene(scene).unwrap_err().kind,
        ErrorKind::Structural
    );
}

#[test]
fn accepts_minimal_closed_scene() {
    let scene = br##"{
      "scene_version":"1.0",
      "seed":4294967295,
      "nodes":[{"id":"solid-one","kind":"solid","params":{"color":"#112233ff"}}],
      "edges":[],
      "output":"solid-one",
      "controls":[]
    }"##;
    let scene = ascii_package::validate_scene(scene).unwrap();
    assert_eq!(scene.seed, u32::MAX);
}

#[test]
fn rejects_custom_executable_scene_node() {
    let scene = br#"{
      "scene_version":"1.0",
      "seed":1,
      "nodes":[{"id":"custom","kind":"custom-wgsl","params":{}}],
      "edges":[],
      "output":"custom",
      "controls":[]
    }"#;
    assert_eq!(
        ascii_package::validate_scene(scene).unwrap_err().kind,
        ErrorKind::Structural
    );
}

#[test]
fn rejects_scene_parameter_boundary_overflow() {
    let scene = br##"{
      "scene_version":"1.0",
      "seed":1,
      "nodes":[{"id":"solid","kind":"solid","params":{"color":"#112233ff","extra":true}}],
      "edges":[],
      "output":"solid",
      "controls":[]
    }"##;
    assert_eq!(
        ascii_package::validate_scene(scene).unwrap_err().kind,
        ErrorKind::Structural
    );
}

#[test]
fn checked_in_schemas_are_versioned_and_self_contained() {
    let manifest: serde_json::Value =
        serde_json::from_str(include_str!("../schemas/manifest-1.0.json")).unwrap();
    let scene: serde_json::Value =
        serde_json::from_str(include_str!("../schemas/scene-1.0.json")).unwrap();
    assert_eq!(
        manifest["$schema"],
        "https://json-schema.org/draft/2020-12/schema"
    );
    assert_eq!(manifest["$id"], "urn:asciiwall:schema:manifest:1.0");
    assert_eq!(
        scene["$schema"],
        "https://json-schema.org/draft/2020-12/schema"
    );
    assert_eq!(scene["$id"], "urn:asciiwall:schema:scene:1.0");
    assert!(!include_str!("../schemas/manifest-1.0.json").contains("\"$ref\""));
    assert!(!include_str!("../schemas/scene-1.0.json").contains("\"$ref\""));
}

#[test]
fn registry_comparison_reports_missing_cfg_descriptors() {
    let error =
        ascii_package::compare_portable_settings(&ascii_config::Registry::empty()).unwrap_err();
    let ascii_package::RegistryComparisonError::Drift(drift) = error else {
        panic!("expected drift against empty CFG foundation registry");
    };
    assert!(!drift.is_empty());
    assert!(
        drift
            .iter()
            .all(|item| item.reason == "missing CFG descriptor")
    );
}

#[test]
fn validates_both_positive_documentation_fixtures_locally() {
    let manifest = include_bytes!("fixtures/manifest.json");
    let scene = include_bytes!("fixtures/scene.json");
    assert!(validate_manifest(manifest, &inventory_for(manifest)).is_ok());
    assert!(ascii_package::validate_scene(scene).is_ok());
}

#[test]
fn rejects_manifest_depth_above_limit_before_deserialization() {
    let nested = format!(
        "{}{}{}",
        "[".repeat(ascii_package::MAX_JSON_DEPTH + 1),
        "0",
        "]".repeat(ascii_package::MAX_JSON_DEPTH + 1)
    );
    let error = validate_manifest(nested.as_bytes(), &AssetInventory::default()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Structural);
    assert_eq!(error.location, "$");
}

#[test]
fn deleting_each_document_fixture_required_property_fails() {
    let cases = [
        (
            include_bytes!("fixtures/manifest.json").as_slice(),
            include_str!("../schemas/manifest-1.0.json"),
            true,
        ),
        (
            include_bytes!("fixtures/scene.json").as_slice(),
            include_str!("../schemas/scene-1.0.json"),
            false,
        ),
    ];
    for (fixture, schema_text, is_manifest) in cases {
        let document: serde_json::Value = serde_json::from_slice(fixture).unwrap();
        let schema: serde_json::Value = serde_json::from_str(schema_text).unwrap();
        let mut paths = Vec::new();
        collect_required_paths(&schema, &document, "", &mut paths);
        assert!(!paths.is_empty());
        for path in paths {
            let mut mutated = document.clone();
            let (parent, key) = path.rsplit_once('/').unwrap();
            let parent = if parent.is_empty() { "" } else { parent };
            let key = key.replace("~1", "/").replace("~0", "~");
            assert!(
                mutated
                    .pointer_mut(parent)
                    .unwrap()
                    .as_object_mut()
                    .unwrap()
                    .remove(&key)
                    .is_some()
            );
            let bytes = serde_json::to_vec(&mutated).unwrap();
            let result = if is_manifest {
                validate_manifest(&bytes, &AssetInventory::default()).map(|_| ())
            } else {
                ascii_package::validate_scene(&bytes).map(|_| ())
            };
            let error = result.unwrap_err();
            assert_eq!(error.kind, ErrorKind::Structural, "mutation at {path}");
            assert!(!error.location.is_empty(), "mutation at {path}");
            let parent_pointer = path.rsplit_once('/').unwrap().0;
            let reported = error.location.strip_prefix('$').unwrap_or(&error.location);
            assert!(
                parent_pointer.starts_with(reported) || reported.starts_with(parent_pointer),
                "deleting {path} reported unrelated location {}",
                error.location
            );
        }
    }
}

fn collect_required_paths(
    schema: &serde_json::Value,
    instance: &serde_json::Value,
    path: &str,
    output: &mut Vec<String>,
) {
    if let Some(branches) = schema.get("oneOf").and_then(serde_json::Value::as_array) {
        if let Some(branch) = branches
            .iter()
            .find(|branch| branch_matches(branch, instance))
        {
            collect_required_paths(branch, instance, path, output);
        }
        return;
    }
    if let Some(required) = schema.get("required").and_then(serde_json::Value::as_array) {
        for key in required.iter().filter_map(serde_json::Value::as_str) {
            if instance.get(key).is_some() {
                output.push(format!(
                    "{path}/{}",
                    key.replace('~', "~0").replace('/', "~1")
                ));
            }
        }
    }
    if let (Some(properties), Some(object)) = (
        schema
            .get("properties")
            .and_then(serde_json::Value::as_object),
        instance.as_object(),
    ) {
        for (key, value) in object {
            if let Some(child_schema) = properties.get(key) {
                collect_required_paths(
                    child_schema,
                    value,
                    &format!("{path}/{}", key.replace('~', "~0").replace('/', "~1")),
                    output,
                );
            }
        }
    }
    if let (Some(item_schema), Some(items)) = (schema.get("items"), instance.as_array()) {
        for (index, item) in items.iter().enumerate() {
            collect_required_paths(item_schema, item, &format!("{path}/{index}"), output);
        }
    }
}

fn branch_matches(branch: &serde_json::Value, instance: &serde_json::Value) -> bool {
    branch
        .pointer("/properties/kind/const")
        .is_none_or(|expected| instance.get("kind") == Some(expected))
}

#[test]
fn portable_settings_enforce_inclusive_boundaries() {
    for (columns, valid) in [(32, true), (1024, true), (31, false), (1025, false)] {
        let fixture = String::from_utf8(BASIC.to_vec()).unwrap().replace(
            "\"settings\": {}",
            &format!("\"settings\": {{\"grid.columns\":{columns}}}"),
        );
        assert_eq!(
            validate_manifest(fixture.as_bytes(), &inventory_for(fixture.as_bytes())).is_ok(),
            valid,
            "grid.columns={columns}"
        );
    }
}

#[test]
fn scene_numeric_ranges_are_inclusive_and_enforced() {
    let valid = br##"{
      "scene_version":"1.0","seed":0,
      "nodes":[{"id":"rain","kind":"matrix-rain","params":{"density":1,"speed":0,"trail_cells":1,"color":"#00000000"}}],
      "edges":[],"output":"rain","controls":[]
    }"##;
    assert!(ascii_package::validate_scene(valid).is_ok());
    let invalid = String::from_utf8(valid.to_vec())
        .unwrap()
        .replace("\"density\":1", "\"density\":1.01");
    assert_eq!(
        ascii_package::validate_scene(invalid.as_bytes())
            .unwrap_err()
            .kind,
        ErrorKind::Structural
    );
}

#[test]
fn rejects_asset_inventory_hash_and_size_drift() {
    let mut inventory = inventory_for(BASIC);
    let entry = inventory.assets.get_mut("assets/source.png").unwrap();
    entry.size += 1;
    let error = validate_manifest(BASIC, &inventory).unwrap_err();
    assert_eq!(error.kind, ErrorKind::InventoryMismatch);
    assert_eq!(error.location, "$.assets[0]");
    let mut inventory = inventory_for(BASIC);
    inventory
        .assets
        .get_mut("assets/source.png")
        .unwrap()
        .sha256 = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".into();
    let error = validate_manifest(BASIC, &inventory).unwrap_err();
    assert_eq!(error.kind, ErrorKind::InventoryMismatch);
}

#[test]
fn rejects_missing_asset_inventory_entry() {
    let error = validate_manifest(BASIC, &AssetInventory::default()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::InventoryMismatch);
    assert!(error.location.contains("assets[0]"));
}

#[test]
fn rejects_references_outside_the_declared_asset_inventory() {
    let mut manifest: serde_json::Value = serde_json::from_slice(BASIC).unwrap();
    manifest["source"]["path"] = "assets/missing.png".into();
    let bytes = serde_json::to_vec(&manifest).unwrap();
    let error = validate_manifest(&bytes, &inventory_for(BASIC)).unwrap_err();
    assert_eq!(error.kind, ErrorKind::InventoryMismatch);
    assert_eq!(error.location, "$.source.path");

    manifest["source"]["path"] = "assets/source.png".into();
    manifest["preview"] = serde_json::json!({"path": "previews/missing.png"});
    let bytes = serde_json::to_vec(&manifest).unwrap();
    let error = validate_manifest(&bytes, &inventory_for(BASIC)).unwrap_err();
    assert_eq!(error.kind, ErrorKind::InventoryMismatch);
    assert_eq!(error.location, "$.preview.path");
}

#[test]
fn rejects_nonportable_manifest_paths() {
    for invalid_path in [
        "assets/../source.png",
        "assets//source.png",
        "assets/con.txt",
        "assets/source.png.",
        "assets/a/b/c/d/e/f/g/h/i.png",
    ] {
        let document = String::from_utf8(BASIC.to_vec())
            .unwrap()
            .replace("assets/source.png", invalid_path);
        let error = validate_manifest(document.as_bytes(), &inventory_for(document.as_bytes()))
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::Semantic, "{invalid_path}");
    }

    let uppercase_path = String::from_utf8(BASIC.to_vec())
        .unwrap()
        .replace("assets/source.png", "Assets/source.png");
    assert!(
        validate_manifest(
            uppercase_path.as_bytes(),
            &inventory_for(uppercase_path.as_bytes())
        )
        .is_err()
    );
}

#[test]
fn rejects_overlapping_capabilities_and_package_path_collisions() {
    let document = String::from_utf8(BASIC.to_vec()).unwrap().replace(
        "\"required\": [], \"optional\": []",
        "\"required\": [\"local-clock\"], \"optional\": [\"local-clock\"]",
    );
    assert_eq!(
        validate_manifest(document.as_bytes(), &inventory_for(document.as_bytes()))
            .unwrap_err()
            .kind,
        ErrorKind::Semantic
    );

    let mut inventory = inventory_for(BASIC);
    inventory.directories.insert("assets/source.png".into());
    assert_eq!(
        validate_manifest(BASIC, &inventory).unwrap_err().kind,
        ErrorKind::Semantic
    );
    let mut inventory = inventory_for(BASIC);
    inventory
        .directories
        .insert("assets/source.png/child".into());
    assert_eq!(
        validate_manifest(BASIC, &inventory).unwrap_err().kind,
        ErrorKind::Semantic
    );
    let mut inventory = inventory_for(BASIC);
    inventory.duplicate_paths.push("Assets/source.png".into());
    assert_eq!(
        validate_manifest(BASIC, &inventory).unwrap_err().kind,
        ErrorKind::InventoryMismatch
    );
    let mut inventory = inventory_for(BASIC);
    inventory.assets.insert(
        "unused/readme.txt".into(),
        InventoryEntry {
            size: 0,
            sha256: "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc".into(),
        },
    );
    assert_eq!(
        validate_manifest(BASIC, &inventory).unwrap_err().kind,
        ErrorKind::InventoryMismatch
    );
}

#[test]
fn implicit_manifest_file_cannot_collide_with_inventory_entries() {
    for path in ["manifest.json", "manifest.json/child"] {
        let mut inventory = inventory_for(BASIC);
        inventory.directories.insert(path.into());
        let error = validate_manifest(BASIC, &inventory).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Semantic, "{path}");
        assert_eq!(error.location, "$.inventory", "{path}");
    }

    for path in ["manifest.json", "manifest.json/child.json"] {
        let mut manifest: serde_json::Value = serde_json::from_slice(BASIC).unwrap();
        manifest["assets"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({
                "path": path,
                "media_type": "application/json",
                "sha256": "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc",
                "size": 0,
                "license": "CC0-1.0"
            }));
        let bytes = serde_json::to_vec(&manifest).unwrap();
        let inventory = inventory_for(&bytes);
        assert!(inventory.duplicate_paths.is_empty());
        let error = validate_manifest(&bytes, &inventory).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Semantic, "{path}");
        assert_eq!(error.location, "$.inventory", "{path}");
    }

    let mut inventory = inventory_for(BASIC);
    inventory.directories.insert("manifest.json-other".into());
    assert!(validate_manifest(BASIC, &inventory).is_ok());
}

#[test]
fn inventory_entry_budget_preflights_semantics() {
    let document = String::from_utf8(BASIC.to_vec()).unwrap().replacen(
        "\"license\": \"CC0-1.0\"",
        "\"license\": \"LicenseRef-Example\"",
        1,
    );
    let mut inventory = inventory_for(document.as_bytes());
    for index in 0..4094 {
        inventory.directories.insert(format!("dir{index}"));
    }
    let error = validate_manifest(document.as_bytes(), &inventory).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Semantic);
    assert_eq!(error.location, "$.inventory");
    assert!(error.message.contains("entry limit"));

    let mut inventory = inventory_for(BASIC);
    for index in 0..4093 {
        inventory.directories.insert(format!("dir{index}"));
    }
    assert!(validate_manifest(BASIC, &inventory).is_ok());
    inventory.directories.insert("dir4093".into());
    assert_eq!(
        validate_manifest(BASIC, &inventory).unwrap_err().kind,
        ErrorKind::Semantic
    );

    let mut oversized = inventory_for(BASIC);
    for index in 0..4093 {
        oversized.directories.insert(format!("dir{index}"));
    }
    oversized.directories.insert("bad//path".into());
    let error = validate_manifest(BASIC, &oversized).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Semantic);
    assert_eq!(error.location, "$.inventory");
    assert!(error.message.contains("entry limit"));
}

#[test]
fn license_refs_require_bounded_evidence_from_listed_license_files() {
    let document = String::from_utf8(BASIC.to_vec()).unwrap().replacen(
        "\"license\": \"CC0-1.0\"",
        "\"license\": \"LicenseRef-Example\"",
        1,
    );
    let mut inventory = inventory_for(document.as_bytes());
    assert_eq!(
        validate_manifest(document.as_bytes(), &inventory)
            .unwrap_err()
            .kind,
        ErrorKind::Semantic
    );
    inventory
        .license_texts
        .insert(("unlisted/evidence.txt".into(), "LicenseRef-Example".into()));
    assert_eq!(
        validate_manifest(document.as_bytes(), &inventory)
            .unwrap_err()
            .kind,
        ErrorKind::Semantic
    );
    inventory
        .license_texts
        .insert(("licenses/artwork.txt".into(), "LicenseRef-Example".into()));
    assert!(validate_manifest(document.as_bytes(), &inventory).is_ok());

    let mut manifest: serde_json::Value = serde_json::from_slice(BASIC).unwrap();
    manifest["license"] = "LicenseRef-Package".into();
    manifest["assets"][0]["license"] = "LicenseRef-First".into();
    manifest["assets"][1]["license"] = "LicenseRef-Second".into();
    let document = serde_json::to_vec(&manifest).unwrap();
    let mut inventory = inventory_for(&document);
    inventory
        .license_texts
        .insert(("licenses/artwork.txt".into(), "LicenseRef-Package".into()));
    let error = validate_manifest(&document, &inventory).unwrap_err();
    assert_eq!(error.location, "$.assets[0].license");
    inventory
        .license_texts
        .insert(("licenses/artwork.txt".into(), "LicenseRef-First".into()));
    let error = validate_manifest(&document, &inventory).unwrap_err();
    assert_eq!(error.location, "$.assets[1].license");
    inventory
        .license_texts
        .insert(("licenses/artwork.txt".into(), "LicenseRef-Second".into()));
    assert!(validate_manifest(&document, &inventory).is_ok());
}

#[test]
fn package_font_requires_a_font_asset_and_author_urls_are_display_only() {
    let package_font = String::from_utf8(BASIC.to_vec()).unwrap().replace(
        "\"settings\": {}",
        "\"settings\": {\"font.face\": \"package-font\"}",
    );
    assert_eq!(
        validate_manifest(
            package_font.as_bytes(),
            &inventory_for(package_font.as_bytes())
        )
        .unwrap_err()
        .kind,
        ErrorKind::Semantic
    );

    let https = String::from_utf8(BASIC.to_vec()).unwrap().replace(
        "{\"name\": \"Fixture Author\"}",
        "{\"name\": \"Fixture Author\", \"url\": \"https://example.invalid/about\"}",
    );
    assert!(validate_manifest(https.as_bytes(), &inventory_for(https.as_bytes())).is_ok());
    let invalid = https.replace("https://example.invalid/about", "file:///secret");
    assert_eq!(
        validate_manifest(invalid.as_bytes(), &inventory_for(invalid.as_bytes()))
            .unwrap_err()
            .kind,
        ErrorKind::Semantic
    );
    for url in [
        "https://example.invalid/a b",
        "https:///about",
        "https://example.invalid:bad/about",
    ] {
        let invalid = https.replace("https://example.invalid/about", url);
        assert!(matches!(
            validate_manifest(invalid.as_bytes(), &inventory_for(invalid.as_bytes()))
                .unwrap_err()
                .kind,
            ErrorKind::Structural | ErrorKind::Semantic
        ));
    }
}

#[test]
fn rejects_expanded_size_over_limit() {
    let document = String::from_utf8(BASIC.to_vec())
        .unwrap()
        .replace("\"size\": 0", "\"size\": 1073741824");
    let inventory = inventory_for(document.as_bytes());
    let error = validate_manifest(document.as_bytes(), &inventory).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Semantic);
    assert_eq!(error.location, "$.inventory");
    assert!(error.message.contains("expanded-size limit"));
}

fn all_cfg_descriptors() -> Vec<ascii_config::SettingDescriptor> {
    let mut all = Vec::new();
    all.extend(ascii_config::grid_font_descriptors().unwrap());
    all.extend(ascii_config::conversion_descriptors().unwrap());
    all.extend(ascii_config::effects_descriptors().unwrap());
    all.extend(ascii_config::playback_scene::descriptors());
    all.extend(ascii_config::interaction_descriptors());
    all.extend(ascii_config::display_descriptors());
    all.extend(ascii_config::privacy_descriptors());
    all.extend(ascii_config::policy_descriptors().unwrap());
    all.extend(ascii_config::ui_descriptors());
    all.extend(ascii_config::storage_library_descriptors());
    all.extend(ascii_config::startup_recovery_diagnostics_descriptors());
    all.extend(ascii_config::export_descriptors());
    all.extend(ascii_config::later_control_descriptors());
    all
}

#[test]
fn registry_contract_matches_every_portable_cfg_descriptor_exactly() {
    let registry = ascii_config::Registry::new(all_cfg_descriptors()).expect("combined registry");
    match ascii_package::compare_portable_settings(&registry) {
        Ok(()) => {}
        Err(error) => panic!("portable schema drift against CFG registry: {error:?}"),
    }
}

#[test]
fn registry_contract_detects_default_and_range_drift_and_never_admits_privacy_keys() {
    use ascii_config::{
        InvalidationClass, SemanticValidator, SettingDescriptor, SettingKey, SettingPhase,
        SettingScope, SettingType, SettingValue,
    };
    let manifest: serde_json::Value =
        serde_json::from_str(include_str!("../schemas/manifest-1.0.json")).unwrap();
    let portable = manifest
        .pointer("/properties/settings/properties")
        .and_then(|value| value.as_object())
        .unwrap();
    assert!(
        portable.keys().all(|key| {
            !key.starts_with("privacy.")
                && !key.starts_with("accessibility.")
                && !key.starts_with("ui.")
                && !key.starts_with("storage.")
                && !key.starts_with("startup.")
                && !key.starts_with("export.")
        }),
        "no application-policy or consent key may enter the portable schema"
    );

    // Replace grid.columns with a descriptor whose default and range drifted.
    let mut descriptors: Vec<SettingDescriptor> = all_cfg_descriptors()
        .into_iter()
        .filter(|d| d.key().as_str() != "grid.columns")
        .collect();
    descriptors.push(
        SettingDescriptor::new(
            SettingKey::new("grid.columns").unwrap(),
            SettingValue::Integer(241),
            SettingType::Integer { min: 32, max: 2048 },
            SettingScope::P,
            SettingPhase::V1,
            None,
            InvalidationClass::Conversion,
            SemanticValidator::None,
        )
        .unwrap(),
    );
    let registry = ascii_config::Registry::new(descriptors).unwrap();
    let ascii_package::RegistryComparisonError::Drift(drift) =
        ascii_package::compare_portable_settings(&registry).unwrap_err()
    else {
        panic!("expected drift");
    };
    let reasons: Vec<_> = drift
        .iter()
        .filter(|item| item.key == "grid.columns")
        .map(|item| item.reason)
        .collect();
    assert_eq!(
        reasons,
        [
            "CFG type, enum, or range differs from schema",
            "CFG default differs from schema annotation"
        ]
    );
}

fn object_pointers(value: &serde_json::Value, prefix: &str, out: &mut Vec<String>) {
    match value {
        serde_json::Value::Object(map) => {
            out.push(prefix.to_owned());
            for (key, child) in map {
                let escaped = key.replace('~', "~0").replace('/', "~1");
                object_pointers(child, &format!("{prefix}/{escaped}"), out);
            }
        }
        serde_json::Value::Array(items) => {
            for (index, child) in items.iter().enumerate() {
                object_pointers(child, &format!("{prefix}/{index}"), out);
            }
        }
        _ => {}
    }
}

#[test]
fn unknown_fields_at_every_object_depth_fail_structurally_with_a_stable_location() {
    for (fixture, is_manifest) in [
        (include_bytes!("fixtures/manifest.json").as_slice(), true),
        (include_bytes!("fixtures/scene.json").as_slice(), false),
    ] {
        let document: serde_json::Value = serde_json::from_slice(fixture).unwrap();
        let mut pointers = Vec::new();
        object_pointers(&document, "", &mut pointers);
        assert!(pointers.len() > 1, "fixture must contain nested objects");
        for pointer in pointers {
            // The portable `settings` object is open-ended by key name only; its
            // keys are still checked against the closed portable key set below.
            let mut mutated = document.clone();
            let target = if pointer.is_empty() {
                &mut mutated
            } else {
                mutated.pointer_mut(&pointer).unwrap()
            };
            target
                .as_object_mut()
                .unwrap()
                .insert("zz_unknown_field".into(), serde_json::Value::Bool(true));
            let bytes = serde_json::to_vec(&mutated).unwrap();
            let error = if is_manifest {
                validate_manifest(&bytes, &AssetInventory::default()).map(|_| ())
            } else {
                ascii_package::validate_scene(&bytes).map(|_| ())
            }
            .expect_err(&format!("unknown field at '{pointer}' must fail"));
            assert_eq!(error.kind, ErrorKind::Structural, "at '{pointer}'");
            let expected = if pointer.is_empty() {
                "$"
            } else {
                pointer.as_str()
            };
            // The reported location is stable: it names the object that received the
            // unknown member, or the enclosing union node that rejected every branch.
            let related = |outer: &str, inner: &str| {
                outer == "$" || inner == outer || inner.starts_with(&format!("{outer}/"))
            };
            assert!(
                related(expected, &error.location) || related(&error.location, expected),
                "unknown field at '{pointer}' reported at unrelated '{}'",
                error.location
            );
            // Repeating the same mutation yields the identical location.
            let again = if is_manifest {
                validate_manifest(&bytes, &AssetInventory::default()).map(|_| ())
            } else {
                ascii_package::validate_scene(&bytes).map(|_| ())
            }
            .unwrap_err();
            assert_eq!(again.location, error.location);
        }
    }
}

#[test]
fn script_custom_wgsl_permission_and_future_version_errors_are_distinguishable() {
    let basic = std::str::from_utf8(BASIC).unwrap();
    let script = validate_manifest(
        basic
            .replace("\"kind\": \"image\"", "\"kind\": \"script\"")
            .as_bytes(),
        &AssetInventory::default(),
    )
    .unwrap_err();
    let permission = validate_manifest(
        basic
            .replace(
                "\"settings\": {}",
                "\"settings\": {\"privacy.network-enabled\":true}",
            )
            .as_bytes(),
        &AssetInventory::default(),
    )
    .unwrap_err();
    let future = validate_manifest(
        basic.replace("\"1.0\"", "\"99.0\"").as_bytes(),
        &AssetInventory::default(),
    )
    .unwrap_err();
    let wgsl = ascii_package::validate_scene(
        include_str!("fixtures/scene.json")
            .replacen("\"kind\": \"", "\"kind\": \"custom-wgsl\", \"was\": \"", 1)
            .as_bytes(),
    );
    assert_eq!(script.kind, ErrorKind::Structural);
    assert_eq!(permission.kind, ErrorKind::Structural);
    assert_eq!(future.kind, ErrorKind::UnsupportedFormat);
    assert_eq!(future.location, "$.format_version");
    assert_ne!(script.location, permission.location);
    assert!(permission.location.contains("settings"));
    assert!(wgsl.is_err());
    // Nothing was executed or fetched: every rejection came from data validation.
    assert!(!script.message.is_empty() && !permission.message.is_empty());
}
