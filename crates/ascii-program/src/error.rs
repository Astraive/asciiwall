//! Typed decode and binding errors that always carry an RFC 6901 JSON pointer.

use std::fmt;

/// Stable classification of a rejected scene 1.4 program document.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ErrorCode {
    /// A JSON value has the wrong type (for example a string where an integer is required).
    WrongType,
    /// A JSON float appears where only integers are allowed.
    FloatLiteral,
    /// An integer is outside the range of its field.
    OutOfRange,
    /// A required field is missing.
    MissingField,
    /// A field is not part of the closed shape.
    UnknownField,
    /// A string is not a valid identifier, name, colour or text for its field.
    InvalidName,
    /// A keyword or enumerated string is not in its closed set.
    UnknownKeyword,
    /// A mnemonic is not in the IR version's closed opcode table.
    UnknownMnemonic,
    /// An intrinsic name is not in the IR version's closed intrinsic table.
    UnknownIntrinsic,
    /// An op has the wrong number of operands.
    OperandCount,
    /// An operand has the wrong kind (for example a name where a register index is required).
    OperandKind,
    /// `if`/`else`/`end` or `loop`/`end` do not balance, or `break_if`/`continue_if` sit outside a loop.
    UnbalancedControl,
    /// An op, load or output is not allowed in the program's role.
    RoleViolation,
    /// A program, parameter, custom property, state field, node, widget, condition,
    /// keyframes, animation or transition reference does not resolve.
    DanglingReference,
    /// A reference resolves to an item of the wrong kind (for example a field program used
    /// as a particle updater).
    ReferenceKind,
    /// Two items share an identifier that must be unique.
    DuplicateId,
    /// A static limit from the design is exceeded.
    LimitExceeded,
    /// A value is structurally valid but inconsistent (for example `min > max`).
    Inconsistent,
    /// The program's `ir_version` is not supported.
    UnsupportedIrVersion,
    /// An indexed table entry is never referenced, so it is dead data.
    Unreferenced,
    /// Decoding was cancelled through the caller's token.
    Cancelled,
}

impl ErrorCode {
    /// Stable kebab-case code for machine-readable diagnostics.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WrongType => "wrong-type",
            Self::FloatLiteral => "float-literal",
            Self::OutOfRange => "out-of-range",
            Self::MissingField => "missing-field",
            Self::UnknownField => "unknown-field",
            Self::InvalidName => "invalid-name",
            Self::UnknownKeyword => "unknown-keyword",
            Self::UnknownMnemonic => "unknown-mnemonic",
            Self::UnknownIntrinsic => "unknown-intrinsic",
            Self::OperandCount => "operand-count",
            Self::OperandKind => "operand-kind",
            Self::UnbalancedControl => "unbalanced-control",
            Self::RoleViolation => "role-violation",
            Self::DanglingReference => "dangling-reference",
            Self::ReferenceKind => "reference-kind",
            Self::DuplicateId => "duplicate-id",
            Self::LimitExceeded => "limit-exceeded",
            Self::Inconsistent => "inconsistent",
            Self::UnsupportedIrVersion => "unsupported-ir-version",
            Self::Unreferenced => "unreferenced",
            Self::Cancelled => "cancelled",
        }
    }
}

/// A rejected scene 1.4 program document.
///
/// `pointer` is an RFC 6901 JSON pointer into the scene document (for example
/// `/programs/0/ops/3/1`), so tools can point at the offending value.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProgramError {
    pub pointer: String,
    pub code: ErrorCode,
    pub detail: &'static str,
}

impl fmt::Display for ProgramError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let pointer = if self.pointer.is_empty() {
            "/"
        } else {
            &self.pointer
        };
        write!(f, "{pointer}: {} ({})", self.detail, self.code.as_str())
    }
}

impl std::error::Error for ProgramError {}

/// One segment of a JSON pointer.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Seg<'a> {
    Key(&'a str),
    Index(usize),
}

/// A JSON pointer built as a borrowed linked list, so the success path never allocates.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Path<'a> {
    parent: Option<&'a Path<'a>>,
    seg: Option<Seg<'a>>,
}

impl<'a> Path<'a> {
    pub(crate) const ROOT: Path<'static> = Path {
        parent: None,
        seg: None,
    };

    pub(crate) fn key(&'a self, key: &'a str) -> Path<'a> {
        Path {
            parent: Some(self),
            seg: Some(Seg::Key(key)),
        }
    }

    pub(crate) fn index(&'a self, index: usize) -> Path<'a> {
        Path {
            parent: Some(self),
            seg: Some(Seg::Index(index)),
        }
    }

    /// Renders the RFC 6901 pointer (`~` and `/` in keys are escaped as `~0` and `~1`).
    pub(crate) fn render(&self) -> String {
        let mut segments = Vec::new();
        let mut cursor = Some(self);
        while let Some(path) = cursor {
            if let Some(seg) = path.seg {
                segments.push(seg);
            }
            cursor = path.parent;
        }
        let mut out = String::new();
        for seg in segments.iter().rev() {
            out.push('/');
            match seg {
                Seg::Key(key) => {
                    for c in key.chars() {
                        match c {
                            '~' => out.push_str("~0"),
                            '/' => out.push_str("~1"),
                            other => out.push(other),
                        }
                    }
                }
                Seg::Index(index) => out.push_str(&index.to_string()),
            }
        }
        out
    }

    pub(crate) fn err(&self, code: ErrorCode, detail: &'static str) -> ProgramError {
        ProgramError {
            pointer: self.render(),
            code,
            detail,
        }
    }
}

/// Builds an error at a pointer that is already rendered (used by binding checks that
/// address node positions supplied by the caller).
pub(crate) fn err_at(pointer: String, code: ErrorCode, detail: &'static str) -> ProgramError {
    ProgramError {
        pointer,
        code,
        detail,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_rfc6901_pointers_with_escapes() {
        let root = Path::ROOT;
        assert_eq!(root.render(), "");
        let programs = root.key("programs");
        let first = programs.index(0);
        let odd = first.key("a/b~c");
        assert_eq!(odd.render(), "/programs/0/a~1b~0c");
        let error = odd.err(ErrorCode::UnknownField, "field is not allowed");
        assert_eq!(
            error.to_string(),
            "/programs/0/a~1b~0c: field is not allowed (unknown-field)"
        );
        assert_eq!(
            root.err(ErrorCode::WrongType, "x").to_string(),
            "/: x (wrong-type)"
        );
    }
}
