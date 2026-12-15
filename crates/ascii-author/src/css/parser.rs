//! CSS Syntax Level 3 parsing (section 5) for the accepted subset: component values, rule
//! lists, at-rules, qualified (style) rules and declaration lists.
//!
//! Blocks, functions and parenthesised groups nest at most [`MAX_NESTING`] levels; deeper input
//! (for example a 1000-deep nested `calc()`) is rejected with `SDK-CSS002` before the parser
//! recurses further, so the parser's stack use is bounded. Nested style rules, stray closing
//! brackets and declarations outside blocks are syntax errors, not recovered.

use crate::css::tokenizer::{Token, TokenKind};
use crate::diagnostics::{Code, Diagnostic, Span};

/// Deepest accepted nesting of `{}`, `()`, `[]` and functions.
pub const MAX_NESTING: usize = 32;

/// A component value.
#[derive(Clone, Debug, PartialEq)]
pub enum Cv {
    Token(Token),
    Function(Function),
    Block(Block),
}

/// A function and its arguments (component values between the parentheses).
#[derive(Clone, Debug, PartialEq)]
pub struct Function {
    /// The function name as written.
    pub name: String,
    pub name_span: Span,
    pub span: Span,
    pub args: Vec<Cv>,
}

/// A simple block.
#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    /// `{`, `(` or `[`.
    pub open: char,
    pub span: Span,
    pub contents: Vec<Cv>,
}

impl Cv {
    #[must_use]
    pub fn span(&self) -> Span {
        match self {
            Self::Token(token) => token.span,
            Self::Function(function) => function.span,
            Self::Block(block) => block.span,
        }
    }

    #[must_use]
    pub fn is_whitespace(&self) -> bool {
        matches!(
            self,
            Self::Token(Token {
                kind: TokenKind::Whitespace,
                ..
            })
        )
    }

    /// The token kind, when this is a plain token.
    #[must_use]
    pub fn kind(&self) -> Option<&TokenKind> {
        match self {
            Self::Token(token) => Some(&token.kind),
            _ => None,
        }
    }

    /// The identifier text, when this is an identifier token.
    #[must_use]
    pub fn ident(&self) -> Option<&str> {
        match self.kind() {
            Some(TokenKind::Ident(name)) => Some(name),
            _ => None,
        }
    }

    #[must_use]
    pub fn is_delim(&self, c: char) -> bool {
        self.kind() == Some(&TokenKind::Delim(c))
    }
}

/// The span covering a run of component values (empty span at `fallback` when empty).
#[must_use]
pub fn span_of(values: &[Cv], fallback: Span) -> Span {
    match (values.first(), values.last()) {
        (Some(first), Some(last)) => first.span().to(last.span()),
        _ => fallback,
    }
}

/// Component values with leading and trailing whitespace removed.
#[must_use]
pub fn trim(values: &[Cv]) -> &[Cv] {
    let start = values
        .iter()
        .position(|value| !value.is_whitespace())
        .unwrap_or(values.len());
    let end = values
        .iter()
        .rposition(|value| !value.is_whitespace())
        .map_or(start, |index| index + 1);
    &values[start..end]
}

/// A qualified rule: a selector prelude and a declaration block.
#[derive(Clone, Debug, PartialEq)]
pub struct StyleRule {
    pub prelude: Vec<Cv>,
    pub prelude_span: Span,
    pub block: Block,
}

/// An at-rule.
#[derive(Clone, Debug, PartialEq)]
pub struct AtRule {
    /// The at-keyword name as written (without `@`).
    pub name: String,
    pub name_span: Span,
    pub prelude: Vec<Cv>,
    pub block: Option<Block>,
    pub span: Span,
}

/// A rule of a rule list.
#[derive(Clone, Debug, PartialEq)]
pub enum Rule {
    Style(StyleRule),
    At(AtRule),
}

/// A declaration `name: value`.
#[derive(Clone, Debug, PartialEq)]
pub struct Declaration {
    /// The property name as written.
    pub name: String,
    pub name_span: Span,
    /// The value, trimmed of surrounding whitespace.
    pub value: Vec<Cv>,
    pub value_span: Span,
    pub span: Span,
}

struct Builder<'a> {
    tokens: &'a [Token],
    position: usize,
}

impl Builder<'_> {
    fn next(&mut self) -> Option<&Token> {
        let token = self.tokens.get(self.position)?;
        self.position += 1;
        Some(token)
    }

    /// Consumes component values until `close` (exclusive of the outer call) at `depth`.
    fn values(
        &mut self,
        close: Option<(&TokenKind, Span)>,
        depth: usize,
    ) -> Result<(Vec<Cv>, Span), Diagnostic> {
        let mut out = Vec::new();
        loop {
            let Some(token) = self.next().cloned() else {
                return match close {
                    None => Ok((out, Span::default())),
                    Some((_, open)) => Err(Diagnostic::error(
                        Code::Css003,
                        open,
                        "block or function is never closed",
                    )),
                };
            };
            if let Some((kind, _)) = close
                && &token.kind == kind
            {
                return Ok((out, token.span));
            }
            let nested = |open: char| -> Option<TokenKind> {
                Some(match open {
                    '{' => TokenKind::RightBrace,
                    '(' => TokenKind::RightParen,
                    _ => TokenKind::RightBracket,
                })
            };
            let open_char = match token.kind {
                TokenKind::LeftBrace => Some('{'),
                TokenKind::LeftParen => Some('('),
                TokenKind::LeftBracket => Some('['),
                _ => None,
            };
            match (&token.kind, open_char) {
                (_, Some(open)) => {
                    self.check_depth(depth, token.span)?;
                    let close_kind = nested(open).unwrap_or(TokenKind::RightParen);
                    let (contents, end) =
                        self.values(Some((&close_kind, token.span)), depth + 1)?;
                    out.push(Cv::Block(Block {
                        open,
                        span: token.span.to(end),
                        contents,
                    }));
                }
                (TokenKind::Function(name), None) => {
                    self.check_depth(depth, token.span)?;
                    let (args, end) =
                        self.values(Some((&TokenKind::RightParen, token.span)), depth + 1)?;
                    out.push(Cv::Function(Function {
                        name: name.clone(),
                        name_span: token.span,
                        span: token.span.to(end),
                        args,
                    }));
                }
                (TokenKind::RightBrace | TokenKind::RightParen | TokenKind::RightBracket, None) => {
                    return Err(Diagnostic::error(
                        Code::Css003,
                        token.span,
                        "closing bracket without a matching opening bracket",
                    ));
                }
                _ => out.push(Cv::Token(token)),
            }
        }
    }

    fn check_depth(&self, depth: usize, span: Span) -> Result<(), Diagnostic> {
        if depth >= MAX_NESTING {
            return Err(Diagnostic::error(
                Code::Css002,
                span,
                format!("nesting deeper than {MAX_NESTING} levels"),
            ));
        }
        Ok(())
    }
}

/// Builds the component-value tree of a token list.
///
/// # Errors
///
/// `SDK-CSS002` beyond [`MAX_NESTING`] levels; `SDK-CSS003` for unbalanced brackets.
pub fn component_values(tokens: &[Token]) -> Result<Vec<Cv>, Diagnostic> {
    let mut builder = Builder {
        tokens,
        position: 0,
    };
    builder.values(None, 0).map(|(values, _)| values)
}

/// Splits a list of component values into rules (top level and `@media`/`@container` bodies).
///
/// # Errors
///
/// `SDK-CSS003` for a qualified rule without a block or stray tokens.
pub fn rule_list(values: &[Cv]) -> Result<Vec<Rule>, Diagnostic> {
    let mut rules = Vec::new();
    let mut index = 0;
    while index < values.len() {
        let value = &values[index];
        match value.kind() {
            Some(TokenKind::Whitespace | TokenKind::Cdo | TokenKind::Cdc) => {
                index += 1;
                continue;
            }
            Some(TokenKind::AtKeyword(name)) => {
                let name = name.clone();
                let name_span = value.span();
                index += 1;
                let start = index;
                let mut block = None;
                let mut end_span = name_span;
                while index < values.len() {
                    match &values[index] {
                        Cv::Token(Token {
                            kind: TokenKind::Semicolon,
                            span,
                        }) => {
                            end_span = *span;
                            break;
                        }
                        Cv::Block(found) if found.open == '{' => {
                            end_span = found.span;
                            block = Some(found.clone());
                            break;
                        }
                        _ => index += 1,
                    }
                }
                let prelude = trim(&values[start..index.min(values.len())]).to_vec();
                index += 1;
                rules.push(Rule::At(AtRule {
                    name,
                    name_span,
                    prelude,
                    block,
                    span: name_span.to(end_span),
                }));
            }
            Some(TokenKind::Semicolon) => {
                return Err(Diagnostic::error(
                    Code::Css003,
                    value.span(),
                    "unexpected `;` outside a declaration block",
                ));
            }
            _ => {
                let start = index;
                while index < values.len()
                    && !matches!(&values[index], Cv::Block(block) if block.open == '{')
                {
                    if values[index].kind() == Some(&TokenKind::Semicolon) {
                        return Err(Diagnostic::error(
                            Code::Css003,
                            values[index].span(),
                            "declaration outside a rule block",
                        ));
                    }
                    index += 1;
                }
                let prelude = trim(&values[start..index.min(values.len())]).to_vec();
                let prelude_span = span_of(&prelude, values[start].span());
                let Some(Cv::Block(block)) = values.get(index) else {
                    return Err(Diagnostic::error(
                        Code::Css003,
                        prelude_span,
                        "rule has no `{ ... }` block",
                    ));
                };
                rules.push(Rule::Style(StyleRule {
                    prelude,
                    prelude_span,
                    block: block.clone(),
                }));
                index += 1;
            }
        }
    }
    Ok(rules)
}

/// Parses the declaration list of a `{}` block.
///
/// # Errors
///
/// `SDK-CSS009` for `!important`; `SDK-CSS003` for nested rules, at-rules inside a
/// declaration block and malformed declarations.
pub fn declarations(block: &Block) -> Result<Vec<Declaration>, Diagnostic> {
    let mut out = Vec::new();
    for chunk in block
        .contents
        .split(|value| value.kind() == Some(&TokenKind::Semicolon))
    {
        let chunk = trim(chunk);
        let Some(first) = chunk.first() else {
            continue;
        };
        if let Some(nested) = chunk
            .iter()
            .find(|value| matches!(value, Cv::Block(block) if block.open == '{'))
        {
            return Err(Diagnostic::error(
                Code::Css003,
                nested.span(),
                "nested rules are not supported",
            )
            .with_help("write each rule at the top level or inside @media/@container"));
        }
        if let Some(TokenKind::AtKeyword(name)) = first.kind() {
            return Err(Diagnostic::error(
                Code::Css003,
                first.span(),
                format!("@{name} is not allowed inside a declaration block"),
            ));
        }
        let Some(name) = first.ident() else {
            return Err(Diagnostic::error(
                Code::Css003,
                first.span(),
                "expected a property name",
            ));
        };
        let rest = trim(&chunk[1..]);
        if rest.first().and_then(Cv::kind) != Some(&TokenKind::Colon) {
            return Err(Diagnostic::error(
                Code::Css003,
                span_of(chunk, first.span()),
                "expected `:` after the property name",
            ));
        }
        let mut value = trim(&rest[1..]);
        // `!important` (and any other `!` annotation) is rejected.
        if let Some(bang) = value.iter().position(|value| value.is_delim('!')) {
            let after = trim(&value[bang + 1..]);
            let span = span_of(&value[bang..], value[bang].span());
            if after.len() == 1
                && after[0]
                    .ident()
                    .is_some_and(|word| word.eq_ignore_ascii_case("important"))
            {
                return Err(
                    Diagnostic::error(Code::Css009, span, "!important is not supported")
                        .with_help("raise the selector's specificity or reorder the rules instead"),
                );
            }
            return Err(Diagnostic::error(
                Code::Css003,
                span,
                "unexpected `!` in a value",
            ));
        }
        value = trim(value);
        if value.is_empty() {
            return Err(Diagnostic::error(
                Code::Css003,
                span_of(chunk, first.span()),
                "declaration has no value",
            ));
        }
        out.push(Declaration {
            name: name.to_owned(),
            name_span: first.span(),
            value: value.to_vec(),
            value_span: span_of(value, first.span()),
            span: span_of(chunk, first.span()),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::css::tokenizer::tokenize;

    fn parse(source: &str) -> Result<Vec<Rule>, Diagnostic> {
        rule_list(&component_values(&tokenize(source)?)?)
    }

    #[test]
    fn rules_and_declarations_parse() {
        let rules =
            parse("@media (width > 1px) { #a { color: red; --x: calc(1px + 2px) } } .b{}").unwrap();
        assert_eq!(rules.len(), 2);
        let Rule::At(media) = &rules[0] else { panic!() };
        assert_eq!(media.name, "media");
        let inner = rule_list(&media.block.as_ref().unwrap().contents).unwrap();
        let Rule::Style(style) = &inner[0] else {
            panic!()
        };
        let decls = declarations(&style.block).unwrap();
        assert_eq!(decls.len(), 2);
        assert_eq!(decls[0].name, "color");
        assert_eq!(decls[1].name, "--x");
        assert!(matches!(decls[1].value[0], Cv::Function(_)));
        assert!(matches!(&parse("@import 'x';").unwrap()[0], Rule::At(at) if at.block.is_none()));
    }

    #[test]
    fn nesting_is_capped_before_recursing() {
        let ok = format!("a{{b:{}1{}}}", "calc(".repeat(30), ")".repeat(30));
        assert!(parse(&ok).is_ok());
        let deep = format!("a{{b:{}1{}}}", "calc(".repeat(1000), ")".repeat(1000));
        assert_eq!(parse(&deep).unwrap_err().code, Code::Css002);
        let braces = format!("{}{}", "@media all{".repeat(40), "}".repeat(40));
        assert_eq!(parse(&braces).unwrap_err().code, Code::Css002);
    }

    #[test]
    fn malformed_structure_is_rejected() {
        assert_eq!(parse("a { b: 1 ").unwrap_err().code, Code::Css003);
        assert_eq!(parse("a } ").unwrap_err().code, Code::Css003);
        assert_eq!(parse("a").unwrap_err().code, Code::Css003);
        assert_eq!(parse("color: red;").unwrap_err().code, Code::Css003);
        let rules = parse("a { color: red !important } b { x { } } c { 1: 2 }").unwrap();
        let block = |index: usize| match &rules[index] {
            Rule::Style(style) => style.block.clone(),
            Rule::At(_) => panic!(),
        };
        let important = declarations(&block(0)).unwrap_err();
        assert_eq!(important.code, Code::Css009);
        assert_eq!(declarations(&block(1)).unwrap_err().code, Code::Css003);
        assert_eq!(declarations(&block(2)).unwrap_err().code, Code::Css003);
    }
}
