//! Source-owned portable playback and deterministic-scene descriptors (CFG-006).

use std::sync::Arc;

use crate::{
    InvalidationClass, SemanticValidator, SettingDescriptor, SettingKey, SettingPhase,
    SettingScope, SettingType, SettingValue,
};

/// Returns the twelve CFG-006 portable v1 descriptors.
///
/// Defaults, ranges, scope, and invalidation classes follow the proposed
/// settings reference exactly. Source-duration and runtime-budget semantics
/// are intentionally evaluated by their owning services, not guessed here.
pub fn descriptors() -> Vec<SettingDescriptor> {
    use InvalidationClass::{Decoder, Runtime, Scene, Scheduler};
    use SettingType::{Boolean, Integer, Number};

    [
        ("playback.fps", SettingValue::Integer(30), Integer { min: 1, max: 120 }, Scheduler),
        ("playback.speed", SettingValue::Number(1.0), Number { min: 0.1, max: 4.0 }, Scheduler),
        ("playback.loop", SettingValue::Boolean(true), Boolean, Scheduler),
        ("playback.loop-start-ms", SettingValue::Integer(0), Integer { min: 0, max: 86_400_000 }, Decoder),
        ("playback.loop-end-ms", SettingValue::Integer(0), Integer { min: 0, max: 86_400_000 }, Decoder),
        ("playback.resume", SettingValue::text("continue"), SettingType::Enum { values: ["continue", "restart", "wall-clock"].into_iter().map(Arc::from).collect() }, Scheduler),
        ("playback.loop-transition-ms", SettingValue::Integer(0), Integer { min: 0, max: 2_000 }, Runtime),
        ("scene.seed", SettingValue::Integer(1), Integer { min: 0, max: 4_294_967_295 }, Scene),
        ("scene.time-scale", SettingValue::Number(1.0), Number { min: 0.0, max: 4.0 }, Scene),
        ("scene.max-particles", SettingValue::Integer(2_000), Integer { min: 0, max: 20_000 }, Scene),
        ("scene.simulation-hz", SettingValue::Integer(60), Integer { min: 15, max: 120 }, Scene),
        ("scene.background-motion", SettingValue::Boolean(true), Boolean, Scene),
    ]
    .into_iter()
    .map(|(key, default, value_type, invalidation)| {
        SettingDescriptor::new(
            SettingKey::new(key).expect("static CFG-006 key"),
            default,
            value_type,
            SettingScope::P,
            SettingPhase::V1,
            None,
            invalidation,
            SemanticValidator::None,
        )
        .expect("CFG-006 descriptor metadata is valid")
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptors_match_source_owned_metadata() {
        let descriptors = descriptors();
        assert_eq!(descriptors.len(), 12);
        let expected = [
            ("playback.fps", SettingValue::Integer(30), SettingType::Integer { min: 1, max: 120 }, InvalidationClass::Scheduler),
            ("playback.speed", SettingValue::Number(1.0), SettingType::Number { min: 0.1, max: 4.0 }, InvalidationClass::Scheduler),
            ("playback.loop", SettingValue::Boolean(true), SettingType::Boolean, InvalidationClass::Scheduler),
            ("playback.loop-start-ms", SettingValue::Integer(0), SettingType::Integer { min: 0, max: 86_400_000 }, InvalidationClass::Decoder),
            ("playback.loop-end-ms", SettingValue::Integer(0), SettingType::Integer { min: 0, max: 86_400_000 }, InvalidationClass::Decoder),
            ("playback.resume", SettingValue::text("continue"), SettingType::Enum { values: ["continue", "restart", "wall-clock"].into_iter().map(Arc::from).collect() }, InvalidationClass::Scheduler),
            ("playback.loop-transition-ms", SettingValue::Integer(0), SettingType::Integer { min: 0, max: 2_000 }, InvalidationClass::Runtime),
            ("scene.seed", SettingValue::Integer(1), SettingType::Integer { min: 0, max: 4_294_967_295 }, InvalidationClass::Scene),
            ("scene.time-scale", SettingValue::Number(1.0), SettingType::Number { min: 0.0, max: 4.0 }, InvalidationClass::Scene),
            ("scene.max-particles", SettingValue::Integer(2_000), SettingType::Integer { min: 0, max: 20_000 }, InvalidationClass::Scene),
            ("scene.simulation-hz", SettingValue::Integer(60), SettingType::Integer { min: 15, max: 120 }, InvalidationClass::Scene),
            ("scene.background-motion", SettingValue::Boolean(true), SettingType::Boolean, InvalidationClass::Scene),
        ];
        for ((key, default, value_type, invalidation), descriptor) in expected.into_iter().zip(descriptors) {
            assert_eq!(descriptor.key.as_str(), key);
            assert_eq!(descriptor.default, default);
            assert_eq!(descriptor.value_type, value_type);
            assert_eq!(descriptor.scope, SettingScope::P);
            assert_eq!(descriptor.phase, SettingPhase::V1);
            assert_eq!(descriptor.capability, None);
            assert_eq!(descriptor.invalidation, invalidation);
            assert_eq!(descriptor.semantic_validator, SemanticValidator::None);
        }
    }
}
