//! Overlay widget layout values (SDK-005): grid track lists and line placements.
//!
//! `grid-template-columns` and `grid-template-rows` take `none` or up to sixteen tracks: lengths
//! (including percentages, `calc()` and `var()`), non-negative `fr` weights, `auto`, and
//! `repeat(<integer>, <track>+)` with a constant count, which is expanded here. `grid-column` and
//! `grid-row` take `auto`, one line number, or `<start> / <end>` line numbers (negative numbers
//! count from the end; `0` is not a line). There is no `span`, no named lines and no implicit
//! tracks: placements outside the explicit grid are clamped by the layout.

use ascii_program::limits::MAX_VALUE_LIST;
use ascii_program::style::{Keyword, Leaf, Term, Value};
use ascii_program::style_math::Dimension;

use crate::css::parser::{Cv, Function, span_of, trim};
use crate::css::tokenizer::TokenKind;
use crate::css::values::{TypeCx, parse_terms, scalar_term};
use crate::diagnostics::{Code, Diagnostic, Span};

/// The layout properties whose values are lowered here rather than by the value lowering.
pub const LAYOUT_PROPERTIES: &[&str] = &[
    "grid-template-columns",
    "grid-template-rows",
    "grid-column",
    "grid-row",
];

fn invalid(span: Span, message: impl Into<String>) -> Diagnostic {
    Diagnostic::error(Code::Css010, span, message)
}

fn keyword(word: &str) -> Term {
    Term::Leaf(Leaf::Kw(
        Keyword::parse(word).expect("layout keywords are in the closed keyword table"),
    ))
}

/// Lowers a track list.
///
/// # Errors
///
/// `SDK-CSS010` for malformed tracks, negative `fr`, a non-constant or non-positive `repeat()`
/// count, and `SDK-CSS020` beyond sixteen tracks.
pub fn tracks(values: &[Cv], span: Span, cx: &TypeCx<'_>) -> Result<Value, Diagnostic> {
    let items: Vec<&Cv> = values.iter().filter(|v| !v.is_whitespace()).collect();
    if let [single] = items.as_slice()
        && single
            .ident()
            .is_some_and(|word| word.eq_ignore_ascii_case("none"))
    {
        return Ok(Value::Term(keyword("none")));
    }
    if items.is_empty() {
        return Err(invalid(span, "missing track list"));
    }
    let mut out = Vec::new();
    for item in items {
        track_or_repeat(item, cx, &mut out, span)?;
    }
    Ok(match <[Term; 1]>::try_from(out) {
        Ok([single]) => Value::Term(single),
        Err(list) => Value::List(list),
    })
}

fn push(out: &mut Vec<Term>, term: Term, span: Span) -> Result<(), Diagnostic> {
    if out.len() == MAX_VALUE_LIST {
        return Err(Diagnostic::error(
            Code::Css020,
            span,
            format!("a grid has at most {MAX_VALUE_LIST} tracks per axis"),
        ));
    }
    out.push(term);
    Ok(())
}

fn track_or_repeat(
    item: &Cv,
    cx: &TypeCx<'_>,
    out: &mut Vec<Term>,
    span: Span,
) -> Result<(), Diagnostic> {
    if let Cv::Function(function) = item
        && function.name.eq_ignore_ascii_case("repeat")
    {
        return repeat(function, cx, out);
    }
    let term = track(item, cx)?;
    push(out, term, span)
}

fn repeat(function: &Function, cx: &TypeCx<'_>, out: &mut Vec<Term>) -> Result<(), Diagnostic> {
    let mut parts = function
        .args
        .split(|value| value.kind() == Some(&TokenKind::Comma))
        .map(trim);
    let count = parts.next().unwrap_or_default();
    let body = parts.next().unwrap_or_default();
    if parts.next().is_some() || body.is_empty() {
        return Err(invalid(
            function.span,
            "repeat() takes a count and a track list",
        ));
    }
    let count = match count {
        [value] => match value.kind() {
            Some(TokenKind::Number(number)) => number.to_integer(),
            _ => None,
        },
        _ => None,
    }
    .filter(|count| (1..=MAX_VALUE_LIST as i32).contains(count))
    .ok_or_else(|| {
        invalid(
            span_of(count, function.span),
            "repeat() needs a constant integer count from 1 to 16",
        )
        .with_help("auto-fill and auto-fit need implicit tracks, which overlays do not have")
    })?;
    let mut inner = Vec::new();
    for value in body.iter().filter(|v| !v.is_whitespace()) {
        if matches!(value, Cv::Function(f) if f.name.eq_ignore_ascii_case("repeat")) {
            return Err(invalid(value.span(), "repeat() does not nest"));
        }
        inner.push(track(value, cx)?);
    }
    for _ in 0..count {
        for term in &inner {
            push(out, term.clone(), function.span)?;
        }
    }
    Ok(())
}

fn track(value: &Cv, cx: &TypeCx<'_>) -> Result<Term, Diagnostic> {
    let span = value.span();
    if let Some(word) = value.ident() {
        return if word.eq_ignore_ascii_case("auto") {
            Ok(keyword("auto"))
        } else {
            Err(invalid(span, format!("`{word}` is not a track size"))
                .with_help("tracks are lengths, percentages, fr weights or auto"))
        };
    }
    if let Some(TokenKind::Dimension(number, unit)) = value.kind()
        && unit.eq_ignore_ascii_case("fr")
    {
        return match number.to_q16() {
            Some(weight) if weight >= 0 => Ok(Term::Leaf(Leaf::Fr(weight))),
            _ => Err(invalid(span, "fr weights are between 0 and 32767")),
        };
    }
    let terms = parse_terms(std::slice::from_ref(value))?;
    match terms.as_slice() {
        [expr] => scalar_term(expr, Dimension::Length, cx),
        _ => Err(invalid(span, "expected one track size")),
    }
}

/// Lowers a line placement: `auto`, `<line>` or `<line> / <line>`.
///
/// # Errors
///
/// `SDK-CSS010` for anything else, `span`, named lines and line `0`.
pub fn placement(values: &[Cv], span: Span) -> Result<Value, Diagnostic> {
    let items: Vec<&Cv> = values.iter().filter(|v| !v.is_whitespace()).collect();
    let line = |value: &Cv| -> Result<Term, Diagnostic> {
        if value
            .ident()
            .is_some_and(|word| word.eq_ignore_ascii_case("auto"))
        {
            return Ok(keyword("auto"));
        }
        match value.kind() {
            Some(TokenKind::Number(number)) => match number.to_integer() {
                Some(0) => Err(invalid(
                    value.span(),
                    "grid lines are numbered from 1 (or -1)",
                )),
                Some(line) if line.unsigned_abs() <= 64 => Ok(Term::Leaf(Leaf::Int(line))),
                _ => Err(invalid(
                    value.span(),
                    "a grid line is an integer from -64 to 64",
                )),
            },
            _ => Err(
                invalid(value.span(), "expected a grid line number or `auto`")
                    .with_help("there are no named lines or `span` in overlay grids"),
            ),
        }
    };
    match items.as_slice() {
        [single] => Ok(Value::Term(line(single)?)),
        [start, slash, end] if slash.is_delim('/') => {
            Ok(Value::List(vec![line(start)?, line(end)?]))
        }
        [] => Err(invalid(span, "missing grid placement")),
        _ => Err(invalid(span, "expected `<line>` or `<line> / <line>`")),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::css::parser::component_values;
    use crate::css::tokenizer::tokenize;
    use ascii_program::fixed::ONE;
    use ascii_program::style::Unit;

    fn cvs(text: &str) -> Vec<Cv> {
        component_values(&tokenize(text).unwrap()).unwrap()
    }

    fn with_cx<T>(f: impl FnOnce(&TypeCx<'_>) -> T) -> T {
        let customs = BTreeMap::new();
        f(&TypeCx {
            customs: &customs,
            params: &[],
        })
    }

    #[test]
    fn tracks_expand_repeat_and_keep_fr_weights() {
        with_cx(|cx| {
            let value = tracks(&cvs("10ch repeat(2, 1fr auto) 0fr"), Span::default(), cx).unwrap();
            let Value::List(list) = value else {
                panic!("list")
            };
            assert_eq!(list.len(), 6);
            assert_eq!(
                list[0],
                Term::Leaf(Leaf::Len {
                    value: 10 * ONE,
                    unit: Unit::Ch
                })
            );
            assert_eq!(list[1], Term::Leaf(Leaf::Fr(ONE)));
            assert_eq!(list[2], keyword("auto"));
            assert_eq!(list[5], Term::Leaf(Leaf::Fr(0)));
            assert_eq!(
                tracks(&cvs("none"), Span::default(), cx).unwrap(),
                Value::Term(keyword("none"))
            );
            for bad in [
                "-1fr",
                "repeat(0, 1fr)",
                "repeat(auto-fill, 1fr)",
                "min-content",
                "repeat(2, repeat(2, 1fr))",
            ] {
                assert_eq!(
                    tracks(&cvs(bad), Span::default(), cx).unwrap_err().code,
                    Code::Css010,
                    "{bad}"
                );
            }
            assert_eq!(
                tracks(&cvs("repeat(9, 1fr 1fr)"), Span::default(), cx)
                    .unwrap_err()
                    .code,
                Code::Css020
            );
        });
    }

    #[test]
    fn placements_are_line_numbers() {
        assert_eq!(
            placement(&cvs("2 / -1"), Span::default()).unwrap(),
            Value::List(vec![Term::Leaf(Leaf::Int(2)), Term::Leaf(Leaf::Int(-1))])
        );
        assert_eq!(
            placement(&cvs("auto"), Span::default()).unwrap(),
            Value::Term(keyword("auto"))
        );
        for bad in ["0", "span 2", "a / b", "1 / 2 / 3", "1.5"] {
            assert_eq!(
                placement(&cvs(bad), Span::default()).unwrap_err().code,
                Code::Css010,
                "{bad}"
            );
        }
    }
}
