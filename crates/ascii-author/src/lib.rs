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
//! - [`sdk_surface`]: the `@asciiwall/sdk` registry shared with the generated declarations,
//! - [`diagnostics`]: coded diagnostics with spans and text/JSON rendering.

pub mod css;
pub mod diagnostics;
pub mod sdk_surface;
pub mod ts;

pub use diagnostics::{Code, Diagnostic, Label, Severity, SourceFile, Span};
pub use ts::{TsLimits, TsOutput, check_module, check_module_with, source_too_large};
