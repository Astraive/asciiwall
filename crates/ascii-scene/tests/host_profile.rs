//! INT-007: the engine host profile advertises exactly the scene features this build executes,
//! so library packages that declare them evaluate as live, and nothing else does.

use std::collections::BTreeSet;

use ascii_package::{
    Activation, IncompatibilityReason, Manifest, PackageFacts, SCENE_EXTENSION_DESCRIPTORS, SemVer,
    StoredValidity, Trust, evaluate_compatibility, validate_scene,
};
use ascii_scene::{
    ACTIVATABLE_EXTENSION_KINDS, EventHorizonConfig, EventHorizonV2Config, HostSupport,
    ProceduralNodeConfig, SCENE_FEATURE, activate_procedural_node, engine_features,
    engine_host_profile, supported_scene_versions,
};
use serde_json::json;

/// The Event Horizon low-power preset as published in Astraive/asciiwall-library
/// (`wallpapers/event-horizon/presets/low-power.json`).
const LIBRARY_LOW_POWER: &str = r#"{
  "scene_version": "1.2",
  "seed": 4128,
  "nodes": [
    {
      "id": "hole",
      "kind": "event-horizon-v2",
      "params": {
        "speed": 2, "inclination": 6, "roll": -4, "spin": "counterclockwise",
        "horizon": 0.2, "disk_inner": 6, "disk_outer": 20, "temperature": 5200,
        "beaming": 0.8, "exposure": 1, "stars": 0.25, "twinkle": 0, "quality": "low"
      }
    }
  ],
  "edges": [],
  "output": "hole",
  "controls": []
}"#;

const EVENT_HORIZON_V1: &str = r##"{
  "scene_version": "1.1",
  "seed": 7,
  "nodes": [
    {
      "id": "hole",
      "kind": "event-horizon",
      "params": {
        "speed": 4, "inclination": 4, "roll": -6, "horizon": 0.17, "disk_extent": 6,
        "brightness": 1, "stars": 0.35, "twinkle": 0.5,
        "core_color": "#fff4e2ff", "rim_color": "#e0782cff"
      }
    }
  ],
  "edges": [],
  "output": "hole",
  "controls": []
}"##;

/// The library manifest's compatibility-relevant fields (`manifest-source.json`).
fn library_manifest(features: &[&str]) -> Manifest {
    serde_json::from_value(json!({
        "format": "asciiwall",
        "format_version": "1.0",
        "id": "org.asciiwall.library.event-horizon",
        "version": "2.0.0",
        "name": "Event Horizon",
        "summary": "Ray-traced black hole.",
        "authors": [{"name": "AsciiWall contributors"}],
        "license": "CC0-1.0",
        "license_files": ["licenses/cc0-1.0.txt"],
        "engine": {"min_version": "0.1.0", "features_required": features},
        "source": {"kind": "scene", "path": "scene.json"},
        "assets": [
            {"path": "scene.json", "media_type": "application/json", "license": "CC0-1.0",
             "sha256": "11".repeat(32), "size": 512},
            {"path": "licenses/cc0-1.0.txt", "media_type": "text/plain", "license": "CC0-1.0",
             "sha256": "22".repeat(32), "size": 7048}
        ],
        "settings": {"grid.columns": 200, "playback.fps": 30},
        "capabilities": {"required": [], "optional": []},
        "tags": ["procedural"]
    }))
    .expect("fixture manifest deserializes")
}

fn desktop_profile() -> ascii_package::HostProfile {
    engine_host_profile(SemVer::parse("0.1.0").unwrap(), HostSupport::default())
}

#[test]
fn advertised_features_are_exactly_the_activatable_extensions() {
    let registry: BTreeSet<&str> = SCENE_EXTENSION_DESCRIPTORS
        .iter()
        .map(|descriptor| descriptor.kind)
        .collect();
    let activatable: BTreeSet<&str> = ACTIVATABLE_EXTENSION_KINDS.into_iter().collect();
    // A new reviewed extension node must gain an activation path (and be listed) before any
    // host advertises its feature; an implemented one must not be left out.
    assert_eq!(activatable, registry);
    assert_eq!(
        engine_features(),
        BTreeSet::from([
            SCENE_FEATURE.to_owned(),
            "scene-event-horizon-v1".to_owned(),
            "scene-event-horizon-v2".to_owned(),
        ])
    );
    let profile = desktop_profile();
    assert_eq!(profile.features, engine_features());
    // Non-scene sources and codecs are host decisions; the engine profile claims none of them.
    assert!(profile.codecs.is_empty() && profile.capabilities.is_empty());
    assert!(!profile.package_font_supported && profile.builtin_fonts.is_empty());
}

#[test]
fn every_advertised_extension_really_activates_a_generator() {
    let v1 = activate_procedural_node(EVENT_HORIZON_V1.as_bytes(), "hole").unwrap();
    assert_eq!(
        v1.config,
        ProceduralNodeConfig::EventHorizon(EventHorizonConfig::default_preset())
    );
    assert_eq!(v1.seed, 7);
    let v2 = activate_procedural_node(LIBRARY_LOW_POWER.as_bytes(), "hole").unwrap();
    assert_eq!(
        v2.config,
        ProceduralNodeConfig::EventHorizonV2(EventHorizonV2Config::low_power())
    );
    assert_eq!((v2.node_id.as_str(), v2.seed), ("hole", 4128));
}

#[test]
fn scene_versions_follow_the_shared_validator() {
    let support = supported_scene_versions();
    assert_eq!(support.major, 1);
    assert!(support.max_minor >= 2, "{support:?}");
    // Every advertised minor version is accepted by the validator...
    for minor in 0..=support.max_minor {
        let document = format!(
            r##"{{"scene_version":"1.{minor}","seed":0,"nodes":[{{"id":"p","kind":"solid","params":{{"color":"#000000ff"}}}}],"edges":[],"output":"p","controls":[]}}"##
        );
        assert!(validate_scene(document.as_bytes()).is_ok(), "1.{minor}");
    }
    // ...and the next one is not.
    let next = format!(
        r##"{{"scene_version":"1.{}","seed":0,"nodes":[{{"id":"p","kind":"solid","params":{{"color":"#000000ff"}}}}],"edges":[],"output":"p","controls":[]}}"##,
        support.max_minor + 1
    );
    assert!(validate_scene(next.as_bytes()).is_err());
}

#[test]
fn the_library_event_horizon_package_is_live_on_this_engine() {
    let scene = validate_scene(LIBRARY_LOW_POWER.as_bytes()).unwrap();
    let manifest = library_manifest(&["scene-v1", "scene-event-horizon-v2"]);
    let facts = PackageFacts::from_manifest(&manifest, Some(&scene), &"ab".repeat(32));
    let report = evaluate_compatibility(&facts, &desktop_profile(), Trust::Unverified);
    assert_eq!(report.stored, StoredValidity::Valid);
    assert_eq!(report.activation, Activation::Live, "{:?}", report.reasons);
    assert!(report.can_apply());
}

#[test]
fn unknown_or_unimplemented_features_still_block() {
    let scene = validate_scene(LIBRARY_LOW_POWER.as_bytes()).unwrap();
    let manifest = library_manifest(&["scene-v1", "scene-event-horizon-v2", "future-feature-x"]);
    let facts = PackageFacts::from_manifest(&manifest, Some(&scene), &"ab".repeat(32));
    let report = evaluate_compatibility(&facts, &desktop_profile(), Trust::Unverified);
    assert_eq!(report.activation, Activation::Blocked);
    assert_eq!(
        report.reasons,
        [IncompatibilityReason::UnknownRequiredFeature {
            feature: "future-feature-x".to_owned()
        }]
    );

    // An older engine without the v2 extension refuses the node even if the manifest omitted
    // the feature: extension nodes imply it.
    let mut older = desktop_profile();
    older.features.remove("scene-event-horizon-v2");
    let manifest = library_manifest(&["scene-v1"]);
    let facts = PackageFacts::from_manifest(&manifest, Some(&scene), &"ab".repeat(32));
    let report = evaluate_compatibility(&facts, &older, Trust::Unverified);
    assert_eq!(report.activation, Activation::Blocked);
    assert!(
        report
            .reasons
            .contains(&IncompatibilityReason::UnknownRequiredFeature {
                feature: "scene-event-horizon-v2".to_owned()
            })
    );
}
