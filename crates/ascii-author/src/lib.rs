//! `ascii-author`: the TypeScript and CSS scene authoring compiler front ends.
//!
//! This crate is linked only by the CLI. No engine crate and not the desktop app depend on it,
//! so the parser stack (oxc) never reaches the runtime. Its output is data: a typed HIR that
//! later stages compile into scene 1.4 programs the engine verifies before running. Source text
//! is never executed or packaged (SEC-007).
//!
//! - [`ts`]: the TypeScript front end (SDK-006),
//! - [`css`]: the CSS front end (SDK-003): an in-house CSS Syntax Level 3 subset tokenizer and
//!   parser, selectors matched against the scene's layer tree, the cascade, typed values with
//!   dimensional analysis, colours and gradients, `@media`/`@container` condition trees and
//!   `@property`, lowered to [`ascii_program::style::StyleTables`],
//! - [`link`]: TypeScript `css.*` reads linked to the stylesheet's custom properties and the
//!   scene parameters, and the layer tree the stylesheet is matched against (SDK-007),
//! - [`codegen`]: lowering, optimisation, register allocation and canonical emission of the
//!   verified scene 1.4 document and its source map (SDK-007),
//! - [`sdk_surface`]: the `@asciiwall/sdk` registry shared with the generated declarations,
//! - [`sdk_types`]: the generated `@asciiwall/sdk` type package (SDK-008),
//! - [`diagnostics`]: coded diagnostics with spans and text/JSON rendering.

pub mod codegen;
pub mod css;
pub mod diagnostics;
pub mod link;
pub mod sdk_surface;
pub mod sdk_types;
pub mod ts;

pub use codegen::{
    Build, BuildDiagnostic, BuildInput, BuildOutput, EngineRejection, EngineValidator, SourceKind,
    build, build_validated, build_with,
};
pub use diagnostics::{Code, Diagnostic, Label, Severity, SourceFile, Span};
pub use ts::{TsLimits, TsOutput, check_module, check_module_with, source_too_large};
