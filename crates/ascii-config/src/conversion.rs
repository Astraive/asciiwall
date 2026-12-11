//! Source-owned descriptors and semantic validation for conversion and color settings.
//!
//! This module defines only the CFG-005 portable visual contract. Its descriptors
//! must still be adopted by the authoritative application registry, and neither
//! the converter nor settings UI currently binds or applies these values.

use std::sync::Arc;

use crate::{
    DescriptorError, EffectiveSettings, InvalidationClass, SemanticValidator, SettingDescriptor,
    SettingKey, SettingPhase, SettingScope, SettingType, SettingValue,
};

/// Returns CFG-005's 21 exact source-owned conversion and color descriptors.
pub fn descriptors() -> Result<Vec<SettingDescriptor>, DescriptorError> {
    let mut result = Vec::with_capacity(21);
    add_enum(&mut result, "conversion.matcher", "density", &["density", "structural"])?;
    add_enum(&mut result, "conversion.sample", "area", &["area", "bilinear"])?;
    add_number(&mut result, "conversion.brightness", 0.0, -1.0, 1.0, InvalidationClass::Conversion)?;
    add_number(&mut result, "conversion.contrast", 1.0, 0.0, 4.0, InvalidationClass::Conversion)?;
    add_number(&mut result, "conversion.gamma", 1.0, 0.1, 5.0, InvalidationClass::Conversion)?;
    add_number(&mut result, "conversion.saturation", 1.0, 0.0, 3.0, InvalidationClass::Conversion)?;
    add_number(&mut result, "conversion.edge-strength", 0.35, 0.0, 2.0, InvalidationClass::Conversion)?;
    add_number(&mut result, "conversion.tone-weight", 1.0, 0.0, 4.0, InvalidationClass::Conversion)?;
    add_number(&mut result, "conversion.shape-weight", 1.0, 0.0, 4.0, InvalidationClass::Conversion)?;
    add_integer(&mut result, "conversion.candidate-count", 12, 1, 128)?;
    add_enum(&mut result, "conversion.dither", "none", &["none", "ordered", "error-diffusion"])?;
    add_number(&mut result, "conversion.dither-strength", 0.25, 0.0, 1.0, InvalidationClass::Conversion)?;
    add_number(&mut result, "conversion.temporal-stability", 0.3, 0.0, 1.0, InvalidationClass::Conversion)?;
    add_number(&mut result, "conversion.cut-threshold", 0.35, 0.0, 1.0, InvalidationClass::Conversion)?;
    add_enum(&mut result, "conversion.alpha", "composite", &["composite", "preserve"])?;

    add_enum(&mut result, "color.mode", "monochrome", &["monochrome", "source", "ansi16", "ansi256", "duotone"])?;
    add_rgba(&mut result, "color.foreground", "#d7fbe8ff", InvalidationClass::Uniform)?;
    add_rgba(&mut result, "color.background", "#07110bff", InvalidationClass::Uniform)?;
    add_rgba(&mut result, "color.secondary", "#58aa80ff", InvalidationClass::Uniform)?;
    add_number(&mut result, "color.opacity", 1.0, 0.0, 1.0, InvalidationClass::Uniform)?;
    result.push(descriptor(
        "color.palette-dither",
        SettingValue::Boolean(false),
        SettingType::Boolean,
        InvalidationClass::Conversion,
    )?);
    Ok(result)
}

/// A parsed, straight-alpha RGBA color represented by exact 8-bit channels.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Rgba8 {
    pub red: u8,
    pub green: u8,
    pub blue: u8,
    pub alpha: u8,
}

/// Parses the source registry's exact `#rrggbbaa` representation.
pub fn parse_rgba8(value: &str) -> Result<Rgba8, RgbaError> {
    let bytes = value.as_bytes();
    if bytes.len() != 9 || bytes[0] != b'#' {
        return Err(RgbaError);
    }
    let channel = |offset| {
        u8::from_str_radix(std::str::from_utf8(&bytes[offset..offset + 2]).map_err(|_| RgbaError)?, 16)
            .map_err(|_| RgbaError)
    };
    Ok(Rgba8 {
        red: channel(1)?,
        green: channel(3)?,
        blue: channel(5)?,
        alpha: channel(7)?,
    })
}

/// The color value was not an exact eight-digit hexadecimal RGBA string.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RgbaError;

impl std::fmt::Display for RgbaError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("color must be RGBA #rrggbbaa")
    }
}

impl std::error::Error for RgbaError {}

/// CFG-005's semantic constraints that cannot be represented by scalar descriptors.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConversionSemanticError {
    MissingValue(&'static str),
    WrongValueType(&'static str),
    InvalidRgba(&'static str),
    ZeroMatcherWeights,
}

/// Validates cross-setting conversion rules on a generic resolved snapshot.
///
/// The caller must include CFG-005's descriptors in the registry used to build
/// `settings`. Requested values remain untouched; capability restrictions such as
/// presenter alpha support belong to the application that knows the output target.
pub fn validate_semantics(settings: &EffectiveSettings) -> Result<(), ConversionSemanticError> {
    let tone = number(settings, "conversion.tone-weight")?;
    let shape = number(settings, "conversion.shape-weight")?;
    if tone == 0.0 && shape == 0.0 {
        return Err(ConversionSemanticError::ZeroMatcherWeights);
    }
    for key in ["color.foreground", "color.background", "color.secondary"] {
        parse_rgba8(text(settings, key)?).map_err(|_| ConversionSemanticError::InvalidRgba(key))?;
    }
    Ok(())
}

fn number<'a>(settings: &'a EffectiveSettings, key: &'static str) -> Result<f64, ConversionSemanticError> {
    match value(settings, key)? {
        SettingValue::Number(number) => Ok(*number),
        _ => Err(ConversionSemanticError::WrongValueType(key)),
    }
}

fn text<'a>(settings: &'a EffectiveSettings, key: &'static str) -> Result<&'a str, ConversionSemanticError> {
    match value(settings, key)? {
        SettingValue::Text(text) => Ok(text),
        _ => Err(ConversionSemanticError::WrongValueType(key)),
    }
}

fn value<'a>(settings: &'a EffectiveSettings, key: &'static str) -> Result<&'a SettingValue, ConversionSemanticError> {
    settings
        .get_str(key)
        .map(|resolved| resolved.effective())
        .ok_or(ConversionSemanticError::MissingValue(key))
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
        SettingType::Enum { values: values.iter().map(|value| Arc::from(*value)).collect() },
        InvalidationClass::Conversion,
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
) -> Result<(), DescriptorError> {
    descriptors.push(descriptor(
        key,
        SettingValue::Integer(default),
        SettingType::Integer { min, max },
        InvalidationClass::Conversion,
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
        SettingKey::new(key).expect("static CFG-005 key is valid"),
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
            registry.get_str("conversion.candidate-count").unwrap().default(),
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
            Ok(Rgba8 { red: 0xd7, green: 0xfb, blue: 0xe8, alpha: 0xff })
        );
        for malformed in ["#fff", "#d7fbe8", "#d7fbe8ff00", "d7fbe8ff", "#d7fbe8fg"] {
            assert_eq!(parse_rgba8(malformed), Err(RgbaError));
        }
    }

    #[test]
    fn semantic_validation_rejects_zero_matcher_weights_and_invalid_rgba() {
        let registry = Registry::new(descriptors().unwrap()).unwrap();
        let mut layers = SettingLayers::default();
        layers.set(
            SettingSource::Package,
            SettingKey::new("conversion.tone-weight").unwrap(),
            SettingValue::Number(0.0),
        );
        layers.set(
            SettingSource::Package,
            SettingKey::new("conversion.shape-weight").unwrap(),
            SettingValue::Number(0.0),
        );
        let resolved = resolve_settings(&registry, &layers, &Constraints::default()).unwrap();
        assert_eq!(
            validate_semantics(&resolved),
            Err(ConversionSemanticError::ZeroMatcherWeights)
        );

        layers.remove(
            SettingSource::Package,
            &SettingKey::new("conversion.tone-weight").unwrap(),
        );
        layers.set(
            SettingSource::Package,
            SettingKey::new("color.foreground").unwrap(),
            SettingValue::text("#bad"),
        );
        let resolved = resolve_settings(&registry, &layers, &Constraints::default()).unwrap();
        assert_eq!(
            validate_semantics(&resolved),
            Err(ConversionSemanticError::InvalidRgba("color.foreground"))
        );
    }
}
