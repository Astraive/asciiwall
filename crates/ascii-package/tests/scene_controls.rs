//! PKG-003 evidence: scene controls and settings are validated against the full
//! CFG portable registry, never against package-supplied metadata.

use std::collections::BTreeMap;

use ascii_config::{Registry, SettingValue};
use ascii_core::Budget;
use ascii_package::{
    Capability, Manifest, SceneFeedReason, SceneFeedState, SceneFeedStatus, SceneFeeds,
    ScenePolicy, SceneResourceInputs, SceneResourceLimits, SceneSemanticError, validate_scene,
    validate_scene_semantics,
};

const DOCUMENTED_MANIFEST: &str = include_str!("fixtures/manifest.json");
const SCENE: &str = include_str!("fixtures/scene.json");

/// The documentation manifest declares both capabilities its click-ripple node consumes
/// (`pointer-buttons` and `pointer-position`), so it validates exactly as published.
fn manifest() -> Manifest {
    let manifest: Manifest = serde_json::from_str(DOCUMENTED_MANIFEST).unwrap();
    assert!(
        manifest
            .capabilities
            .optional
            .contains(&Capability::PointerPosition)
    );
    manifest
}

fn registry() -> Registry {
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
    Registry::new(all).unwrap()
}

fn inputs() -> SceneResourceInputs {
    SceneResourceInputs {
        columns: 80,
        rows: 24,
        sources: BTreeMap::new(),
        limits: SceneResourceLimits {
            core: Budget::new(u64::MAX, u64::MAX, u64::MAX),
            max_particles: 100_000,
            max_decoders: 4,
            max_aggregate_memory_bytes: u64::MAX,
        },
    }
}

fn feeds() -> SceneFeeds {
    let supported = SceneFeedStatus {
        state: SceneFeedState::Supported,
        usable: true,
        reason: SceneFeedReason::new("supported").unwrap(),
    };
    SceneFeeds {
        capabilities: [
            (Capability::PointerPosition, supported.clone()),
            (Capability::PointerButtons, supported),
        ]
        .into_iter()
        .collect(),
    }
}

fn run(scene_text: &str) -> Result<ascii_package::SceneValidationPlan, SceneSemanticError> {
    let scene = validate_scene(scene_text.as_bytes()).expect("schema-valid scene");
    let manifest = manifest();
    validate_scene_semantics(
        &scene,
        &manifest,
        &registry(),
        &inputs(),
        1_000,
        feeds(),
        ScenePolicy::default(),
    )
}

#[test]
fn documentation_fixtures_pass_end_to_end_against_the_full_cfg_registry() {
    let plan = run(SCENE).expect("fixture scene and manifest validate");
    assert_eq!(plan.seed, 42);
    assert_eq!(plan.topological_order, ["rain", "ripple"]);
    // Missing manifest settings resolve to registry defaults; none are invented here.
    let manifest = manifest();
    for (key, value) in &plan.effective_settings {
        match manifest.settings.get(key) {
            Some(explicit) => assert_eq!(value, explicit, "{key}"),
            None => {
                let descriptor = registry().get_str(key).unwrap().default().clone();
                let expected = match descriptor {
                    SettingValue::Boolean(v) => serde_json::json!(v),
                    SettingValue::Integer(v) => serde_json::json!(v),
                    SettingValue::Number(v) => serde_json::json!(v),
                    SettingValue::Text(v) => serde_json::json!(v.as_ref()),
                };
                assert_eq!(value, &expected, "{key}");
            }
        }
    }
    assert!(plan.effective_settings.contains_key("playback.fps"));
    assert!(
        !plan
            .effective_settings
            .keys()
            .any(|k| k.starts_with("privacy."))
    );
}

#[test]
fn control_labels_cannot_imply_permissions_and_ids_are_unique() {
    for label in [
        "Grant access",
        "Sensor Permission",
        "CONSENT toggle",
        "Authorize it",
    ] {
        let scene = SCENE.replace("Frame rate", label);
        let error = run(&scene).unwrap_err();
        assert!(
            matches!(
                error,
                SceneSemanticError::InvalidControl { ref location, .. } if location == "$.controls[0]"
            ),
            "{label}: {error:?}"
        );
    }
    let duplicate = SCENE.replace(
        "\"controls\": [",
        "\"controls\": [{\"id\": \"frame-rate\", \"label\": \"Again\", \"setting\": \"playback.speed\"},",
    );
    let error = run(&duplicate).unwrap_err();
    assert!(matches!(
        error,
        SceneSemanticError::InvalidControl { ref location, reason }
            if location == "$.controls[1]" && reason == "control IDs must be unique"
    ));
}

#[test]
fn controls_can_never_bind_application_only_settings_or_callbacks() {
    // The closed scene schema rejects any non-portable setting key and any callback field
    // before semantic validation can run.
    for setting in [
        "privacy.network-enabled",
        "ui.theme",
        "storage.cache-limit-mb",
        "export.max-duration-s",
    ] {
        let scene = SCENE.replace("playback.fps", setting);
        let error = validate_scene(scene.as_bytes()).unwrap_err();
        assert_eq!(
            error.kind,
            ascii_package::ErrorKind::Structural,
            "{setting}"
        );
        assert!(
            error.location.contains("controls"),
            "{setting}: {}",
            error.location
        );
    }
    let callback = SCENE.replace(
        "\"setting\": \"playback.fps\"",
        "\"setting\": \"playback.fps\", \"on_change\": \"run()\"",
    );
    assert_eq!(
        validate_scene(callback.as_bytes()).unwrap_err().kind,
        ascii_package::ErrorKind::Structural
    );
}

#[test]
fn registry_drift_is_reported_instead_of_trusting_a_partial_registry() {
    let scene = validate_scene(SCENE.as_bytes()).unwrap();
    let manifest = manifest();
    let error = validate_scene_semantics(
        &scene,
        &manifest,
        &Registry::empty(),
        &inputs(),
        1_000,
        feeds(),
        ScenePolicy::default(),
    )
    .unwrap_err();
    assert!(
        matches!(error, SceneSemanticError::SettingsRegistry(_)),
        "{error:?}"
    );
}

#[test]
fn the_documented_manifest_without_pointer_position_is_rejected_for_the_inferred_capability() {
    let scene = validate_scene(SCENE.as_bytes()).unwrap();
    let mut documented: Manifest = serde_json::from_str(DOCUMENTED_MANIFEST).unwrap();
    documented
        .capabilities
        .optional
        .retain(|capability| *capability != Capability::PointerPosition);
    let error = validate_scene_semantics(
        &scene,
        &documented,
        &registry(),
        &inputs(),
        1_000,
        feeds(),
        ScenePolicy::default(),
    )
    .unwrap_err();
    assert!(matches!(
        error,
        SceneSemanticError::InvalidCapability {
            capability: Capability::PointerPosition,
            ..
        }
    ));
}
