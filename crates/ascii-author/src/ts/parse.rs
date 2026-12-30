//! The oxc boundary: input limits, the pre-parse nesting check, parsing and scope analysis.
//!
//! oxc is pre-1.0 and its API changes between releases, so all parser and semantic-builder
//! calls live here; the subset checker and the lowering only read the resulting AST.

use oxc_allocator::Allocator;
use oxc_ast::ast::Program;
use oxc_diagnostics::OxcDiagnostic;
use oxc_parser::{ParseOptions, Parser};
use oxc_semantic::{Semantic, SemanticBuilder};
use oxc_span::SourceType;

use super::TsLimits;
use super::scan::check_nesting;
use crate::diagnostics::{Code, Diagnostic, Span};

/// Byte order mark.
const BOM: char = '\u{feff}';

/// Validates the raw input before anything is allocated for it: size first, then encoding.
pub fn validate_input<'s>(source: &'s [u8], limits: &TsLimits) -> Result<&'s str, Box<Diagnostic>> {
    if source.len() > limits.max_source_bytes {
        return Err(Box::new(source_too_large(source.len() as u64, limits)));
    }
    std::str::from_utf8(source).map_err(|error| {
        let at = error.valid_up_to() as u32;
        Box::new(
            Diagnostic::error(
                Code::Ts012,
                Span::new(at, at + 1),
                "source is not valid UTF-8",
            )
            .with_help("save the file as UTF-8"),
        )
    })
}

/// The diagnostic for a source of `len` bytes over [`TsLimits::max_source_bytes`]. Callers
/// that learn the size from file metadata use it to reject a file without reading it.
pub fn source_too_large(len: u64, limits: &TsLimits) -> Diagnostic {
    Diagnostic::error(
        Code::Ts012,
        Span::new(0, 0),
        format!(
            "source is {len} bytes; the limit is {} bytes",
            limits.max_source_bytes
        ),
    )
    .with_help("split the scene into smaller helpers or move data into CSS")
}

/// Runs the nesting check, parses and analyses scopes, then hands the AST to `check`.
/// Returns `None` (with diagnostics) when the source does not parse.
pub fn with_parsed<R>(
    text: &str,
    limits: &TsLimits,
    diagnostics: &mut Vec<Diagnostic>,
    check: impl FnOnce(&Program<'_>, &Semantic<'_>, u32, &mut Vec<Diagnostic>) -> R,
) -> Option<R> {
    // A leading BOM is not part of the program; spans stay relative to the original text.
    let base = if text.starts_with(BOM) {
        BOM.len_utf8()
    } else {
        0
    };
    let body = &text[base..];
    if let Err(diagnostic) = check_nesting(body, limits.max_scan_nesting, base as u32) {
        diagnostics.push(*diagnostic);
        return None;
    }
    let allocator = Allocator::default();
    let options = ParseOptions {
        allow_return_outside_function: false,
        preserve_parens: true,
        allow_v8_intrinsics: false,
        enable_ident_hashes: true,
    };
    let parsed = Parser::new(&allocator, body, SourceType::ts().with_module(true))
        .with_options(options)
        .parse();
    let shift = |span: oxc_span::Span| Span::new(span.start + base as u32, span.end + base as u32);
    let mut failed = parsed.fatal_error;
    for error in parsed.diagnostics.iter() {
        failed = true;
        diagnostics.push(convert(error, &shift));
    }
    if failed {
        if diagnostics.is_empty() {
            diagnostics.push(Diagnostic::error(
                Code::Ts000,
                Span::new(0, 0),
                "the source could not be parsed",
            ));
        }
        return None;
    }
    let built = SemanticBuilder::new()
        .with_check_syntax_error(true)
        .build(&parsed.program);
    if !built.diagnostics.is_empty() {
        for error in built.diagnostics.iter() {
            diagnostics.push(convert(error, &shift));
        }
        return None;
    }
    // Parser spans are relative to `body`; the checker shifts them by `base`.
    Some(check(
        &parsed.program,
        &built.semantic,
        base as u32,
        diagnostics,
    ))
}

fn convert(error: &OxcDiagnostic, shift: &impl Fn(oxc_span::Span) -> Span) -> Diagnostic {
    let primary = error
        .labels
        .iter()
        .find(|label| label.primary())
        .or_else(|| error.labels.first());
    let span = primary.map_or(Span::new(0, 0), |label| shift(label.span()));
    let mut diagnostic = Diagnostic::error(Code::Ts000, span, error.message.to_string());
    if let Some(label) = primary.and_then(|label| label.label()) {
        diagnostic = diagnostic.with_label(label);
    }
    for label in &error.labels {
        if Some(label) != primary {
            diagnostic = diagnostic.with_secondary(
                shift(label.span()),
                label.label().unwrap_or_default().to_owned(),
            );
        }
    }
    if let Some(help) = &error.help {
        diagnostic = diagnostic.with_help(help.to_string());
    }
    diagnostic
}
