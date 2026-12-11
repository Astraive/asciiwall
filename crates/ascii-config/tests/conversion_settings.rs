use ascii_config::{
    ConstraintReason, Constraints, EffectiveConstraint, InvalidationClass, Registry, RegistryError,
    ResolveError, SemanticValidator, SettingDescriptor, SettingKey, SettingLayers, SettingPhase,
    SettingScope, SettingSource, SettingType, SettingValue, conversion_descriptors, parse_rgba8,
    resolve_settings,
};
#[test]
fn every_cfg005_default_and_domain_metadata_is_exact() {

    let registry = Registry::new(conversion_descriptors().unwrap()).unwrap();
    let defaults = [
        ("conversion.matcher", SettingValue::text("density")),
        ("conversion.sample", SettingValue::text("area")),
        ("conversion.brightness", SettingValue::Number(0.0)),
        ("conversion.contrast", SettingValue::Number(1.0)),
        ("conversion.gamma", SettingValue::Number(1.0)),
        ("conversion.saturation", SettingValue::Number(1.0)),
        ("conversion.edge-strength", SettingValue::Number(0.35)),
        ("conversion.tone-weight", SettingValue::Number(1.0)),
        ("conversion.shape-weight", SettingValue::Number(1.0)),
        ("conversion.candidate-count", SettingValue::Integer(12)),
        ("conversion.dither", SettingValue::text("none")),
        ("conversion.dither-strength", SettingValue::Number(0.25)),
        ("conversion.temporal-stability", SettingValue::Number(0.3)),
        ("conversion.cut-threshold", SettingValue::Number(0.35)),
        ("conversion.alpha", SettingValue::text("composite")),
        ("color.mode", SettingValue::text("monochrome")),
        ("color.foreground", SettingValue::text("#d7fbe8ff")),
        ("color.background", SettingValue::text("#07110bff")),
        ("color.secondary", SettingValue::text("#58aa80ff")),
        ("color.opacity", SettingValue::Number(1.0)),
        ("color.palette-dither", SettingValue::Boolean(false)),
    ];
    for (key, default) in defaults {
        let descriptor = registry.get_str(key).unwrap();
        assert_eq!(descriptor.default(), &default, "{key}");
        assert_eq!(descriptor.scope(), SettingScope::P, "{key}");
        assert_eq!(descriptor.phase(), SettingPhase::V1, "{key}");
        assert_eq!(descriptor.capability(), None, "{key}");
        assert_eq!(
            descriptor.invalidation(),
            if matches!(key, "color.foreground" | "color.background" | "color.secondary" | "color.opacity") {
                InvalidationClass::Uniform
            } else {
                InvalidationClass::Conversion
            },
            "{key}"
        );
    }
    for (key, values) in [
        ("conversion.matcher", &["density", "structural"][..]),
        ("conversion.sample", &["area", "bilinear"][..]),
        ("conversion.dither", &["none", "ordered", "error-diffusion"][..]),
        ("conversion.alpha", &["composite", "preserve"][..]),
        ("color.mode", &["monochrome", "source", "ansi16", "ansi256", "duotone"][..]),
    ] {
        let SettingType::Enum { values: declared } = registry.get_str(key).unwrap().value_type() else {
            panic!("{key} must be an enum");
        };
        assert_eq!(
            declared.iter().map(|value| value.as_ref()).collect::<Vec<_>>(),
            values,
            "{key}"
        );
    }
    for (key, min, max) in [
        ("conversion.brightness", -1.0, 1.0),
        ("conversion.contrast", 0.0, 4.0),
        ("conversion.gamma", 0.1, 5.0),
        ("conversion.saturation", 0.0, 3.0),
        ("conversion.edge-strength", 0.0, 2.0),
        ("conversion.tone-weight", 0.0, 4.0),
        ("conversion.shape-weight", 0.0, 4.0),
        ("conversion.dither-strength", 0.0, 1.0),
        ("conversion.temporal-stability", 0.0, 1.0),
        ("conversion.cut-threshold", 0.0, 1.0),
        ("color.opacity", 0.0, 1.0),
    ] {
        assert_eq!(
            registry.get_str(key).unwrap().value_type(),
            &SettingType::Number { min, max },
            "{key}"
        );
    }
    assert_eq!(
        registry.get_str("conversion.candidate-count").unwrap().value_type(),
        &SettingType::Integer { min: 1, max: 128 }
    );
    for key in ["color.foreground", "color.background", "color.secondary"] {
        assert_eq!(
            registry.get_str(key).unwrap().value_type(),
            &SettingType::String { max_chars: 9 }
        );
    }
    assert_eq!(
        registry.get_str("color.palette-dither").unwrap().value_type(),
        &SettingType::Boolean
    );
}

#[test]
fn declared_numeric_endpoints_and_rejections_resolve_as_declared() {
    let registry = Registry::new(conversion_descriptors().unwrap()).unwrap();
    for (key, min, max) in [
        ("conversion.brightness", -1.0, 1.0),
        ("conversion.contrast", 0.0, 4.0),
        ("conversion.gamma", 0.1, 5.0),
        ("conversion.saturation", 0.0, 3.0),
        ("conversion.edge-strength", 0.0, 2.0),
        ("conversion.tone-weight", 0.0, 4.0),
        ("conversion.shape-weight", 0.0, 4.0),
        ("conversion.dither-strength", 0.0, 1.0),
        ("conversion.temporal-stability", 0.0, 1.0),
        ("conversion.cut-threshold", 0.0, 1.0),
        ("color.opacity", 0.0, 1.0),
    ] {
        for endpoint in [min, max] {
            let mut layers = SettingLayers::default();
            layers.set(
                SettingSource::Package,
                SettingKey::new(key).unwrap(),
                SettingValue::Number(endpoint),
            );
            assert!(
                resolve_settings(&registry, &layers, &Constraints::default()).is_ok(),
                "{key} must include {endpoint}"
            );
        }
        for invalid in [min - f64::EPSILON * min.abs().max(1.0), max + f64::EPSILON * max.abs().max(1.0)] {
            let mut layers = SettingLayers::default();
            layers.set(
                SettingSource::Package,
                SettingKey::new(key).unwrap(),
                SettingValue::Number(invalid),
            );
            assert!(
                resolve_settings(&registry, &layers, &Constraints::default()).is_err(),
                "{key} must reject {invalid}"
            );
        }
    }
    for value in [1, 128] {
        let mut layers = SettingLayers::default();
        layers.set(
            SettingSource::Package,
            SettingKey::new("conversion.candidate-count").unwrap(),
            SettingValue::Integer(value),
        );
        assert!(resolve_settings(&registry, &layers, &Constraints::default()).is_ok());
    }
}

#[test]
fn every_color_requires_exact_rgba_in_requests_and_policy_fallbacks() {
    let registry = Registry::new(conversion_descriptors().unwrap()).unwrap();
    for name in ["color.foreground", "color.background", "color.secondary"] {
        let key = SettingKey::new(name).unwrap();
        let mut layers = SettingLayers::default();
        let valid = SettingValue::text("#A1b2C380");
        layers.set(SettingSource::Assignment, key.clone(), valid.clone());
        let settings = resolve_settings(&registry, &layers, &Constraints::default()).unwrap();
        assert_eq!(settings.get(&key).unwrap().effective(), &valid);
        assert_eq!(parse_rgba8("#A1b2C380").unwrap().alpha, 0x80);

        for malformed in ["#112233", "#1122338g", "#+1223380", "#é223380"] {
            let value = SettingValue::text(malformed);
            let mut constraints = Constraints::default();
            constraints.set(
                key.clone(),
                EffectiveConstraint::Unavailable {
                    fallback: value.clone(),
                    reason: ConstraintReason::CapabilityUnavailable,
                },
            );
            assert_eq!(
                resolve_settings(&registry, &layers, &constraints),
                Err(ResolveError::InvalidConstraint(key.clone())),
                "{name}: {malformed} cannot become an effective fallback",
            );

            layers.set(SettingSource::Package, key.clone(), value);
            let violation = Err(ResolveError::SemanticViolation {
                key: key.clone(),
                related: None,
            });
            assert_eq!(
                resolve_settings(&registry, &layers, &Constraints::default()),
                violation,
                "{name}: precedence cannot hide {malformed}",
            );
            layers.remove(SettingSource::Assignment, &key);
            assert_eq!(
                resolve_settings(&registry, &layers, &Constraints::default()),
                violation,
                "{name}: {malformed} cannot be the effective color",
            );
            layers.remove(SettingSource::Package, &key);
            layers.set(SettingSource::Assignment, key.clone(), valid.clone());
        }
    }
}

#[test]
fn zero_matcher_weights_fail_for_requested_and_effective_pairs() {
    let registry = Registry::new(conversion_descriptors().unwrap()).unwrap();
    let tone = SettingKey::new("conversion.tone-weight").unwrap();
    let shape = SettingKey::new("conversion.shape-weight").unwrap();
    let violation = Err(ResolveError::SemanticViolation {
        key: tone.clone(),
        related: Some(shape.clone()),
    });
    let mut layers = SettingLayers::default();
    layers.set(
        SettingSource::Package,
        tone.clone(),
        SettingValue::Number(0.0),
    );
    layers.set(
        SettingSource::Preset,
        shape.clone(),
        SettingValue::Number(0.0),
    );
    assert_eq!(
        resolve_settings(&registry, &layers, &Constraints::default()),
        violation,
    );

    let mut constraints = Constraints::default();
    constraints.set(
        tone.clone(),
        EffectiveConstraint::Unavailable {
            fallback: SettingValue::Number(1.0),
            reason: ConstraintReason::ResourceLimit,
        },
    );
    assert_eq!(resolve_settings(&registry, &layers, &constraints), violation);

    layers.remove(SettingSource::Preset, &shape);
    let settings = resolve_settings(&registry, &layers, &Constraints::default()).unwrap();
    assert_eq!(
        settings.get(&tone).unwrap().effective(),
        &SettingValue::Number(0.0),
    );
    assert_eq!(
        settings.get(&shape).unwrap().effective(),
        &SettingValue::Number(1.0),
    );

    constraints.remove(&tone);
    constraints.set(
        shape,
        EffectiveConstraint::AtMost {
            value: SettingValue::Number(0.0),
            reason: ConstraintReason::ResourceLimit,
        },
    );
    assert_eq!(resolve_settings(&registry, &layers, &constraints), violation);
}

#[test]
fn a_partial_registry_does_not_require_the_other_matcher_weight() {
    for name in ["conversion.tone-weight", "conversion.shape-weight"] {
        let registry = Registry::new(
            conversion_descriptors()
                .unwrap()
                .into_iter()
                .filter(|descriptor| descriptor.key().as_str() == name),
        )
        .unwrap();
        let key = SettingKey::new(name).unwrap();
        let zero = SettingValue::Number(0.0);
        let mut layers = SettingLayers::default();
        layers.set(SettingSource::Package, key.clone(), zero.clone());
        let settings = resolve_settings(&registry, &layers, &Constraints::default()).unwrap();
        assert_eq!(settings.get(&key).unwrap().effective(), &zero);
    }
}

#[test]
fn rgba_hooks_validate_defaults_without_requiring_other_descriptors() {
    let key = SettingKey::new("test.tint").unwrap();
    let descriptor = SettingDescriptor::new(
        key.clone(),
        SettingValue::text("#012345"),
        SettingType::String { max_chars: 9 },
        SettingScope::P,
        SettingPhase::V1,
        None,
        InvalidationClass::Uniform,
        SemanticValidator::Rgba8,
    )
    .unwrap();
    assert_eq!(
        Registry::new([descriptor]).unwrap_err(),
        RegistryError::InvalidDefaults(ResolveError::SemanticViolation {
            key,
            related: None,
        }),
    );
}

#[test]
fn portable_scope_accepts_per_assignment_overrides() {
    let registry = Registry::new(conversion_descriptors().unwrap()).unwrap();
    let mut layers = SettingLayers::default();
    layers.set(
        SettingSource::Assignment,
        SettingKey::new("conversion.alpha").unwrap(),
        SettingValue::text("preserve"),
    );
    let settings = resolve_settings(&registry, &layers, &Constraints::default()).unwrap();
    let alpha = settings.get_str("conversion.alpha").unwrap();
    assert_eq!(alpha.source(), Some(SettingSource::Assignment));
    assert_eq!(alpha.requested(), &SettingValue::text("preserve"));
}
