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
            if key == "playback.loop-end-ms" {
                SemanticValidator::GreaterThanOrZero(
                    SettingKey::new("playback.loop-start-ms").expect("static CFG-006 key"),
                )
            } else {
                SemanticValidator::None
            },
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

    fn resolve(
        registry: &Registry,
        key: &str,
        value: SettingValue,
    ) -> Result<crate::EffectiveSettings, ResolveError> {
        let mut layers = SettingLayers::default();
        layers.set(
            SettingSource::Package,
            SettingKey::new(key).unwrap(),
            value,
        );
        crate::resolve_settings(registry, &layers, &Constraints::default())
    }

    #[test]
    fn resolver_accepts_both_numeric_endpoints_and_tracks_package_source() {
        let registry = registry();
        let numeric_bounds = [
            (
                "playback.fps",
                SettingValue::Integer(1),
                SettingValue::Integer(120),
            ),
            (
                "playback.speed",
                SettingValue::Number(0.1),
                SettingValue::Number(4.0),
            ),
            (
                "playback.loop-start-ms",
                SettingValue::Integer(0),
                SettingValue::Integer(86_400_000),
            ),
            (
                "playback.loop-end-ms",
                SettingValue::Integer(0),
                SettingValue::Integer(86_400_000),
            ),
            (
                "playback.loop-transition-ms",
                SettingValue::Integer(0),
                SettingValue::Integer(2_000),
            ),
            (
                "scene.seed",
                SettingValue::Integer(0),
                SettingValue::Integer(4_294_967_295),
            ),
            (
                "scene.time-scale",
                SettingValue::Number(0.0),
                SettingValue::Number(4.0),
            ),
            (
                "scene.max-particles",
                SettingValue::Integer(0),
                SettingValue::Integer(20_000),
            ),
            (
                "scene.simulation-hz",
                SettingValue::Integer(15),
                SettingValue::Integer(120),
            ),
        ];

        for (key, lower, upper) in numeric_bounds {
            for endpoint in [lower, upper] {
                let resolved = resolve(&registry, key, endpoint.clone())
                    .expect("documented numeric endpoint resolves");
                let value = resolved.get_str(key).unwrap();
                assert_eq!(value.requested(), &endpoint);
                assert_eq!(value.effective(), &endpoint);
                assert_eq!(value.source(), Some(SettingSource::Package));
            }
        }
    }

    #[test]
    fn resolver_rejects_numeric_out_of_range_and_wrong_type_values() {
        let registry = registry();
        let invalid_values = [
            ("playback.fps", SettingValue::Integer(0)),
            ("playback.fps", SettingValue::Integer(121)),
            ("playback.speed", SettingValue::Number(0.09)),
            ("playback.speed", SettingValue::Number(4.01)),
            ("playback.loop-start-ms", SettingValue::Integer(-1)),
            ("playback.loop-start-ms", SettingValue::Integer(86_400_001)),
            ("playback.loop-end-ms", SettingValue::Integer(-1)),
            ("playback.loop-end-ms", SettingValue::Integer(86_400_001)),
            ("playback.loop-transition-ms", SettingValue::Integer(-1)),
            ("playback.loop-transition-ms", SettingValue::Integer(2_001)),
            ("scene.seed", SettingValue::Integer(-1)),
            ("scene.seed", SettingValue::Integer(4_294_967_296)),
            ("scene.time-scale", SettingValue::Number(-0.01)),
            ("scene.time-scale", SettingValue::Number(4.01)),
            ("scene.max-particles", SettingValue::Integer(-1)),
            ("scene.max-particles", SettingValue::Integer(20_001)),
            ("scene.simulation-hz", SettingValue::Integer(14)),
            ("scene.simulation-hz", SettingValue::Integer(121)),
        ];

        for (key, value) in invalid_values {
            assert!(matches!(
                resolve(&registry, key, value),
                Err(ResolveError::InvalidValue { .. })
            ));
        }
        for key in [
            "playback.fps",
            "playback.speed",
            "playback.loop-start-ms",
            "playback.loop-end-ms",
            "playback.loop-transition-ms",
            "scene.seed",
            "scene.time-scale",
            "scene.max-particles",
            "scene.simulation-hz",
        ] {
            assert!(matches!(
                resolve(&registry, key, SettingValue::text("wrong-kind")),
                Err(ResolveError::InvalidValue { .. })
            ));
        }
    }

    #[test]
    fn resolver_accepts_and_rejects_resume_enum_values() {
        let registry = registry();
        for value in ["continue", "restart", "wall-clock"] {
            let requested = SettingValue::text(value);
            let resolved = resolve(&registry, "playback.resume", requested.clone())
                .expect("declared resume value resolves");
            let resolved = resolved.get_str("playback.resume").unwrap();
            assert_eq!(resolved.requested(), &requested);
            assert_eq!(resolved.source(), Some(SettingSource::Package));
        }

        for invalid in [
            SettingValue::text("skip"),
            SettingValue::Boolean(true),
            SettingValue::Integer(1),
        ] {
            assert!(matches!(
                resolve(&registry, "playback.resume", invalid),
                Err(ResolveError::InvalidValue { .. })
            ));
        }
    }

    #[test]
    fn resolver_accepts_boolean_values_and_rejects_wrong_types() {
        let registry = registry();
        for key in ["playback.loop", "scene.background-motion"] {
            for requested in [SettingValue::Boolean(false), SettingValue::Boolean(true)] {
                let resolved = resolve(&registry, key, requested.clone())
                    .expect("boolean setting resolves");
                let resolved = resolved.get_str(key).unwrap();
                assert_eq!(resolved.requested(), &requested);
                assert_eq!(resolved.source(), Some(SettingSource::Package));
            }
            assert!(matches!(
                resolve(&registry, key, SettingValue::text("true")),
                Err(ResolveError::InvalidValue { .. })
            ));
            assert!(matches!(
                resolve(&registry, key, SettingValue::Integer(1)),
                Err(ResolveError::InvalidValue { .. })
            ));
        }
    }
}
