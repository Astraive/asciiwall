//! Portable interaction reaction requests (not observation consent or adapters).

use crate::{
    InvalidationClass, SemanticValidator, SettingDescriptor, SettingKey, SettingPhase,
    SettingScope, SettingType, SettingValue,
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
        descriptor(
            "interaction.pointer.mode",
            SettingValue::text("none"),
            Enum {
                values: ["none", "attract", "repel", "parallax", "reveal"]
                    .into_iter()
                    .map(Into::into)
                    .collect(),
            },
            "pointer-position",
            Runtime,
        ),
        descriptor(
            "interaction.pointer.radius-cells",
            SettingValue::Number(10.0),
            Number {
                min: 0.5,
                max: 100.0,
            },
            "pointer-position",
            Uniform,
        ),
        descriptor(
            "interaction.pointer.strength",
            SettingValue::Number(0.5),
            Number { min: 0.0, max: 5.0 },
            "pointer-position",
            Uniform,
        ),
        descriptor(
            "interaction.pointer.smoothing-ms",
            SettingValue::Integer(80),
            Integer { min: 0, max: 1000 },
            "pointer-position",
            Runtime,
        ),
        descriptor(
            "interaction.pointer.max-offset-cells",
            SettingValue::Number(4.0),
            Number {
                min: 0.0,
                max: 32.0,
            },
            "pointer-position",
            Uniform,
        ),
        descriptor(
            "interaction.click.mode",
            SettingValue::text("none"),
            Enum {
                values: ["none", "ripple", "burst", "reveal", "pulse"]
                    .into_iter()
                    .map(Into::into)
                    .collect(),
            },
            "pointer-buttons",
            Runtime,
        ),
        descriptor(
            "interaction.click.radius-cells",
            SettingValue::Number(15.0),
            Number {
                min: 1.0,
                max: 100.0,
            },
            "pointer-buttons",
            Uniform,
        ),
        descriptor(
            "interaction.click.duration-ms",
            SettingValue::Integer(700),
            Integer { min: 50, max: 5000 },
            "pointer-buttons",
            Runtime,
        ),
        descriptor(
            "interaction.click.strength",
            SettingValue::Number(0.6),
            Number { min: 0.0, max: 3.0 },
            "pointer-buttons",
            Uniform,
        ),
        descriptor(
            "interaction.click.max-active",
            SettingValue::Integer(8),
            Integer { min: 1, max: 64 },
            "pointer-buttons",
            Runtime,
        ),
        descriptor(
            "interaction.click.cooldown-ms",
            SettingValue::Integer(60),
            Integer { min: 0, max: 2000 },
            "pointer-buttons",
            Runtime,
        ),
        descriptor(
            "interaction.window.mode",
            SettingValue::text("none"),
            Enum {
                values: ["none", "avoid", "wake", "edge-glow"]
                    .into_iter()
                    .map(Into::into)
                    .collect(),
            },
            "window-rectangles",
            Runtime,
        ),
        descriptor(
            "interaction.window.margin-cells",
            SettingValue::Number(2.0),
            Number {
                min: 0.0,
                max: 32.0,
            },
            "window-rectangles",
            Uniform,
        ),
        descriptor(
            "interaction.window.strength",
            SettingValue::Number(0.5),
            Number { min: 0.0, max: 5.0 },
            "window-rectangles",
            Uniform,
        ),
        descriptor(
            "interaction.window.decay-ms",
            SettingValue::Integer(250),
            Integer { min: 0, max: 3000 },
            "window-rectangles",
            Runtime,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::descriptors;
    use crate::{
        ConstraintReason, Constraints, EffectiveConstraint, Registry, SettingKey, SettingLayers,
        SettingScope, SettingSource, SettingValue, resolve_settings,
    };

    fn package_resolution(
        registry: &Registry,
        name: &str,
        value: SettingValue,
    ) -> crate::EffectiveSettings {
        let key = SettingKey::new(name).unwrap();
        let mut layers = SettingLayers::default();
        layers.set(SettingSource::Package, key, value);
        resolve_settings(registry, &layers, &Constraints::default())
            .expect("valid package setting resolves")
    }

    fn assert_package_value(registry: &Registry, name: &str, value: SettingValue) {
        let expected = value.clone();
        let key = SettingKey::new(name).unwrap();
        let resolved = package_resolution(registry, name, value);
        let resolved = resolved.get(&key).unwrap();
        assert_eq!(resolved.requested(), &expected);
        assert_eq!(resolved.effective(), &expected);
        assert_eq!(resolved.source(), Some(SettingSource::Package));
        assert_eq!(resolved.constraint_reason(), None);
    }

    #[test]
    fn package_requests_resolve_and_capability_denial_preserves_pointer_click_and_window_requests()
    {
        let descriptors = descriptors();
        assert_eq!(descriptors.len(), 15);
        assert!(descriptors.iter().all(|d| d.scope() == SettingScope::P));
        let registry = Registry::new(descriptors).expect("unique, valid descriptors");

        for (name, requested) in [
            ("interaction.pointer.mode", "attract"),
            ("interaction.click.mode", "ripple"),
            ("interaction.window.mode", "avoid"),
        ] {
            let key = SettingKey::new(name).unwrap();
            let mut layers = SettingLayers::default();
            layers.set(
                SettingSource::Package,
                key.clone(),
                SettingValue::text(requested),
            );
            let mut constraints = Constraints::default();
            constraints.set(
                key.clone(),
                EffectiveConstraint::Unavailable {
                    fallback: SettingValue::text("none"),
                    reason: ConstraintReason::CapabilityUnavailable,
                },
            );
            let result = resolve_settings(&registry, &layers, &constraints)
                .expect("valid package request resolves");
            let resolved = result.get(&key).unwrap();
            assert_eq!(resolved.requested(), &SettingValue::text(requested));
            assert_eq!(resolved.effective(), &SettingValue::text("none"));
            assert_eq!(resolved.source(), Some(SettingSource::Package));
            assert_eq!(
                resolved.constraint_reason(),
                Some(ConstraintReason::CapabilityUnavailable)
            );
        }
    }

    #[test]
    fn registry_resolution_accepts_numeric_boundaries_and_rejects_invalid_types_and_ranges() {
        let registry = Registry::new(descriptors()).expect("valid interaction registry");
        for (name, lower, upper, below, above, wrong_type) in [
            (
                "interaction.pointer.radius-cells",
                SettingValue::Number(0.5),
                SettingValue::Number(100.0),
                SettingValue::Number(0.49),
                SettingValue::Number(100.01),
                SettingValue::Integer(10),
            ),
            (
                "interaction.pointer.strength",
                SettingValue::Number(0.0),
                SettingValue::Number(5.0),
                SettingValue::Number(-0.01),
                SettingValue::Number(5.01),
                SettingValue::Integer(1),
            ),
            (
                "interaction.pointer.smoothing-ms",
                SettingValue::Integer(0),
                SettingValue::Integer(1000),
                SettingValue::Integer(-1),
                SettingValue::Integer(1001),
                SettingValue::Number(80.0),
            ),
            (
                "interaction.pointer.max-offset-cells",
                SettingValue::Number(0.0),
                SettingValue::Number(32.0),
                SettingValue::Number(-0.01),
                SettingValue::Number(32.01),
                SettingValue::Integer(4),
            ),
            (
                "interaction.click.radius-cells",
                SettingValue::Number(1.0),
                SettingValue::Number(100.0),
                SettingValue::Number(0.99),
                SettingValue::Number(100.01),
                SettingValue::Integer(15),
            ),
            (
                "interaction.click.duration-ms",
                SettingValue::Integer(50),
                SettingValue::Integer(5000),
                SettingValue::Integer(49),
                SettingValue::Integer(5001),
                SettingValue::Number(700.0),
            ),
            (
                "interaction.click.strength",
                SettingValue::Number(0.0),
                SettingValue::Number(3.0),
                SettingValue::Number(-0.01),
                SettingValue::Number(3.01),
                SettingValue::Integer(1),
            ),
            (
                "interaction.click.max-active",
                SettingValue::Integer(1),
                SettingValue::Integer(64),
                SettingValue::Integer(0),
                SettingValue::Integer(65),
                SettingValue::Number(8.0),
            ),
            (
                "interaction.click.cooldown-ms",
                SettingValue::Integer(0),
                SettingValue::Integer(2000),
                SettingValue::Integer(-1),
                SettingValue::Integer(2001),
                SettingValue::Number(60.0),
            ),
            (
                "interaction.window.margin-cells",
                SettingValue::Number(0.0),
                SettingValue::Number(32.0),
                SettingValue::Number(-0.01),
                SettingValue::Number(32.01),
                SettingValue::Integer(2),
            ),
            (
                "interaction.window.strength",
                SettingValue::Number(0.0),
                SettingValue::Number(5.0),
                SettingValue::Number(-0.01),
                SettingValue::Number(5.01),
                SettingValue::Integer(1),
            ),
            (
                "interaction.window.decay-ms",
                SettingValue::Integer(0),
                SettingValue::Integer(3000),
                SettingValue::Integer(-1),
                SettingValue::Integer(3001),
                SettingValue::Number(250.0),
            ),
        ] {
            assert_package_value(&registry, name, lower);
            assert_package_value(&registry, name, upper);
            let mut layers = SettingLayers::default();
            let key = SettingKey::new(name).unwrap();
            for invalid in [below, above, wrong_type] {
                layers.set(SettingSource::Package, key.clone(), invalid);
                assert!(
                    resolve_settings(&registry, &layers, &Constraints::default()).is_err(),
                    "{name} accepted an invalid package value"
                );
                layers.remove(SettingSource::Package, &key);
            }
        }
    }

    #[test]
    fn enum_requests_are_validated_by_registry_resolution() {
        let registry = Registry::new(descriptors()).expect("valid interaction registry");
        for (name, values, invalid) in [
            (
                "interaction.pointer.mode",
                &["none", "attract", "repel", "parallax", "reveal"][..],
                "hover",
            ),
            (
                "interaction.click.mode",
                &["none", "ripple", "burst", "reveal", "pulse"][..],
                "double-click",
            ),
            (
                "interaction.window.mode",
                &["none", "avoid", "wake", "edge-glow"][..],
                "enumerate",
            ),
        ] {
            for valid in values {
                assert_package_value(&registry, name, SettingValue::text(valid));
            }
            let mut layers = SettingLayers::default();
            layers.set(
                SettingSource::Package,
                SettingKey::new(name).unwrap(),
                SettingValue::text(invalid),
            );
            assert!(resolve_settings(&registry, &layers, &Constraints::default()).is_err());
        }
    }
}
