//! Read-only settings loading used by headless consumers.

use ascii_config::{
    ConfigError, DocumentError, MAX_CONFIG_BYTES, SettingKey, SettingValue, read_only_snapshot,
    standard_registry,
};

fn key(name: &str) -> SettingKey {
    SettingKey::new(name).unwrap()
}

#[test]
fn explicit_values_are_reported_separately_from_defaults() {
    let registry = standard_registry().unwrap();
    let document = b"schema_version = 2\nrevision = 7\n[settings]\n\"privacy.network-enabled\" = true\n\"conversion.matcher\" = \"structural\"\n";
    let snapshot = read_only_snapshot(&registry, document).unwrap();
    assert_eq!(snapshot.revision(), 7);
    assert_eq!(
        snapshot.overrides().get(&key("privacy.network-enabled")),
        Some(&SettingValue::Boolean(true))
    );
    assert_eq!(
        snapshot.overrides().get(&key("conversion.matcher")),
        Some(&SettingValue::Text("structural".into()))
    );
    // Defaults stay out of the explicit override map.
    assert!(snapshot.overrides().get(&key("color.mode")).is_none());
    assert!(snapshot.effective().get_str("color.mode").is_some());
}

#[test]
fn empty_document_has_no_overrides() {
    let registry = standard_registry().unwrap();
    let snapshot = read_only_snapshot(&registry, b"schema_version = 2\nrevision = 0\n").unwrap();
    assert!(snapshot.overrides().is_empty());
}

#[test]
fn older_schema_is_migrated_in_memory_only() {
    let registry = standard_registry().unwrap();
    let document =
        b"schema_version = 1\nrevision = 3\n[settings]\n\"privacy.network-enabled\" = false\n";
    let snapshot = read_only_snapshot(&registry, document).unwrap();
    assert_eq!(
        snapshot.overrides().get(&key("privacy.network-enabled")),
        Some(&SettingValue::Boolean(false))
    );
}

#[test]
fn future_schema_unknown_keys_bad_values_and_oversize_are_rejected() {
    let registry = standard_registry().unwrap();
    assert!(matches!(
        read_only_snapshot(&registry, b"schema_version = 999\nrevision = 1\n"),
        Err(ConfigError::ReadOnlyFutureSchema {
            schema_version: 999
        })
    ));
    assert!(
        read_only_snapshot(
            &registry,
            b"schema_version = 2\nrevision = 1\n[settings]\n\"nope.unknown\" = true\n"
        )
        .is_err()
    );
    assert!(
        read_only_snapshot(
            &registry,
            b"schema_version = 2\nrevision = 1\n[settings]\n\"conversion.matcher\" = \"bogus\"\n"
        )
        .is_err()
    );
    assert!(read_only_snapshot(&registry, b"not = [toml").is_err());
    let oversized = vec![b'#'; MAX_CONFIG_BYTES + 1];
    assert!(matches!(
        read_only_snapshot(&registry, &oversized),
        Err(ConfigError::Document(DocumentError::TooLarge { .. }))
    ));
}
