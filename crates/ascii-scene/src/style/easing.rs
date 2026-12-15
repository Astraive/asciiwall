//! Fixed-point easing functions (SDK-004): `linear`, `ease`, `ease-in`, `ease-out`,
//! `ease-in-out`, `cubic-bezier()`, `steps()` / `step-start` / `step-end` and `linear()` point
//! lists, evaluated exactly on Q16.16 progress.
//!
//! `cubic-bezier()` is solved with a fixed number of bisection steps on the curve's `x`
//! polynomial in Q2.30 (`x1` and `x2` are in `0..=1`, so `x` is monotonic): there is no
//! data-dependent loop, no floating point and no tolerance, so every machine computes the same
//! bits. `y` is then evaluated at the solved parameter and rounded half to even to Q16.16; it
//! may leave `0..=1` when `y1` or `y2` does (overshoot).

use ascii_program::fixed::{self, ONE};
use ascii_program::style::{Call, Leaf, StyleFn, Term, Unit, Value};

/// Bisection steps of the cubic-bezier solver: one per bit of the Q2.30 parameter.
pub const BEZIER_STEPS: u32 = 30;

const Q30: i64 = 1 << 30;

/// The `steps()` jump position.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum StepPosition {
    JumpStart,
    JumpEnd,
    JumpNone,
    JumpBoth,
}

/// One control point of a `linear()` easing: Q16.16 input progress and output.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct LinearPoint {
    pub input: i32,
    pub output: i32,
}

/// A resolved easing function.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum Easing {
    Linear,
    /// Q16.16 control points; `x1` and `x2` are in `0..=1`.
    CubicBezier {
        x1: i32,
        y1: i32,
        x2: i32,
        y2: i32,
    },
    Steps {
        count: u32,
        position: StepPosition,
    },
    /// `linear()` with every input resolved (non-decreasing, at least two points).
    Points(Vec<LinearPoint>),
}

impl Default for Easing {
    /// CSS's initial `animation-timing-function` and `transition-timing-function`: `ease`.
    fn default() -> Self {
        Self::ease()
    }
}

/// CSS keyword control points in Q16.16, each rounded half to even once.
const Q_0_1: i32 = 6_554;
const Q_0_25: i32 = 16_384;
const Q_0_42: i32 = 27_525;
const Q_0_58: i32 = 38_011;

impl Easing {
    /// `ease`: `cubic-bezier(0.25, 0.1, 0.25, 1)`.
    #[must_use]
    pub const fn ease() -> Self {
        Self::CubicBezier {
            x1: Q_0_25,
            y1: Q_0_1,
            x2: Q_0_25,
            y2: ONE,
        }
    }

    /// Resolves an easing keyword (`linear`, `ease`, `ease-in`, `ease-out`, `ease-in-out`,
    /// `step-start`, `step-end`).
    #[must_use]
    pub fn keyword(word: &str) -> Option<Self> {
        Some(match word {
            "linear" => Self::Linear,
            "ease" => Self::ease(),
            "ease-in" => Self::CubicBezier {
                x1: Q_0_42,
                y1: 0,
                x2: ONE,
                y2: ONE,
            },
            "ease-out" => Self::CubicBezier {
                x1: 0,
                y1: 0,
                x2: Q_0_58,
                y2: ONE,
            },
            "ease-in-out" => Self::CubicBezier {
                x1: Q_0_42,
                y1: 0,
                x2: Q_0_58,
                y2: ONE,
            },
            "step-start" => Self::Steps {
                count: 1,
                position: StepPosition::JumpStart,
            },
            "step-end" => Self::Steps {
                count: 1,
                position: StepPosition::JumpEnd,
            },
            _ => return None,
        })
    }

    /// Resolves an easing table value. Easing arguments must be constants: `None` for a
    /// `var()`, parameter or expression argument, an `x` control point outside `0..=1`,
    /// `steps(0)`, `steps(1, jump-none)` or a malformed `linear()`.
    #[must_use]
    pub fn from_value(value: &Value) -> Option<Self> {
        match value {
            Value::Term(Term::Leaf(Leaf::Kw(keyword))) => Self::keyword(keyword.as_str()),
            Value::Call(call) => Self::from_call(call),
            _ => None,
        }
    }

    fn from_call(call: &Call) -> Option<Self> {
        let num = |term: &Term| match term {
            Term::Leaf(Leaf::Num(value)) => Some(*value),
            Term::Leaf(Leaf::Int(value)) => Some(value.saturating_mul(ONE)),
            _ => None,
        };
        match call.function {
            StyleFn::CubicBezier => {
                let [x1, y1, x2, y2] = <&[Term; 4]>::try_from(call.args.as_slice()).ok()?;
                let (x1, y1, x2, y2) = (num(x1)?, num(y1)?, num(x2)?, num(y2)?);
                ((0..=ONE).contains(&x1) && (0..=ONE).contains(&x2)).then_some(Self::CubicBezier {
                    x1,
                    y1,
                    x2,
                    y2,
                })
            }
            StyleFn::Steps => {
                let count = match call.args.first()? {
                    Term::Leaf(Leaf::Int(count)) if *count >= 1 => u32::try_from(*count).ok()?,
                    _ => return None,
                };
                let position = match call.args.get(1) {
                    None => StepPosition::JumpEnd,
                    Some(Term::Leaf(Leaf::Kw(keyword))) => match keyword.as_str() {
                        "jump-start" | "start" => StepPosition::JumpStart,
                        "jump-end" | "end" => StepPosition::JumpEnd,
                        "jump-none" => StepPosition::JumpNone,
                        "jump-both" => StepPosition::JumpBoth,
                        _ => return None,
                    },
                    Some(_) => return None,
                };
                if call.args.len() > 2 || (position == StepPosition::JumpNone && count < 2) {
                    return None;
                }
                Some(Self::Steps { count, position })
            }
            StyleFn::Linear => linear_points(&call.args).map(Self::Points),
            _ => None,
        }
    }

    /// The eased value of `progress` (Q16.16). Progress outside `0..=1` is clamped; the
    /// output can leave `0..=1` only through cubic-bezier overshoot or `linear()` outputs.
    #[must_use]
    pub fn sample(&self, progress: i32) -> i32 {
        let t = progress.clamp(0, ONE);
        match self {
            Self::Linear => t,
            Self::CubicBezier { x1, y1, x2, y2 } => cubic_bezier(*x1, *y1, *x2, *y2, t),
            Self::Steps { count, position } => steps(*count, *position, t),
            Self::Points(points) => linear_eval(points, t),
        }
    }
}

/// `3 p1 s (1-s)^2 + 3 p2 s^2 (1-s) + s^3`, all Q2.30 (`p1`, `p2` may be large for `y`).
fn bezier_q30(p1: i64, p2: i64, s: i64) -> i128 {
    let (s, u) = (i128::from(s), i128::from(Q30 - s));
    let q30 = i128::from(Q30);
    let s2 = s * s / q30;
    let u2 = u * u / q30;
    let a = 3 * s * u2 / q30;
    let b = 3 * s2 * u / q30;
    let c = s2 * s / q30;
    (i128::from(p1) * a + i128::from(p2) * b) / q30 + c
}

fn cubic_bezier(x1: i32, y1: i32, x2: i32, y2: i32, t: i32) -> i32 {
    if t == 0 || t == ONE {
        return t;
    }
    let widen = |v: i32| i64::from(v) << 14;
    let target = i128::from(widen(t));
    // Invariant: x(lo) < t <= x(hi). Exactly BEZIER_STEPS halvings, whatever the inputs.
    let (mut lo, mut hi) = (0_i64, Q30);
    for _ in 0..BEZIER_STEPS {
        let mid = (lo + hi) / 2;
        if bezier_q30(widen(x1), widen(x2), mid) < target {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let y = bezier_q30(widen(y1), widen(y2), hi);
    fixed::sat128(fixed::round_shift128(y, 14))
}

fn steps(count: u32, position: StepPosition, t: i32) -> i32 {
    let count = i64::from(count.max(1));
    let mut step = (i64::from(t) * count) >> 16;
    if matches!(position, StepPosition::JumpStart | StepPosition::JumpBoth) {
        step += 1;
    }
    let jumps = match position {
        StepPosition::JumpStart | StepPosition::JumpEnd => count,
        StepPosition::JumpNone => count - 1,
        StepPosition::JumpBoth => count + 1,
    };
    if jumps <= 0 {
        return if t >= ONE { ONE } else { 0 };
    }
    fixed::from_ratio(step.clamp(0, jumps), jumps)
}

/// Resolves `linear()` arguments: numbers (outputs), each followed by up to two percentages
/// (inputs). Missing inputs follow CSS Easing 2: the first defaults to 0%, the last to 100%,
/// an input below an earlier one is raised to it, and runs of missing inputs are spread evenly
/// between their neighbours.
fn linear_points(args: &[Term]) -> Option<Vec<LinearPoint>> {
    let mut raw: Vec<(i32, Option<i32>)> = Vec::with_capacity(args.len());
    let mut positions_after = 0;
    for arg in args {
        match arg {
            Term::Leaf(Leaf::Num(output)) => {
                raw.push((*output, None));
                positions_after = 0;
            }
            Term::Leaf(Leaf::Len {
                value,
                unit: Unit::Percent,
            }) => {
                let input = fixed::div(*value, 100 * ONE);
                let last = raw.last_mut()?;
                match (positions_after, last.1) {
                    (0, _) => last.1 = Some(input),
                    (1, _) => {
                        let output = last.0;
                        raw.push((output, Some(input)));
                    }
                    _ => return None,
                }
                positions_after += 1;
            }
            _ => return None,
        }
    }
    if raw.len() < 2 {
        return None;
    }
    let last = raw.len() - 1;
    if raw[0].1.is_none() {
        raw[0].1 = Some(0);
    }
    if raw[last].1.is_none() {
        raw[last].1 = Some(ONE);
    }
    let mut highest = i32::MIN;
    for point in &mut raw {
        if let Some(input) = &mut point.1 {
            *input = (*input).max(highest);
            highest = *input;
        }
    }
    let mut points = Vec::with_capacity(raw.len());
    let mut index = 0;
    while index < raw.len() {
        if let Some(input) = raw[index].1 {
            points.push(LinearPoint {
                input,
                output: raw[index].0,
            });
            index += 1;
            continue;
        }
        // A run of missing inputs between two known neighbours.
        let start = index - 1;
        let mut end = index;
        while raw[end].1.is_none() {
            end += 1;
        }
        let (from, to) = (raw[start].1?, raw[end].1?);
        let gaps = (end - start) as i64;
        for (offset, point) in raw.iter().enumerate().take(end).skip(index) {
            let k = (offset - start) as i64;
            let input = from + fixed::from_ratio(i64::from(to - from) * k, gaps * i64::from(ONE));
            points.push(LinearPoint {
                input,
                output: point.0,
            });
        }
        index = end;
    }
    Some(points)
}

fn linear_eval(points: &[LinearPoint], t: i32) -> i32 {
    let Some(mut a) = points.iter().rposition(|point| point.input <= t) else {
        return points.first().map_or(t, |p| p.output);
    };
    if a + 1 >= points.len() {
        a = points.len().saturating_sub(2);
    }
    let (pa, pb) = (points[a], points[a + 1]);
    if pa.input == pb.input {
        return pb.output;
    }
    let between = fixed::from_ratio(
        i64::from(t) - i64::from(pa.input),
        i64::from(pb.input) - i64::from(pa.input),
    );
    fixed::mix(pa.output, pb.output, between)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keywords_match_css_definitions_and_hit_their_end_points() {
        for word in [
            "linear",
            "ease",
            "ease-in",
            "ease-out",
            "ease-in-out",
            "step-start",
            "step-end",
        ] {
            let easing = Easing::keyword(word).unwrap();
            assert_eq!(easing.sample(ONE), ONE, "{word}");
        }
        assert_eq!(Easing::keyword("linear").unwrap().sample(12_345), 12_345);
        assert_eq!(Easing::keyword("step-start").unwrap().sample(0), ONE);
        assert_eq!(Easing::keyword("step-end").unwrap().sample(ONE - 1), 0);
        assert!(Easing::keyword("bounce").is_none());
    }

    #[test]
    fn cubic_bezier_is_exact_and_monotonic_for_monotonic_curves() {
        let ease = Easing::ease();
        let mut previous = 0;
        for t in (0..=ONE).step_by(97) {
            let y = ease.sample(t);
            assert!(y >= previous, "ease is monotonic at {t}");
            previous = y;
        }
        // Symmetric curve: ease-in-out at 0.5 is exactly 0.5.
        assert_eq!(
            Easing::keyword("ease-in-out").unwrap().sample(ONE / 2),
            ONE / 2
        );
        // The identity curve.
        let identity = Easing::CubicBezier {
            x1: 0,
            y1: 0,
            x2: ONE,
            y2: ONE,
        };
        for t in [1, 100, ONE / 3, ONE / 2, ONE - 1] {
            assert!((identity.sample(t) - t).abs() <= 1, "{t}");
        }
        // Overshoot is preserved.
        let back = Easing::CubicBezier {
            x1: 19_661,
            y1: -32_768,
            x2: 45_875,
            y2: 98_304,
        };
        assert!((0..=ONE).step_by(1024).any(|t| back.sample(t) < 0));
        assert!((0..=ONE).step_by(1024).any(|t| back.sample(t) > ONE));
    }

    #[test]
    fn steps_follow_every_jump_position() {
        let s = |count, position, t| Easing::Steps { count, position }.sample(t);
        let quarter = ONE / 4;
        assert_eq!(s(4, StepPosition::JumpEnd, 0), 0);
        assert_eq!(s(4, StepPosition::JumpEnd, quarter - 1), 0);
        assert_eq!(s(4, StepPosition::JumpEnd, quarter), quarter);
        assert_eq!(s(4, StepPosition::JumpEnd, ONE), ONE);
        assert_eq!(s(4, StepPosition::JumpStart, 0), quarter);
        assert_eq!(s(4, StepPosition::JumpStart, ONE), ONE);
        assert_eq!(s(3, StepPosition::JumpNone, 0), 0);
        assert_eq!(s(3, StepPosition::JumpNone, ONE / 2), ONE / 2);
        assert_eq!(s(3, StepPosition::JumpNone, ONE), ONE);
        assert_eq!(s(3, StepPosition::JumpBoth, 0), quarter);
        assert_eq!(s(3, StepPosition::JumpBoth, ONE), ONE);
    }

    #[test]
    fn linear_point_lists_resolve_missing_inputs() {
        let pct = |p: i32| {
            Term::Leaf(Leaf::Len {
                value: p * ONE,
                unit: Unit::Percent,
            })
        };
        let num = |v: i32| Term::Leaf(Leaf::Num(v));
        // linear(0, 0.25 75%, 1): the middle point sits at 75%.
        let easing = Easing::from_call(&Call {
            function: StyleFn::Linear,
            args: vec![num(0), num(ONE / 4), pct(75), num(ONE)],
        })
        .unwrap();
        assert_eq!(easing.sample(ONE * 3 / 4), ONE / 4);
        assert_eq!(easing.sample(ONE * 3 / 8), ONE / 8);
        // linear(0, 0.5, 0.5, 1): even spacing of the missing inputs.
        let Easing::Points(points) = Easing::from_call(&Call {
            function: StyleFn::Linear,
            args: vec![num(0), num(ONE / 2), num(ONE / 2), num(ONE)],
        })
        .unwrap() else {
            panic!("points");
        };
        let inputs: Vec<i32> = points.iter().map(|p| p.input).collect();
        assert_eq!(inputs, vec![0, 21_845, 43_691, ONE]);
        // A hold: two positions on one output.
        let hold = Easing::from_call(&Call {
            function: StyleFn::Linear,
            args: vec![num(0), num(ONE / 2), pct(25), pct(75), num(ONE)],
        })
        .unwrap();
        assert_eq!(hold.sample(ONE / 2), ONE / 2);
        // Decreasing inputs are raised.
        let raised = Easing::from_call(&Call {
            function: StyleFn::Linear,
            args: vec![num(0), pct(50), num(ONE), pct(10)],
        })
        .unwrap();
        assert_eq!(raised.sample(ONE / 2), ONE);
    }

    #[test]
    fn invalid_easings_are_rejected() {
        let call = |function, args| Easing::from_call(&Call { function, args });
        let int = |v| Term::Leaf(Leaf::Int(v));
        let num = |v| Term::Leaf(Leaf::Num(v));
        assert!(call(StyleFn::Steps, vec![int(0)]).is_none());
        assert!(
            call(
                StyleFn::Steps,
                vec![
                    int(1),
                    Term::Leaf(Leaf::Kw(
                        ascii_program::style::Keyword::parse("jump-none").unwrap()
                    ))
                ]
            )
            .is_none()
        );
        assert!(
            call(
                StyleFn::CubicBezier,
                vec![num(-1), num(0), num(ONE), num(ONE)]
            )
            .is_none()
        );
        assert!(
            call(
                StyleFn::CubicBezier,
                vec![num(0), num(0), num(ONE + 1), num(ONE)]
            )
            .is_none()
        );
        assert!(call(StyleFn::Linear, vec![num(0)]).is_none());
    }
}
