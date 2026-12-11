use ascii_config::{
    Constraints, InvalidationClass, Registry, SettingKey, SettingLayers, SettingPhase,
    SettingScope, SettingSource, SettingType, SettingValue, conversion_descriptors, parse_rgba8,
    resolve_settings, validate_conversion_semantics,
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
fn public_conversion_descriptors_resolve_and_enforce_semantics() {
    let registry = Registry::new(conversion_descriptors().unwrap()).unwrap();
    assert_eq!(registry.len(), 21);

    let mut package = SettingLayers::default();
    package.set(
        SettingSource::Package,
        SettingKey::new("color.foreground").unwrap(),
        SettingValue::text("#11223380"),
    );
    let settings = resolve_settings(&registry, &package, &Constraints::default()).unwrap();
    validate_conversion_semantics(&settings).unwrap();
    assert_eq!(parse_rgba8("#11223380").unwrap().alpha, 0x80);

    package.set(
        SettingSource::Package,
        SettingKey::new("conversion.tone-weight").unwrap(),
        SettingValue::Number(0.0),
    );
    package.set(
        SettingSource::Package,
        SettingKey::new("conversion.shape-weight").unwrap(),
        SettingValue::Number(0.0),
    );
    let settings = resolve_settings(&registry, &package, &Constraints::default()).unwrap();
    assert!(validate_conversion_semantics(&settings).is_err());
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
