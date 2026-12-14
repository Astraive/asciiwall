//! Coded compiler diagnostics with source spans.
//!
//! Every rejection carries a stable code (`SDK-CSS001` ...), a message, a primary span into the
//! source, optional secondary labels and an optional help line. Codes are documented in
//! `docs/engine/ts-css-authoring.md` ("CSS diagnostics") and never change meaning.

use std::fmt;

/// A half-open byte range `start..end` into the compiled source.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Span {
    pub start: u32,
    pub end: u32,
}

impl Span {
    #[must_use]
    pub const fn new(start: u32, end: u32) -> Self {
        Self { start, end }
    }

    /// The smallest span covering both.
    #[must_use]
    pub fn to(self, other: Self) -> Self {
        Self {
            start: self.start.min(other.start),
            end: self.end.max(other.end),
        }
    }

    /// The text of the span in `source` (empty when out of range).
    #[must_use]
    pub fn text(self, source: &str) -> &str {
        source
            .get(self.start as usize..self.end as usize)
            .unwrap_or("")
    }

    /// One-based line and column (in Unicode scalar values) of the span start.
    #[must_use]
    pub fn line_col(self, source: &str) -> (usize, usize) {
        let start = (self.start as usize).min(source.len());
        let before = source.get(..start).unwrap_or("");
        let line = before.matches('\n').count() + 1;
        let column = before
            .rsplit('\n')
            .next()
            .map_or(0, |text| text.chars().count())
            + 1;
        (line, column)
    }
}

/// Stable diagnostic codes of the CSS front end.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum Code {
    /// SDK-CSS001: the stylesheet exceeds 256 KiB.
    SourceTooLarge,
    /// SDK-CSS002: blocks, functions or parentheses nest deeper than 32.
    NestingTooDeep,
    /// SDK-CSS003: malformed CSS syntax.
    Syntax,
    /// SDK-CSS004: an at-rule outside the subset (`@import`, `@font-face`, `@layer`, ...).
    UnsupportedAtRule,
    /// SDK-CSS005: a selector outside the subset (`:hover`, attributes, `*`, siblings, ...).
    UnsupportedSelector,
    /// SDK-CSS006: a property outside the subset.
    UnsupportedProperty,
    /// SDK-CSS007: a unit outside the subset, or one that is invalid where it is used.
    UnsupportedUnit,
    /// SDK-CSS008: a function outside the subset (`url()`, `env()`, `attr()`, ...).
    UnsupportedFunction,
    /// SDK-CSS009: `!important`.
    Important,
    /// SDK-CSS010: a value that does not fit the property.
    InvalidValue,
    /// SDK-CSS011: a dimension error in `calc()`/`min()`/`max()`/`clamp()`.
    Dimension,
    /// SDK-CSS012: a `var()` reference cycle.
    VarCycle,
    /// SDK-CSS013: a reference to an undeclared custom property or parameter.
    UndeclaredReference,
    /// SDK-CSS014: a custom property whose name or type is invalid or inconsistent.
    CustomProperty,
    /// SDK-CSS015: an invalid `@property` rule.
    InvalidPropertyRule,
    /// SDK-CSS016: an invalid `@media` query.
    InvalidMediaQuery,
    /// SDK-CSS017: an invalid `@container` query.
    InvalidContainerQuery,
    /// SDK-CSS018: an invalid colour.
    InvalidColor,
    /// SDK-CSS019: an invalid gradient.
    InvalidGradient,
    /// SDK-CSS020: a static limit of the style tables is exceeded.
    LimitExceeded,
    /// SDK-CSS021: a feature of a later compiler stage (animations, transitions, transforms,
    /// grid tracks; SDK-004/SDK-005).
    LaterStage,
    /// SDK-CSS022: a property that does not apply to the elements its rule matches.
    NotApplicable,
}

impl Code {
    pub const ALL: [Self; 22] = [
        Self::SourceTooLarge,
        Self::NestingTooDeep,
        Self::Syntax,
        Self::UnsupportedAtRule,
        Self::UnsupportedSelector,
        Self::UnsupportedProperty,
        Self::UnsupportedUnit,
        Self::UnsupportedFunction,
        Self::Important,
        Self::InvalidValue,
        Self::Dimension,
        Self::VarCycle,
        Self::UndeclaredReference,
        Self::CustomProperty,
        Self::InvalidPropertyRule,
        Self::InvalidMediaQuery,
        Self::InvalidContainerQuery,
        Self::InvalidColor,
        Self::InvalidGradient,
        Self::LimitExceeded,
        Self::LaterStage,
        Self::NotApplicable,
    ];

    /// The stable code text, for example `SDK-CSS009`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SourceTooLarge => "SDK-CSS001",
            Self::NestingTooDeep => "SDK-CSS002",
            Self::Syntax => "SDK-CSS003",
            Self::UnsupportedAtRule => "SDK-CSS004",
            Self::UnsupportedSelector => "SDK-CSS005",
            Self::UnsupportedProperty => "SDK-CSS006",
            Self::UnsupportedUnit => "SDK-CSS007",
            Self::UnsupportedFunction => "SDK-CSS008",
            Self::Important => "SDK-CSS009",
            Self::InvalidValue => "SDK-CSS010",
            Self::Dimension => "SDK-CSS011",
            Self::VarCycle => "SDK-CSS012",
            Self::UndeclaredReference => "SDK-CSS013",
            Self::CustomProperty => "SDK-CSS014",
            Self::InvalidPropertyRule => "SDK-CSS015",
            Self::InvalidMediaQuery => "SDK-CSS016",
            Self::InvalidContainerQuery => "SDK-CSS017",
            Self::InvalidColor => "SDK-CSS018",
            Self::InvalidGradient => "SDK-CSS019",
            Self::LimitExceeded => "SDK-CSS020",
            Self::LaterStage => "SDK-CSS021",
            Self::NotApplicable => "SDK-CSS022",
        }
    }
}

impl fmt::Display for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One compiler diagnostic. Every diagnostic is an error: unsupported syntax is never ignored.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Diagnostic {
    pub code: Code,
    pub message: String,
    pub span: Span,
    /// Secondary spans with a short label each.
    pub labels: Vec<(Span, String)>,
    pub help: Option<String>,
}

impl Diagnostic {
    #[must_use]
    pub fn new(code: Code, span: Span, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            span,
            labels: Vec::new(),
            help: None,
        }
    }

    #[must_use]
    pub fn with_help(mut self, help: impl Into<String>) -> Self {
        self.help = Some(help.into());
        self
    }

    #[must_use]
    pub fn with_label(mut self, span: Span, label: impl Into<String>) -> Self {
        self.labels.push((span, label.into()));
        self
    }

    /// Renders the diagnostic as plain text in the familiar `error[CODE]` layout.
    #[must_use]
    pub fn render(&self, path: &str, source: &str) -> String {
        let (line, column) = self.span.line_col(source);
        let mut out = format!(
            "error[{}]: {}\n  --> {path}:{line}:{column}\n",
            self.code, self.message
        );
        if let Some(text) = source.lines().nth(line.saturating_sub(1)) {
            let width = self.span.text(source).chars().count().max(1);
            let gutter = line.to_string();
            out.push_str(&format!("{:>w$} |\n", "", w = gutter.len()));
            out.push_str(&format!("{gutter} | {text}\n"));
            out.push_str(&format!(
                "{:>w$} | {}{}\n",
                "",
                " ".repeat(column - 1),
                "^".repeat(width.min(text.chars().count().saturating_sub(column - 1).max(1))),
                w = gutter.len()
            ));
        }
        for (span, label) in &self.labels {
            let (line, column) = span.line_col(source);
            out.push_str(&format!("  = note: {path}:{line}:{column}: {label}\n"));
        }
        if let Some(help) = &self.help {
            out.push_str(&format!("  = help: {help}\n"));
        }
        out
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} at {}..{}: {}",
            self.code, self.span.start, self.span.end, self.message
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_unique_and_sequential() {
        for (index, code) in Code::ALL.iter().enumerate() {
            assert_eq!(code.as_str(), format!("SDK-CSS{:03}", index + 1));
        }
    }

    #[test]
    fn spans_report_lines_and_render() {
        let source = "a {}\n#x { color: bogus; }\n";
        let span = Span::new(17, 22);
        assert_eq!(span.text(source), "bogus");
        assert_eq!(span.line_col(source), (2, 13));
        let text = Diagnostic::new(Code::InvalidColor, span, "unknown colour")
            .with_help("use a hex colour")
            .render("style.css", source);
        assert!(text.contains("error[SDK-CSS018]: unknown colour"));
        assert!(text.contains("--> style.css:2:13"));
        assert!(text.contains("^^^^^"));
        assert!(text.contains("help: use a hex colour"));
    }
}
