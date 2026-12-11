//! Portable interaction reaction requests (not observation consent or adapters).

use crate::{
    InvalidationClass, SemanticValidator, SettingDescriptor, SettingKey, SettingPhase, SettingScope,
    SettingType, SettingValue,
};

fn descriptor(
    name: &str,
    default: SettingValue,
    value_type: SettingType,
    capability: &str,
    invalidation: InvalidationClass,
) -> SettingDescriptor {
    SettingDescriptor::new(
        SettingKey::new(name).expect("static interaction setting key"),
        default,
        value_type,
        SettingScope::P,
        SettingPhase::V1,
        Some(capability),
        invalidation,
        SemanticValidator::None,
    )
    .expect("valid interaction setting descriptor")
}

/// Returns the source-owned v1 descriptors for pointer, click, and window
/// reaction requests. Observation permissions remain independent application
/// policy and are deliberately absent from this portable domain.
#[must_use]
pub fn descriptors() -> [SettingDescriptor; 15] {
    use InvalidationClass::{Runtime, Uniform};
    use SettingType::{Enum, Integer, Number};
    [
        descriptor("interaction.pointer.mode", SettingValue::text("none"), Enum { values: ["none", "attract", "repel", "parallax", "reveal"].into_iter().map(Into::into).collect() }, "pointer-position", Runtime),
        descriptor("interaction.pointer.radius-cells", SettingValue::Number(10.0), Number { min: 0.5, max: 100.0 }, "pointer-position", Uniform),
        descriptor("interaction.pointer.strength", SettingValue::Number(0.5), Number { min: 0.0, max: 5.0 }, "pointer-position", Uniform),
        descriptor("interaction.pointer.smoothing-ms", SettingValue::Integer(80), Integer { min: 0, max: 1000 }, "pointer-position", Runtime),
        descriptor("interaction.pointer.max-offset-cells", SettingValue::Number(4.0), Number { min: 0.0, max: 32.0 }, "pointer-position", Uniform),
        descriptor("interaction.click.mode", SettingValue::text("none"), Enum { values: ["none", "ripple", "burst", "reveal", "pulse"].into_iter().map(Into::into).collect() }, "pointer-buttons", Runtime),
        descriptor("interaction.click.radius-cells", SettingValue::Number(15.0), Number { min: 1.0, max: 100.0 }, "pointer-buttons", Uniform),
        descriptor("interaction.click.duration-ms", SettingValue::Integer(700), Integer { min: 50, max: 5000 }, "pointer-buttons", Runtime),
        descriptor("interaction.click.strength", SettingValue::Number(0.6), Number { min: 0.0, max: 3.0 }, "pointer-buttons", Uniform),
        descriptor("interaction.click.max-active", SettingValue::Integer(8), Integer { min: 1, max: 64 }, "pointer-buttons", Runtime),
        descriptor("interaction.click.cooldown-ms", SettingValue::Integer(60), Integer { min: 0, max: 2000 }, "pointer-buttons", Runtime),
        descriptor("interaction.window.mode", SettingValue::text("none"), Enum { values: ["none", "avoid", "wake", "edge-glow"].into_iter().map(Into::into).collect() }, "window-rectangles", Runtime),
        descriptor("interaction.window.margin-cells", SettingValue::Number(2.0), Number { min: 0.0, max: 32.0 }, "window-rectangles", Uniform),
        descriptor("interaction.window.strength", SettingValue::Number(0.5), Number { min: 0.0, max: 5.0 }, "window-rectangles", Uniform),
        descriptor("interaction.window.decay-ms", SettingValue::Integer(250), Integer { min: 0, max: 3000 }, "window-rectangles", Runtime),
    ]
}

#[cfg(test)]
mod tests {
    use super::descriptors;
    use crate::{
        resolve_settings, Constraints, EffectiveConstraint, InvalidationClass, Registry,
        SettingKey, SettingLayers, SettingScope, SettingSource, SettingType, SettingValue,
        ConstraintReason,
    };

    #[test]
    fn interaction_descriptors_resolve_requests_without_granting_consent() {
        let descriptors = descriptors();
        assert_eq!(descriptors.len(), 15);
        assert!(descriptors.iter().all(|d| d.scope() == SettingScope::P && d.phase() == crate::SettingPhase::V1));
        let registry = Registry::new(descriptors.clone()).expect("unique, valid descriptors");
        for d in &descriptors {
            assert_eq!(registry.get(d.key()), Some(d));
        }
        let pointer_key = SettingKey::new("interaction.pointer.mode").unwrap();
        let mut layers = SettingLayers::default();
        layers.set(SettingSource::Package, pointer_key.clone(), SettingValue::text("attract"));
        let mut constraints = Constraints::default();
        constraints.set(pointer_key.clone(), EffectiveConstraint::Unavailable {
            fallback: SettingValue::text("none"),
            reason: ConstraintReason::CapabilityUnavailable,
        });
        let result = resolve_settings(&registry, &layers, &constraints).expect("valid package request");
        let resolved = result.get(&pointer_key).unwrap();
        assert_eq!(resolved.requested(), &SettingValue::text("attract"));
        assert_eq!(resolved.effective(), &SettingValue::text("none"));
        assert_eq!(resolved.source(), Some(SettingSource::Package));
        assert_eq!(resolved.constraint_reason(), Some(ConstraintReason::CapabilityUnavailable));
        assert_eq!(descriptors.iter().filter(|d| d.invalidation() == InvalidationClass::Observer).count(), 0);
    }

    #[test]
    fn interaction_metadata_matches_exact_registry_contract() {
        let expected = [
            ("interaction.pointer.mode", SettingValue::text("none"), SettingType::Enum { values: ["none", "attract", "repel", "parallax", "reveal"].into_iter().map(Into::into).collect() }, "pointer-position", InvalidationClass::Runtime),
            ("interaction.pointer.radius-cells", SettingValue::Number(10.0), SettingType::Number { min: 0.5, max: 100.0 }, "pointer-position", InvalidationClass::Uniform),
            ("interaction.pointer.strength", SettingValue::Number(0.5), SettingType::Number { min: 0.0, max: 5.0 }, "pointer-position", InvalidationClass::Uniform),
            ("interaction.pointer.smoothing-ms", SettingValue::Integer(80), SettingType::Integer { min: 0, max: 1000 }, "pointer-position", InvalidationClass::Runtime),
            ("interaction.pointer.max-offset-cells", SettingValue::Number(4.0), SettingType::Number { min: 0.0, max: 32.0 }, "pointer-position", InvalidationClass::Uniform),
            ("interaction.click.mode", SettingValue::text("none"), SettingType::Enum { values: ["none", "ripple", "burst", "reveal", "pulse"].into_iter().map(Into::into).collect() }, "pointer-buttons", InvalidationClass::Runtime),
            ("interaction.click.radius-cells", SettingValue::Number(15.0), SettingType::Number { min: 1.0, max: 100.0 }, "pointer-buttons", InvalidationClass::Uniform),
            ("interaction.click.duration-ms", SettingValue::Integer(700), SettingType::Integer { min: 50, max: 5000 }, "pointer-buttons", InvalidationClass::Runtime),
            ("interaction.click.strength", SettingValue::Number(0.6), SettingType::Number { min: 0.0, max: 3.0 }, "pointer-buttons", InvalidationClass::Uniform),
            ("interaction.click.max-active", SettingValue::Integer(8), SettingType::Integer { min: 1, max: 64 }, "pointer-buttons", InvalidationClass::Runtime),
            ("interaction.click.cooldown-ms", SettingValue::Integer(60), SettingType::Integer { min: 0, max: 2000 }, "pointer-buttons", InvalidationClass::Runtime),
            ("interaction.window.mode", SettingValue::text("none"), SettingType::Enum { values: ["none", "avoid", "wake", "edge-glow"].into_iter().map(Into::into).collect() }, "window-rectangles", InvalidationClass::Runtime),
            ("interaction.window.margin-cells", SettingValue::Number(2.0), SettingType::Number { min: 0.0, max: 32.0 }, "window-rectangles", InvalidationClass::Uniform),
            ("interaction.window.strength", SettingValue::Number(0.5), SettingType::Number { min: 0.0, max: 5.0 }, "window-rectangles", InvalidationClass::Uniform),
            ("interaction.window.decay-ms", SettingValue::Integer(250), SettingType::Integer { min: 0, max: 3000 }, "window-rectangles", InvalidationClass::Runtime),
        ];
        let actual = descriptors();
        for ((name, default, kind, capability, invalidation), got) in expected.iter().zip(&actual) {
            assert_eq!(got.key().to_string(), *name);
            assert_eq!(got.default(), default);
            assert_eq!(got.value_type(), kind);
            assert_eq!(got.capability(), Some(*capability));
            assert_eq!(got.invalidation(), *invalidation);
        }
    }
}
