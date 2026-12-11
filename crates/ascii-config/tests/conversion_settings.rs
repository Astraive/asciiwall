use ascii_config::{
    Constraints, Registry, SettingKey, SettingLayers, SettingSource, SettingValue,
    conversion_descriptors, parse_rgba8, resolve_settings, validate_conversion_semantics,
};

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
fn portable_scope_does_not_admit_settings_from_assignment_layer() {
    let registry = Registry::new(conversion_descriptors().unwrap()).unwrap();
    let mut layers = SettingLayers::default();
    layers.set(
        SettingSource::Assignment,
        SettingKey::new("conversion.alpha").unwrap(),
        SettingValue::text("preserve"),
    );
    assert!(resolve_settings(&registry, &layers, &Constraints::default()).is_err());
}
