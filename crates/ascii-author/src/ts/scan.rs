//! Pre-parse nesting check.
//!
//! oxc's parser and semantic builder recurse once per syntactic nesting level and have no depth
//! guard of their own, so a hostile source such as ten thousand opening parentheses, a long
//! `!!!!x` or `a + a + ... + a` chain, or `if (x) if (x) ...` would overflow the stack. This
//! scanner runs first, in linear time and constant memory per nesting level, and computes an
//! upper bound of the AST depth the parser can reach. Sources whose bound exceeds the limit are
//! rejected with a diagnostic before oxc sees them.
//!
//! The bound counts, per bracket level, every token that can open a nesting level (brackets,
//! operator characters, unary keywords, statement keywords) since the last point where an
//! expression or statement chain provably ended (`;` or `,` at that level, or a statement
//! keyword that starts a sibling statement). Bracket levels add up. Over-counting only makes
//! the check stricter; it never under-counts.
//!
//! Lexing is faithful for strings, template literals (with nested `${}`), comments and line
//! terminators. The one context-dependent token in JavaScript is `/` (division or the start of
//! a regular expression literal). Instead of guessing, the scanner follows both
//! interpretations as separate states, merging states that reach the same lexical situation,
//! so the true interpretation is always among the tracked states and the bound stays sound.

use crate::diagnostics::{Code, Diagnostic, Span};

/// Largest number of simultaneously tracked lexical interpretations.
const MAX_STATES: usize = 16;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FrameKind {
    File,
    Paren,
    Bracket,
    Brace,
    TemplateExpr,
    Template,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Frame {
    kind: FrameKind,
    count: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Mode {
    /// Code, or template text when the top frame is a template.
    Normal,
    Str {
        quote: char,
        escaped: bool,
    },
    TemplateEscape,
    LineComment,
    BlockComment {
        star: bool,
    },
    Regex {
        in_class: bool,
        escaped: bool,
    },
}

/// Class of the previous significant token, for the statement-keyword reset rule.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Prev {
    /// Start of a frame, `;` or a block-closing `}`: a keyword here starts a sibling statement.
    Boundary,
    Other,
}

#[derive(Clone, Debug)]
struct State {
    frames: Vec<Frame>,
    /// Rolling hashes of the frame kinds, one per frame, for cheap state comparison.
    hashes: Vec<u64>,
    total: u32,
    peak: u32,
    peak_offset: u32,
    mode: Mode,
    prev: Prev,
    word: [u8; 12],
    word_len: u8,
    word_long: bool,
    in_word: bool,
    /// The second character of a two-character token (`//`, `/*`, `${`) is consumed.
    skip_next: bool,
}

impl State {
    fn new() -> Self {
        Self {
            frames: vec![Frame {
                kind: FrameKind::File,
                count: 0,
            }],
            hashes: vec![hash_step(0, FrameKind::File)],
            total: 1,
            peak: 1,
            peak_offset: 0,
            mode: Mode::Normal,
            prev: Prev::Boundary,
            word: [0; 12],
            word_len: 0,
            word_long: false,
            in_word: false,
            skip_next: false,
        }
    }

    fn key(&self) -> (bool, Mode, Prev, u64, usize, bool, [u8; 12], u8, bool) {
        (
            self.skip_next,
            self.mode,
            self.prev,
            *self.hashes.last().unwrap_or(&0),
            self.frames.len(),
            self.in_word,
            self.word,
            self.word_len,
            self.word_long,
        )
    }

    fn top(&self) -> FrameKind {
        self.frames
            .last()
            .map_or(FrameKind::File, |frame| frame.kind)
    }

    fn bump(&mut self, offset: u32) {
        if let Some(frame) = self.frames.last_mut() {
            frame.count = frame.count.saturating_add(1);
        }
        self.total = self.total.saturating_add(1);
        self.note(offset);
    }

    fn note(&mut self, offset: u32) {
        if self.total > self.peak {
            self.peak = self.total;
            self.peak_offset = offset;
        }
    }

    fn reset(&mut self) {
        if let Some(frame) = self.frames.last_mut() {
            self.total = self.total.saturating_sub(frame.count);
            frame.count = 0;
        }
    }

    fn push(&mut self, kind: FrameKind, offset: u32) {
        // The opener is a nesting token of the enclosing level, and the new level adds one.
        if kind != FrameKind::Template {
            self.bump(offset);
        }
        let parent = *self.hashes.last().unwrap_or(&0);
        self.frames.push(Frame { kind, count: 0 });
        self.hashes.push(hash_step(parent, kind));
        self.total = self.total.saturating_add(1);
        self.note(offset);
        self.prev = Prev::Boundary;
    }

    /// Pops a frame of `kind`. A mismatched closer is a syntax error; it is ignored so the
    /// bound can only over-count.
    fn pop(&mut self, kind: FrameKind) -> bool {
        if self.frames.len() > 1 && self.top() == kind {
            let frame = self.frames.pop().unwrap_or(Frame { kind, count: 0 });
            self.hashes.pop();
            self.total = self.total.saturating_sub(frame.count + 1);
            true
        } else {
            false
        }
    }

    fn end_word(&mut self, offset: u32) {
        if !self.in_word {
            return;
        }
        self.in_word = false;
        let word = &self.word[..usize::from(self.word_len)];
        if self.word_long {
            self.prev = Prev::Other;
        } else if STATEMENT_KEYWORDS.contains(&word) {
            // A statement keyword after a boundary starts a sibling statement: every chain at
            // this level has ended. Anywhere else (`if (x) if`, `else if`, `a: if`) it nests.
            if self.prev == Prev::Boundary {
                self.reset();
            }
            self.bump(offset);
            self.prev = Prev::Other;
        } else {
            if UNARY_KEYWORDS.contains(&word) {
                self.bump(offset);
            }
            self.prev = Prev::Other;
        }
        self.word_len = 0;
        self.word_long = false;
    }

    fn push_word_char(&mut self, c: char) {
        if !self.in_word {
            self.in_word = true;
            self.word_len = 0;
            self.word_long = false;
        }
        if c.is_ascii() && usize::from(self.word_len) < self.word.len() {
            self.word[usize::from(self.word_len)] = c as u8;
            self.word_len += 1;
        } else {
            self.word_long = true;
        }
    }
}

const STATEMENT_KEYWORDS: &[&[u8]] = &[
    b"const",
    b"let",
    b"var",
    b"if",
    b"for",
    b"while",
    b"do",
    b"return",
    b"break",
    b"continue",
    b"switch",
    b"try",
    b"throw",
    b"import",
    b"export",
    b"case",
    b"default",
    b"debugger",
    b"with",
];

const UNARY_KEYWORDS: &[&[u8]] = &[
    b"typeof",
    b"void",
    b"delete",
    b"new",
    b"await",
    b"yield",
    b"in",
    b"instanceof",
    b"of",
    b"else",
    b"keyof",
    b"infer",
    b"function",
    b"class",
    b"extends",
];

fn hash_step(parent: u64, kind: FrameKind) -> u64 {
    // FNV-1a style mixing; collisions only merge two states, which keeps the larger counts.
    let mut hash = parent ^ 0xcbf2_9ce4_8422_2325;
    hash = hash.wrapping_mul(0x0100_0000_01b3);
    hash ^= kind as u64 + 1;
    hash.wrapping_mul(0x0100_0000_01b3)
}

fn is_line_terminator(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

fn is_whitespace(c: char) -> bool {
    matches!(
        c,
        ' ' | '\t' | '\u{000b}' | '\u{000c}' | '\u{00a0}' | '\u{feff}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}' | '\u{202f}' | '\u{205f}' | '\u{3000}'
    )
}

fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric()
        || c == '_'
        || c == '$'
        || c == '\\'
        || (!c.is_ascii() && !is_whitespace(c) && !is_line_terminator(c))
}

/// Result of stepping one state over one character.
enum Step {
    One,
    /// The state forks at a `/` into a division state (self) and a regex state.
    Fork(Box<State>),
}

fn step(state: &mut State, c: char, next: Option<char>, offset: u32) -> Step {
    if state.skip_next {
        state.skip_next = false;
        return Step::One;
    }
    match state.mode {
        Mode::Str { quote, escaped } => {
            state.mode = if escaped {
                Mode::Str {
                    quote,
                    escaped: false,
                }
            } else if c == '\\' {
                Mode::Str {
                    quote,
                    escaped: true,
                }
            } else if c == quote || is_line_terminator(c) {
                state.prev = Prev::Other;
                Mode::Normal
            } else {
                state.mode
            };
            Step::One
        }
        Mode::TemplateEscape => {
            state.mode = Mode::Normal;
            Step::One
        }
        Mode::LineComment => {
            if is_line_terminator(c) {
                state.mode = Mode::Normal;
            }
            Step::One
        }
        Mode::BlockComment { star } => {
            state.mode = if star && c == '/' {
                Mode::Normal
            } else {
                Mode::BlockComment { star: c == '*' }
            };
            Step::One
        }
        Mode::Regex { in_class, escaped } => {
            state.mode = if is_line_terminator(c) {
                // An unterminated literal: the parser reports it and resumes as code.
                state.prev = Prev::Other;
                Mode::Normal
            } else if escaped {
                Mode::Regex {
                    in_class,
                    escaped: false,
                }
            } else if c == '\\' {
                Mode::Regex {
                    in_class,
                    escaped: true,
                }
            } else if c == '[' {
                Mode::Regex {
                    in_class: true,
                    escaped: false,
                }
            } else if c == ']' {
                Mode::Regex {
                    in_class: false,
                    escaped: false,
                }
            } else if c == '/' && !in_class {
                state.prev = Prev::Other;
                Mode::Normal
            } else {
                state.mode
            };
            Step::One
        }
        Mode::Normal if state.top() == FrameKind::Template => {
            match c {
                '\\' => state.mode = Mode::TemplateEscape,
                '`' => {
                    state.pop(FrameKind::Template);
                    state.prev = Prev::Other;
                }
                '$' if next == Some('{') => {
                    state.push(FrameKind::TemplateExpr, offset);
                    state.skip_next = true;
                }
                _ => {}
            }
            Step::One
        }
        Mode::Normal => code(state, c, next, offset),
    }
}

fn code(state: &mut State, c: char, next: Option<char>, offset: u32) -> Step {
    if is_word_char(c) {
        state.push_word_char(c);
        return Step::One;
    }
    state.end_word(offset);
    if is_whitespace(c) || is_line_terminator(c) {
        return Step::One;
    }
    match c {
        '"' | '\'' => {
            state.mode = Mode::Str {
                quote: c,
                escaped: false,
            };
        }
        '`' => {
            state.bump(offset);
            state.push(FrameKind::Template, offset);
        }
        '(' => state.push(FrameKind::Paren, offset),
        '[' => state.push(FrameKind::Bracket, offset),
        '{' => state.push(FrameKind::Brace, offset),
        ')' => {
            state.pop(FrameKind::Paren);
            state.prev = Prev::Other;
        }
        ']' => {
            state.pop(FrameKind::Bracket);
            state.prev = Prev::Other;
        }
        '}' => {
            if state.top() == FrameKind::TemplateExpr {
                state.pop(FrameKind::TemplateExpr);
            } else {
                state.pop(FrameKind::Brace);
                state.prev = Prev::Boundary;
            }
        }
        ';' | ',' => {
            state.reset();
            state.prev = Prev::Boundary;
        }
        '/' if next == Some('/') => {
            state.mode = Mode::LineComment;
            state.skip_next = true;
        }
        '/' if next == Some('*') => {
            state.mode = Mode::BlockComment { star: false };
            state.skip_next = true;
        }
        '/' => {
            // Division here; the regular-expression reading continues as a second state.
            let mut regex = Box::new(state.clone());
            regex.mode = Mode::Regex {
                in_class: false,
                escaped: false,
            };
            regex.bump(offset);
            state.bump(offset);
            state.prev = Prev::Other;
            return Step::Fork(regex);
        }
        _ => {
            // Operators and other punctuation: each can open an expression level.
            state.bump(offset);
            state.prev = Prev::Other;
        }
    }
    Step::One
}

/// Checks that the nesting bound of `source` stays within `limit`. `base` is the byte offset
/// of `source` in the original text (non-zero after a stripped BOM).
pub fn check_nesting(source: &str, limit: u32, base: u32) -> Result<(), Box<Diagnostic>> {
    let mut states = vec![State::new()];
    let mut chars = source.char_indices().peekable();
    while let Some((index, c)) = chars.next() {
        let next = chars.peek().map(|&(_, next)| next);
        let offset = base + index as u32;
        let mut forks = Vec::new();
        for state in &mut states {
            if let Step::Fork(regex) = step(state, c, next, offset) {
                forks.push(*regex);
            }
        }
        states.extend(forks);
        merge(&mut states);
        if states.len() > MAX_STATES {
            return Err(Box::new(Diagnostic::error(
                Code::Ts012,
                Span::new(offset, offset + c.len_utf8() as u32),
                "source is too ambiguous to pre-check: too many `/` that could start regular expressions",
            )
            .with_help("regular expressions are not part of the authoring subset; remove them")));
        }
        if let Some(state) = states.iter().find(|state| state.peak > limit) {
            let at = state.peak_offset;
            return Err(Box::new(
                Diagnostic::error(
                    Code::Ts012,
                    Span::new(at, at + 1),
                    format!("source nests too deeply (more than {limit} levels before parsing)"),
                )
                .with_label("nesting limit exceeded here")
                .with_note(
                    "the parser runs only on sources whose nesting bound is known to be safe",
                )
                .with_help("split deeply nested expressions into named `const` steps"),
            ));
        }
    }
    Ok(())
}

fn merge(states: &mut Vec<State>) {
    if states.len() < 2 {
        return;
    }
    let mut merged: Vec<State> = Vec::with_capacity(states.len());
    for state in states.drain(..) {
        if let Some(existing) = merged
            .iter_mut()
            .find(|existing| existing.key() == state.key())
        {
            for (a, b) in existing.frames.iter_mut().zip(&state.frames) {
                a.count = a.count.max(b.count);
            }
            existing.total = existing.frames.len() as u32
                + existing.frames.iter().map(|frame| frame.count).sum::<u32>();
            if state.peak > existing.peak {
                existing.peak = state.peak;
                existing.peak_offset = state.peak_offset;
            }
        } else {
            merged.push(state);
        }
    }
    *states = merged;
}
