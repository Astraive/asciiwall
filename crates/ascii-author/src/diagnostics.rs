//! Coded compiler diagnostics with byte spans, line/column mapping and text/JSON rendering.
//!
//! Every rejection of the authoring front ends carries a stable [`Code`] (`SDK-TS0xx` for
//! TypeScript subset rules, `SDK-TY0xx` for typing, `SDK-CSS0xx` for the CSS front end,
//! `SDK-LK0xx` for linking TypeScript reads to CSS custom properties and parameters,
//! `SDK-CG0xx` for code generation limits, `SDK-BG0xx` for budgets and `SDK-IR0xx` for compiler
//! output the engine verifier would reject), a primary span, optional secondary spans,
//! notes and a help line. Spans are byte offsets into the exact source the author wrote, so a
//! byte order mark, CRLF line endings and non-ASCII identifiers all map back to the right line
//! and column. The types here are free of any parser crate, so callers never see oxc.

use std::fmt::{self, Write as _};

/// Half-open byte range `[start, end)` into the source text.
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

    /// An empty span at `offset`.
    #[must_use]
    pub const fn at(offset: u32) -> Self {
        Self {
            start: offset,
            end: offset,
        }
    }

    #[must_use]
    pub const fn len(self) -> u32 {
        self.end.saturating_sub(self.start)
    }

    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.end <= self.start
    }

    /// The smallest span covering both.
    #[must_use]
    pub fn to(self, other: Self) -> Self {
        Self {
            start: self.start.min(other.start),
            end: self.end.max(other.end),
        }
    }

    /// The text of the span in `source` (empty when out of range or not on a char boundary).
    #[must_use]
    pub fn text(self, source: &str) -> &str {
        source
            .get(self.start as usize..self.end as usize)
            .unwrap_or("")
    }
}

/// Stable diagnostic codes. The string form is part of the authoring contract: tests, docs
/// and editor integrations match on it, so a code is never renumbered or reused.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum Code {
    /// Syntax error reported by the TypeScript parser.
    Ts000,
    /// Import from anything but `@asciiwall/sdk`, `require`, dynamic `import()`.
    Ts001,
    /// Non-deterministic or I/O globals (`Math`, `Date`, `globalThis`, `console`, ...).
    Ts002,
    /// `eval`, `Function`, `new`, classes, `this`, prototypes.
    Ts003,
    /// `while`, `do`, `for...in`, `for...of` over non-`range` values, labels.
    Ts004,
    /// Loop bound that does not fold to a constant, or over the trip limits.
    Ts005,
    /// Recursion, direct or mutual.
    Ts006,
    /// `async`, `await`, generators, `yield`.
    Ts007,
    /// `try`, `throw`, getters/setters, `delete`, `in`, `instanceof`, `typeof`.
    Ts008,
    /// Computed property access with a non-constant key; arrays of non-constant length.
    Ts009,
    /// Mutation of captured variables; closures stored in data.
    Ts010,
    /// Runtime strings: template literals with expressions, regular expressions, string ops.
    Ts011,
    /// An input limit (source size, nesting depth, identifier or literal size, expansion).
    Ts012,
    /// Syntax outside the subset that no more specific code covers, or a malformed module.
    Ts013,
    /// Mixing `int` and `number` without an explicit `int()`/`num()` conversion.
    Ty001,
    /// Numeric literal outside the Q16.16 (or `int`) range.
    Ty002,
    /// Type mismatch.
    Ty003,
    /// Unknown name, property or SDK member.
    Ty004,
    /// Wrong number of arguments.
    Ty005,
    /// Unsupported type annotation.
    Ty006,
    /// A value that must be known at compile time is not.
    Ty007,
    /// A function whose result is used does not return a value on every path.
    Ty008,
    /// SDK-CSS001: the stylesheet exceeds 256 KiB.
    Css001,
    /// SDK-CSS002: blocks, functions or parentheses nest deeper than 32.
    Css002,
    /// SDK-CSS003: malformed CSS syntax.
    Css003,
    /// SDK-CSS004: an at-rule outside the subset (`@import`, `@font-face`, `@layer`, ...).
    Css004,
    /// SDK-CSS005: a selector outside the subset (`:hover`, attributes, `*`, siblings, ...).
    Css005,
    /// SDK-CSS006: a property outside the subset.
    Css006,
    /// SDK-CSS007: a unit outside the subset, or one that is invalid where it is used.
    Css007,
    /// SDK-CSS008: a function outside the subset (`url()`, `env()`, `attr()`, ...).
    Css008,
    /// SDK-CSS009: `!important`.
    Css009,
    /// SDK-CSS010: a value that does not fit the property.
    Css010,
    /// SDK-CSS011: a dimension error in `calc()`/`min()`/`max()`/`clamp()`.
    Css011,
    /// SDK-CSS012: a `var()` reference cycle.
    Css012,
    /// SDK-CSS013: a reference to an undeclared custom property or parameter.
    Css013,
    /// SDK-CSS014: a custom property whose name or type is invalid or inconsistent.
    Css014,
    /// SDK-CSS015: an invalid `@property` rule.
    Css015,
    /// SDK-CSS016: an invalid `@media` query.
    Css016,
    /// SDK-CSS017: an invalid `@container` query.
    Css017,
    /// SDK-CSS018: an invalid colour.
    Css018,
    /// SDK-CSS019: an invalid gradient.
    Css019,
    /// SDK-CSS020: a static limit of the style tables is exceeded.
    Css020,
    /// SDK-CSS021: retired. It marked features of later compiler stages (animations,
    /// transitions, transforms, grid tracks), which SDK-004 and SDK-005 now compile; the code
    /// is kept so it is never reused with another meaning.
    Css021,
    /// SDK-CSS022: a property that does not apply to the elements its rule matches.
    Css022,
    /// SDK-LK001: a TypeScript `css.*("--x")` read of a custom property the stylesheet never
    /// declares (in a rule, inside a condition or with `@property`).
    Lk001,
    /// SDK-LK002: a `css.*` read whose kind does not match the property's type (for example
    /// `css.color` on a `<length>`).
    Lk002,
    /// SDK-LK003: a `--param-*` read that names no declared parameter, or one of another type.
    Lk003,
    /// SDK-CG001: a program needs more than 256 live registers at once.
    Cg001,
    /// SDK-CG002: a program or the scene exceeds an IR size limit (ops, constants, programs).
    Cg002,
    /// SDK-CG003: the layer declaration cannot be expressed as a scene graph (a group with fewer
    /// than two layers, a particle state field that is not a numeric identifier, no layers).
    Cg003,
    /// SDK-CG004: the engine's node schema rejects a `builtin` layer: an unregistered kind, or
    /// parameters the node does not accept (reported when the caller supplies the full engine
    /// validation, as the CLI does).
    Cg004,
    /// SDK-BG001: a program's static worst-case cost per invocation exceeds the budget.
    Bg001,
    /// SDK-BG002: the scene's program layers exceed the per-frame work, activation or memory
    /// budget.
    Bg002,
    /// SDK-IR001: the engine validator or verifier rejected the compiler's output (a compiler
    /// bug; nothing is written).
    Ir001,
}

impl Code {
    pub const ALL: [Self; 54] = [
        Self::Ts000,
        Self::Ts001,
        Self::Ts002,
        Self::Ts003,
        Self::Ts004,
        Self::Ts005,
        Self::Ts006,
        Self::Ts007,
        Self::Ts008,
        Self::Ts009,
        Self::Ts010,
        Self::Ts011,
        Self::Ts012,
        Self::Ts013,
        Self::Ty001,
        Self::Ty002,
        Self::Ty003,
        Self::Ty004,
        Self::Ty005,
        Self::Ty006,
        Self::Ty007,
        Self::Ty008,
        Self::Css001,
        Self::Css002,
        Self::Css003,
        Self::Css004,
        Self::Css005,
        Self::Css006,
        Self::Css007,
        Self::Css008,
        Self::Css009,
        Self::Css010,
        Self::Css011,
        Self::Css012,
        Self::Css013,
        Self::Css014,
        Self::Css015,
        Self::Css016,
        Self::Css017,
        Self::Css018,
        Self::Css019,
        Self::Css020,
        Self::Css021,
        Self::Css022,
        Self::Lk001,
        Self::Lk002,
        Self::Lk003,
        Self::Cg001,
        Self::Cg002,
        Self::Cg003,
        Self::Cg004,
        Self::Bg001,
        Self::Bg002,
        Self::Ir001,
    ];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ts000 => "SDK-TS000",
            Self::Ts001 => "SDK-TS001",
            Self::Ts002 => "SDK-TS002",
            Self::Ts003 => "SDK-TS003",
            Self::Ts004 => "SDK-TS004",
            Self::Ts005 => "SDK-TS005",
            Self::Ts006 => "SDK-TS006",
            Self::Ts007 => "SDK-TS007",
            Self::Ts008 => "SDK-TS008",
            Self::Ts009 => "SDK-TS009",
            Self::Ts010 => "SDK-TS010",
            Self::Ts011 => "SDK-TS011",
            Self::Ts012 => "SDK-TS012",
            Self::Ts013 => "SDK-TS013",
            Self::Ty001 => "SDK-TY001",
            Self::Ty002 => "SDK-TY002",
            Self::Ty003 => "SDK-TY003",
            Self::Ty004 => "SDK-TY004",
            Self::Ty005 => "SDK-TY005",
            Self::Ty006 => "SDK-TY006",
            Self::Ty007 => "SDK-TY007",
            Self::Ty008 => "SDK-TY008",
            Self::Css001 => "SDK-CSS001",
            Self::Css002 => "SDK-CSS002",
            Self::Css003 => "SDK-CSS003",
            Self::Css004 => "SDK-CSS004",
            Self::Css005 => "SDK-CSS005",
            Self::Css006 => "SDK-CSS006",
            Self::Css007 => "SDK-CSS007",
            Self::Css008 => "SDK-CSS008",
            Self::Css009 => "SDK-CSS009",
            Self::Css010 => "SDK-CSS010",
            Self::Css011 => "SDK-CSS011",
            Self::Css012 => "SDK-CSS012",
            Self::Css013 => "SDK-CSS013",
            Self::Css014 => "SDK-CSS014",
            Self::Css015 => "SDK-CSS015",
            Self::Css016 => "SDK-CSS016",
            Self::Css017 => "SDK-CSS017",
            Self::Css018 => "SDK-CSS018",
            Self::Css019 => "SDK-CSS019",
            Self::Css020 => "SDK-CSS020",
            Self::Css021 => "SDK-CSS021",
            Self::Css022 => "SDK-CSS022",
            Self::Lk001 => "SDK-LK001",
            Self::Lk002 => "SDK-LK002",
            Self::Lk003 => "SDK-LK003",
            Self::Cg001 => "SDK-CG001",
            Self::Cg002 => "SDK-CG002",
            Self::Cg003 => "SDK-CG003",
            Self::Cg004 => "SDK-CG004",
            Self::Bg001 => "SDK-BG001",
            Self::Bg002 => "SDK-BG002",
            Self::Ir001 => "SDK-IR001",
        }
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|code| code.as_str() == text)
    }
}

impl fmt::Display for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Severity {
    Error,
    Warning,
}

impl Severity {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
        }
    }
}

/// A span with an optional message.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Label {
    pub span: Span,
    pub message: String,
}

impl Label {
    #[must_use]
    pub fn new(span: Span, message: impl Into<String>) -> Self {
        Self {
            span,
            message: message.into(),
        }
    }
}

/// One coded diagnostic.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Diagnostic {
    pub code: Code,
    pub severity: Severity,
    pub message: String,
    pub primary: Label,
    pub secondary: Vec<Label>,
    pub notes: Vec<String>,
    pub help: Option<String>,
}

impl Diagnostic {
    #[must_use]
    pub fn error(code: Code, span: Span, message: impl Into<String>) -> Self {
        Self {
            code,
            severity: Severity::Error,
            message: message.into(),
            primary: Label::new(span, String::new()),
            secondary: Vec::new(),
            notes: Vec::new(),
            help: None,
        }
    }

    /// Sets the message under the primary span.
    #[must_use]
    pub fn with_label(mut self, message: impl Into<String>) -> Self {
        self.primary.message = message.into();
        self
    }

    #[must_use]
    pub fn with_secondary(mut self, span: Span, message: impl Into<String>) -> Self {
        self.secondary.push(Label::new(span, message));
        self
    }

    #[must_use]
    pub fn with_note(mut self, note: impl Into<String>) -> Self {
        self.notes.push(note.into());
        self
    }

    #[must_use]
    pub fn with_help(mut self, help: impl Into<String>) -> Self {
        self.help = Some(help.into());
        self
    }

    #[must_use]
    pub fn is_error(&self) -> bool {
        self.severity == Severity::Error
    }

    /// Renders the diagnostic in the familiar compiler layout:
    ///
    /// ```text
    /// error[SDK-TS005]: loop bound is not a compile-time constant
    ///   --> src/scene.ts:14:23
    ///    |
    /// 14 |   for (let i = 0; i < p.count; i++) {
    ///    |                       ^^^^^^^ `p.count` is a parameter
    ///    |
    ///    = help: ...
    /// ```
    #[must_use]
    pub fn render(&self, file: &SourceFile<'_>) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "{}[{}]: {}",
            self.severity.as_str(),
            self.code,
            self.message
        );
        let primary = file.position(self.primary.span.start);
        let mut gutter_lines = vec![primary.line];
        for label in &self.secondary {
            gutter_lines.push(file.position(label.span.start).line);
        }
        let width = gutter_lines
            .iter()
            .map(|line| line.to_string().len())
            .max()
            .unwrap_or(1);
        let pad = " ".repeat(width);
        let _ = writeln!(
            out,
            "{pad}--> {}:{}:{}",
            file.name(),
            primary.line,
            primary.column
        );
        let _ = writeln!(out, "{pad} |");
        render_label(&mut out, file, &self.primary, '^', width);
        for label in &self.secondary {
            render_label(&mut out, file, label, '-', width);
        }
        if !self.notes.is_empty() || self.help.is_some() {
            let _ = writeln!(out, "{pad} |");
        }
        for note in &self.notes {
            let _ = writeln!(out, "{pad} = note: {note}");
        }
        if let Some(help) = &self.help {
            let _ = writeln!(out, "{pad} = help: {help}");
        }
        out
    }

    /// Machine-readable form for `asciiwall build --json` and editor integrations.
    #[must_use]
    pub fn to_json(&self, file: &SourceFile<'_>) -> serde_json::Value {
        let label = |label: &Label| {
            let start = file.position(label.span.start);
            let end = file.position(label.span.end);
            serde_json::json!({
                "start": label.span.start,
                "end": label.span.end,
                "line": start.line,
                "column": start.column,
                "end_line": end.line,
                "end_column": end.column,
                "message": label.message,
            })
        };
        serde_json::json!({
            "code": self.code.as_str(),
            "severity": self.severity.as_str(),
            "message": self.message,
            "file": file.name(),
            "primary": label(&self.primary),
            "secondary": self.secondary.iter().map(label).collect::<Vec<_>>(),
            "notes": self.notes,
            "help": self.help,
        })
    }
}

fn render_label(out: &mut String, file: &SourceFile<'_>, label: &Label, mark: char, width: usize) {
    let start = file.position(label.span.start);
    let line_text = file.line_text(start.line);
    let display: String = line_text
        .chars()
        .map(|c| if c == '\t' { ' ' } else { c })
        .collect();
    let _ = writeln!(out, "{:>width$} | {display}", start.line);
    let end = file.position(label.span.end.max(label.span.start));
    let first = start.column.saturating_sub(1) as usize;
    let line_len = line_text.chars().count();
    let last = if end.line == start.line {
        (end.column.saturating_sub(1) as usize).max(first + 1)
    } else {
        line_len.max(first + 1)
    };
    let carets: String = std::iter::repeat_n(mark, last - first).collect();
    let pad = " ".repeat(width);
    if label.message.is_empty() {
        let _ = writeln!(out, "{pad} | {}{carets}", " ".repeat(first));
    } else {
        let _ = writeln!(
            out,
            "{pad} | {}{carets} {}",
            " ".repeat(first),
            label.message
        );
    }
}

/// One-based line and column (columns count Unicode scalar values).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Position {
    pub line: u32,
    pub column: u32,
}

/// Source text with a line index. Offsets past the end clamp to the end; offsets inside a
/// multi-byte character clamp to its start, so no rendering path can panic.
#[derive(Clone, Debug)]
pub struct SourceFile<'s> {
    name: &'s str,
    text: &'s str,
    line_starts: Vec<u32>,
}

impl<'s> SourceFile<'s> {
    /// Builds the index. `text` must already be within the input size limit (its length fits
    /// `u32`); longer text is indexed up to `u32::MAX` bytes.
    #[must_use]
    pub fn new(name: &'s str, text: &'s str) -> Self {
        let limit = text.len().min(u32::MAX as usize);
        let mut line_starts = vec![0u32];
        let bytes = &text.as_bytes()[..limit];
        let mut index = 0usize;
        while index < bytes.len() {
            match bytes[index] {
                b'\n' => line_starts.push(index as u32 + 1),
                b'\r' => {
                    if bytes.get(index + 1) == Some(&b'\n') {
                        index += 1;
                    }
                    line_starts.push(index as u32 + 1);
                }
                _ => {}
            }
            index += 1;
        }
        Self {
            name,
            text,
            line_starts,
        }
    }

    #[must_use]
    pub fn name(&self) -> &str {
        self.name
    }

    #[must_use]
    pub fn text(&self) -> &str {
        self.text
    }

    fn clamp(&self, offset: u32) -> usize {
        let mut offset = (offset as usize).min(self.text.len());
        while offset > 0 && !self.text.is_char_boundary(offset) {
            offset -= 1;
        }
        offset
    }

    #[must_use]
    pub fn position(&self, offset: u32) -> Position {
        let offset = self.clamp(offset);
        let line_index = match self.line_starts.binary_search(&(offset as u32)) {
            Ok(index) => index,
            Err(index) => index.saturating_sub(1),
        };
        let line_start = self.line_starts[line_index] as usize;
        let mut column = self.text[line_start..offset].chars().count() as u32 + 1;
        // A byte order mark is not a visible column.
        if line_index == 0 && self.text.starts_with('\u{feff}') && offset > 0 {
            column -= 1;
        }
        Position {
            line: line_index as u32 + 1,
            column,
        }
    }

    /// The text of a one-based line without its terminator (and without a leading BOM).
    #[must_use]
    pub fn line_text(&self, line: u32) -> &str {
        let index = (line.max(1) - 1) as usize;
        let Some(&start) = self.line_starts.get(index) else {
            return "";
        };
        let start = start as usize;
        let end = self
            .line_starts
            .get(index + 1)
            .map_or(self.text.len(), |&next| next as usize);
        let line = self.text[start..end].trim_end_matches(['\n', '\r']);
        if index == 0 {
            line.trim_start_matches('\u{feff}')
        } else {
            line
        }
    }
}

/// Renders every diagnostic, sorted by position, separated by blank lines.
#[must_use]
pub fn render_all(diagnostics: &[Diagnostic], file: &SourceFile<'_>) -> String {
    let mut out = String::new();
    for (index, diagnostic) in diagnostics.iter().enumerate() {
        if index > 0 {
            out.push('\n');
        }
        out.push_str(&diagnostic.render(file));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_round_trip_and_are_unique() {
        let mut seen = std::collections::BTreeSet::new();
        for code in Code::ALL {
            assert_eq!(Code::parse(code.as_str()), Some(code));
            assert!(seen.insert(code.as_str()));
        }
    }

    #[test]
    fn positions_handle_crlf_bom_and_non_ascii() {
        let text = "\u{feff}let a = 1;\r\nconst é = 2;\rx\n";
        let file = SourceFile::new("s.ts", text);
        assert_eq!(file.position(3), Position { line: 1, column: 1 });
        let second = text.find("const").unwrap() as u32;
        assert_eq!(file.position(second), Position { line: 2, column: 1 });
        let eq = text.find("= 2").unwrap() as u32;
        assert_eq!(file.position(eq), Position { line: 2, column: 9 });
        let x = text.find('x').unwrap() as u32;
        assert_eq!(file.position(x), Position { line: 3, column: 1 });
        assert_eq!(file.line_text(1), "let a = 1;");
        assert_eq!(file.line_text(2), "const é = 2;");
        // Inside a multi-byte character and past the end never panic.
        let inside = text.find('é').unwrap() as u32 + 1;
        assert_eq!(file.position(inside).line, 2);
        assert_eq!(file.position(10_000).line, 4);
    }

    #[test]
    fn render_points_at_the_span() {
        let text = "for (let i = 0; i < p.count; i++) {}\n";
        let file = SourceFile::new("src/scene.ts", text);
        let start = text.find("p.count").unwrap() as u32;
        let diagnostic = Diagnostic::error(
            Code::Ts005,
            Span::new(start, start + 7),
            "loop bound is not a compile-time constant",
        )
        .with_label("`p.count` is a parameter")
        .with_help("declare a maximum");
        let rendered = diagnostic.render(&file);
        assert!(rendered.starts_with("error[SDK-TS005]: loop bound"));
        assert!(rendered.contains("--> src/scene.ts:1:21"));
        assert!(rendered.contains("^^^^^^^ `p.count` is a parameter"));
        assert!(rendered.contains("= help: declare a maximum"));
        let json = diagnostic.to_json(&file);
        assert_eq!(json["code"], "SDK-TS005");
        assert_eq!(json["primary"]["column"], 21);
        assert_eq!(json["primary"]["end_column"], 28);
    }
}
