//! Local storage, cache and library policy settings (CFG-013).
//!
//! All thirteen descriptors are application-policy (`A`) scope: they are never
//! eligible for portable package export or suggestion. This module supplies
//! source-owned descriptors only; it adds no cache, watcher, log rotation,
//! catalog or download behavior and no UI.

use crate::model::{
    InvalidationClass, SemanticValidator, SettingDescriptor, SettingKey, SettingPhase,
    SettingScope, SettingType, SettingValue,
};

/// Source-owned `storage.*` and `library.*` descriptors for CFG-013, ordered as
/// in the settings reference. Consumers combine them with the other domain
/// fragments.
#[must_use]
pub fn storage_library_descriptors() -> [SettingDescriptor; 13] {
    use InvalidationClass::{Controller, Ui};
    [
        boolean("storage.copy-imported-media", false, Controller),
        integer("storage.cache-budget-mib", 2048, 64, 32768),
        integer("storage.cache-max-age-days", 30, 1, 365),
        boolean("storage.keep-import-original", true, Controller),
        boolean("storage.watch-local-sources", false, Controller),
        integer("storage.watch-debounce-ms", 300, 50, 5000),
        integer("storage.log-retention-days", 7, 1, 30),
        integer("storage.log-budget-mib", 20, 1, 100),
        descriptor(
            "library.online-catalog",
            SettingValue::text("disabled"),
            SettingType::Enum {
                values: ["disabled", "manual"].map(Into::into).to_vec(),
            },
            Controller,
        ),
        boolean("library.show-incompatible", true, Ui),
        boolean("library.download-confirmation", true, Controller),
        boolean("library.retain-previous-version", true, Controller),
        boolean("library.apply-after-import", false, Controller),
    ]
}

fn boolean(name: &str, default: bool, invalidation: InvalidationClass) -> SettingDescriptor {
    descriptor(
        name,
        SettingValue::Boolean(default),
        SettingType::Boolean,
        invalidation,
    )
}

fn integer(name: &str, default: i64, min: i64, max: i64) -> SettingDescriptor {
    descriptor(
        name,
        SettingValue::Integer(default),
        SettingType::Integer { min, max },
        InvalidationClass::Controller,
    )
}

fn descriptor(
    name: &str,
    default: SettingValue,
    value_type: SettingType,
    invalidation: InvalidationClass,
) -> SettingDescriptor {
    SettingDescriptor::new(
        SettingKey::new(name).expect("CFG-013 declares valid static setting keys"),
        default,
        value_type,
        SettingScope::A,
        SettingPhase::V1,
        None,
        invalidation,
        SemanticValidator::None,
    )
    .expect("CFG-013 storage/library descriptor metadata is valid")
}
