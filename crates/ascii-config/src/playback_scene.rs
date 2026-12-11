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
        (
            "playback.fps",
            SettingValue::Integer(30),
            Integer { min: 1, max: 120 },
            Scheduler,
        ),
        (
            "playback.speed",
            SettingValue::Number(1.0),
            Number { min: 0.1, max: 4.0 },
            Scheduler,
        ),
        (
            "playback.loop",
            SettingValue::Boolean(true),
            Boolean,
            Scheduler,
        ),
        (
            "playback.loop-start-ms",
            SettingValue::Integer(0),
            Integer {
                min: 0,
                max: 86_400_000,
            },
            Decoder,
        ),
        (
            "playback.loop-end-ms",
            SettingValue::Integer(0),
            Integer {
                min: 0,
                max: 86_400_000,
            },
            Decoder,
        ),
        (
            "playback.resume",
            SettingValue::text("continue"),
            SettingType::Enum {
                values: ["continue", "restart", "wall-clock"]
                    .into_iter()
                    .map(Arc::from)
                    .collect(),
            },
            Scheduler,
        ),
        (
            "playback.loop-transition-ms",
            SettingValue::Integer(0),
            Integer { min: 0, max: 2_000 },
            Runtime,
        ),
        (
            "scene.seed",
            SettingValue::Integer(1),
            Integer {
                min: 0,
                max: 4_294_967_295,
            },
            Scene,
        ),
        (
            "scene.time-scale",
            SettingValue::Number(1.0),
            Number { min: 0.0, max: 4.0 },
            Scene,
        ),
        (
            "scene.max-particles",
            SettingValue::Integer(2_000),
            Integer { min: 0, max: 20_000 },
            Scene,
        ),
        (
            "scene.simulation-hz",
            SettingValue::Integer(60),
            Integer { min: 15, max: 120 },
            Scene,
        ),
        (
            "scene.background-motion",
            SettingValue::Boolean(true),
            Boolean,
            Scene,
        ),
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
    use crate::{Constraints, Registry, ResolveError, SettingLayers, SettingSource};

    fn registry() -> Registry {
        Registry::new(descriptors()).expect("CFG-006 descriptors are unique and valid")
    }

    #[test]
    fn resolver_accepts_documented_playback_and_scene_boundaries() {
        let registry = registry();
        let mut layers = SettingLayers::default();
        for (key, value) in [
            ("playback.fps", SettingValue::Integer(1)),
            ("playback.speed", SettingValue::Number(4.0)),
            ("playback.loop-start-ms", SettingValue::Integer(86_400_000)),
            ("playback.loop-transition-ms", SettingValue::Integer(2_000)),
            ("scene.seed", SettingValue::Integer(4_294_967_295)),
            ("scene.time-scale", SettingValue::Number(0.0)),
            ("scene.max-particles", SettingValue::Integer(20_000)),
            ("scene.simulation-hz", SettingValue::Integer(120)),
            ("scene.background-motion", SettingValue::Boolean(false)),
        ] {
            layers.set(
                SettingSource::Package,
                SettingKey::new(key).unwrap(),
                value,
            );
        }

        let resolved = crate::resolve_settings(&registry, &layers, &Constraints::default())
            .expect("valid portable values resolve");
        assert_eq!(
            resolved.get_str("scene.time-scale").unwrap().requested(),
            &SettingValue::Number(0.0)
        );
        assert_eq!(
            resolved.get_str("scene.time-scale").unwrap().effective(),
            &SettingValue::Number(0.0)
        );
        assert_eq!(
            resolved.get_str("playback.fps").unwrap().source(),
            Some(SettingSource::Package)
        );
    }

    #[test]
    fn resolver_rejects_out_of_range_portable_values() {
        let registry = registry();
        let mut layers = SettingLayers::default();
        layers.set(
            SettingSource::Package,
            SettingKey::new("playback.fps").unwrap(),
            SettingValue::Integer(121),
        );

        assert!(matches!(
            crate::resolve_settings(&registry, &layers, &Constraints::default()),
            Err(ResolveError::InvalidValue { .. })
        ));
    }
}
