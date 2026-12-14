//! Scene authoring compiler (`asciiwall build`): author sources to scene 1.4 data.
//!
//! The compiler turns TypeScript and CSS into the declarative scene 1.4 sections that the
//! engine validates; nothing it reads is ever shipped or interpreted at runtime (SEC-007). It is
//! linked only by the CLI. No engine crate depends on it.
//!
//! - [`css`]: the CSS front end (SDK-003): an in-house CSS Syntax Level 3 subset tokenizer and
//!   parser, selectors matched against the scene's layer tree, the cascade, typed values with
//!   dimensional analysis, colours and gradients, `@media`/`@container` condition trees and
//!   `@property`, lowered to [`ascii_program::style::StyleTables`].
//! - [`diag`]: coded diagnostics with source spans, shared by every front end.
//!
//! The TypeScript front end (oxc) is SDK-006 and code generation and linking are SDK-007.

pub mod css;
pub mod diag;

pub use diag::{Code, Diagnostic, Span};
