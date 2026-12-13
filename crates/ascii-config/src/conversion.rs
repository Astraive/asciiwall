//! Source-owned descriptors and semantic validation for conversion and color settings.
//!
//! The settings resolver enforces these descriptors' value and cross-field rules.
//! The application registry, converter, and settings UI do not yet bind them.

use std::sync::Arc;

use crate::{
    DescriptorError, InvalidationClass, SemanticValidator, SettingDescriptor, SettingKey,
    SettingPhase, SettingScope, SettingType, SettingValue,
};

/// Returns CFG-005's 21 exact source-owned conversion and color descriptors.
pub fn descriptors() -> Result<Vec<SettingDescriptor>, DescriptorError> {
    let mut result = Vec::with_capacity(21);
    add_enum(
        &mut result,
        "conversion.matcher",
        "density",
        &["density", "structural"],
    )?;
    add_enum(
        &mut result,
        "conversion.sample",
        "area",
        &["area", "bilinear"],
    )?;
    add_number(
        &mut result,
        "conversion.brightness",
        0.0,
        -1.0,
        1.0,
        InvalidationClass::Conversion,
    )?;
    add_number(
        &mut result,
        "conversion.contrast",
        1.0,
        0.0,
        4.0,
        InvalidationClass::Conversion,
    )?;
    add_number(
        &mut result,
        "conversion.gamma",
        1.0,
        0.1,
        5.0,
        InvalidationClass::Conversion,
    )?;
    add_number(
        &mut result,
        "conversion.saturation",
        1.0,
        0.0,
        3.0,
        InvalidationClass::Conversion,
    )?;
    add_number(
        &mut result,
        "conversion.edge-strength",
        0.35,
        0.0,
        2.0,
        InvalidationClass::Conversion,
    )?;
    result.push(descriptor(
        "conversion.tone-weight",
        SettingValue::Number(1.0),
        SettingType::Number { min: 0.0, max: 4.0 },
        InvalidationClass::Conversion,
        SemanticValidator::AtLeastOnePositive(
            SettingKey::new("conversion.shape-weight").expect("static CFG-005 key is valid"),
        ),
    )?);
    add_number(
        &mut result,
        "conversion.shape-weight",
        1.0,
        0.0,
        4.0,
        InvalidationClass::Conversion,
    )?;
    add_integer(&mut result, "conversion.candidate-count", 12, 1, 128)?;
    add_enum(
        &mut result,
        "conversion.dither",
        "none",
        &["none", "ordered", "error-diffusion"],
    )?;
    add_number(
        &mut result,
        "conversion.dither-strength",
        0.25,
        0.0,
        1.0,
        InvalidationClass::Conversion,
    )?;
    add_number(
        &mut result,
        "conversion.temporal-stability",
        0.3,
        0.0,
        1.0,
        InvalidationClass::Conversion,
    )?;
    add_number(
        &mut result,
        "conversion.cut-threshold",
        0.35,
        0.0,
        1.0,
        InvalidationClass::Conversion,
    )?;
    add_enum(
        &mut result,
        "conversion.alpha",
        "composite",
        &["composite", "preserve"],
    )?;

    add_enum(
        &mut result,
        "color.mode",
        "monochrome",
        &["monochrome", "source", "ansi16", "ansi256", "duotone"],
    )?;
    add_rgba(
        &mut result,
        "color.foreground",
        "#d7fbe8ff",
        InvalidationClass::Uniform,
    )?;
    add_rgba(
        &mut result,
        "color.background",
        "#07110bff",
        InvalidationClass::Uniform,
    )?;
    add_rgba(
        &mut result,
        "color.secondary",
        "#58aa80ff",
        InvalidationClass::Uniform,
    )?;
    add_number(
        &mut result,
        "color.opacity",
        1.0,
        0.0,
        1.0,
        InvalidationClass::Uniform,
    )?;
    result.push(descriptor(
        "color.palette-dither",
        SettingValue::Boolean(false),
        SettingType::Boolean,
        InvalidationClass::Conversion,
        SemanticValidator::None,
    )?);
    Ok(result)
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
        InvalidationClass::Conversion,
        SemanticValidator::None,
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
        SemanticValidator::None,
    )?);
    Ok(())
}

fn add_integer(
    descriptors: &mut Vec<SettingDescriptor>,
    key: &str,
    default: i64,
    min: i64,
    max: i64,
) -> Result<(), DescriptorError> {
    descriptors.push(descriptor(
        key,
        SettingValue::Integer(default),
        SettingType::Integer { min, max },
        InvalidationClass::Conversion,
        SemanticValidator::None,
    )?);
    Ok(())
}

fn add_rgba(
    descriptors: &mut Vec<SettingDescriptor>,
    key: &str,
    default: &str,
    invalidation: InvalidationClass,
) -> Result<(), DescriptorError> {
    descriptors.push(descriptor(
        key,
        SettingValue::text(default),
        SettingType::String { max_chars: 9 },
        invalidation,
        SemanticValidator::Rgba8,
    )?);
    Ok(())
}

fn descriptor(
    key: &str,
    default: SettingValue,
    value_type: SettingType,
    invalidation: InvalidationClass,
    semantic_validator: SemanticValidator,
) -> Result<SettingDescriptor, DescriptorError> {
    SettingDescriptor::new(
        SettingKey::new(key).expect("static CFG-005 key is valid"),
        default,
        value_type,
        SettingScope::P,
        SettingPhase::V1,
        None,
        invalidation,
        semantic_validator,
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Registry, Rgba8, RgbaError, parse_rgba8};

    #[test]
    fn descriptors_match_the_conversion_and_color_source_contract() {
        let descriptors = descriptors().expect("static descriptors are valid");
        assert_eq!(descriptors.len(), 21);
        let registry = Registry::new(descriptors).expect("keys and defaults are valid");
        let expected = [
            ("conversion.matcher", "density"),
            ("conversion.sample", "area"),
            ("conversion.alpha", "composite"),
            ("color.mode", "monochrome"),
            ("color.foreground", "#d7fbe8ff"),
            ("color.background", "#07110bff"),
            ("color.secondary", "#58aa80ff"),
        ];
        for (key, default) in expected {
            let descriptor = registry.get_str(key).expect("source key registered");
            assert_eq!(descriptor.default(), &SettingValue::text(default));
            assert_eq!(descriptor.scope(), SettingScope::P);
            assert_eq!(descriptor.phase(), SettingPhase::V1);
            assert_eq!(descriptor.capability(), None);
        }
        assert_eq!(
            registry
                .get_str("conversion.candidate-count")
                .unwrap()
                .default(),
            &SettingValue::Integer(12)
        );
        assert_eq!(
            registry.get_str("color.palette-dither").unwrap().default(),
            &SettingValue::Boolean(false)
        );
    }

    #[test]
    fn rgba_parser_requires_exact_rgba_hex() {
        assert_eq!(
            parse_rgba8("#d7fbe8ff"),
            Ok(Rgba8 {
                red: 0xd7,
                green: 0xfb,
                blue: 0xe8,
                alpha: 0xff
            })
        );
        for malformed in ["#fff", "#d7fbe8", "#d7fbe8ff00", "d7fbe8ff", "#d7fbe8fg"] {
            assert_eq!(parse_rgba8(malformed), Err(RgbaError));
        }
    }
}
