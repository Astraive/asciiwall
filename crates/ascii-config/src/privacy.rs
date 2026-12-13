use crate::model::{
    InvalidationClass, SemanticValidator, SettingDescriptor, SettingFallback, SettingKey,
    SettingPhase, SettingScope, SettingType, SettingValue,
};

/// The ten source-owned privacy descriptors for CFG-009.
///
/// This set is intentionally separate from the foundation registry: consumers
/// combine it with descriptors from the other domain owners when constructing
/// the authoritative registry.
#[must_use]
pub fn privacy_descriptors() -> [SettingDescriptor; 10] {
    [
        boolean_descriptor(
            "privacy.pointer-observation",
            Some("pointer-position"),
            InvalidationClass::Observer,
            SemanticValidator::UnavailableFallback(SettingFallback::Boolean(false)),
        ),
        boolean_descriptor(
            "privacy.button-observation",
            Some("pointer-buttons"),
            InvalidationClass::Observer,
            SemanticValidator::UnavailableFallback(SettingFallback::Boolean(false)),
        ),
        boolean_descriptor(
            "privacy.window-observation",
            Some("window-state"),
            InvalidationClass::Observer,
            SemanticValidator::UnavailableFallback(SettingFallback::Boolean(false)),
        ),
        enum_descriptor(
            "privacy.interaction-scope",
            "desktop-only",
            &["desktop-only", "global-observed"],
            Some("pointer-position"),
            InvalidationClass::Observer,
            SemanticValidator::UnavailableFallback(SettingFallback::Text("desktop-only".into())),
        ),
        boolean_descriptor(
            "privacy.observe-right-click",
            Some("pointer-buttons"),
            InvalidationClass::Observer,
            SemanticValidator::UnavailableFallback(SettingFallback::Boolean(false)),
        ),
        boolean_descriptor(
            "privacy.observe-middle-click",
            Some("pointer-buttons"),
            InvalidationClass::Observer,
            SemanticValidator::UnavailableFallback(SettingFallback::Boolean(false)),
        ),
        boolean_descriptor(
            "privacy.observe-wheel",
            Some("pointer-buttons"),
            InvalidationClass::Observer,
            SemanticValidator::UnavailableFallback(SettingFallback::Boolean(false)),
        ),
        boolean_descriptor(
            "privacy.network-enabled",
            None,
            InvalidationClass::Controller,
            SemanticValidator::None,
        ),
        enum_descriptor(
            "privacy.diagnostics-detail",
            "redacted",
            &["minimal", "redacted", "explicit-full"],
            None,
            InvalidationClass::Controller,
            SemanticValidator::None,
        ),
        boolean_descriptor(
            "privacy.crash-upload",
            None,
            InvalidationClass::Controller,
            SemanticValidator::MustBeFalse,
        ),
    ]
}

fn boolean_descriptor(
    name: &str,
    capability: Option<&str>,
    invalidation: InvalidationClass,
    semantic_validator: SemanticValidator,
) -> SettingDescriptor {
    descriptor(
        name,
        SettingValue::Boolean(false),
        SettingType::Boolean,
        capability,
        invalidation,
        semantic_validator,
    )
}

fn enum_descriptor(
    name: &str,
    default: &str,
    values: &[&str],
    capability: Option<&str>,
    invalidation: InvalidationClass,
    semantic_validator: SemanticValidator,
) -> SettingDescriptor {
    descriptor(
        name,
        SettingValue::text(default),
        SettingType::Enum {
            values: values.iter().map(|value| (*value).into()).collect(),
        },
        capability,
        invalidation,
        semantic_validator,
    )
}

fn descriptor(
    name: &str,
    default: SettingValue,
    value_type: SettingType,
    capability: Option<&str>,
    invalidation: InvalidationClass,
    semantic_validator: SemanticValidator,
) -> SettingDescriptor {
    SettingDescriptor::new(
        SettingKey::new(name).expect("CFG-009 declares valid static setting keys"),
        default,
        value_type,
        SettingScope::A,
        SettingPhase::V1,
        capability,
        invalidation,
        semantic_validator,
    )
    .expect("CFG-009 privacy descriptor metadata is valid")
}
