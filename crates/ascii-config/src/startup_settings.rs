//! Startup, recovery and session-only diagnostics settings (CFG-014).
//!
//! Seven descriptors are application-policy (`A`) scope and three are
//! session (`S`) scope; none is eligible for portable package export. This
//! module supplies source-owned descriptors and one pure helper that derives a
//! [`RestorePolicy`] from effective recovery settings. It adds no autostart
//! registration, shell-readiness wait, crash-loop persistence, safe mode,
//! overlay, logging or UI.

use crate::model::{
    InvalidationClass, SemanticValidator, SettingDescriptor, SettingKey, SettingPhase,
    SettingScope, SettingType, SettingValue,
};
use crate::resolve::EffectiveSettings;
use crate::startup::RestorePolicy;

/// Source-owned `startup.*`, `recovery.*` and `diagnostics.*` descriptors for
/// CFG-014, ordered as in the settings reference.
#[must_use]
pub fn startup_recovery_diagnostics_descriptors() -> [SettingDescriptor; 10] {
    use InvalidationClass::{Controller, Runtime};
    use SettingScope::{A, S};
    [
        boolean("startup.autostart", false, A, Controller),
        boolean("startup.restore-last", true, A, Controller),
        integer("startup.delay-ms", 1500, 0, 15_000, A, Controller),
        boolean("startup.open-settings", false, A, Controller),
        integer("recovery.max-retries", 3, 0, 5, A, Controller),
        integer("recovery.window-seconds", 300, 30, 1800, A, Controller),
        boolean("recovery.static-fallback", true, A, Runtime),
        boolean("diagnostics.overlay", false, S, Runtime),
        descriptor(
            "diagnostics.log-level",
            SettingValue::text("warn"),
            SettingType::Enum {
                values: ["error", "warn", "info", "debug"]
                    .iter()
                    .map(|value| (*value).into())
                    .collect(),
            },
            S,
            Controller,
        ),
        boolean("diagnostics.record-metrics", false, S, Controller),
    ]
}

/// Builds the restore retry policy from the effective `recovery.max-retries`
/// and `recovery.window-seconds`. Returns `None` if the effective settings do
/// not contain the recovery descriptors.
#[must_use]
pub fn restore_policy(effective: &EffectiveSettings) -> Option<RestorePolicy> {
    let SettingValue::Integer(retries) = effective.get_str("recovery.max-retries")?.effective()
    else {
        return None;
    };
    let SettingValue::Integer(seconds) = effective.get_str("recovery.window-seconds")?.effective()
    else {
        return None;
    };
    let retries = u32::try_from(*retries).ok()?;
    let millis = u64::try_from(*seconds).ok()?.checked_mul(1000)?;
    RestorePolicy::new(retries, millis).ok()
}

fn boolean(
    name: &str,
    default: bool,
    scope: SettingScope,
    invalidation: InvalidationClass,
) -> SettingDescriptor {
    descriptor(
        name,
        SettingValue::Boolean(default),
        SettingType::Boolean,
        scope,
        invalidation,
    )
}

fn integer(
    name: &str,
    default: i64,
    min: i64,
    max: i64,
    scope: SettingScope,
    invalidation: InvalidationClass,
) -> SettingDescriptor {
    descriptor(
        name,
        SettingValue::Integer(default),
        SettingType::Integer { min, max },
        scope,
        invalidation,
    )
}

fn descriptor(
    name: &str,
    default: SettingValue,
    value_type: SettingType,
    scope: SettingScope,
    invalidation: InvalidationClass,
) -> SettingDescriptor {
    SettingDescriptor::new(
        SettingKey::new(name).expect("CFG-014 declares valid static setting keys"),
        default,
        value_type,
        scope,
        SettingPhase::V1,
        None,
        invalidation,
        SemanticValidator::None,
    )
    .expect("CFG-014 descriptor metadata is valid")
}
