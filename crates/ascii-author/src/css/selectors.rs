//! Selectors of the subset and their matching against the layer tree.
//!
//! Accepted: `:root`, `#id`, `.class`, layer-type selectors (`field`, `particles`, `overlay`,
//! `builtin`, `group`) and widget-type selectors (`box`, `text`, `clock`), compound selectors,
//! and the descendant and child combinators. Specificity is the standard `(ids, classes and
//! pseudo-classes, types)` triple. Everything else (`:hover` and every other pseudo-class,
//! pseudo-elements, attribute selectors, `*`, sibling combinators, namespaces, nesting `&`) is
//! rejected with `SDK-CSS005`.

use ascii_program::ir::Ident;

use crate::css::parser::{Cv, span_of};
use crate::css::tokenizer::TokenKind;
use crate::css::tree::{ElementKind, LayerTree};
use crate::diag::{Code, Diagnostic, Span};

/// Largest compound count of one complex selector.
pub const MAX_COMPOUNDS: usize = 8;
/// Largest selector count of one selector list.
pub const MAX_SELECTORS: usize = 32;

/// One compound selector.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Compound {
    pub root: bool,
    pub kind: Option<ElementKind>,
    pub id: Option<Ident>,
    pub classes: Vec<Ident>,
}

/// A combinator between two compounds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Combinator {
    Descendant,
    Child,
}

/// Selector specificity `(a, b, c)`.
pub type Specificity = (u16, u16, u16);

/// One complex selector: compounds joined by combinators (`combinators[i]` joins compounds `i`
/// and `i + 1`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Selector {
    pub compounds: Vec<Compound>,
    pub combinators: Vec<Combinator>,
    pub specificity: Specificity,
    pub span: Span,
}

/// What a selector matched: the virtual root (`:root`) or a tree element.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum Target {
    Root,
    Element(usize),
}

fn unsupported(span: Span, message: impl Into<String>) -> Diagnostic {
    Diagnostic::new(Code::UnsupportedSelector, span, message)
}

fn name(text: &str, span: Span, what: &str) -> Result<Ident, Diagnostic> {
    Ident::new(text).ok_or_else(|| {
        unsupported(
            span,
            format!("{what} `{text}` is not a lowercase identifier"),
        )
        .with_help("layer ids and classes match ^[a-z][a-z0-9-]{0,63}$")
    })
}

/// Parses a selector list prelude.
///
/// # Errors
///
/// `SDK-CSS005` for selectors outside the subset; `SDK-CSS003` for malformed selectors;
/// `SDK-CSS020` beyond the compound or selector limits.
pub fn parse_list(prelude: &[Cv], rule_span: Span) -> Result<Vec<Selector>, Diagnostic> {
    let mut selectors = Vec::new();
    for part in prelude.split(|value| value.kind() == Some(&TokenKind::Comma)) {
        let part = crate::css::parser::trim(part);
        if part.is_empty() {
            return Err(Diagnostic::new(Code::Syntax, rule_span, "empty selector"));
        }
        if selectors.len() >= MAX_SELECTORS {
            return Err(Diagnostic::new(
                Code::LimitExceeded,
                span_of(part, rule_span),
                format!("more than {MAX_SELECTORS} selectors in one list"),
            ));
        }
        selectors.push(parse_complex(part)?);
    }
    Ok(selectors)
}

fn parse_complex(values: &[Cv]) -> Result<Selector, Diagnostic> {
    let span = span_of(values, Span::default());
    let mut compounds: Vec<Compound> = Vec::new();
    let mut combinators = Vec::new();
    let mut current: Option<Compound> = None;
    let mut pending: Option<Combinator> = None;
    let mut index = 0;
    let finish = |current: &mut Option<Compound>,
                  compounds: &mut Vec<Compound>,
                  combinators: &mut Vec<Combinator>,
                  pending: &mut Option<Combinator>,
                  at: Span|
     -> Result<(), Diagnostic> {
        if let Some(compound) = current.take() {
            if !compounds.is_empty() {
                combinators.push(pending.take().unwrap_or(Combinator::Descendant));
            }
            if compounds.len() >= MAX_COMPOUNDS {
                return Err(Diagnostic::new(
                    Code::LimitExceeded,
                    at,
                    format!("more than {MAX_COMPOUNDS} compound selectors"),
                ));
            }
            compounds.push(compound);
        }
        Ok(())
    };
    while index < values.len() {
        let value = &values[index];
        let at = value.span();
        match value {
            Cv::Token(token) => match &token.kind {
                TokenKind::Whitespace => {
                    finish(
                        &mut current,
                        &mut compounds,
                        &mut combinators,
                        &mut pending,
                        at,
                    )?;
                }
                TokenKind::Delim('>') => {
                    finish(
                        &mut current,
                        &mut compounds,
                        &mut combinators,
                        &mut pending,
                        at,
                    )?;
                    if compounds.is_empty() || pending.is_some() {
                        return Err(Diagnostic::new(
                            Code::Syntax,
                            at,
                            "misplaced `>` combinator",
                        ));
                    }
                    pending = Some(Combinator::Child);
                }
                TokenKind::Delim(c @ ('+' | '~')) => {
                    return Err(unsupported(
                        at,
                        format!("sibling combinator `{c}` is not supported"),
                    )
                    .with_help("layers are matched by id, class, type and ancestry only"));
                }
                TokenKind::Delim('*') => {
                    return Err(
                        unsupported(at, "the universal selector `*` is not supported")
                            .with_help("use :root for inherited values, or a class"),
                    );
                }
                TokenKind::Delim('|') => {
                    return Err(unsupported(at, "namespaces are not supported"));
                }
                TokenKind::Delim('&') => {
                    return Err(unsupported(at, "nesting selectors are not supported"));
                }
                TokenKind::Hash { value: text, id } => {
                    if !id {
                        return Err(Diagnostic::new(
                            Code::Syntax,
                            at,
                            format!("`#{text}` is not a valid id selector"),
                        ));
                    }
                    let compound = current.get_or_insert_with(Compound::default);
                    if compound.id.is_some() {
                        return Err(unsupported(at, "a compound selector has two ids"));
                    }
                    compound.id = Some(name(text, at, "id")?);
                }
                TokenKind::Delim('.') => {
                    let Some(class) = values.get(index + 1).and_then(Cv::ident) else {
                        return Err(Diagnostic::new(
                            Code::Syntax,
                            at,
                            "expected a class name after `.`",
                        ));
                    };
                    let span = at.to(values[index + 1].span());
                    let class = name(class, span, "class")?;
                    current
                        .get_or_insert_with(Compound::default)
                        .classes
                        .push(class);
                    index += 1;
                }
                TokenKind::Colon => match values.get(index + 1) {
                    Some(next) if next.kind() == Some(&TokenKind::Colon) => {
                        return Err(unsupported(
                            at.to(next.span()),
                            "pseudo-elements are not supported",
                        ));
                    }
                    Some(next) if next.ident().is_some_and(|n| n.eq_ignore_ascii_case("root")) => {
                        let compound = current.get_or_insert_with(Compound::default);
                        compound.root = true;
                        index += 1;
                    }
                    Some(next) => {
                        let span = at.to(next.span());
                        let label = match next {
                            Cv::Function(function) => format!(":{}()", function.name),
                            other => format!(":{}", other.ident().unwrap_or("?")),
                        };
                        let mut diagnostic =
                            unsupported(span, format!("pseudo-class `{label}` is not supported"));
                        if label == ":hover" || label == ":active" || label == ":focus" {
                            diagnostic = diagnostic.with_help(
                                "pointer effects go through consent-gated programs, not CSS",
                            );
                        }
                        return Err(diagnostic);
                    }
                    None => return Err(Diagnostic::new(Code::Syntax, at, "dangling `:`")),
                },
                TokenKind::Ident(text) => {
                    let lower = text.to_ascii_lowercase();
                    let Some(kind) = ElementKind::from_selector(&lower) else {
                        return Err(unsupported(at, format!("unknown layer type `{text}`"))
                            .with_help(
                                "type selectors are field, particles, overlay, builtin, group, box, text and clock",
                            ));
                    };
                    let compound = current.get_or_insert_with(Compound::default);
                    if compound.kind.is_some()
                        || compound.id.is_some()
                        || !compound.classes.is_empty()
                        || compound.root
                    {
                        return Err(Diagnostic::new(
                            Code::Syntax,
                            at,
                            "a type selector must come first in its compound",
                        ));
                    }
                    compound.kind = Some(kind);
                }
                _ => {
                    return Err(Diagnostic::new(
                        Code::Syntax,
                        at,
                        "unexpected token in selector",
                    ));
                }
            },
            Cv::Block(block) if block.open == '[' => {
                return Err(unsupported(at, "attribute selectors are not supported"));
            }
            Cv::Function(function) => {
                return Err(unsupported(
                    at,
                    format!("`{}()` is not a supported selector", function.name),
                ));
            }
            Cv::Block(_) => {
                return Err(Diagnostic::new(
                    Code::Syntax,
                    at,
                    "unexpected block in selector",
                ));
            }
        }
        index += 1;
    }
    finish(
        &mut current,
        &mut compounds,
        &mut combinators,
        &mut pending,
        span,
    )?;
    if pending.is_some() || compounds.is_empty() {
        return Err(Diagnostic::new(
            Code::Syntax,
            span,
            "selector ends with a combinator",
        ));
    }
    let mut specificity: Specificity = (0, 0, 0);
    for (position, compound) in compounds.iter().enumerate() {
        if compound.root {
            if position != 0
                || compound.kind.is_some()
                || compound.id.is_some()
                || !compound.classes.is_empty()
            {
                return Err(unsupported(
                    span,
                    ":root must stand alone as the first compound of a selector",
                ));
            }
            specificity.1 += 1;
        }
        specificity.0 += u16::from(compound.id.is_some());
        specificity.1 += compound.classes.len() as u16;
        specificity.2 += u16::from(compound.kind.is_some());
    }
    Ok(Selector {
        compounds,
        combinators,
        specificity,
        span,
    })
}

fn compound_matches(compound: &Compound, tree: &LayerTree, target: Target) -> bool {
    match target {
        Target::Root => compound.root,
        Target::Element(index) => {
            let Some(element) = tree.get(index) else {
                return false;
            };
            !compound.root
                && compound.kind.is_none_or(|kind| kind == element.kind)
                && compound.id.as_ref().is_none_or(|id| *id == element.id)
                && compound
                    .classes
                    .iter()
                    .all(|class| element.classes.contains(class))
        }
    }
}

/// Every target the selector matches, in tree order (the root first).
///
/// Dynamic programming over the tree in pre-order (parents precede children): `O(compounds x
/// elements)`, no backtracking.
#[must_use]
pub fn matches(selector: &Selector, tree: &LayerTree) -> Vec<Target> {
    let count = tree.elements().len() + 1;
    let target = |node: usize| {
        if node == 0 {
            Target::Root
        } else {
            Target::Element(node - 1)
        }
    };
    let parent = |node: usize| -> Option<usize> {
        if node == 0 {
            None
        } else {
            Some(tree.elements()[node - 1].parent.map_or(0, |p| p + 1))
        }
    };
    let mut matched = vec![false; count];
    let mut within = vec![false; count];
    for (k, compound) in selector.compounds.iter().enumerate() {
        let mut next = vec![false; count];
        for (node, slot) in next.iter_mut().enumerate() {
            if !compound_matches(compound, tree, target(node)) {
                continue;
            }
            *slot = if k == 0 {
                true
            } else {
                match (selector.combinators[k - 1], parent(node)) {
                    (_, None) => false,
                    (Combinator::Child, Some(p)) => matched[p],
                    (Combinator::Descendant, Some(p)) => within[p],
                }
            };
        }
        // within[n]: n or one of its ancestors matched the prefix up to compound k.
        let mut next_within = vec![false; count];
        for node in 0..count {
            next_within[node] = next[node] || parent(node).is_some_and(|p| next_within[p]);
        }
        matched = next;
        within = next_within;
    }
    (0..count)
        .filter(|node| matched[*node])
        .map(target)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::css::parser::component_values;
    use crate::css::tokenizer::tokenize;

    fn list(text: &str) -> Result<Vec<Selector>, Diagnostic> {
        let values = component_values(&tokenize(text).unwrap()).unwrap();
        parse_list(&values, Span::default())
    }

    fn tree() -> LayerTree {
        let mut tree = LayerTree::new();
        let group = tree.add("g", ElementKind::Group, &["outer"], None).unwrap();
        tree.add("sky", ElementKind::Builtin, &["bg"], Some(group))
            .unwrap();
        let hud = tree
            .add("hud", ElementKind::Overlay, &[], Some(group))
            .unwrap();
        let panel = tree
            .add("panel", ElementKind::Box, &["corner"], Some(hud))
            .unwrap();
        tree.add("time", ElementKind::Clock, &["big"], Some(panel))
            .unwrap();
        tree.add("stars", ElementKind::Particles, &["bg", "glow"], None)
            .unwrap();
        tree
    }

    fn hits(text: &str) -> Vec<Target> {
        matches(&list(text).unwrap()[0], &tree())
    }

    #[test]
    fn specificity_and_matching_follow_css() {
        assert_eq!(list(":root").unwrap()[0].specificity, (0, 1, 0));
        assert_eq!(list("group #sky.bg").unwrap()[0].specificity, (1, 1, 1));
        assert_eq!(list(".a.b > box").unwrap()[0].specificity, (0, 2, 1));
        assert_eq!(hits(":root"), vec![Target::Root]);
        assert_eq!(hits(".bg"), vec![Target::Element(1), Target::Element(5)]);
        assert_eq!(hits(".bg.glow"), vec![Target::Element(5)]);
        assert_eq!(hits("group .bg"), vec![Target::Element(1)]);
        assert_eq!(
            hits(":root .bg"),
            vec![Target::Element(1), Target::Element(5)]
        );
        assert_eq!(hits(":root > .bg"), vec![Target::Element(5)]);
        assert_eq!(hits("#hud clock"), vec![Target::Element(4)]);
        assert_eq!(hits("#hud > clock"), Vec::<Target>::new());
        assert_eq!(
            hits(".outer > overlay > box > .big"),
            vec![Target::Element(4)]
        );
        assert_eq!(hits("particles"), vec![Target::Element(5)]);
        assert_eq!(list("#a, .b").unwrap().len(), 2);
    }

    #[test]
    fn unsupported_selectors_are_coded() {
        for text in [
            "a:hover",
            "#a:hover",
            "::before",
            "[x]",
            "*",
            "a + b",
            "a ~ b",
            "#a:not(.b)",
            "unknown",
            ".Upper",
            "#a :root",
            "svg|a",
            "&.x",
        ] {
            let error = list(text).unwrap_err();
            assert_eq!(error.code, Code::UnsupportedSelector, "{text}: {error:?}");
        }
        assert!(
            list("#hud:hover")
                .unwrap_err()
                .help
                .unwrap()
                .contains("consent")
        );
        for text in ["#a >", "> #a", "#1x", ". x", "#a, "] {
            let error = list(text).unwrap_err();
            assert_eq!(error.code, Code::Syntax, "{text}: {error:?}");
        }
    }
}
