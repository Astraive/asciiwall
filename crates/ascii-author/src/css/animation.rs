//! Motion: `@keyframes` selectors, the `animation` and `transition` shorthands and longhands,
//! easing functions and `transform` lists (SDK-004).
//!
//! Every motion value is a compile-time constant: durations and delays fold to whole
//! milliseconds, iteration counts to Q16.16, easing arguments to numbers. Only keyframe
//! *values* and `transform` lengths may use `var()`, viewport units and `calc()`; they are
//! evaluated by the engine like any other declaration.
//!
//! Longhands are comma-separated lists. A rule's motion declarations apply in source order on
//! top of each other (a shorthand resets every longhand of its family). The cascade
//! ([`crate::css::cascade`]) then layers a rule's lists over the element's earlier rules that
//! hold unconditionally or under the same condition, and resolves the lists the CSS way: the
//! `animation-name` (or `transition-property`) list sets the count and the other lists repeat
//! to match.

use ascii_program::fixed::ONE;
use ascii_program::limits::{MAX_CALL_ARGS, MAX_LIST_REFERENCES, MAX_TIME_MS, MAX_VALUE_CALLS};
use ascii_program::style::{
    Call, Direction, FillMode, Iterations, Keyword, Leaf, PlayState, StyleFn, Term, Unit, Value,
};
use ascii_program::style_math::Dimension;

use crate::css::parser::{Cv, Function, span_of, trim};
use crate::css::tokenizer::TokenKind;
use crate::css::values::{Expr, TypeCx, parse_terms, scalar_term};
use crate::diagnostics::{Code, Diagnostic, Span};

/// The motion properties handled here rather than by the value lowering.
pub const MOTION_PROPERTIES: &[&str] = &[
    "animation",
    "animation-name",
    "animation-duration",
    "animation-delay",
    "animation-iteration-count",
    "animation-direction",
    "animation-fill-mode",
    "animation-play-state",
    "animation-timing-function",
    "transition",
    "transition-property",
    "transition-duration",
    "transition-delay",
    "transition-timing-function",
];

/// Whether `name` is a motion shorthand or longhand.
#[must_use]
pub fn is_motion(name: &str) -> bool {
    MOTION_PROPERTIES.contains(&name)
}

fn invalid(span: Span, message: impl Into<String>) -> Diagnostic {
    Diagnostic::error(Code::Css010, span, message)
}

fn closed(word: &str) -> Keyword {
    Keyword::parse(word).expect("motion keywords are in the closed keyword table")
}

/// Splits a value at top-level commas; every item is trimmed and non-empty.
fn split(values: &[Cv], span: Span) -> Result<Vec<&[Cv]>, Diagnostic> {
    let items: Vec<&[Cv]> = values
        .split(|value| value.kind() == Some(&TokenKind::Comma))
        .map(trim)
        .collect();
    if items.iter().any(|item| item.is_empty()) {
        return Err(Diagnostic::error(Code::Css003, span, "empty list item"));
    }
    if items.len() > MAX_LIST_REFERENCES {
        return Err(Diagnostic::error(
            Code::Css020,
            span,
            format!("a motion list has more than {MAX_LIST_REFERENCES} items"),
        ));
    }
    Ok(items)
}

/// The non-whitespace component values of one list item.
fn words(item: &[Cv]) -> Vec<&Cv> {
    item.iter().filter(|value| !value.is_whitespace()).collect()
}

// --- keyframe selectors -----------------------------------------------------------------------

/// Parses a keyframe selector list (`from`, `to`, percentages) into Q16.16 offsets.
///
/// # Errors
///
/// `SDK-CSS003` for anything else and percentages outside `0%..=100%`.
pub fn keyframe_offsets(prelude: &[Cv], span: Span) -> Result<Vec<i32>, Diagnostic> {
    let bad = |at: Span| {
        Diagnostic::error(
            Code::Css003,
            at,
            "a keyframe selector is `from`, `to` or a percentage",
        )
    };
    let mut offsets = Vec::new();
    for item in split(prelude, span)? {
        let at = span_of(item, span);
        let offset = match words(item).as_slice() {
            [value] => match value.kind() {
                Some(TokenKind::Ident(word)) if word.eq_ignore_ascii_case("from") => 0,
                Some(TokenKind::Ident(word)) if word.eq_ignore_ascii_case("to") => ONE,
                Some(TokenKind::Percentage(number)) => number
                    .scaled(1, 100, 16)
                    .and_then(|v| i32::try_from(v).ok())
                    .filter(|v| (0..=ONE).contains(v))
                    .ok_or_else(|| {
                        Diagnostic::error(
                            Code::Css003,
                            at,
                            "keyframe offsets are between 0% and 100%",
                        )
                    })?,
                _ => return Err(bad(at)),
            },
            _ => return Err(bad(at)),
        };
        offsets.push(offset);
    }
    Ok(offsets)
}

// --- scalars ----------------------------------------------------------------------------------

fn parse_one(value: &Cv) -> Result<Expr, Diagnostic> {
    let mut terms = parse_terms(std::slice::from_ref(value))?;
    terms
        .pop()
        .ok_or_else(|| Diagnostic::error(Code::Css003, value.span(), "missing value"))
}

/// A constant time in milliseconds (`0` is accepted).
fn time_ms(value: &Cv, cx: &TypeCx<'_>, non_negative: bool) -> Result<i32, Diagnostic> {
    let span = value.span();
    let expr = parse_one(value)?;
    if let Expr::Number(number, _) = &expr
        && number.is_zero()
    {
        return Ok(0);
    }
    let ms = match scalar_term(&expr, Dimension::Time, cx)? {
        Term::Leaf(Leaf::Ms(ms)) => ms,
        _ => {
            return Err(invalid(span, "durations and delays must be constant times")
                .with_help("use s or ms without var() or parameters"));
        }
    };
    if ms.unsigned_abs() > MAX_TIME_MS.unsigned_abs() || (non_negative && ms < 0) {
        return Err(invalid(
            span,
            if non_negative {
                "a duration is between 0s and one day"
            } else {
                "a delay is within one day either way"
            },
        ));
    }
    Ok(ms)
}

fn is_time(value: &Cv) -> bool {
    match value {
        Cv::Token(token) => matches!(&token.kind, TokenKind::Dimension(_, unit)
            if unit.eq_ignore_ascii_case("s") || unit.eq_ignore_ascii_case("ms")),
        Cv::Function(function) => function.name.eq_ignore_ascii_case("calc"),
        Cv::Block(_) => false,
    }
}

fn number_q16(value: &Cv) -> Option<i32> {
    match value.kind() {
        Some(TokenKind::Number(number)) => number.to_q16(),
        _ => None,
    }
}

fn iterations(value: &Cv) -> Result<Iterations, Diagnostic> {
    if value
        .ident()
        .is_some_and(|word| word.eq_ignore_ascii_case("infinite"))
    {
        return Ok(Iterations::Infinite);
    }
    match number_q16(value) {
        Some(count) if count >= 0 => Ok(Iterations::Finite(count)),
        _ => Err(invalid(
            value.span(),
            "an iteration count is a non-negative number or `infinite`",
        )),
    }
}

// --- easing -----------------------------------------------------------------------------------

fn is_easing(value: &Cv) -> bool {
    match value {
        Cv::Token(_) => value.ident().is_some_and(|word| {
            ascii_program::style::EASING_KEYWORDS.contains(&word.to_ascii_lowercase().as_str())
        }),
        Cv::Function(function) => matches!(
            function.name.to_ascii_lowercase().as_str(),
            "cubic-bezier" | "steps" | "linear"
        ),
        Cv::Block(_) => false,
    }
}

/// Lowers one easing function (`linear`, `ease`, `ease-in`, `ease-out`, `ease-in-out`,
/// `step-start`, `step-end`, `cubic-bezier()`, `steps()`, `linear()`).
///
/// # Errors
///
/// `SDK-CSS010` for other values, `cubic-bezier()` x values outside `0..=1`, `steps(0)` and
/// `steps(1, jump-none)`, and malformed `linear()` point lists.
pub fn easing(value: &Cv) -> Result<Value, Diagnostic> {
    let span = value.span();
    if let Some(word) = value.ident() {
        let word = word.to_ascii_lowercase();
        if ascii_program::style::EASING_KEYWORDS.contains(&word.as_str()) {
            return Ok(Value::Term(Term::Leaf(Leaf::Kw(closed(&word)))));
        }
        return Err(invalid(span, format!("`{word}` is not an easing function")).with_help(
            "use linear, ease, ease-in, ease-out, ease-in-out, step-start, step-end, cubic-bezier(), steps() or linear()",
        ));
    }
    let Cv::Function(function) = value else {
        return Err(invalid(span, "expected an easing function"));
    };
    let name = function.name.to_ascii_lowercase();
    let args = split(&function.args, function.span)?;
    let number = |item: &[Cv]| -> Result<i32, Diagnostic> {
        match words(item).as_slice() {
            [single] => number_q16(single)
                .ok_or_else(|| invalid(single.span(), "easing arguments are constant numbers")),
            _ => Err(invalid(span_of(item, span), "expected one number")),
        }
    };
    match name.as_str() {
        "cubic-bezier" => {
            if args.len() != 4 {
                return Err(invalid(span, "cubic-bezier() takes four numbers"));
            }
            let mut out = Vec::with_capacity(4);
            for (position, item) in args.iter().enumerate() {
                let value = number(item)?;
                if position % 2 == 0 && !(0..=ONE).contains(&value) {
                    return Err(invalid(
                        span_of(item, span),
                        "cubic-bezier() x values are between 0 and 1",
                    ));
                }
                out.push(Term::Leaf(Leaf::Num(value)));
            }
            Ok(Value::Call(Call {
                function: StyleFn::CubicBezier,
                args: out,
            }))
        }
        "steps" => {
            if args.is_empty() || args.len() > 2 {
                return Err(invalid(
                    span,
                    "steps() takes a count and an optional position",
                ));
            }
            let count = match words(args[0]).as_slice() {
                [single] => match single.kind() {
                    Some(TokenKind::Number(number)) => number.to_integer(),
                    _ => None,
                },
                _ => None,
            }
            .filter(|count| *count >= 1)
            .ok_or_else(|| {
                invalid(
                    span_of(args[0], span),
                    "steps() needs a positive integer count",
                )
            })?;
            let mut out = vec![Term::Leaf(Leaf::Int(count))];
            if let Some(item) = args.get(1) {
                let word = match words(item).as_slice() {
                    [single] => single.ident().map(str::to_ascii_lowercase),
                    _ => None,
                }
                .filter(|word| ascii_program::style::STEP_POSITIONS.contains(&word.as_str()))
                .ok_or_else(|| {
                    invalid(span_of(item, span), "unknown steps() position")
                        .with_help("use jump-start, jump-end, jump-none, jump-both, start or end")
                })?;
                if word == "jump-none" && count < 2 {
                    return Err(invalid(
                        span,
                        "steps() with jump-none needs at least 2 steps",
                    ));
                }
                out.push(Term::Leaf(Leaf::Kw(closed(&word))));
            }
            Ok(Value::Call(Call {
                function: StyleFn::Steps,
                args: out,
            }))
        }
        "linear" => {
            let mut out = Vec::new();
            for item in &args {
                let parts = words(item);
                let Some((first, positions)) = parts.split_first() else {
                    continue;
                };
                let output = number_q16(first)
                    .ok_or_else(|| invalid(first.span(), "linear() points start with a number"))?;
                out.push(Term::Leaf(Leaf::Num(output)));
                if positions.len() > 2 {
                    return Err(invalid(
                        positions[2].span(),
                        "a linear() point has at most two positions",
                    ));
                }
                for position in positions {
                    match position.kind() {
                        Some(TokenKind::Percentage(number)) => {
                            let value = number.to_q16().ok_or_else(|| {
                                invalid(position.span(), "percentage is out of range")
                            })?;
                            out.push(Term::Leaf(Leaf::Len {
                                value,
                                unit: Unit::Percent,
                            }));
                        }
                        _ => {
                            return Err(invalid(
                                position.span(),
                                "linear() positions are percentages",
                            ));
                        }
                    }
                }
            }
            if args.len() < 2 {
                return Err(invalid(span, "linear() needs at least two points"));
            }
            if out.len() > 32 || out.len() > MAX_CALL_ARGS {
                return Err(Diagnostic::error(
                    Code::Css020,
                    span,
                    "linear() has more than 32 numbers and positions",
                ));
            }
            Ok(Value::Call(Call {
                function: StyleFn::Linear,
                args: out,
            }))
        }
        _ => Err(invalid(span, format!("{name}() is not an easing function"))),
    }
}

fn easing_item(item: &[Cv], span: Span) -> Result<Value, Diagnostic> {
    match words(item).as_slice() {
        [single] => easing(single),
        _ => Err(invalid(span_of(item, span), "expected one easing function")),
    }
}

// --- animation lists --------------------------------------------------------------------------

/// A keyframes reference: the name and where it was written (`None` is `none`).
pub type NameRef = Option<(String, Span)>;

/// The longhand lists of the `animation` family set by one rule (`None`: not set).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AnimationLists {
    pub names: Option<Vec<NameRef>>,
    pub durations: Option<Vec<i32>>,
    pub delays: Option<Vec<i32>>,
    pub iterations: Option<Vec<Iterations>>,
    pub directions: Option<Vec<Direction>>,
    pub fills: Option<Vec<FillMode>>,
    pub play_states: Option<Vec<PlayState>>,
    pub easings: Option<Vec<Value>>,
}

/// One resolved animation of an element.
#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedAnimation {
    pub name: NameRef,
    pub duration_ms: i32,
    pub delay_ms: i32,
    pub iterations: Iterations,
    pub direction: Direction,
    pub fill_mode: FillMode,
    pub play_state: PlayState,
    pub easing: Value,
}

fn ease() -> Value {
    Value::Term(Term::Leaf(Leaf::Kw(closed("ease"))))
}

fn layer<T: Clone>(list: Option<&Vec<T>>, index: usize, initial: T) -> T {
    match list {
        Some(items) if !items.is_empty() => items[index % items.len()].clone(),
        _ => initial,
    }
}

fn keyword_of<T: Copy>(value: &Cv, all: &[T], key: fn(T) -> &'static str) -> Option<T> {
    let word = value.ident()?.to_ascii_lowercase();
    all.iter().copied().find(|item| key(*item) == word)
}

fn ident_name(value: &Cv) -> Option<NameRef> {
    let word = value.ident()?;
    if word.eq_ignore_ascii_case("none") {
        return Some(None);
    }
    Some(Some((word.to_owned(), value.span())))
}

impl AnimationLists {
    /// Applies one `animation` or `animation-*` declaration of the rule.
    ///
    /// # Errors
    ///
    /// Malformed values (`SDK-CSS010`), unknown keywords and list limits (`SDK-CSS020`).
    pub fn apply(
        &mut self,
        name: &str,
        value: &[Cv],
        span: Span,
        cx: &TypeCx<'_>,
    ) -> Result<(), Diagnostic> {
        let items = split(value, span)?;
        let each = |parse: &dyn Fn(&Cv) -> Option<()>| -> Result<(), Diagnostic> {
            for item in &items {
                match words(item).as_slice() {
                    [single] if parse(single).is_some() => {}
                    _ => {
                        return Err(invalid(
                            span_of(item, span),
                            format!("invalid `{name}` value"),
                        ));
                    }
                }
            }
            Ok(())
        };
        let singles = || items.iter().map(|item| words(item)).collect::<Vec<_>>();
        match name {
            "animation" => return self.shorthand(&items, cx),
            "animation-name" => {
                each(&|v| ident_name(v).map(drop))?;
                self.names = Some(singles().iter().filter_map(|w| ident_name(w[0])).collect());
            }
            "animation-duration" | "animation-delay" => {
                let mut list = Vec::with_capacity(items.len());
                for item in &items {
                    match words(item).as_slice() {
                        [single] => list.push(time_ms(single, cx, name == "animation-duration")?),
                        _ => return Err(invalid(span_of(item, span), "expected one time")),
                    }
                }
                if name == "animation-duration" {
                    self.durations = Some(list);
                } else {
                    self.delays = Some(list);
                }
            }
            "animation-iteration-count" => {
                let mut list = Vec::with_capacity(items.len());
                for item in &items {
                    match words(item).as_slice() {
                        [single] => list.push(iterations(single)?),
                        _ => return Err(invalid(span_of(item, span), "expected one count")),
                    }
                }
                self.iterations = Some(list);
            }
            "animation-direction" => {
                each(&|v| keyword_of(v, Direction::ALL, Direction::key).map(drop))?;
                self.directions = Some(
                    singles()
                        .iter()
                        .filter_map(|w| keyword_of(w[0], Direction::ALL, Direction::key))
                        .collect(),
                );
            }
            "animation-fill-mode" => {
                each(&|v| keyword_of(v, FillMode::ALL, FillMode::key).map(drop))?;
                self.fills = Some(
                    singles()
                        .iter()
                        .filter_map(|w| keyword_of(w[0], FillMode::ALL, FillMode::key))
                        .collect(),
                );
            }
            "animation-play-state" => {
                each(&|v| keyword_of(v, PlayState::ALL, PlayState::key).map(drop))?;
                self.play_states = Some(
                    singles()
                        .iter()
                        .filter_map(|w| keyword_of(w[0], PlayState::ALL, PlayState::key))
                        .collect(),
                );
            }
            "animation-timing-function" => {
                let mut list = Vec::with_capacity(items.len());
                for item in &items {
                    list.push(easing_item(item, span)?);
                }
                self.easings = Some(list);
            }
            _ => {
                return Err(invalid(
                    span,
                    format!("`{name}` is not an animation property"),
                ));
            }
        }
        Ok(())
    }

    /// `animation: [<time> || <easing> || <time> || <count> || <direction> || <fill-mode> ||
    /// <play-state> || <name>]#`. Keywords of the other longhands win over names, as in CSS.
    fn shorthand(&mut self, items: &[&[Cv]], cx: &TypeCx<'_>) -> Result<(), Diagnostic> {
        let mut lists = Self {
            names: Some(Vec::new()),
            durations: Some(Vec::new()),
            delays: Some(Vec::new()),
            iterations: Some(Vec::new()),
            directions: Some(Vec::new()),
            fills: Some(Vec::new()),
            play_states: Some(Vec::new()),
            easings: Some(Vec::new()),
        };
        for item in items {
            let mut name: Option<NameRef> = None;
            let (mut duration, mut delay) = (None, None);
            let (mut count, mut direction, mut fill, mut state, mut easing_value) =
                (None, None, None, None, None);
            let duplicate = |at: Span| invalid(at, "a value is given twice in one animation");
            for word in words(item) {
                let at = word.span();
                if is_time(word) {
                    let ms = time_ms(word, cx, duration.is_none())?;
                    if duration.is_none() {
                        duration = Some(ms);
                    } else if delay.is_none() {
                        delay = Some(ms);
                    } else {
                        return Err(duplicate(at));
                    }
                } else if is_easing(word) && easing_value.is_none() {
                    easing_value = Some(easing(word)?);
                } else if (number_q16(word).is_some()
                    || word
                        .ident()
                        .is_some_and(|w| w.eq_ignore_ascii_case("infinite")))
                    && count.is_none()
                {
                    count = Some(iterations(word)?);
                } else if let Some(found) =
                    keyword_of(word, Direction::ALL, Direction::key).filter(|_| direction.is_none())
                {
                    direction = Some(found);
                } else if let Some(found) =
                    keyword_of(word, FillMode::ALL, FillMode::key).filter(|_| {
                        fill.is_none()
                            && !word.ident().is_some_and(|w| w.eq_ignore_ascii_case("none"))
                    })
                {
                    fill = Some(found);
                } else if let Some(found) =
                    keyword_of(word, PlayState::ALL, PlayState::key).filter(|_| state.is_none())
                {
                    state = Some(found);
                } else if let Some(found) = ident_name(word).filter(|_| name.is_none()) {
                    name = Some(found);
                } else {
                    return Err(invalid(at, "unexpected value in `animation`").with_help(
                        "write `animation: <name> <duration> [<easing>] [<delay>] [<count>] [<direction>] [<fill-mode>] [<play-state>]`",
                    ));
                }
            }
            if let Some(l) = lists.names.as_mut() {
                l.push(name.unwrap_or(None));
            }
            if let Some(l) = lists.durations.as_mut() {
                l.push(duration.unwrap_or(0));
            }
            if let Some(l) = lists.delays.as_mut() {
                l.push(delay.unwrap_or(0));
            }
            if let Some(l) = lists.iterations.as_mut() {
                l.push(count.unwrap_or(Iterations::Finite(ONE)));
            }
            if let Some(l) = lists.directions.as_mut() {
                l.push(direction.unwrap_or(Direction::Normal));
            }
            if let Some(l) = lists.fills.as_mut() {
                l.push(fill.unwrap_or(FillMode::None));
            }
            if let Some(l) = lists.play_states.as_mut() {
                l.push(state.unwrap_or(PlayState::Running));
            }
            if let Some(l) = lists.easings.as_mut() {
                l.push(easing_value.unwrap_or_else(ease));
            }
        }
        *self = lists;
        Ok(())
    }

    /// These lists layered over `base` (an earlier rule of the same element).
    #[must_use]
    pub fn over(&self, base: &Self) -> Self {
        Self {
            names: self.names.clone().or_else(|| base.names.clone()),
            durations: self.durations.clone().or_else(|| base.durations.clone()),
            delays: self.delays.clone().or_else(|| base.delays.clone()),
            iterations: self.iterations.clone().or_else(|| base.iterations.clone()),
            directions: self.directions.clone().or_else(|| base.directions.clone()),
            fills: self.fills.clone().or_else(|| base.fills.clone()),
            play_states: self
                .play_states
                .clone()
                .or_else(|| base.play_states.clone()),
            easings: self.easings.clone().or_else(|| base.easings.clone()),
        }
    }

    /// Whether any longhand is set.
    #[must_use]
    pub fn is_set(&self) -> bool {
        *self != Self::default()
    }

    /// The resolved animations (`None` when no name list is set: the rule has no effect).
    #[must_use]
    pub fn resolve(&self) -> Option<Vec<ResolvedAnimation>> {
        let names = self.names.as_ref()?;
        Some(
            names
                .iter()
                .enumerate()
                .map(|(index, name)| ResolvedAnimation {
                    name: name.clone(),
                    duration_ms: layer(self.durations.as_ref(), index, 0),
                    delay_ms: layer(self.delays.as_ref(), index, 0),
                    iterations: layer(self.iterations.as_ref(), index, Iterations::Finite(ONE)),
                    direction: layer(self.directions.as_ref(), index, Direction::Normal),
                    fill_mode: layer(self.fills.as_ref(), index, FillMode::None),
                    play_state: layer(self.play_states.as_ref(), index, PlayState::Running),
                    easing: layer(self.easings.as_ref(), index, ease()),
                })
                .collect(),
        )
    }
}

// --- transition lists -------------------------------------------------------------------------

/// A `transition-property` entry.
#[derive(Clone, Debug, PartialEq)]
pub enum TransitionTarget {
    All,
    None,
    Property(String, Span),
}

/// The longhand lists of the `transition` family set by one rule.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TransitionLists {
    pub properties: Option<Vec<TransitionTarget>>,
    pub durations: Option<Vec<i32>>,
    pub delays: Option<Vec<i32>>,
    pub easings: Option<Vec<Value>>,
}

/// One resolved transition of an element.
#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedTransition {
    pub target: TransitionTarget,
    pub duration_ms: i32,
    pub delay_ms: i32,
    pub easing: Value,
}

fn transition_target(value: &Cv) -> Option<TransitionTarget> {
    let word = value.ident()?;
    let lower = word.to_ascii_lowercase();
    Some(match lower.as_str() {
        "all" => TransitionTarget::All,
        "none" => TransitionTarget::None,
        _ if word.starts_with("--") => TransitionTarget::Property(word.to_owned(), value.span()),
        _ => TransitionTarget::Property(lower, value.span()),
    })
}

impl TransitionLists {
    /// Applies one `transition` or `transition-*` declaration of the rule.
    ///
    /// # Errors
    ///
    /// Malformed values (`SDK-CSS010`) and list limits (`SDK-CSS020`).
    pub fn apply(
        &mut self,
        name: &str,
        value: &[Cv],
        span: Span,
        cx: &TypeCx<'_>,
    ) -> Result<(), Diagnostic> {
        let items = split(value, span)?;
        match name {
            "transition" => {
                let mut lists = Self {
                    properties: Some(Vec::new()),
                    durations: Some(Vec::new()),
                    delays: Some(Vec::new()),
                    easings: Some(Vec::new()),
                };
                for item in &items {
                    let (mut target, mut duration, mut delay, mut easing_value) =
                        (None, None, None, None);
                    for word in words(item) {
                        let at = word.span();
                        if is_time(word) {
                            let ms = time_ms(word, cx, duration.is_none())?;
                            if duration.is_none() {
                                duration = Some(ms);
                            } else if delay.is_none() {
                                delay = Some(ms);
                            } else {
                                return Err(invalid(
                                    at,
                                    "a value is given twice in one transition",
                                ));
                            }
                        } else if is_easing(word) && easing_value.is_none() {
                            easing_value = Some(easing(word)?);
                        } else if let Some(found) =
                            transition_target(word).filter(|_| target.is_none())
                        {
                            target = Some(found);
                        } else {
                            return Err(invalid(at, "unexpected value in `transition`").with_help(
                                "write `transition: <property> <duration> [<easing>] [<delay>]`",
                            ));
                        }
                    }
                    if let Some(l) = lists.properties.as_mut() {
                        l.push(target.unwrap_or(TransitionTarget::All));
                    }
                    if let Some(l) = lists.durations.as_mut() {
                        l.push(duration.unwrap_or(0));
                    }
                    if let Some(l) = lists.delays.as_mut() {
                        l.push(delay.unwrap_or(0));
                    }
                    if let Some(l) = lists.easings.as_mut() {
                        l.push(easing_value.unwrap_or_else(ease));
                    }
                }
                *self = lists;
            }
            "transition-property" => {
                let mut list = Vec::with_capacity(items.len());
                for item in &items {
                    match words(item).as_slice() {
                        [single] => list.push(transition_target(single).ok_or_else(|| {
                            invalid(single.span(), "expected a property name, `all` or `none`")
                        })?),
                        _ => return Err(invalid(span_of(item, span), "expected one property")),
                    }
                }
                self.properties = Some(list);
            }
            "transition-duration" | "transition-delay" => {
                let mut list = Vec::with_capacity(items.len());
                for item in &items {
                    match words(item).as_slice() {
                        [single] => {
                            list.push(time_ms(single, cx, name == "transition-duration")?);
                        }
                        _ => return Err(invalid(span_of(item, span), "expected one time")),
                    }
                }
                if name == "transition-duration" {
                    self.durations = Some(list);
                } else {
                    self.delays = Some(list);
                }
            }
            "transition-timing-function" => {
                let mut list = Vec::with_capacity(items.len());
                for item in &items {
                    list.push(easing_item(item, span)?);
                }
                self.easings = Some(list);
            }
            _ => {
                return Err(invalid(
                    span,
                    format!("`{name}` is not a transition property"),
                ));
            }
        }
        Ok(())
    }

    /// These lists layered over `base`.
    #[must_use]
    pub fn over(&self, base: &Self) -> Self {
        Self {
            properties: self.properties.clone().or_else(|| base.properties.clone()),
            durations: self.durations.clone().or_else(|| base.durations.clone()),
            delays: self.delays.clone().or_else(|| base.delays.clone()),
            easings: self.easings.clone().or_else(|| base.easings.clone()),
        }
    }

    #[must_use]
    pub fn is_set(&self) -> bool {
        *self != Self::default()
    }

    /// The resolved transitions; `transition-property` defaults to `all`.
    #[must_use]
    pub fn resolve(&self) -> Vec<ResolvedTransition> {
        let all = vec![TransitionTarget::All];
        let properties = self.properties.as_ref().unwrap_or(&all);
        properties
            .iter()
            .enumerate()
            .map(|(index, target)| ResolvedTransition {
                target: target.clone(),
                duration_ms: layer(self.durations.as_ref(), index, 0),
                delay_ms: layer(self.delays.as_ref(), index, 0),
                easing: layer(self.easings.as_ref(), index, ease()),
            })
            .collect()
    }
}

// --- transform --------------------------------------------------------------------------------

/// Lowers a `transform` value: `none` or up to eight `translate()`, `translateX()`,
/// `translateY()`, `scale()`, `scaleX()`, `scaleY()` and `rotate()` functions.
///
/// # Errors
///
/// `SDK-CSS010` for other functions (3-D transforms, `skew()`, `matrix()`), wrong argument
/// counts or types (including angles outside the Q16.16 range, such as `rotate(1e9deg)`), and
/// `SDK-CSS020` beyond eight functions.
pub fn transform(values: &[Cv], span: Span, cx: &TypeCx<'_>) -> Result<Value, Diagnostic> {
    let items: Vec<&Cv> = values.iter().filter(|v| !v.is_whitespace()).collect();
    if let [single] = items.as_slice()
        && single
            .ident()
            .is_some_and(|word| word.eq_ignore_ascii_case("none"))
    {
        return Ok(Value::Term(Term::Leaf(Leaf::Kw(closed("none")))));
    }
    if items.is_empty() {
        return Err(invalid(span, "missing transform"));
    }
    if items.len() > MAX_VALUE_CALLS {
        return Err(Diagnostic::error(
            Code::Css020,
            span,
            format!("a transform has at most {MAX_VALUE_CALLS} functions"),
        ));
    }
    let mut calls = Vec::with_capacity(items.len());
    for item in items {
        let Cv::Function(function) = item else {
            return Err(invalid(item.span(), "expected a transform function"));
        };
        calls.push(transform_call(function, cx)?);
    }
    Ok(match <[Call; 1]>::try_from(calls) {
        Ok([call]) => Value::Call(call),
        Err(calls) => Value::Calls(calls),
    })
}

fn transform_call(function: &Function, cx: &TypeCx<'_>) -> Result<Call, Diagnostic> {
    let name = function.name.to_ascii_lowercase();
    let span = function.span;
    let args = split(&function.args, span)?;
    let arg = |item: &[Cv], want: Dimension| -> Result<Term, Diagnostic> {
        let terms = parse_terms(item)?;
        match terms.as_slice() {
            [expr] => scalar_term(expr, want, cx),
            _ => Err(invalid(span_of(item, span), "expected one value")),
        }
    };
    let count = |min: usize, max: usize| -> Result<(), Diagnostic> {
        if (min..=max).contains(&args.len()) {
            Ok(())
        } else {
            Err(invalid(
                span,
                format!("wrong number of arguments to {name}()"),
            ))
        }
    };
    let zero_len = || {
        Term::Leaf(Leaf::Len {
            value: 0,
            unit: Unit::Px,
        })
    };
    let one = || Term::Leaf(Leaf::Num(ONE));
    let (function, terms) = match name.as_str() {
        "translate" => {
            count(1, 2)?;
            let x = arg(args[0], Dimension::Length)?;
            let y = match args.get(1) {
                Some(item) => arg(item, Dimension::Length)?,
                None => zero_len(),
            };
            (StyleFn::Translate, vec![x, y])
        }
        "translatex" => {
            count(1, 1)?;
            (
                StyleFn::Translate,
                vec![arg(args[0], Dimension::Length)?, zero_len()],
            )
        }
        "translatey" => {
            count(1, 1)?;
            (
                StyleFn::Translate,
                vec![zero_len(), arg(args[0], Dimension::Length)?],
            )
        }
        "scale" => {
            count(1, 2)?;
            let x = arg(args[0], Dimension::Number)?;
            let y = match args.get(1) {
                Some(item) => arg(item, Dimension::Number)?,
                None => x.clone(),
            };
            (StyleFn::Scale, vec![x, y])
        }
        "scalex" => {
            count(1, 1)?;
            (
                StyleFn::Scale,
                vec![arg(args[0], Dimension::Number)?, one()],
            )
        }
        "scaley" => {
            count(1, 1)?;
            (
                StyleFn::Scale,
                vec![one(), arg(args[0], Dimension::Number)?],
            )
        }
        "rotate" => {
            count(1, 1)?;
            (StyleFn::Rotate, vec![arg(args[0], Dimension::Angle)?])
        }
        other => {
            return Err(invalid(function.name_span, format!("{other}() is not supported")).with_help(
                "transforms are translate(), translateX(), translateY(), scale(), scaleX(), scaleY() and rotate(); there are no 3-D transforms, skew() or matrix()",
            ));
        }
    };
    Ok(Call {
        function,
        args: terms,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::css::parser::component_values;
    use crate::css::tokenizer::tokenize;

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
    fn animation_shorthand_assigns_every_longhand() {
        let lists = with_cx(|cx| {
            let mut lists = AnimationLists::default();
            lists
                .apply(
                    "animation",
                    &cvs("pulse 2s ease-in 0.5s infinite alternate both paused, spin 1s"),
                    Span::default(),
                    cx,
                )
                .unwrap();
            lists
        });
        let resolved = lists.resolve().unwrap();
        assert_eq!(resolved.len(), 2);
        let first = &resolved[0];
        assert_eq!(first.name.as_ref().unwrap().0, "pulse");
        assert_eq!((first.duration_ms, first.delay_ms), (2_000, 500));
        assert_eq!(first.iterations, Iterations::Infinite);
        assert_eq!(first.direction, Direction::Alternate);
        assert_eq!(first.fill_mode, FillMode::Both);
        assert_eq!(first.play_state, PlayState::Paused);
        assert_eq!(
            first.easing,
            Value::Term(Term::Leaf(Leaf::Kw(closed("ease-in"))))
        );
        let second = &resolved[1];
        assert_eq!(second.iterations, Iterations::Finite(ONE));
        assert_eq!(second.easing, ease());
    }

    #[test]
    fn animation_longhands_repeat_to_the_name_count() {
        let resolved = with_cx(|cx| {
            let mut lists = AnimationLists::default();
            for (name, value) in [
                ("animation-name", "a, b, c"),
                ("animation-duration", "1s, 2s"),
                ("animation-iteration-count", "2.5"),
            ] {
                lists.apply(name, &cvs(value), Span::default(), cx).unwrap();
            }
            lists.resolve().unwrap()
        });
        let durations: Vec<i32> = resolved.iter().map(|r| r.duration_ms).collect();
        assert_eq!(durations, vec![1_000, 2_000, 1_000]);
        assert!(
            resolved
                .iter()
                .all(|r| r.iterations == Iterations::Finite(ONE * 5 / 2))
        );
    }

    #[test]
    fn animation_values_are_checked() {
        with_cx(|cx| {
            let reject = |name: &str, value: &str| {
                let mut lists = AnimationLists::default();
                lists
                    .apply(name, &cvs(value), Span::default(), cx)
                    .unwrap_err()
                    .code
            };
            assert_eq!(reject("animation-duration", "-1s"), Code::Css010);
            assert_eq!(reject("animation-duration", "2days"), Code::Css007);
            assert_eq!(reject("animation-iteration-count", "-1"), Code::Css010);
            assert_eq!(reject("animation-direction", "sideways"), Code::Css010);
            assert_eq!(
                reject("animation-timing-function", "steps(0)"),
                Code::Css010
            );
            assert_eq!(
                reject("animation-timing-function", "steps(1, jump-none)"),
                Code::Css010
            );
            assert_eq!(
                reject("animation-timing-function", "cubic-bezier(1.5, 0, 0, 1)"),
                Code::Css010
            );
            assert_eq!(reject("animation", "spin 1s 2s 3s"), Code::Css010);
            assert_eq!(
                reject("animation-name", &vec!["a"; 17].join(",")),
                Code::Css020
            );
        });
    }

    #[test]
    fn easing_functions_lower_to_table_calls() {
        let call = |text: &str| easing(&cvs(text)[0]).unwrap();
        assert!(
            matches!(call("cubic-bezier(0.1, -2, 0.9, 3)"), Value::Call(Call { function: StyleFn::CubicBezier, ref args }) if args.len() == 4)
        );
        assert!(
            matches!(call("steps(4, jump-both)"), Value::Call(Call { function: StyleFn::Steps, ref args }) if args.len() == 2)
        );
        assert!(
            matches!(call("linear(0, 0.25 50% 75%, 1)"), Value::Call(Call { function: StyleFn::Linear, ref args }) if args.len() == 5)
        );
        assert!(easing(&cvs("linear(0)")[0]).is_err());
        assert!(easing(&cvs("bounce")[0]).is_err());
    }

    #[test]
    fn transition_shorthand_and_targets() {
        let resolved = with_cx(|cx| {
            let mut lists = TransitionLists::default();
            lists
                .apply(
                    "transition",
                    &cvs("opacity 1s ease-out, --warp 250ms 100ms, all 2s"),
                    Span::default(),
                    cx,
                )
                .unwrap();
            lists.resolve()
        });
        assert_eq!(resolved.len(), 3);
        assert!(matches!(&resolved[0].target, TransitionTarget::Property(p, _) if p == "opacity"));
        assert!(matches!(&resolved[1].target, TransitionTarget::Property(p, _) if p == "--warp"));
        assert_eq!((resolved[1].duration_ms, resolved[1].delay_ms), (250, 100));
        assert_eq!(resolved[2].target, TransitionTarget::All);
        assert_eq!(
            TransitionLists::default().resolve().len(),
            1,
            "defaults to all"
        );
    }

    #[test]
    fn keyframe_selectors_and_transforms() {
        assert_eq!(
            keyframe_offsets(&cvs("from, 50%, to"), Span::default()).unwrap(),
            vec![0, ONE / 2, ONE]
        );
        assert!(keyframe_offsets(&cvs("150%"), Span::default()).is_err());
        assert!(keyframe_offsets(&cvs("middle"), Span::default()).is_err());
        with_cx(|cx| {
            let value = transform(
                &cvs("translateX(10px) rotate(0.25turn) scale(2)"),
                Span::default(),
                cx,
            )
            .unwrap();
            let Value::Calls(calls) = value else {
                panic!("calls")
            };
            assert_eq!(calls.len(), 3);
            assert_eq!(calls[1].args, vec![Term::Leaf(Leaf::Angle(90 * ONE))]);
            assert_eq!(calls[2].args.len(), 2);
            for bad in [
                "skew(10deg)",
                "rotate3d(1, 0, 0, 1deg)",
                "rotate(1e9deg)",
                "translate(1px, 2px, 3px)",
                "scale(1px)",
            ] {
                assert_eq!(
                    transform(&cvs(bad), Span::default(), cx).unwrap_err().code,
                    Code::Css010,
                    "{bad}"
                );
            }
            assert_eq!(
                transform(&cvs(&"rotate(1deg) ".repeat(9)), Span::default(), cx)
                    .unwrap_err()
                    .code,
                Code::Css020
            );
        });
    }
}
