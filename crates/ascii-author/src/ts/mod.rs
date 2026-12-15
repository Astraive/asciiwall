//! TypeScript front end: parse with oxc, resolve scopes with `oxc_semantic`, enforce the
//! deterministic authoring subset, infer types and lower to a typed HIR.
//!
//! The pipeline runs on a dedicated worker thread with a large stack, after the input passed
//! the size, encoding and nesting checks, so a hostile source fails with a diagnostic instead
//! of overflowing the stack. Nothing here executes the source: TypeScript is only ever data to
//! the compiler (SEC-007).

pub mod hir;
mod lower;
pub mod numeric;
mod parse;
mod scan;
mod scene;
mod subset;
pub mod types;

use std::sync::atomic::{AtomicBool, Ordering};

use crate::diagnostics::{Code, Diagnostic, Span};
use hir::HirModule;

/// Input limits of the TypeScript front end.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TsLimits {
    /// Largest accepted source, in bytes.
    pub max_source_bytes: usize,
    /// Upper bound of the pre-parse nesting estimate (protects the parser's recursion).
    pub max_scan_nesting: u32,
    /// Deepest accepted AST nesting (statements, expressions and types).
    pub max_ast_depth: u32,
    /// Longest identifier, in bytes.
    pub max_identifier_bytes: usize,
    /// Longest string literal, in bytes of source text.
    pub max_string_bytes: usize,
    /// Longest numeric literal, in bytes of source text.
    pub max_numeric_bytes: usize,
    /// Most author functions in one module.
    pub max_functions: usize,
    /// Most HIR nodes in one program after inlining.
    pub max_program_nodes: u32,
    /// Most diagnostics reported before the front end stops.
    pub max_diagnostics: usize,
}

impl TsLimits {
    pub const DEFAULT: Self = Self {
        max_source_bytes: 512 * 1024,
        max_scan_nesting: 4_096,
        max_ast_depth: 256,
        max_identifier_bytes: 256,
        max_string_bytes: 4_096,
        max_numeric_bytes: 64,
        max_functions: 256,
        max_program_nodes: 32_768,
        max_diagnostics: 64,
    };
}

impl Default for TsLimits {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Stack of the front-end worker thread. It is reserved address space, committed on demand;
/// the nesting check keeps the parser's recursion far below it.
pub const WORKER_STACK_BYTES: usize = 256 * 1024 * 1024;

/// Result of checking one module.
#[derive(Clone, Debug)]
pub struct TsOutput {
    /// The typed HIR, present only when there are no errors.
    pub module: Option<HirModule>,
    pub diagnostics: Vec<Diagnostic>,
    /// The run stopped because the cancel flag was raised.
    pub cancelled: bool,
}

impl TsOutput {
    #[must_use]
    pub fn has_errors(&self) -> bool {
        self.diagnostics.iter().any(Diagnostic::is_error)
    }
}

/// The SDK-TS012 diagnostic for a source of `len` bytes over `limits.max_source_bytes`, for
/// callers that know a file's size from its metadata and must not read all of it.
#[must_use]
pub fn source_too_large(len: u64, limits: &TsLimits) -> Diagnostic {
    parse::source_too_large(len, limits)
}

/// Checks a TypeScript scene module and lowers it to HIR.
#[must_use]
pub fn check_module(source: &[u8]) -> TsOutput {
    check_module_with(source, &TsLimits::DEFAULT, &AtomicBool::new(false))
}

/// [`check_module`] with explicit limits and a cancel flag polled during checking.
#[must_use]
pub fn check_module_with(source: &[u8], limits: &TsLimits, cancel: &AtomicBool) -> TsOutput {
    let text = match parse::validate_input(source, limits) {
        Ok(text) => text,
        Err(diagnostic) => {
            return TsOutput {
                module: None,
                diagnostics: vec![*diagnostic],
                cancelled: false,
            };
        }
    };
    let spawned = std::thread::scope(|scope| {
        std::thread::Builder::new()
            .name("ascii-author-ts".to_owned())
            .stack_size(WORKER_STACK_BYTES)
            .spawn_scoped(scope, || run(text, limits, cancel))
            .map(|handle| handle.join())
    });
    match spawned {
        Ok(Ok(output)) => output,
        Ok(Err(_)) => internal_error("the TypeScript front end failed unexpectedly"),
        Err(_) => internal_error("could not start the TypeScript front-end thread"),
    }
}

fn internal_error(message: &str) -> TsOutput {
    TsOutput {
        module: None,
        diagnostics: vec![Diagnostic::error(Code::Ts012, Span::new(0, 0), message)],
        cancelled: false,
    }
}

fn run(text: &str, limits: &TsLimits, cancel: &AtomicBool) -> TsOutput {
    let mut diagnostics = Vec::new();
    let mut cancelled = false;
    let module = parse::with_parsed(
        text,
        limits,
        &mut diagnostics,
        |program, semantic, base, diagnostics| {
            let checked = subset::check(program, semantic, base, limits, diagnostics);
            if diagnostics.iter().any(Diagnostic::is_error) || cancel.load(Ordering::Relaxed) {
                cancelled = cancel.load(Ordering::Relaxed);
                return None;
            }
            let module = lower::lower(
                program,
                semantic,
                base,
                limits,
                &checked,
                cancel,
                diagnostics,
            );
            cancelled = cancel.load(Ordering::Relaxed);
            module
        },
    )
    .flatten();
    diagnostics.sort_by_key(|diagnostic| (diagnostic.primary.span.start, diagnostic.code));
    diagnostics.dedup();
    if diagnostics.len() > limits.max_diagnostics {
        diagnostics.truncate(limits.max_diagnostics);
    }
    let failed = diagnostics.iter().any(Diagnostic::is_error) || cancelled;
    TsOutput {
        module: if failed { None } else { module },
        diagnostics,
        cancelled,
    }
}
