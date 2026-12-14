//! Scene 1.4 program IR: author parameters, programs, provenance and the parameters of the
//! three program node kinds. Everything here is data; nothing is evaluated as text.

use std::fmt;

use crate::opcodes::{
    CellField, Intrinsic, Opcode, OutField, PointerField, RegType, Role, TimeField,
};
use crate::style::StyleTables;

/// Engine feature implied by, and required for, every scene 1.4 program section and node kind.
pub const SCENE_PROGRAM_FEATURE: &str = "scene-program-v1";

/// Longest identifier, matching the scene node id pattern `^[a-z][a-z0-9-]{0,63}$`.
pub const MAX_IDENT_BYTES: usize = 64;

/// An identifier with the scene node id shape: `^[a-z][a-z0-9-]{0,63}$`.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Ident(Box<str>);

impl Ident {
    /// Validates and wraps an identifier.
    #[must_use]
    pub fn new(text: &str) -> Option<Self> {
        is_ident(text).then(|| Self(text.into()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Ident {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

pub(crate) fn is_ident(text: &str) -> bool {
    let bytes = text.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= MAX_IDENT_BYTES
        && bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

/// A custom property name: `--` followed by an identifier.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct CustomName(Box<str>);

impl CustomName {
    #[must_use]
    pub fn new(text: &str) -> Option<Self> {
        text.strip_prefix("--")
            .is_some_and(is_ident)
            .then(|| Self(text.into()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// `--param-*` is reserved for the read-only author parameter properties.
    #[must_use]
    pub fn is_reserved(&self) -> bool {
        self.0.starts_with("--param-")
    }
}

impl fmt::Display for CustomName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Display text (labels, descriptions, text widgets): bounded Unicode without control or
/// bidirectional formatting characters. It is shown through the safe text path, never
/// interpreted.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct Text(Box<str>);

impl Text {
    #[must_use]
    pub fn new(text: &str, max_scalars: usize) -> Option<Self> {
        let mut count = 0usize;
        for c in text.chars() {
            count += 1;
            if count > max_scalars || !is_display_char(c) {
                return None;
            }
        }
        (count > 0).then(|| Self(text.into()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

pub(crate) fn is_display_char(c: char) -> bool {
    !c.is_control()
        && !matches!(c,
            '\u{200e}' | '\u{200f}' | '\u{061c}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}'
            | '\u{feff}')
}

/// Build provenance. The engine ignores it for behaviour and never skips a check because of it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Authoring {
    pub compiler: Ident,
    /// Semantic version of the compiler.
    pub compiler_version: Box<str>,
    pub ir_version: u32,
    /// SHA-256 of the build inputs.
    pub input_sha256: [u8; 32],
}

/// Type, default and bounds of an author parameter. Numbers are Q16.16 raw values.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ParamKind {
    Number {
        default: i32,
        min: i32,
        max: i32,
        step: Option<i32>,
    },
    Int {
        default: i32,
        min: i32,
        max: i32,
        step: Option<i32>,
    },
    Bool {
        default: bool,
    },
    Color {
        default: [u8; 4],
    },
    Choice {
        default: Ident,
        options: Vec<Ident>,
    },
}

impl ParamKind {
    #[must_use]
    pub const fn key(&self) -> &'static str {
        match self {
            Self::Number { .. } => "number",
            Self::Int { .. } => "int",
            Self::Bool { .. } => "bool",
            Self::Color { .. } => "color",
            Self::Choice { .. } => "choice",
        }
    }
}

/// One author parameter. It is also the read-only custom property `--param-<id>` on `:root`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ParamDecl {
    pub id: Ident,
    pub kind: ParamKind,
    pub label: Text,
    pub group: Option<Text>,
    pub description: Option<Text>,
}

/// Longest parameter label, in Unicode scalar values.
pub const MAX_LABEL_SCALARS: usize = 80;
/// Longest parameter group, in Unicode scalar values.
pub const MAX_GROUP_SCALARS: usize = 40;
/// Longest parameter description, in Unicode scalar values.
pub const MAX_DESCRIPTION_SCALARS: usize = 200;

/// One decoded operand.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Operand {
    /// Register index (destination or source).
    Reg(u16),
    /// Constant-pool index.
    Const(u16),
    /// Loop trip count.
    Trip(u16),
    /// `noise.fbm2` octave count.
    Octaves(u16),
    Param(Ident),
    Var(CustomName),
    State(Ident),
    Cell(CellField),
    Time(TimeField),
    Pointer(PointerField),
    Out(OutField),
    Intrinsic(Intrinsic),
}

/// One op: a mnemonic from the closed table and its operands, in encoding order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Op {
    pub opcode: Opcode,
    pub operands: Vec<Operand>,
}

/// One compiled program.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Program {
    pub id: Ident,
    pub role: Role,
    pub ir_version: u32,
    pub regs: Vec<RegType>,
    /// Constant pool: Q16.16 raw values or `i32`, typed by the register they are loaded into.
    pub consts: Vec<i32>,
    pub ops: Vec<Op>,
}

impl Program {
    /// Whether any op loads pointer input (which the verifier gates on the consented pointer
    /// capability).
    #[must_use]
    pub fn reads_pointer(&self) -> bool {
        self.ops.iter().any(|op| op.opcode == Opcode::LdPointer)
    }

    /// Particle state fields loaded or stored by the program, with their op index.
    pub fn state_fields(&self) -> impl Iterator<Item = (usize, usize, &Ident)> {
        self.ops.iter().enumerate().flat_map(|(index, op)| {
            op.operands
                .iter()
                .enumerate()
                .filter_map(move |(position, operand)| match operand {
                    Operand::State(name) => Some((index, position, name)),
                    _ => None,
                })
        })
    }
}

/// The four scene 1.4 top-level sections. A section that is absent from the document is
/// `None`; any present section implies [`SCENE_PROGRAM_FEATURE`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SceneProgram {
    pub authoring: Option<Authoring>,
    pub params: Option<Vec<ParamDecl>>,
    pub style: Option<StyleTables>,
    pub programs: Option<Vec<Program>>,
}

impl SceneProgram {
    /// Declared author parameters (empty when the section is absent).
    #[must_use]
    pub fn params(&self) -> &[ParamDecl] {
        self.params.as_deref().unwrap_or_default()
    }

    /// Compiled programs (empty when the section is absent).
    #[must_use]
    pub fn programs(&self) -> &[Program] {
        self.programs.as_deref().unwrap_or_default()
    }

    #[must_use]
    pub fn param(&self, id: &str) -> Option<&ParamDecl> {
        self.params().iter().find(|param| param.id.as_str() == id)
    }

    #[must_use]
    pub fn program(&self, id: &str) -> Option<&Program> {
        self.programs()
            .iter()
            .find(|program| program.id.as_str() == id)
    }

    /// Whether any section is present.
    #[must_use]
    pub fn has_sections(&self) -> bool {
        self.authoring.is_some()
            || self.params.is_some()
            || self.style.is_some()
            || self.programs.is_some()
    }
}

/// The three scene 1.4 node kinds. All are zero-input sources with a character-frame output.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ProgramNodeKind {
    ProgramField,
    ParticleSystem,
    OverlayLayout,
}

impl ProgramNodeKind {
    pub const ALL: [Self; 3] = [
        Self::ProgramField,
        Self::ParticleSystem,
        Self::OverlayLayout,
    ];

    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::ProgramField => "program-field",
            Self::ParticleSystem => "particle-system",
            Self::OverlayLayout => "overlay-layout",
        }
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.key() == text)
    }
}

/// Parameters of a `program-field` node.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProgramFieldParams {
    /// A `field` program.
    pub program: Ident,
}

/// Parameters of a `particle-system` node.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ParticleSystemParams {
    /// Pool size, allocated once at activation.
    pub capacity: u32,
    /// State field names of one particle record.
    pub state: Vec<Ident>,
    pub spawn: Ident,
    pub update: Ident,
    pub draw: Ident,
    /// Respawns per fixed step, `1..=capacity`.
    pub emit_per_step_max: u32,
    /// An `int` parameter that sets the live count (clamped to `capacity`).
    pub active_param: Option<Ident>,
}

/// Overlay widget kinds.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum WidgetKind {
    Box,
    Text,
    Clock,
}

impl WidgetKind {
    pub const ALL: [Self; 3] = [Self::Box, Self::Text, Self::Clock];

    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Box => "box",
            Self::Text => "text",
            Self::Clock => "clock",
        }
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.key() == text)
    }
}

/// The SCN-010 reviewed clock-format allowlist, reused verbatim.
pub const CLOCK_FORMATS: &[&str] = &["HH:mm", "HH:mm:ss", "hh:mm a", "yyyy-MM-dd", "dd.MM.yyyy"];

/// One overlay widget. Widgets are stored flat in pre-order: the root box is entry 0 and has
/// no parent; every other widget names an earlier box as its parent, so the tree is acyclic
/// and bounded without recursion.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Widget {
    pub id: Ident,
    pub kind: WidgetKind,
    pub parent: Option<u16>,
    /// `text` widgets only.
    pub text: Option<Text>,
    /// `clock` widgets only: one of [`CLOCK_FORMATS`].
    pub format: Option<&'static str>,
}

/// Parameters of an `overlay-layout` node.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OverlayLayoutParams {
    pub widgets: Vec<Widget>,
}

impl OverlayLayoutParams {
    #[must_use]
    pub fn widget(&self, id: &str) -> Option<&Widget> {
        self.widgets.iter().find(|widget| widget.id.as_str() == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_follow_the_node_id_pattern() {
        assert!(Ident::new("a").is_some());
        assert!(Ident::new("stars-update-2").is_some());
        assert!(Ident::new(&format!("a{}", "b".repeat(63))).is_some());
        for bad in ["", "A", "1a", "-a", "a_b", "a.b", "a b", "é"] {
            assert!(Ident::new(bad).is_none(), "{bad:?}");
        }
        assert!(Ident::new(&format!("a{}", "b".repeat(64))).is_none());
        assert!(CustomName::new("--warp").is_some());
        assert!(CustomName::new("--param-speed").unwrap().is_reserved());
        for bad in ["warp", "-warp", "--", "--Warp", "--1"] {
            assert!(CustomName::new(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn display_text_rejects_control_and_bidi_characters() {
        assert!(Text::new("Speed", 80).is_some());
        assert!(Text::new("Sternfarbe ✦", 80).is_some());
        assert!(Text::new("", 80).is_none());
        assert!(Text::new("abc", 2).is_none());
        for bad in ["a\nb", "a\u{0}b", "a\u{202e}b", "a\u{2066}b", "a\u{feff}"] {
            assert!(Text::new(bad, 80).is_none(), "{bad:?}");
        }
    }
}
