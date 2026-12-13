//! Local display assignment and diagnostic scaling settings (CFG-010).
//!
//! All six descriptors are local output-assignment (`O`) scope: they are never
//! eligible for portable package export. This module supplies source-owned
//! descriptors and one pure resolver helper; it adds no display topology
//! discovery, surface handling or UI.

use crate::model::{
    InvalidationClass, SemanticValidator, SettingDescriptor, SettingKey, SettingPhase,
    SettingScope, SettingType, SettingValue,
};
use crate::resolve::EffectiveSettings;

/// Source-owned `display.*` descriptors for CFG-010, ordered as in the
/// settings reference. Consumers combine them with the other domain fragments.
#[must_use]
pub fn display_descriptors() -> [SettingDescriptor; 6] {
    use InvalidationClass::{Runtime, Surface};
    [
        enum_descriptor(
            "display.assignment-mode",
            "independent",
            &["independent", "mirror", "span", "synchronized"],
            Surface,
        ),
        enum_descriptor(
            "display.on-disconnect",
            "park",
            &["park", "move-to-primary", "stop"],
            Surface,
        ),
        enum_descriptor(
            "display.missing-source",
            "keep-last",
            &["keep-last", "static-fallback", "stop"],
            Runtime,
        ),
        enum_descriptor("display.output-scale", "auto", &["auto", "manual"], Surface),
        descriptor(
            "display.manual-scale",
            SettingValue::Number(1.0),
            SettingType::Number { min: 0.5, max: 4.0 },
            Surface,
        ),
        descriptor(
            "display.safe-margin-px",
            SettingValue::Integer(0),
            SettingType::Integer { min: 0, max: 256 },
            Surface,
        ),
    ]
}

/// Diagnostic scale override: `Some(manual-scale)` only when
/// `display.output-scale` is effectively `manual`; `None` in `auto` mode, which
/// retains the stored manual value without applying it. Returns `None` if the
/// effective settings do not contain the display descriptors.
#[must_use]
pub fn effective_manual_scale(effective: &EffectiveSettings) -> Option<f64> {
    let mode = effective.get_str("display.output-scale")?;
    if mode.effective() != &SettingValue::text("manual") {
        return None;
    }
    match effective.get_str("display.manual-scale")?.effective() {
        SettingValue::Number(scale) => Some(*scale),
        _ => None,
    }
}

fn enum_descriptor(
    name: &str,
    default: &str,
    values: &[&str],
    invalidation: InvalidationClass,
) -> SettingDescriptor {
    descriptor(
        name,
        SettingValue::text(default),
        SettingType::Enum {
            values: values.iter().map(|value| (*value).into()).collect(),
        },
        invalidation,
    )
}

fn descriptor(
    name: &str,
    default: SettingValue,
    value_type: SettingType,
    invalidation: InvalidationClass,
) -> SettingDescriptor {
    SettingDescriptor::new(
        SettingKey::new(name).expect("CFG-010 declares valid static setting keys"),
        default,
        value_type,
        SettingScope::O,
        SettingPhase::V1,
        None,
        invalidation,
        SemanticValidator::None,
    )
    .expect("CFG-010 display descriptor metadata is valid")
}
