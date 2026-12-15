//! The CSS front end (SDK-003): a visual CSS subset compiled to the style tables of scene 1.4.
//!
//! The pipeline is [`tokenizer`] (CSS Syntax Level 3, 256 KiB cap) then [`parser`] (rules and
//! declarations, nesting depth 32) then [`selectors`], [`values`], [`media`] and [`cascade`],
//! which assembles [`ascii_program::style::StyleTables`]. Every rejection carries an
//! `SDK-CSSnnn` code and a source span (see [`crate::diagnostics::Code`]).

pub mod cascade;
pub mod color;
pub mod media;
pub mod parser;
pub mod selectors;
pub mod tokenizer;
pub mod tree;
pub mod values;

pub use cascade::{
    CompileFailure, CompiledStyle, MAX_DIAGNOSTICS, StyleInput, compile, compile_with_cancel,
};
pub use tree::{Element, ElementKind, LayerTree, TreeError};
pub use values::{ParamInfo, ParamType};
