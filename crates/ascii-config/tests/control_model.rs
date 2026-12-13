//! CFG-004 / CFG-006 / CFG-009 evidence: the registry-driven typed control model
//! shows default/reset, bounds/unit, requested/effective provenance and explains
//! irrelevant or constrained controls without altering any request.

use ascii_config::{
    ConstraintReason, ConstraintRule, Constraints, ControlAvailability, ControlContext,
    ControlKind, ControlNote, EffectiveConstraint, EffectiveSettings, IrrelevantReason, Registry,
    ResetTarget, SettingKey, SettingLayers, SettingSource, SettingType, SettingValue,
    SourceRepresentation, build_control, build_controls, grid_font_descriptors, playback_scene,
    privacy_descriptors, resolve_settings, unit_for,
};

fn key(name: &str) -> SettingKey {
    SettingKey::new(name).expect("valid key")
}

fn registry() -> Registry {
    let mut descriptors = grid_font_descriptors().expect("grid/font descriptors");
    descriptors.extend(playback_scene::descriptors());
    descriptors.extend(privacy_descriptors());
    Registry::new(descriptors).expect("combined registry")
}

const RASTER: ControlContext = ControlContext {
    representation: SourceRepresentation::RasterToCharacter,
};

fn resolve(layers: &SettingLayers, constraints: &Constraints) -> EffectiveSettings {
    resolve_settings(&registry(), layers, constraints).expect("resolves")
}

fn control(
    layers: &SettingLayers,
    constraints: &Constraints,
    context: ControlContext,
    name: &str,
) -> ascii_config::SettingControl {
    let effective = resolve(layers, constraints);
    build_control(&registry(), layers, &effective, context, &key(name)).expect("control")
}

#[test]
fn every_owned_key_gets_a_control_matching_its_descriptor_exactly() {
    let registry = registry();
    let layers = SettingLayers::default();
    let effective = resolve(&layers, &Constraints::default());
    let controls = build_controls(&registry, &layers, &effective, RASTER);
    assert_eq!(controls.len(), 15 + 12 + 10);
    for control in &controls {
        let descriptor = registry.get(&control.key).expect("registered");
        let expected = match descriptor.value_type() {
            SettingType::Boolean => ControlKind::Toggle,
            SettingType::Integer { min, max } => ControlKind::Integer {
                min: *min,
                max: *max,
            },
            SettingType::Number { min, max } => ControlKind::Number {
                min: *min,
                max: *max,
            },
            SettingType::String { max_chars } => ControlKind::Text {
                max_chars: *max_chars,
            },
            SettingType::Enum { values } => ControlKind::Choice {
                options: values.clone(),
            },
        };
        assert_eq!(control.kind, expected, "{}", control.key.as_str());
        assert_eq!(&control.default, descriptor.default());
        assert_eq!(control.requested, control.effective);
        assert!(control.is_default() && !control.overridden);
        assert_eq!(
            control.requested_source, None,
            "default supplies the request"
        );
        assert_eq!(control.reset, ResetTarget::NothingToReset);
        assert!(!control.can_reset());
        assert!(control.is_editable());
    }
}

#[test]
fn numeric_controls_declare_units_for_every_dimensional_key() {
    for name in [
        "grid.columns",
        "grid.rows",
        "grid.padding-cells",
        "grid.cell-aspect",
        "grid.anchor-x",
        "grid.anchor-y",
        "font.pixel-size",
        "font.letter-spacing",
        "font.line-spacing",
        "playback.fps",
        "playback.speed",
        "playback.loop-start-ms",
        "playback.loop-end-ms",
        "playback.loop-transition-ms",
        "scene.time-scale",
        "scene.max-particles",
        "scene.simulation-hz",
    ] {
        assert!(unit_for(name).is_some(), "{name} needs a unit");
    }
    assert_eq!(unit_for("font.pixel-size"), Some("px"));
    assert_eq!(unit_for("scene.seed"), None);
    assert_eq!(unit_for("grid.fit"), None);
}

#[test]
fn scope_drives_export_and_persistence_flags() {
    let none = SettingLayers::default();
    let c = Constraints::default();
    let grid = control(&none, &c, RASTER, "grid.columns");
    assert!(grid.package_exportable && grid.persisted_locally);
    let privacy = control(&none, &c, RASTER, "privacy.network-enabled");
    assert!(!privacy.package_exportable, "A scope never exports");
    assert!(privacy.persisted_locally);
    assert_eq!(
        control(&none, &c, RASTER, "privacy.pointer-observation")
            .capability
            .as_deref(),
        Some("pointer-position")
    );
}

#[test]
fn reset_reports_which_layer_it_would_expose() {
    let mut layers = SettingLayers::default();
    let k = key("grid.columns");
    let c = Constraints::default();

    // Override only: reset exposes the source-owned default.
    layers.set(
        SettingSource::Assignment,
        k.clone(),
        SettingValue::Integer(100),
    );
    let ctl = control(&layers, &c, RASTER, "grid.columns");
    assert_eq!(ctl.requested, SettingValue::Integer(100));
    assert_eq!(ctl.requested_source, Some(SettingSource::Assignment));
    assert_eq!(ctl.reset, ResetTarget::Default);
    assert!(ctl.can_reset() && !ctl.is_default());

    // Package suggestion beneath it: reset exposes the package value.
    layers.set(SettingSource::Package, k.clone(), SettingValue::Integer(64));
    assert_eq!(
        control(&layers, &c, RASTER, "grid.columns").reset,
        ResetTarget::Layer(SettingSource::Package)
    );

    // A session override on top exposes the assignment beneath it.
    layers.set(
        SettingSource::Session,
        k.clone(),
        SettingValue::Integer(200),
    );
    let ctl = control(&layers, &c, RASTER, "grid.columns");
    assert_eq!(ctl.requested_source, Some(SettingSource::Session));
    assert_eq!(ctl.reset, ResetTarget::Layer(SettingSource::Assignment));

    // A package-only suggestion is not a user override: nothing to reset.
    let mut only_package = SettingLayers::default();
    only_package.set(SettingSource::Package, k, SettingValue::Integer(64));
    let ctl = control(&only_package, &c, RASTER, "grid.columns");
    assert_eq!(ctl.requested_source, Some(SettingSource::Package));
    assert_eq!(ctl.reset, ResetTarget::NothingToReset);
}

#[test]
fn application_scope_override_resets_to_default() {
    let mut layers = SettingLayers::default();
    layers.set(
        SettingSource::Application,
        key("privacy.network-enabled"),
        SettingValue::Boolean(true),
    );
    let ctl = control(
        &layers,
        &Constraints::default(),
        RASTER,
        "privacy.network-enabled",
    );
    assert_eq!(ctl.reset, ResetTarget::Default);
    assert_eq!(ctl.requested_source, Some(SettingSource::Application));
}

#[test]
fn policy_cap_shows_requested_and_effective_with_rule_and_keeps_the_request() {
    let mut layers = SettingLayers::default();
    layers.set(
        SettingSource::Assignment,
        key("scene.max-particles"),
        SettingValue::Integer(15000),
    );
    let mut constraints = Constraints::default();
    constraints.set_with_rule(
        key("scene.max-particles"),
        EffectiveConstraint::AtMost {
            value: SettingValue::Integer(4000),
            reason: ConstraintReason::PowerPolicy,
        },
        ConstraintRule::new("power.battery-saver", None).unwrap(),
    );
    let ctl = control(&layers, &constraints, RASTER, "scene.max-particles");
    assert_eq!(ctl.requested, SettingValue::Integer(15000));
    assert_eq!(ctl.effective, SettingValue::Integer(4000));
    assert!(ctl.overridden);
    assert_eq!(
        ctl.availability,
        ControlAvailability::Constrained {
            reason: ConstraintReason::PowerPolicy,
            rule: Some("power.battery-saver".into()),
            missing_capability: None,
        }
    );
    assert!(ctl.notes.contains(&ControlNote::PolicyMayLower));
    assert!(!ctl.is_editable());
    // The stored layer value was never modified.
    assert_eq!(layers_value(&layers, "scene.max-particles"), 15000);
}

fn layers_value(layers: &SettingLayers, name: &str) -> i64 {
    let effective = resolve(layers, &Constraints::default());
    match effective.get_str(name).unwrap().requested() {
        SettingValue::Integer(value) => *value,
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn unavailable_capability_names_the_missing_capability_and_keeps_the_consent_request() {
    let mut layers = SettingLayers::default();
    layers.set(
        SettingSource::Application,
        key("privacy.pointer-observation"),
        SettingValue::Boolean(true),
    );
    let mut constraints = Constraints::default();
    constraints.set_with_rule(
        key("privacy.pointer-observation"),
        EffectiveConstraint::Unavailable {
            fallback: SettingValue::Boolean(false),
            reason: ConstraintReason::CapabilityUnavailable,
        },
        ConstraintRule::new("host.no-pointer-observer", Some("pointer-position")).unwrap(),
    );
    let ctl = control(&layers, &constraints, RASTER, "privacy.pointer-observation");
    assert_eq!(ctl.requested, SettingValue::Boolean(true));
    assert_eq!(ctl.effective, SettingValue::Boolean(false));
    assert_eq!(
        ctl.availability,
        ControlAvailability::Constrained {
            reason: ConstraintReason::CapabilityUnavailable,
            rule: Some("host.no-pointer-observer".into()),
            missing_capability: Some("pointer-position".into()),
        }
    );
    assert!(ctl.notes.contains(&ControlNote::ConsentRequired {
        capability: Some("pointer-position".into())
    }));
}

#[test]
fn conversion_font_and_charset_controls_are_irrelevant_for_baked_and_procedural_sources() {
    let mut layers = SettingLayers::default();
    layers.set(
        SettingSource::Assignment,
        key("font.pixel-size"),
        SettingValue::Integer(24),
    );
    let c = Constraints::default();
    for (representation, reason) in [
        (
            SourceRepresentation::BakedVideo,
            IrrelevantReason::BakedVideoIsFixed,
        ),
        (
            SourceRepresentation::ProceduralDirect,
            IrrelevantReason::ProceduralSourceIsDirect,
        ),
    ] {
        let context = ControlContext { representation };
        for name in [
            "grid.columns",
            "grid.fit",
            "font.face",
            "font.pixel-size",
            "charset.mode",
            "charset.invert",
        ] {
            let ctl = control(&layers, &c, context, name);
            assert_eq!(
                ctl.availability,
                ControlAvailability::Irrelevant(reason),
                "{name}"
            );
            assert!(!ctl.is_editable());
        }
        // The request survives untouched and non-conversion controls stay editable.
        let font = control(&layers, &c, context, "font.pixel-size");
        assert_eq!(font.requested, SettingValue::Integer(24));
        assert_eq!(font.effective, SettingValue::Integer(24));
        assert!(control(&layers, &c, context, "playback.fps").is_editable());
        assert!(control(&layers, &c, context, "scene.seed").is_editable());
        assert!(!reason.explanation().is_empty());
    }
}

#[test]
fn domain_notes_state_sentinels_reserved_policy_and_distinct_unicode_labelling() {
    let c = Constraints::default();
    let none = SettingLayers::default();
    let notes = |layers: &SettingLayers, name: &str| control(layers, &c, RASTER, name).notes;

    assert!(matches!(
        notes(&none, "grid.rows")[..],
        [ControlNote::ZeroMeans(_)]
    ));
    assert!(matches!(
        notes(&none, "grid.cell-aspect")[..],
        [ControlNote::ZeroMeans(_)]
    ));
    assert!(
        notes(&none, "scene.time-scale")
            .iter()
            .any(|n| matches!(n, ControlNote::ZeroMeans(_)))
    );
    assert!(
        notes(&none, "playback.loop-end-ms")
            .contains(&ControlNote::CompanionBound("playback.loop-start-ms"))
    );
    assert!(notes(&none, "playback.fps").contains(&ControlNote::CeilingNotGuarantee));
    assert!(notes(&none, "privacy.crash-upload").contains(&ControlNote::ReservedNonFunctional));
    assert!(
        notes(&none, "charset.mode").is_empty(),
        "ascii is the plain default"
    );
    assert!(notes(&none, "grid.fit").is_empty());
    assert!(notes(&none, "privacy.diagnostics-detail").is_empty());

    let mut layers = SettingLayers::default();
    layers.set(
        SettingSource::Assignment,
        key("charset.mode"),
        SettingValue::text("braille"),
    );
    layers.set(
        SettingSource::Assignment,
        key("grid.fit"),
        SettingValue::text("stretch"),
    );
    layers.set(
        SettingSource::Application,
        key("privacy.diagnostics-detail"),
        SettingValue::text("explicit-full"),
    );
    assert!(notes(&layers, "charset.mode").contains(&ControlNote::UnicodeRepertoire));
    assert!(notes(&layers, "grid.fit").contains(&ControlNote::DistortsImage));
    assert!(
        notes(&layers, "privacy.diagnostics-detail")
            .contains(&ControlNote::FreshExportConfirmationRequired)
    );
}
