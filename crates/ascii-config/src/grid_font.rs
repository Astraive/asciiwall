//! Source-owned CFG-004 descriptors and validation helpers for grid, font, and glyph settings.
//!
//! The source contract declares portable visual settings and their type-level limits. Runtime
//! resolution of approved font assets, measured glyph metrics, and aggregate grid budgets requires
//! context owned by the renderer/package/resource consumers and is intentionally not guessed here.

use std::collections::BTreeSet;

use unicode_general_category::{GeneralCategory, get_general_category};

use crate::{
    InvalidationClass, SemanticValidator, SettingDescriptor, SettingKey, SettingPhase,
    SettingScope, SettingType, SettingValue,
};

/// Errors constructing the statically declared CFG-004 descriptors.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GridFontDescriptorError {
    InvalidKey,
    InvalidDescriptor,
}

/// Returns the exact 15 portable v1 grid, font, and charset descriptors from the settings reference.
pub fn grid_font_descriptors() -> Result<Vec<SettingDescriptor>, GridFontDescriptorError> {
    use InvalidationClass::{Atlas, Conversion};
    use SettingType::{Boolean, Enum, Integer, Number, String};
    use SettingValue::{Boolean as Bool, Integer as Int, Number as Num, Text};

    let mut descriptors = Vec::with_capacity(15);
    let definitions = [
        (
            "grid.columns",
            Int(240),
            Integer { min: 32, max: 1024 },
            Conversion,
        ),
        (
            "grid.rows",
            Int(0),
            Integer { min: 0, max: 1024 },
            Conversion,
        ),
        (
            "grid.cell-aspect",
            Num(0.0),
            Number { min: 0.0, max: 4.0 },
            Conversion,
        ),
        (
            "grid.fit",
            Text("contain".into()),
            Enum {
                values: strings(&["contain", "cover", "stretch"]),
            },
            Conversion,
        ),
        (
            "grid.anchor-x",
            Num(0.5),
            Number { min: 0.0, max: 1.0 },
            Conversion,
        ),
        (
            "grid.anchor-y",
            Num(0.5),
            Number { min: 0.0, max: 1.0 },
            Conversion,
        ),
        (
            "grid.padding-cells",
            Int(0),
            Integer { min: 0, max: 64 },
            Conversion,
        ),
        (
            "font.face",
            Text("builtin-mono".into()),
            String { max_chars: 80 },
            Atlas,
        ),
        (
            "font.pixel-size",
            Int(16),
            Integer { min: 6, max: 128 },
            Atlas,
        ),
        (
            "font.line-spacing",
            Num(1.0),
            Number { min: 0.5, max: 3.0 },
            Atlas,
        ),
        (
            "font.letter-spacing",
            Num(0.0),
            Number {
                min: -2.0,
                max: 8.0,
            },
            Atlas,
        ),
        ("font.antialias", Bool(true), Boolean, Atlas),
        (
            "charset.mode",
            Text("ascii".into()),
            Enum {
                values: strings(&["ascii", "blocks", "braille", "custom"]),
            },
            Atlas,
        ),
        (
            "charset.custom",
            Text(" .:-=+*#%@".into()),
            String { max_chars: 4096 },
            Atlas,
        ),
        ("charset.invert", Bool(false), Boolean, Conversion),
    ];

    for (key, default, value_type, invalidation) in definitions {
        let key = SettingKey::new(key).map_err(|_| GridFontDescriptorError::InvalidKey)?;
        let semantic_validator = match key.as_str() {
            "charset.custom" => SemanticValidator::CustomGlyphRepertoire,
            "font.face" => SemanticValidator::FontIdentifier,
            _ => SemanticValidator::None,
        };
        let descriptor = SettingDescriptor::new(
            key,
            default,
            value_type,
            SettingScope::P,
            SettingPhase::V1,
            None,
            invalidation,
            semantic_validator,
        )
        .map_err(|_| GridFontDescriptorError::InvalidDescriptor)?;
        descriptors.push(descriptor);
    }
    Ok(descriptors)
}

fn strings(values: &[&str]) -> Vec<std::sync::Arc<str>> {
    values
        .iter()
        .map(|value| std::sync::Arc::from(*value))
        .collect()
}

pub(crate) fn valid_font_identifier(face: &str) -> bool {
    let mut count = 0;
    for character in face.chars() {
        count += 1;
        if count > 80
            || character.is_control()
            || matches!(character, '/' | '\\' | ':')
            || (!character.is_ascii() && get_general_category(character) == GeneralCategory::Format)
        {
            return false;
        }
    }
    count != 0
}

pub(crate) fn valid_custom_glyphs(input: &str) -> bool {
    let mut count = 0;
    for glyph in input.chars() {
        count += 1;
        if count > 4096 || !supported_glyph(glyph) {
            return false;
        }
    }
    count != 0
}

fn supported_glyph(glyph: char) -> bool {
    matches!(glyph as u32, 0x20..=0x7e | 0x2580..=0x259f | 0x2800..=0x28ff)
}

/// Removes duplicate supported scalars while preserving their first occurrence.
///
/// CFG-004 v1 supports printable ASCII, Unicode block elements, and Braille patterns. Unsupported
/// combining marks, bidi controls, control characters, and multi-cell scalars are rejected.
pub fn normalize_custom_glyphs(input: &str) -> Result<String, GlyphRepertoireError> {
    if input.chars().count() > 4096 {
        return Err(GlyphRepertoireError::TooManyCharacters);
    }
    let mut seen = BTreeSet::new();
    let mut glyphs = String::new();
    for glyph in input.chars() {
        if !supported_glyph(glyph) {
            return Err(GlyphRepertoireError::UnsupportedCharacter);
        }
        if seen.insert(glyph) {
            glyphs.push(glyph);
        }
    }
    if glyphs.is_empty() {
        return Err(GlyphRepertoireError::Empty);
    }
    Ok(glyphs)
}

/// Failure to validate or normalize `charset.custom`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GlyphRepertoireError {
    Empty,
    TooManyCharacters,
    UnsupportedCharacter,
}

/// Grid request and real source and font metrics supplied by the caller.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GridMetrics {
    pub columns: u32,
    /// Zero requests derivation from source and cell aspect ratios.
    pub rows: u32,
    /// Zero requests the measured cell width divided by line height.
    pub cell_aspect: f64,
    pub source_width: f64,
    pub source_height: f64,
    pub font_advance: f64,
    pub line_height: f64,
    pub letter_spacing: f64,
    /// Cell limits supplied by the format, engine, user, and device respectively.
    pub cell_caps: [u64; 4],
}

/// Validated dimensions and cell aspect; no request or package is modified.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResolvedGrid {
    pub columns: u32,
    pub rows: u32,
    pub cell_aspect: f64,
}

/// An invalid metric, setting, or aggregate cell budget.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GridResolutionError {
    InvalidSettings,
    InvalidMetrics,
    NonPositiveCellWidth,
    RowsExceedLimit,
    CellBudgetExceeded,
}

/// Derives automatic rows from source aspect and measured cell geometry.
///
/// Derived rows round upward and must fit the descriptor's row limit. All four
/// caller-supplied cell caps apply to the result.
pub fn resolve_grid(metrics: GridMetrics) -> Result<ResolvedGrid, GridResolutionError> {
    if !(32..=1024).contains(&metrics.columns)
        || metrics.rows > 1024
        || !metrics.cell_aspect.is_finite()
        || !(0.0..=4.0).contains(&metrics.cell_aspect)
        || !metrics.letter_spacing.is_finite()
        || !(-2.0..=8.0).contains(&metrics.letter_spacing)
    {
        return Err(GridResolutionError::InvalidSettings);
    }
    if ![
        metrics.source_width,
        metrics.source_height,
        metrics.font_advance,
        metrics.line_height,
    ]
    .iter()
    .all(|value| value.is_finite() && *value > 0.0)
    {
        return Err(GridResolutionError::InvalidMetrics);
    }
    let width = metrics.font_advance + metrics.letter_spacing;
    if !width.is_finite() || width <= 0.0 {
        return Err(GridResolutionError::NonPositiveCellWidth);
    }
    let aspect = if metrics.cell_aspect == 0.0 {
        width / metrics.line_height
    } else {
        metrics.cell_aspect
    };
    if !aspect.is_finite() || aspect <= 0.0 {
        return Err(GridResolutionError::InvalidMetrics);
    }
    let rows = if metrics.rows == 0 {
        let derived =
            (f64::from(metrics.columns) * (metrics.source_height / metrics.source_width) * aspect)
                .ceil();
        if !derived.is_finite() || derived > 1024.0 {
            return Err(GridResolutionError::RowsExceedLimit);
        }
        derived.max(1.0) as u32
    } else {
        metrics.rows
    };
    let cells = u64::from(metrics.columns) * u64::from(rows);
    if metrics.cell_caps.iter().any(|cap| cells > *cap) {
        return Err(GridResolutionError::CellBudgetExceeded);
    }
    Ok(ResolvedGrid {
        columns: metrics.columns,
        rows,
        cell_aspect: aspect,
    })
}

/// Validates a font selection against caller-owned package and built-in font inventory.
///
/// Font identifiers are resolved only by exact registry membership. This API has no system-path
/// fallback; `package-font` is admitted only when a declared package font asset is present.
pub fn validate_font_face<'a>(
    face: &str,
    approved_builtins: impl IntoIterator<Item = &'a str>,
    package_font_declared: bool,
) -> Result<(), FontFaceError> {
    if face == "package-font" {
        return if package_font_declared {
            Ok(())
        } else {
            Err(FontFaceError::PackageAssetMissing)
        };
    }
    if !valid_font_identifier(face) {
        return Err(FontFaceError::InvalidIdentifier);
    }
    if approved_builtins
        .into_iter()
        .any(|approved| approved == face)
    {
        Ok(())
    } else {
        Err(FontFaceError::UnapprovedFont)
    }
}

/// Failure to resolve a font face without using arbitrary filesystem paths.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FontFaceError {
    InvalidIdentifier,
    PackageAssetMissing,
    UnapprovedFont,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SettingType, SettingValue};

    #[test]
    fn descriptors_match_source_defaults_ranges_and_scope() {
        let descriptors = grid_font_descriptors().unwrap();
        assert_eq!(descriptors.len(), 15);
        let expected = [
            (
                "grid.columns",
                SettingValue::Integer(240),
                SettingType::Integer { min: 32, max: 1024 },
            ),
            (
                "grid.rows",
                SettingValue::Integer(0),
                SettingType::Integer { min: 0, max: 1024 },
            ),
            (
                "grid.cell-aspect",
                SettingValue::Number(0.0),
                SettingType::Number { min: 0.0, max: 4.0 },
            ),
            (
                "grid.fit",
                SettingValue::Text("contain".into()),
                SettingType::Enum {
                    values: strings(&["contain", "cover", "stretch"]),
                },
            ),
            (
                "grid.anchor-x",
                SettingValue::Number(0.5),
                SettingType::Number { min: 0.0, max: 1.0 },
            ),
            (
                "grid.anchor-y",
                SettingValue::Number(0.5),
                SettingType::Number { min: 0.0, max: 1.0 },
            ),
            (
                "grid.padding-cells",
                SettingValue::Integer(0),
                SettingType::Integer { min: 0, max: 64 },
            ),
            (
                "font.face",
                SettingValue::Text("builtin-mono".into()),
                SettingType::String { max_chars: 80 },
            ),
            (
                "font.pixel-size",
                SettingValue::Integer(16),
                SettingType::Integer { min: 6, max: 128 },
            ),
            (
                "font.line-spacing",
                SettingValue::Number(1.0),
                SettingType::Number { min: 0.5, max: 3.0 },
            ),
            (
                "font.letter-spacing",
                SettingValue::Number(0.0),
                SettingType::Number {
                    min: -2.0,
                    max: 8.0,
                },
            ),
            (
                "font.antialias",
                SettingValue::Boolean(true),
                SettingType::Boolean,
            ),
            (
                "charset.mode",
                SettingValue::Text("ascii".into()),
                SettingType::Enum {
                    values: strings(&["ascii", "blocks", "braille", "custom"]),
                },
            ),
            (
                "charset.custom",
                SettingValue::Text(" .:-=+*#%@".into()),
                SettingType::String { max_chars: 4096 },
            ),
            (
                "charset.invert",
                SettingValue::Boolean(false),
                SettingType::Boolean,
            ),
        ];
        for descriptor in &descriptors {
            assert_eq!(descriptor.scope(), SettingScope::P);
            assert_eq!(descriptor.phase(), SettingPhase::V1);
            let (key, default, value_type) = expected
                .iter()
                .find(|(key, _, _)| *key == descriptor.key().as_str())
                .expect("descriptor has a source-owned contract");
            assert_eq!(descriptor.key().as_str(), *key);
            assert_eq!(descriptor.default(), default);
            assert_eq!(descriptor.value_type(), value_type);
        }
        assert_eq!(expected.len(), descriptors.len());
    }

    #[test]
    fn resolution_keeps_portable_grid_request_when_resource_policy_caps_it() {
        use crate::{
            ConstraintReason, Constraints, EffectiveConstraint, Registry, SettingLayers,
            SettingSource, resolve_settings,
        };

        let registry = Registry::new(grid_font_descriptors().unwrap()).unwrap();
        let mut layers = SettingLayers::default();
        layers.set(
            SettingSource::Package,
            SettingKey::new("grid.columns").unwrap(),
            SettingValue::Integer(700),
        );
        let mut constraints = Constraints::default();
        constraints.set(
            SettingKey::new("grid.columns").unwrap(),
            EffectiveConstraint::AtMost {
                value: SettingValue::Integer(512),
                reason: ConstraintReason::ResourceLimit,
            },
        );

        let resolved = resolve_settings(&registry, &layers, &constraints).unwrap();
        let columns = resolved.get_str("grid.columns").unwrap();
        assert_eq!(columns.requested(), &SettingValue::Integer(700));
        assert_eq!(columns.effective(), &SettingValue::Integer(512));
        assert_eq!(columns.source(), Some(SettingSource::Package));
        assert_eq!(
            columns.constraint_reason(),
            Some(ConstraintReason::ResourceLimit)
        );
        assert_eq!(
            resolved.get_str("grid.rows").unwrap().effective(),
            &SettingValue::Integer(0)
        );
    }

    #[test]
    fn resolution_rejects_invalid_requested_and_effective_custom_glyphs() {
        use crate::{
            ConstraintReason, Constraints, EffectiveConstraint, Registry, ResolveError,
            SettingLayers, SettingSource, resolve_settings,
        };

        let registry = Registry::new(grid_font_descriptors().unwrap()).unwrap();
        let key = SettingKey::new("charset.custom").unwrap();
        for invalid in ["", "\n", "A\u{0301}"] {
            let mut layers = SettingLayers::default();
            layers.set(
                SettingSource::Package,
                key.clone(),
                SettingValue::Text(invalid.into()),
            );
            assert!(matches!(
                resolve_settings(&registry, &layers, &Constraints::default()),
                Err(ResolveError::SemanticViolation { key: rejected, .. }) if rejected == key
            ));
        }

        let mut layers = SettingLayers::default();
        layers.set(
            SettingSource::Package,
            key.clone(),
            SettingValue::Text("##..".into()),
        );
        let resolved = resolve_settings(&registry, &layers, &Constraints::default()).unwrap();
        assert_eq!(
            resolved.get(&key).unwrap().requested(),
            &SettingValue::Text("##..".into())
        );
        assert_eq!(normalize_custom_glyphs("##..").unwrap(), "#.");

        let mut constraints = Constraints::default();
        constraints.set(
            key.clone(),
            EffectiveConstraint::Unavailable {
                fallback: SettingValue::Text("\n".into()),
                reason: ConstraintReason::SafetyPolicy,
            },
        );
        assert!(matches!(
            resolve_settings(&registry, &layers, &constraints),
            Err(ResolveError::SemanticViolation { key: rejected, .. }) if rejected == key
        ));
    }

    #[test]
    fn resolution_rejects_paths_and_control_characters_in_font_requests() {
        use crate::{
            ConstraintReason, Constraints, EffectiveConstraint, Registry, ResolveError,
            SettingLayers, SettingSource, resolve_settings,
        };

        let registry = Registry::new(grid_font_descriptors().unwrap()).unwrap();
        let key = SettingKey::new("font.face").unwrap();
        for invalid in [
            "",
            "C:\\fonts\\face.ttf",
            "../face",
            "face\nname",
            "builtin-\u{202e}evil",
            "a\u{200b}b",
        ] {
            let mut layers = SettingLayers::default();
            layers.set(
                SettingSource::Package,
                key.clone(),
                SettingValue::Text(invalid.into()),
            );
            assert!(matches!(
                resolve_settings(&registry, &layers, &Constraints::default()),
                Err(ResolveError::SemanticViolation { key: rejected, .. }) if rejected == key
            ));
        }

        let mut layers = SettingLayers::default();
        layers.set(
            SettingSource::Package,
            key.clone(),
            SettingValue::Text("package-font".into()),
        );
        assert!(resolve_settings(&registry, &layers, &Constraints::default()).is_ok());
        assert_eq!(
            validate_font_face("package-font", [], false),
            Err(FontFaceError::PackageAssetMissing)
        );

        let mut constraints = Constraints::default();
        constraints.set(
            key.clone(),
            EffectiveConstraint::Unavailable {
                fallback: SettingValue::Text("C:\\unsafe.ttf".into()),
                reason: ConstraintReason::SafetyPolicy,
            },
        );
        assert!(matches!(
            resolve_settings(&registry, &layers, &constraints),
            Err(ResolveError::SemanticViolation { key: rejected, .. }) if rejected == key
        ));
    }

    #[test]
    fn custom_glyphs_are_deduplicated_and_unsupported_scalars_rejected() {
        assert_eq!(normalize_custom_glyphs("##.. ").unwrap(), "#. ");
        assert_eq!(normalize_custom_glyphs(" .:-=+*#%@").unwrap(), " .:-=+*#%@");
        assert_eq!(
            normalize_custom_glyphs("\n").unwrap_err(),
            GlyphRepertoireError::UnsupportedCharacter
        );
        assert_eq!(
            normalize_custom_glyphs("").unwrap_err(),
            GlyphRepertoireError::Empty
        );
    }

    #[test]
    fn grid_resolution_uses_metrics_and_enforces_each_cell_cap() {
        let metrics = GridMetrics {
            columns: 240,
            rows: 0,
            cell_aspect: 0.0,
            source_width: 1920.0,
            source_height: 1080.0,
            font_advance: 8.0,
            line_height: 16.0,
            letter_spacing: 0.0,
            cell_caps: [1_048_576; 4],
        };
        let resolved = resolve_grid(metrics).unwrap();
        assert_eq!(resolved.rows, 68);
        assert_eq!(resolved.cell_aspect, 0.5);
        assert_eq!(
            resolve_grid(GridMetrics {
                rows: 100,
                ..metrics
            })
            .unwrap()
            .rows,
            100
        );
        assert_eq!(
            resolve_grid(GridMetrics {
                cell_aspect: 1.0,
                ..metrics
            })
            .unwrap()
            .rows,
            135
        );
        for index in 0..4 {
            let mut caps = metrics.cell_caps;
            caps[index] = 240 * 68 - 1;
            assert_eq!(
                resolve_grid(GridMetrics {
                    cell_caps: caps,
                    ..metrics
                }),
                Err(GridResolutionError::CellBudgetExceeded)
            );
        }
        assert_eq!(
            resolve_grid(GridMetrics {
                columns: 1024,
                rows: 1024,
                cell_caps: [1_000_000; 4],
                ..metrics
            }),
            Err(GridResolutionError::CellBudgetExceeded)
        );
        assert_eq!(
            resolve_grid(GridMetrics {
                font_advance: 1.0,
                letter_spacing: -1.0,
                ..metrics
            }),
            Err(GridResolutionError::NonPositiveCellWidth)
        );
        assert_eq!(
            resolve_grid(GridMetrics {
                source_width: 0.0,
                ..metrics
            }),
            Err(GridResolutionError::InvalidMetrics)
        );
        assert_eq!(
            resolve_grid(GridMetrics {
                source_height: f64::NAN,
                ..metrics
            }),
            Err(GridResolutionError::InvalidMetrics)
        );
        assert_eq!(
            resolve_grid(GridMetrics {
                source_height: 1e9,
                ..metrics
            }),
            Err(GridResolutionError::RowsExceedLimit)
        );
    }

    #[test]
    fn font_faces_resolve_only_from_approved_inventory_or_declared_asset() {
        assert_eq!(
            validate_font_face("builtin-mono", ["builtin-mono"], false),
            Ok(())
        );
        assert_eq!(
            validate_font_face("package-font", [], false),
            Err(FontFaceError::PackageAssetMissing)
        );
        assert_eq!(validate_font_face("package-font", [], true), Ok(()));
        assert_eq!(
            validate_font_face("C:\\windows\\font.ttf", ["builtin-mono"], false),
            Err(FontFaceError::InvalidIdentifier)
        );
        assert_eq!(
            validate_font_face("\n", ["\n"], false),
            Err(FontFaceError::InvalidIdentifier)
        );
        assert_eq!(
            validate_font_face("face\u{202e}evil", ["face\u{202e}evil"], false),
            Err(FontFaceError::InvalidIdentifier)
        );
        assert_eq!(validate_font_face("café", ["café"], false), Ok(()));
        assert_eq!(
            validate_font_face("cafe\u{0301}", ["cafe\u{0301}"], false),
            Ok(())
        );
        assert_eq!(
            validate_font_face("unknown", ["builtin-mono"], false),
            Err(FontFaceError::UnapprovedFont)
        );
    }
}
