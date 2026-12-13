//! Source-owned descriptors and capability policy for CFG-011 performance, power
//! and visibility settings.
//!
//! Every key is application scope (`A`): it is local policy and is rejected from
//! portable package, preset and assignment layers by the shared resolver. Values
//! are requested limits, never frame-rate guarantees or exact pixel-occlusion
//! claims. The defaults below are the proposed registry values.

use std::sync::Arc;

use crate::{
    ConstraintReason, ConstraintRule, Constraints, DescriptorError, EffectiveConstraint,
    InvalidationClass, SemanticValidator, SettingDescriptor, SettingKey, SettingPhase,
    SettingScope, SettingType, SettingValue,
};

/// Number of CFG-011 keys (10 performance, 7 power, 8 visibility).
pub const POLICY_DESCRIPTOR_COUNT: usize = 25;

/// Returns CFG-011's 25 exact local-policy descriptors.
pub fn policy_descriptors() -> Result<Vec<SettingDescriptor>, DescriptorError> {
    use InvalidationClass::{Restart, Runtime, Scheduler, Surface};
    let mut d = Vec::with_capacity(POLICY_DESCRIPTOR_COUNT);
    let n = SemanticValidator::None;
    // Performance.
    d.push(entry(
        "performance.profile",
        text("balanced"),
        choices(&["quiet", "balanced", "performance", "battery", "custom"]),
        None,
        Runtime,
        n.clone(),
    )?);
    d.push(entry(
        "performance.auto-quality",
        SettingValue::Boolean(true),
        SettingType::Boolean,
        None,
        Runtime,
        n.clone(),
    )?);
    d.push(int(
        "performance.max-cells",
        65_536,
        1024,
        1_048_576,
        None,
        Runtime,
    )?);
    d.push(int(
        "performance.max-live-decoders",
        2,
        1,
        8,
        None,
        Runtime,
    )?);
    d.push(int(
        "performance.frame-queue-depth",
        3,
        2,
        3,
        None,
        Runtime,
    )?);
    d.push(int("performance.cpu-workers", 0, 0, 64, None, Restart)?);
    d.push(entry(
        "performance.cpu-fallback",
        text("static"),
        choices(&["disabled", "static", "limited-animation"]),
        None,
        Runtime,
        n.clone(),
    )?);
    d.push(entry(
        "performance.gpu-preference",
        text("power-saving"),
        choices(&["power-saving", "high-performance", "auto"]),
        None,
        Surface,
        n.clone(),
    )?);
    d.push(int(
        "performance.memory-budget-mib",
        512,
        128,
        4096,
        None,
        Runtime,
    )?);
    d.push(int(
        "performance.max-catchup-steps",
        4,
        1,
        8,
        None,
        Runtime,
    )?);
    // Power.
    let battery = Some("battery-state");
    d.push(entry(
        "power.on-battery",
        text("reduce"),
        choices(&["continue", "reduce", "static", "pause"]),
        battery,
        Runtime,
        n.clone(),
    )?);
    d.push(int("power.battery-fps", 10, 1, 30, battery, Scheduler)?);
    d.push(int(
        "power.low-battery-percent",
        20,
        5,
        50,
        battery,
        Runtime,
    )?);
    d.push(int(
        "power.low-battery-hysteresis",
        5,
        1,
        15,
        battery,
        Runtime,
    )?);
    d.push(entry(
        "power.pause-on-lock",
        SettingValue::Boolean(true),
        SettingType::Boolean,
        Some("lock-state"),
        Runtime,
        SemanticValidator::MustBeTrue,
    )?);
    d.push(entry(
        "power.pause-on-display-sleep",
        SettingValue::Boolean(true),
        SettingType::Boolean,
        None,
        Runtime,
        n.clone(),
    )?);
    d.push(entry(
        "power.resume-policy",
        text("revalidate"),
        choices(&["revalidate", "manual"]),
        None,
        Runtime,
        n.clone(),
    )?);
    // Visibility.
    d.push(entry(
        "visibility.pause-fullscreen",
        SettingValue::Boolean(true),
        SettingType::Boolean,
        Some("window-state"),
        Runtime,
        n.clone(),
    )?);
    d.push(entry(
        "visibility.pause-covered",
        SettingValue::Boolean(true),
        SettingType::Boolean,
        Some("window-rectangles"),
        Runtime,
        n.clone(),
    )?);
    let rectangles = Some("window-rectangles");
    d.push(entry(
        "visibility.covered-threshold",
        SettingValue::Number(0.98),
        SettingType::Number { min: 0.5, max: 1.0 },
        rectangles,
        Runtime,
        SemanticValidator::None,
    )?);
    d.push(entry(
        "visibility.resume-threshold",
        SettingValue::Number(0.9),
        SettingType::Number {
            min: 0.0,
            max: 0.99,
        },
        rectangles,
        Runtime,
        SemanticValidator::LessThan(static_key("visibility.covered-threshold")),
    )?);
    d.push(int(
        "visibility.pause-delay-ms",
        1000,
        0,
        10_000,
        rectangles,
        Runtime,
    )?);
    d.push(int(
        "visibility.resume-delay-ms",
        300,
        0,
        5000,
        rectangles,
        Runtime,
    )?);
    d.push(entry(
        "visibility.unknown-policy",
        text("continue-reduced"),
        choices(&["continue", "continue-reduced", "pause"]),
        None,
        Runtime,
        n.clone(),
    )?);
    d.push(entry(
        "visibility.global-app-rule",
        SettingValue::Boolean(false),
        SettingType::Boolean,
        Some("window-state"),
        Runtime,
        n,
    )?);
    debug_assert_eq!(d.len(), POLICY_DESCRIPTOR_COUNT);
    Ok(d)
}

/// Host capabilities known to the caller. A sensor that is absent is unknown,
/// never a zero-percent battery.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PolicyCapabilities {
    pub battery_state: bool,
    pub lock_state: bool,
    pub window_state: bool,
    pub window_rectangles: bool,
}

impl PolicyCapabilities {
    /// Every capability is available.
    #[must_use]
    pub const fn all() -> Self {
        Self {
            battery_state: true,
            lock_state: true,
            window_state: true,
            window_rectangles: true,
        }
    }
}

/// Builds resolver constraints for missing power and visibility capabilities.
///
/// Requests are retained; each affected control reports the missing capability
/// and an inert effective fallback (no battery policy, locked-state pause kept
/// on, no fullscreen or coverage pausing). Thresholds and delays keep their
/// proposed defaults so the paired-threshold rule stays satisfiable.
#[must_use]
pub fn policy_constraints(capabilities: PolicyCapabilities) -> Constraints {
    let mut constraints = Constraints::default();
    let groups: [CapabilityGroup<'_>; 4] = [
        (
            capabilities.battery_state,
            "battery-state",
            &[
                ("power.on-battery", SettingValue::Text("continue".into())),
                ("power.battery-fps", SettingValue::Integer(10)),
                ("power.low-battery-percent", SettingValue::Integer(20)),
                ("power.low-battery-hysteresis", SettingValue::Integer(5)),
            ],
        ),
        (
            capabilities.lock_state,
            "lock-state",
            &[("power.pause-on-lock", SettingValue::Boolean(true))],
        ),
        (
            capabilities.window_state,
            "window-state",
            &[
                ("visibility.pause-fullscreen", SettingValue::Boolean(false)),
                ("visibility.global-app-rule", SettingValue::Boolean(false)),
            ],
        ),
        (
            capabilities.window_rectangles,
            "window-rectangles",
            &[
                ("visibility.pause-covered", SettingValue::Boolean(false)),
                ("visibility.covered-threshold", SettingValue::Number(0.98)),
                ("visibility.resume-threshold", SettingValue::Number(0.9)),
                ("visibility.pause-delay-ms", SettingValue::Integer(1000)),
                ("visibility.resume-delay-ms", SettingValue::Integer(300)),
            ],
        ),
    ];
    for (available, capability, entries) in groups {
        if available {
            continue;
        }
        for (name, fallback) in entries {
            let rule = ConstraintRule::new(&format!("cfg-011.{capability}"), Some(capability))
                .expect("static rule identifiers are valid");
            constraints.set_with_rule(
                static_key(name),
                EffectiveConstraint::Unavailable {
                    fallback: fallback.clone(),
                    reason: ConstraintReason::CapabilityUnavailable,
                },
                rule,
            );
        }
    }
    constraints
}

type CapabilityGroup<'a> = (bool, &'a str, &'a [(&'a str, SettingValue)]);

fn static_key(name: &str) -> SettingKey {
    SettingKey::new(name).expect("static setting key")
}

fn text(value: &str) -> SettingValue {
    SettingValue::text(value)
}

fn choices(values: &[&str]) -> SettingType {
    SettingType::Enum {
        values: values.iter().map(|value| Arc::from(*value)).collect(),
    }
}

fn int(
    key: &str,
    default: i64,
    min: i64,
    max: i64,
    capability: Option<&str>,
    invalidation: InvalidationClass,
) -> Result<SettingDescriptor, DescriptorError> {
    entry(
        key,
        SettingValue::Integer(default),
        SettingType::Integer { min, max },
        capability,
        invalidation,
        SemanticValidator::None,
    )
}

fn entry(
    key: &str,
    default: SettingValue,
    value_type: SettingType,
    capability: Option<&str>,
    invalidation: InvalidationClass,
    semantic_validator: SemanticValidator,
) -> Result<SettingDescriptor, DescriptorError> {
    SettingDescriptor::new(
        static_key(key),
        default,
        value_type,
        SettingScope::A,
        SettingPhase::V1,
        capability,
        invalidation,
        semantic_validator,
    )
}
