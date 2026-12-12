//! Source-owned descriptors and effective policy for CFG-007 effects and transitions.

use std::sync::Arc;

use crate::{
    ConstraintReason, Constraints, DescriptorError, EffectiveConstraint, InvalidationClass,
    SemanticValidator, SettingDescriptor, SettingKey, SettingPhase, SettingScope, SettingType,
    SettingValue,
};

/// Returns CFG-007's 17 exact portable visual descriptors.
pub fn descriptors() -> Result<Vec<SettingDescriptor>, DescriptorError> {
    let mut descriptors = Vec::with_capacity(17);
    add_boolean(
        &mut descriptors,
        "effects.glitch.enabled",
        false,
        InvalidationClass::Runtime,
    )?;
    add_number(
        &mut descriptors,
        "effects.glitch.strength",
        0.1,
        0.0,
        1.0,
        InvalidationClass::Uniform,
    )?;
    add_integer(
        &mut descriptors,
        "effects.glitch.interval-ms",
        3000,
        100,
        60_000,
        InvalidationClass::Runtime,
    )?;
    add_boolean(
        &mut descriptors,
        "effects.scanlines.enabled",
        false,
        InvalidationClass::Uniform,
    )?;
    add_number(
        &mut descriptors,
        "effects.scanlines.strength",
        0.1,
        0.0,
        0.5,
        InvalidationClass::Uniform,
    )?;
    add_boolean(
        &mut descriptors,
        "effects.bloom.enabled",
        false,
        InvalidationClass::Runtime,
    )?;
    add_number(
        &mut descriptors,
        "effects.bloom.strength",
        0.2,
        0.0,
        2.0,
        InvalidationClass::Uniform,
    )?;
    add_boolean(
        &mut descriptors,
        "effects.trails.enabled",
        false,
        InvalidationClass::Runtime,
    )?;
    add_number(
        &mut descriptors,
        "effects.trails.decay",
        0.8,
        0.0,
        0.99,
        InvalidationClass::Uniform,
    )?;
    add_number(
        &mut descriptors,
        "effects.vignette",
        0.0,
        0.0,
        1.0,
        InvalidationClass::Uniform,
    )?;
    add_number(
        &mut descriptors,
        "effects.noise",
        0.0,
        0.0,
        0.5,
        InvalidationClass::Uniform,
    )?;
    add_enum(&mut descriptors, "transition.in", "fade", &TRANSITIONS)?;
    add_enum(&mut descriptors, "transition.out", "fade", &TRANSITIONS)?;
    add_integer(
        &mut descriptors,
        "transition.duration-ms",
        350,
        0,
        5000,
        InvalidationClass::Runtime,
    )?;
    add_enum(
        &mut descriptors,
        "transition.easing",
        "ease-in-out",
        &["linear", "ease-in", "ease-out", "ease-in-out"],
    )?;
    add_enum(
        &mut descriptors,
        "transition.direction",
        "left-to-right",
        &[
            "left-to-right",
            "right-to-left",
            "top-to-bottom",
            "bottom-to-top",
        ],
    )?;
    add_boolean(
        &mut descriptors,
        "transition.on-resume",
        false,
        InvalidationClass::Runtime,
    )?;
    Ok(descriptors)
}

const TRANSITIONS: [&str; 7] = [
    "none", "fade", "dissolve", "scanline", "cascade", "radial", "glitch",
];

/// Builds resolver constraints for known presentation and accessibility policy.
///
/// The resolver preserves each requested value and reports the policy reason. The
/// caller remains responsible for supplying actual presenter support and user
/// accessibility policy; this function does not infer either from the host.
#[must_use]
pub fn policy_constraints(
    bloom_supported: bool,
    reduced_motion: bool,
    disable_flashes: bool,
) -> Constraints {
    let mut constraints = Constraints::default();
    if !bloom_supported {
        unavailable(
            &mut constraints,
            "effects.bloom.enabled",
            SettingValue::Boolean(false),
            ConstraintReason::CapabilityUnavailable,
        );
    }
    if reduced_motion {
        for key in ["transition.in", "transition.out"] {
            unavailable(
                &mut constraints,
                key,
                SettingValue::text("none"),
                ConstraintReason::AccessibilityPolicy,
            );
        }
        unavailable(
            &mut constraints,
            "transition.duration-ms",
            SettingValue::Integer(0),
            ConstraintReason::AccessibilityPolicy,
        );
        unavailable(
            &mut constraints,
            "effects.glitch.enabled",
            SettingValue::Boolean(false),
            ConstraintReason::AccessibilityPolicy,
        );
        unavailable(
            &mut constraints,
            "transition.on-resume",
            SettingValue::Boolean(false),
            ConstraintReason::AccessibilityPolicy,
        );
    } else if disable_flashes {
        unavailable(
            &mut constraints,
            "effects.glitch.enabled",
            SettingValue::Boolean(false),
            ConstraintReason::AccessibilityPolicy,
        );
        for key in ["transition.in", "transition.out"] {
            disallow_value(
                &mut constraints,
                key,
                SettingValue::text("glitch"),
                SettingValue::text("fade"),
                ConstraintReason::AccessibilityPolicy,
            );
        }
    }
    constraints
}

fn unavailable(
    constraints: &mut Constraints,
    key: &str,
    fallback: SettingValue,
    reason: ConstraintReason,
) {
    constraints.set(
        SettingKey::new(key).expect("static setting key"),
        EffectiveConstraint::Unavailable { fallback, reason },
    );
}
fn disallow_value(
    constraints: &mut Constraints,
    key: &str,
    value: SettingValue,
    fallback: SettingValue,
    reason: ConstraintReason,
) {
    constraints.set(
        SettingKey::new(key).expect("static setting key"),
        EffectiveConstraint::DisallowValue {
            value,
            fallback,
            reason,
        },
    );
}

fn add_boolean(
    descriptors: &mut Vec<SettingDescriptor>,
    key: &str,
    default: bool,
    invalidation: InvalidationClass,
) -> Result<(), DescriptorError> {
    descriptors.push(descriptor(
        key,
        SettingValue::Boolean(default),
        SettingType::Boolean,
        invalidation,
    )?);
    Ok(())
}

fn add_number(
    descriptors: &mut Vec<SettingDescriptor>,
    key: &str,
    default: f64,
    min: f64,
    max: f64,
    invalidation: InvalidationClass,
) -> Result<(), DescriptorError> {
    descriptors.push(descriptor(
        key,
        SettingValue::Number(default),
        SettingType::Number { min, max },
        invalidation,
    )?);
    Ok(())
}

fn add_integer(
    descriptors: &mut Vec<SettingDescriptor>,
    key: &str,
    default: i64,
    min: i64,
    max: i64,
    invalidation: InvalidationClass,
) -> Result<(), DescriptorError> {
    descriptors.push(descriptor(
        key,
        SettingValue::Integer(default),
        SettingType::Integer { min, max },
        invalidation,
    )?);
    Ok(())
}

fn add_enum(
    descriptors: &mut Vec<SettingDescriptor>,
    key: &str,
    default: &str,
    values: &[&str],
) -> Result<(), DescriptorError> {
    descriptors.push(descriptor(
        key,
        SettingValue::text(default),
        SettingType::Enum {
            values: values.iter().map(|value| Arc::from(*value)).collect(),
        },
        InvalidationClass::Runtime,
    )?);
    Ok(())
}

fn descriptor(
    key: &str,
    default: SettingValue,
    value_type: SettingType,
    invalidation: InvalidationClass,
) -> Result<SettingDescriptor, DescriptorError> {
    SettingDescriptor::new(
        SettingKey::new(key).expect("static setting key"),
        default,
        value_type,
        SettingScope::P,
        SettingPhase::V1,
        None,
        invalidation,
        SemanticValidator::None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Constraints, Registry, SettingLayers, SettingSource, resolve_settings};

    #[test]
    fn descriptors_match_source_owned_domain() {
        let descriptors = descriptors().unwrap();
        assert_eq!(descriptors.len(), 17);
        let registry = Registry::new(descriptors).unwrap();
        assert_eq!(registry.len(), 17);
        let expected = [
            ("effects.glitch.enabled", SettingValue::Boolean(false)),
            ("effects.glitch.strength", SettingValue::Number(0.1)),
            ("effects.glitch.interval-ms", SettingValue::Integer(3000)),
            ("effects.scanlines.enabled", SettingValue::Boolean(false)),
            ("effects.scanlines.strength", SettingValue::Number(0.1)),
            ("effects.bloom.enabled", SettingValue::Boolean(false)),
            ("effects.bloom.strength", SettingValue::Number(0.2)),
            ("effects.trails.enabled", SettingValue::Boolean(false)),
            ("effects.trails.decay", SettingValue::Number(0.8)),
            ("effects.vignette", SettingValue::Number(0.0)),
            ("effects.noise", SettingValue::Number(0.0)),
            ("transition.in", SettingValue::text("fade")),
            ("transition.out", SettingValue::text("fade")),
            ("transition.duration-ms", SettingValue::Integer(350)),
            ("transition.easing", SettingValue::text("ease-in-out")),
            ("transition.direction", SettingValue::text("left-to-right")),
            ("transition.on-resume", SettingValue::Boolean(false)),
        ];
        for (key, default) in expected {
            let descriptor = registry.get_str(key).unwrap();
            assert_eq!(descriptor.default(), &default, "{key}");
            assert_eq!(descriptor.scope(), SettingScope::P, "{key}");
            assert_eq!(descriptor.phase(), SettingPhase::V1, "{key}");
            assert!(descriptor.capability().is_none(), "{key}");
        }
        assert_eq!(
            registry
                .get_str("effects.trails.decay")
                .unwrap()
                .value_type(),
            &SettingType::Number {
                min: 0.0,
                max: 0.99
            }
        );
        assert_eq!(
            registry.get_str("transition.in").unwrap().value_type(),
            &SettingType::Enum {
                values: TRANSITIONS.iter().map(|value| Arc::from(*value)).collect()
            }
        );
    }

    #[test]
    fn accessibility_and_capability_constraints_preserve_requests() {
        let registry = Registry::new(descriptors().unwrap()).unwrap();
        let cases = [
            (
                "effects.bloom.enabled",
                SettingValue::Boolean(true),
                SettingValue::Boolean(false),
                ConstraintReason::CapabilityUnavailable,
            ),
            (
                "effects.glitch.enabled",
                SettingValue::Boolean(true),
                SettingValue::Boolean(false),
                ConstraintReason::AccessibilityPolicy,
            ),
            (
                "transition.in",
                SettingValue::text("cascade"),
                SettingValue::text("none"),
                ConstraintReason::AccessibilityPolicy,
            ),
            (
                "transition.out",
                SettingValue::text("radial"),
                SettingValue::text("none"),
                ConstraintReason::AccessibilityPolicy,
            ),
            (
                "transition.duration-ms",
                SettingValue::Integer(700),
                SettingValue::Integer(0),
                ConstraintReason::AccessibilityPolicy,
            ),
            (
                "transition.on-resume",
                SettingValue::Boolean(true),
                SettingValue::Boolean(false),
                ConstraintReason::AccessibilityPolicy,
            ),
        ];
        let mut layers = SettingLayers::default();
        for (key, requested, _, _) in &cases {
            layers.set(
                SettingSource::Package,
                SettingKey::new(key).unwrap(),
                requested.clone(),
            );
        }
        let constrained =
            resolve_settings(&registry, &layers, &policy_constraints(false, true, false)).unwrap();
        let unrestricted =
            resolve_settings(&registry, &layers, &policy_constraints(true, false, false)).unwrap();
        for (key, requested, effective, reason) in cases {
            let actual = constrained.get_str(key).unwrap();
            assert_eq!(actual.requested(), &requested, "{key}");
            assert_eq!(actual.effective(), &effective, "{key}");
            assert_eq!(actual.source(), Some(SettingSource::Package), "{key}");
            assert_eq!(actual.constraint_reason(), Some(reason), "{key}");
            let actual = unrestricted.get_str(key).unwrap();
            assert_eq!(actual.requested(), &requested, "{key}");
            assert_eq!(actual.effective(), &requested, "{key}");
            assert_eq!(actual.source(), Some(SettingSource::Package), "{key}");
            assert_eq!(actual.constraint_reason(), None, "{key}");
        }
    }

    #[test]
    fn descriptor_ranges_reject_decay_one_and_unknown_transition() {
        let registry = Registry::new(descriptors().unwrap()).unwrap();
        for (key, value) in [
            ("effects.trails.decay", SettingValue::Number(1.0)),
            ("transition.duration-ms", SettingValue::Integer(5001)),
            ("transition.in", SettingValue::text("surprise")),
        ] {
            let mut layers = SettingLayers::default();
            layers.set(SettingSource::Package, SettingKey::new(key).unwrap(), value);
            assert!(
                resolve_settings(&registry, &layers, &Constraints::default()).is_err(),
                "{key}"
            );
        }
    }

    #[test]
    fn numeric_endpoints_resolve_and_adjacent_out_of_range_values_reject() {
        let registry = Registry::new(descriptors().unwrap()).unwrap();
        let cases = [
            (
                "effects.glitch.strength",
                SettingValue::Number(0.0),
                SettingValue::Number(1.0),
                SettingValue::Number(-f64::EPSILON),
                SettingValue::Number(1.0 + f64::EPSILON),
            ),
            (
                "effects.glitch.interval-ms",
                SettingValue::Integer(100),
                SettingValue::Integer(60_000),
                SettingValue::Integer(99),
                SettingValue::Integer(60_001),
            ),
            (
                "effects.scanlines.strength",
                SettingValue::Number(0.0),
                SettingValue::Number(0.5),
                SettingValue::Number(-f64::EPSILON),
                SettingValue::Number(0.5 + f64::EPSILON),
            ),
            (
                "effects.bloom.strength",
                SettingValue::Number(0.0),
                SettingValue::Number(2.0),
                SettingValue::Number(-f64::EPSILON),
                SettingValue::Number(f64::from_bits(2.0_f64.to_bits() + 1)),
            ),
            (
                "effects.trails.decay",
                SettingValue::Number(0.0),
                SettingValue::Number(0.99),
                SettingValue::Number(-f64::EPSILON),
                SettingValue::Number(0.99 + f64::EPSILON),
            ),
            (
                "effects.vignette",
                SettingValue::Number(0.0),
                SettingValue::Number(1.0),
                SettingValue::Number(-f64::EPSILON),
                SettingValue::Number(1.0 + f64::EPSILON),
            ),
            (
                "effects.noise",
                SettingValue::Number(0.0),
                SettingValue::Number(0.5),
                SettingValue::Number(-f64::EPSILON),
                SettingValue::Number(0.5 + f64::EPSILON),
            ),
            (
                "transition.duration-ms",
                SettingValue::Integer(0),
                SettingValue::Integer(5000),
                SettingValue::Integer(-1),
                SettingValue::Integer(5001),
            ),
        ];
        for (key, minimum, maximum, below, above) in cases {
            assert_candidate(&registry, key, minimum, true);
            assert_candidate(&registry, key, maximum, true);
            assert_candidate(&registry, key, below, false);
            assert_candidate(&registry, key, above, false);
        }
    }

    #[test]
    fn every_transition_enum_alternative_resolves() {
        let registry = Registry::new(descriptors().unwrap()).unwrap();
        for key in ["transition.in", "transition.out"] {
            for value in [
                "none", "fade", "dissolve", "scanline", "cascade", "radial", "glitch",
            ] {
                assert_candidate(&registry, key, SettingValue::text(value), true);
            }
        }
        for value in ["linear", "ease-in", "ease-out", "ease-in-out"] {
            assert_candidate(
                &registry,
                "transition.easing",
                SettingValue::text(value),
                true,
            );
        }
        for value in [
            "left-to-right",
            "right-to-left",
            "top-to-bottom",
            "bottom-to-top",
        ] {
            assert_candidate(
                &registry,
                "transition.direction",
                SettingValue::text(value),
                true,
            );
        }
        for key in [
            "transition.in",
            "transition.out",
            "transition.easing",
            "transition.direction",
        ] {
            assert_candidate(&registry, key, SettingValue::text("invalid"), false);
        }
    }

    #[test]
    fn flash_policy_preserves_requests_and_suppresses_only_glitch_choices() {
        let registry = Registry::new(descriptors().unwrap()).unwrap();
        let mut layers = SettingLayers::default();
        layers.set(
            SettingSource::Package,
            SettingKey::new("effects.glitch.enabled").unwrap(),
            SettingValue::Boolean(true),
        );
        layers.set(
            SettingSource::Package,
            SettingKey::new("transition.in").unwrap(),
            SettingValue::text("glitch"),
        );
        layers.set(
            SettingSource::Package,
            SettingKey::new("transition.out").unwrap(),
            SettingValue::text("radial"),
        );
        let settings =
            resolve_settings(&registry, &layers, &policy_constraints(true, false, true)).unwrap();
        let glitch = settings.get_str("effects.glitch.enabled").unwrap();
        assert_eq!(glitch.requested(), &SettingValue::Boolean(true));
        assert_eq!(glitch.effective(), &SettingValue::Boolean(false));
        assert_eq!(glitch.source(), Some(SettingSource::Package));
        assert_eq!(
            glitch.constraint_reason(),
            Some(ConstraintReason::AccessibilityPolicy)
        );

        let transition_in = settings.get_str("transition.in").unwrap();
        assert_eq!(transition_in.requested(), &SettingValue::text("glitch"));
        assert_eq!(transition_in.effective(), &SettingValue::text("fade"));
        assert_eq!(transition_in.source(), Some(SettingSource::Package));
        assert_eq!(
            transition_in.constraint_reason(),
            Some(ConstraintReason::AccessibilityPolicy)
        );
        let transition_out = settings.get_str("transition.out").unwrap();
        assert_eq!(transition_out.requested(), &SettingValue::text("radial"));
        assert_eq!(transition_out.effective(), &SettingValue::text("radial"));
        assert_eq!(transition_out.source(), Some(SettingSource::Package));
        assert_eq!(transition_out.constraint_reason(), None);
    }

    fn assert_candidate(registry: &Registry, key: &str, value: SettingValue, valid: bool) {
        let mut layers = SettingLayers::default();
        layers.set(
            SettingSource::Package,
            SettingKey::new(key).unwrap(),
            value.clone(),
        );
        let result = resolve_settings(registry, &layers, &Constraints::default());
        if valid {
            let settings = result.unwrap();
            let actual = settings.get_str(key).unwrap();
            assert_eq!(actual.requested(), &value, "{key}");
            assert_eq!(actual.effective(), &value, "{key}");
            assert_eq!(actual.source(), Some(SettingSource::Package), "{key}");
            assert_eq!(actual.constraint_reason(), None, "{key}");
        } else {
            assert!(result.is_err(), "{key}: {value:?}");
        }
    }

    #[test]
    fn package_scope_is_allowed_but_application_scope_is_rejected() {
        let registry = Registry::new(descriptors().unwrap()).unwrap();
        let key = SettingKey::new("transition.duration-ms").unwrap();
        let mut package = SettingLayers::default();
        package.set(
            SettingSource::Package,
            key.clone(),
            SettingValue::Integer(0),
        );
        assert_eq!(
            resolve_settings(&registry, &package, &Constraints::default())
                .unwrap()
                .get(&key)
                .unwrap()
                .effective(),
            &SettingValue::Integer(0)
        );
        let mut application = SettingLayers::default();
        application.set(SettingSource::Application, key, SettingValue::Integer(0));
        assert!(resolve_settings(&registry, &application, &Constraints::default()).is_err());
    }
}
