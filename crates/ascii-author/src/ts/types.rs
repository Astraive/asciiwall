//! Types of the TypeScript authoring subset.
//!
//! `number` is Q16.16 fixed point, `int` is an exact `i32`, and every other value type is a
//! fixed-size aggregate of those: vectors, colours, glyph indices, records of fixed shape and
//! fixed-length tuples. There are no strings, functions, arrays of unknown length or objects
//! with identity at runtime, so every value has a size known at compile time.

use std::fmt;

use crate::sdk_surface::SdkType;

/// Largest number of fields in one record type.
pub const MAX_RECORD_FIELDS: usize = 32;
/// Largest number of elements in one tuple type.
pub const MAX_TUPLE_ELEMENTS: usize = 16;
/// Deepest nesting of record and tuple types.
pub const MAX_TYPE_DEPTH: usize = 8;

/// A value type.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum Ty {
    /// Q16.16 fixed point.
    Number,
    /// Exact `i32`.
    Int,
    Bool,
    Vec2,
    Vec3,
    /// sRGBA8.
    Color,
    /// Glyph index into the layer's ramp.
    Glyph,
    /// Record of fixed shape; field order is declaration order.
    Record(RecordTy),
    /// Fixed-length tuple.
    Tuple(Vec<Ty>),
    /// The value of a `param.choice`: compared with its option literals only.
    Choice(ChoiceTy),
    /// `null`: only as the "recycle" result of a particle update.
    Null,
    /// `T | null`: only as the result of a particle update.
    Nullable(Box<Ty>),
}

/// Fields of a record type, in declaration order.
#[derive(Clone, Debug, Default, Eq, Hash, PartialEq)]
pub struct RecordTy {
    pub fields: Vec<(String, Ty)>,
}

impl RecordTy {
    #[must_use]
    pub fn field(&self, name: &str) -> Option<(usize, &Ty)> {
        self.fields
            .iter()
            .enumerate()
            .find(|(_, (field, _))| field == name)
            .map(|(index, (_, ty))| (index, ty))
    }

    /// Whether both records have the same fields with the same types, in any order.
    #[must_use]
    pub fn same_shape(&self, other: &Self) -> bool {
        self.fields.len() == other.fields.len()
            && self
                .fields
                .iter()
                .all(|(name, ty)| other.field(name).is_some_and(|(_, other)| other == ty))
    }
}

/// Options of a choice parameter.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct ChoiceTy {
    pub param: String,
    pub options: Vec<String>,
}

impl Ty {
    /// Maps an SDK scalar type to a subset type. Generic, literal and range types have no
    /// value type and return `None`.
    #[must_use]
    pub fn from_sdk(ty: SdkType) -> Option<Self> {
        Some(match ty {
            SdkType::Number => Self::Number,
            SdkType::Int | SdkType::ConstInt => Self::Int,
            SdkType::Bool => Self::Bool,
            SdkType::Vec2 => Self::Vec2,
            SdkType::Vec3 => Self::Vec3,
            SdkType::Color => Self::Color,
            SdkType::Glyph => Self::Glyph,
            SdkType::T | SdkType::StringLiteral | SdkType::Range => return None,
        })
    }

    /// The SDK scalar type of this type, if it is one.
    #[must_use]
    pub fn to_sdk(&self) -> Option<SdkType> {
        Some(match self {
            Self::Number => SdkType::Number,
            Self::Int => SdkType::Int,
            Self::Bool => SdkType::Bool,
            Self::Vec2 => SdkType::Vec2,
            Self::Vec3 => SdkType::Vec3,
            Self::Color => SdkType::Color,
            Self::Glyph => SdkType::Glyph,
            _ => return None,
        })
    }

    #[must_use]
    pub fn is_numeric(&self) -> bool {
        matches!(self, Self::Number | Self::Int)
    }

    #[must_use]
    pub fn is_vector(&self) -> bool {
        matches!(self, Self::Vec2 | Self::Vec3)
    }

    /// Number of `i32` storage words a value occupies.
    #[must_use]
    pub fn words(&self) -> usize {
        match self {
            Self::Number | Self::Int | Self::Bool | Self::Color | Self::Glyph | Self::Choice(_) => {
                1
            }
            Self::Vec2 => 2,
            Self::Vec3 => 3,
            Self::Record(record) => record.fields.iter().map(|(_, ty)| ty.words()).sum(),
            Self::Tuple(elements) => elements.iter().map(Self::words).sum(),
            Self::Null => 0,
            Self::Nullable(inner) => inner.words() + 1,
        }
    }

    /// Whether a value of type `self` may be used where `expected` is required. Records match
    /// by shape (structural typing, as in TypeScript); `null` and `T` fit `T | null`.
    #[must_use]
    pub fn assignable_to(&self, expected: &Self) -> bool {
        match (self, expected) {
            (Self::Record(a), Self::Record(b)) => a.same_shape(b),
            (Self::Null, Self::Nullable(_)) => true,
            (Self::Nullable(a), Self::Nullable(b)) => a.assignable_to(b),
            (Self::Tuple(a), Self::Tuple(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.assignable_to(b))
            }
            (value, Self::Nullable(inner)) => value.assignable_to(inner),
            (a, b) => a == b,
        }
    }
}

impl fmt::Display for Ty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Number => f.write_str("number"),
            Self::Int => f.write_str("int"),
            Self::Bool => f.write_str("boolean"),
            Self::Vec2 => f.write_str("vec2"),
            Self::Vec3 => f.write_str("vec3"),
            Self::Color => f.write_str("Color"),
            Self::Glyph => f.write_str("Glyph"),
            Self::Record(record) => {
                f.write_str("{ ")?;
                for (index, (name, ty)) in record.fields.iter().enumerate() {
                    if index > 0 {
                        f.write_str("; ")?;
                    }
                    write!(f, "{name}: {ty}")?;
                }
                f.write_str(" }")
            }
            Self::Tuple(elements) => {
                f.write_str("[")?;
                for (index, ty) in elements.iter().enumerate() {
                    if index > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{ty}")?;
                }
                f.write_str("]")
            }
            Self::Choice(choice) => {
                for (index, option) in choice.options.iter().enumerate() {
                    if index > 0 {
                        f.write_str(" | ")?;
                    }
                    write!(f, "\"{option}\"")?;
                }
                Ok(())
            }
            Self::Null => f.write_str("null"),
            Self::Nullable(inner) => write!(f, "{inner} | null"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn star() -> RecordTy {
        RecordTy {
            fields: vec![
                ("x".into(), Ty::Number),
                ("y".into(), Ty::Number),
                ("z".into(), Ty::Number),
            ],
        }
    }

    #[test]
    fn records_are_structural_and_nullable_accepts_null() {
        let a = Ty::Record(star());
        let mut reordered = star();
        reordered.fields.reverse();
        assert!(a.assignable_to(&Ty::Record(reordered)));
        let mut fewer = star();
        fewer.fields.pop();
        assert!(!a.assignable_to(&Ty::Record(fewer)));
        let nullable = Ty::Nullable(Box::new(a.clone()));
        assert!(Ty::Null.assignable_to(&nullable));
        assert!(a.assignable_to(&nullable));
        assert!(!Ty::Number.assignable_to(&Ty::Int));
        assert_eq!(a.words(), 3);
        assert_eq!(Ty::Tuple(vec![Ty::Vec3, Ty::Int]).words(), 4);
        assert_eq!(a.to_string(), "{ x: number; y: number; z: number }");
        assert_eq!(
            nullable.to_string(),
            "{ x: number; y: number; z: number } | null"
        );
    }

    #[test]
    fn sdk_types_map_both_ways() {
        for sdk in [
            SdkType::Number,
            SdkType::Int,
            SdkType::Bool,
            SdkType::Vec2,
            SdkType::Vec3,
            SdkType::Color,
            SdkType::Glyph,
        ] {
            assert_eq!(Ty::from_sdk(sdk).unwrap().to_sdk(), Some(sdk));
        }
        assert_eq!(Ty::from_sdk(SdkType::T), None);
    }
}
