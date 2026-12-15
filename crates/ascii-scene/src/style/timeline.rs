//! The animation timeline on the fixed-step scene clock (SDK-004).
//!
//! Time is a step index at the scene's simulation rate. Wall-clock time is never read, so a
//! live wallpaper, a preview and an offline export of the same steps compute the same values.
//! All arithmetic is exact: elapsed time is kept in units of `1 / hz` milliseconds (an
//! integer), so iteration boundaries never drift with rounding.
//!
//! Phases follow CSS Animations (Web Animations timing):
//!
//! - *before* (`local < 0`, a positive delay not yet elapsed): iteration 0 at progress 0 when
//!   `animation-fill-mode` is `backwards` or `both`, otherwise no effect;
//! - *active*: `iteration = floor(local / duration)`, progress the floored Q16.16 fraction;
//! - *after* (finite animations only): the end state, `iterations` as a whole: an integral,
//!   positive count ends at progress 1 of the last iteration, a fractional count at its
//!   fraction. It applies with `forwards`/`both`, otherwise the animation has no effect.
//!
//! A zero duration has no active phase. A zero-duration infinite animation is treated as
//! having ended at progress 1 of iteration 0. The direction then maps the progress
//! (`reverse` mirrors every iteration, `alternate` the odd ones, `alternate-reverse` the even
//! ones). The animation's timing function applies per keyframe interval, as in CSS.
//!
//! Reduced motion (`prefers-reduced-motion: reduce`, which `scene.background-motion = false`
//! also sets) freezes every animation at a documented state: a finite animation holds its
//! fill-mode end state (no effect without `forwards`/`both`), an infinite one holds the start
//! of its first iteration (the `from` keyframe for the `normal` and `alternate` directions).

use ascii_program::color::{MixSpace, mix as mix_color};
use ascii_program::fixed::{self, ONE};
use ascii_program::style::{Direction, FillMode, Iterations};
use ascii_program::style_math::Scalar;

use super::easing::Easing;
use super::transform::{Offset, TransformFn};
use super::{Computed, CustomValue};

/// A point on the fixed-step scene clock.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct SceneTime {
    /// Fixed steps since the scene started.
    pub step: u64,
    /// Simulation steps per second (at least 1).
    pub hz: u16,
}

impl SceneTime {
    #[must_use]
    pub const fn new(step: u64, hz: u16) -> Self {
        Self { step, hz }
    }
}

impl Default for SceneTime {
    fn default() -> Self {
        Self::new(0, 60)
    }
}

/// The timing of one animation or transition.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Timing {
    pub(super) duration_ms: i32,
    pub(super) delay_ms: i32,
    pub(super) iterations: Iterations,
    pub(super) direction: Direction,
    pub(super) fill: FillMode,
}

/// What an animation contributes at one time.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Sample {
    /// Directed Q16.16 iteration progress, or `None` when the animation has no effect.
    pub(super) progress: Option<i32>,
    /// Whether a later time can give a different result.
    pub(super) running: bool,
}

fn directed(direction: Direction, iteration: i128, progress: i32) -> i32 {
    let odd = iteration & 1 == 1;
    let reverse = match direction {
        Direction::Normal => false,
        Direction::Reverse => true,
        Direction::Alternate => odd,
        Direction::AlternateReverse => !odd,
    };
    if reverse { ONE - progress } else { progress }
}

impl Timing {
    const fn backwards(self) -> bool {
        matches!(self.fill, FillMode::Backwards | FillMode::Both)
    }

    const fn forwards(self) -> bool {
        matches!(self.fill, FillMode::Forwards | FillMode::Both)
    }

    /// The end state (after phase), filled or not.
    fn end(self) -> Option<i32> {
        if !self.forwards() {
            return None;
        }
        let (iteration, progress) = match self.iterations {
            Iterations::Infinite => (0, ONE),
            Iterations::Finite(0) => (0, 0),
            Iterations::Finite(count) if count % ONE == 0 => (i128::from(count / ONE - 1), ONE),
            Iterations::Finite(count) => (i128::from(count / ONE), count % ONE),
        };
        Some(directed(self.direction, iteration, progress))
    }

    /// Samples the animation `elapsed` steps after it started, at `hz` steps per second.
    pub(super) fn sample(self, elapsed: u64, hz: u16) -> Sample {
        let hz = i128::from(hz.max(1));
        // Units of 1/hz milliseconds.
        let local = i128::from(elapsed) * 1_000 - i128::from(self.delay_ms) * hz;
        let duration = i128::from(self.duration_ms.max(0)) * hz;
        if local < 0 {
            return Sample {
                progress: self.backwards().then(|| directed(self.direction, 0, 0)),
                running: true,
            };
        }
        let ended = match self.iterations {
            _ if duration == 0 => true,
            Iterations::Infinite => false,
            Iterations::Finite(count) => local * i128::from(ONE) >= duration * i128::from(count),
        };
        if ended {
            return Sample {
                progress: self.end(),
                running: false,
            };
        }
        let iteration = local / duration;
        let progress = ((local % duration) * i128::from(ONE) / duration) as i32;
        Sample {
            progress: Some(directed(self.direction, iteration, progress)),
            running: true,
        }
    }

    /// The frozen reduced-motion state.
    pub(super) fn reduced(self) -> Sample {
        Sample {
            progress: match self.iterations {
                Iterations::Infinite => Some(directed(self.direction, 0, 0)),
                Iterations::Finite(_) => self.end(),
            },
            running: false,
        }
    }
}

/// One keyframe of one property: Q16.16 offset, value and the easing of the interval that
/// starts here (`None`: the animation's timing function).
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Frame<'a> {
    pub(super) at: i32,
    pub(super) value: AnimValue,
    pub(super) easing: Option<&'a Easing>,
}

/// An animatable value: a supported property's computed value or a custom property's value.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum AnimValue {
    Prop(Computed),
    Custom(CustomValue),
}

/// Samples a property track (offsets strictly increasing from 0 to 1) at directed progress
/// `progress`.
pub(super) fn sample_track(frames: &[Frame<'_>], easing: &Easing, progress: i32) -> AnimValue {
    let Some(first) = frames.first() else {
        return AnimValue::Prop(Computed::Keyword("none"));
    };
    if frames.len() == 1 {
        return first.value.clone();
    }
    let mut index = frames
        .iter()
        .rposition(|frame| frame.at <= progress)
        .unwrap_or(0);
    if index + 1 >= frames.len() {
        index = frames.len() - 2;
    }
    let (a, b) = (&frames[index], &frames[index + 1]);
    let span = i64::from(b.at) - i64::from(a.at);
    let local = if span <= 0 {
        ONE
    } else {
        fixed::sat(((i64::from(progress) - i64::from(a.at)) << 16).div_euclid(span))
    };
    let eased = a.easing.unwrap_or(easing).sample(local);
    interpolate(&a.value, &b.value, eased)
}

/// Interpolates two animatable values at Q16.16 `t` (which may overshoot `0..=1`). Values of
/// different shapes, keywords, glyphs and gradients are discrete: they flip at `t = 1/2`.
pub(super) fn interpolate(a: &AnimValue, b: &AnimValue, t: i32) -> AnimValue {
    let interpolated = match (a, b) {
        (AnimValue::Prop(x), AnimValue::Prop(y)) => computed(x, y, t).map(AnimValue::Prop),
        (AnimValue::Custom(CustomValue::Scalar(x)), AnimValue::Custom(CustomValue::Scalar(y))) => {
            scalar(*x, *y, t).map(|s| AnimValue::Custom(CustomValue::Scalar(s)))
        }
        _ => None,
    };
    interpolated.unwrap_or_else(|| if t < ONE / 2 { a.clone() } else { b.clone() })
}

fn lerp_int(a: i32, b: i32, t: i32) -> i32 {
    let delta = i128::from(b) - i128::from(a);
    fixed::sat128(i128::from(a) + fixed::round_shift128(delta * i128::from(t), 16))
}

fn scalar(a: Scalar, b: Scalar, t: i32) -> Option<Scalar> {
    Some(match (a, b) {
        (Scalar::Num(x), Scalar::Num(y)) => Scalar::Num(fixed::mix(x, y, t)),
        (Scalar::Int(x), Scalar::Int(y)) => Scalar::Int(lerp_int(x, y, t)),
        (Scalar::Px(x), Scalar::Px(y)) => Scalar::Px(fixed::mix(x, y, t)),
        (Scalar::Deg(x), Scalar::Deg(y)) => Scalar::Deg(fixed::mix(x, y, t)),
        (Scalar::Ms(x), Scalar::Ms(y)) => Scalar::Ms(lerp_int(x, y, t)),
        // Oklab, premultiplied, like SDK-003's color-mix() default.
        (Scalar::Color(x), Scalar::Color(y)) => Scalar::Color(mix_color(MixSpace::Oklab, x, y, t)),
        _ => return None,
    })
}

fn computed(a: &Computed, b: &Computed, t: i32) -> Option<Computed> {
    Some(match (a, b) {
        (Computed::Num(x), Computed::Num(y)) => Computed::Num(fixed::mix(*x, *y, t)),
        (Computed::Int(x), Computed::Int(y)) => Computed::Int(lerp_int(*x, *y, t)),
        (Computed::Px(x), Computed::Px(y)) => Computed::Px(fixed::mix(*x, *y, t)),
        (Computed::Deg(x), Computed::Deg(y)) => Computed::Deg(fixed::mix(*x, *y, t)),
        (Computed::Ms(x), Computed::Ms(y)) => Computed::Ms(lerp_int(*x, *y, t)),
        (Computed::Color(x), Computed::Color(y)) => {
            Computed::Color(mix_color(MixSpace::Oklab, *x, *y, t))
        }
        (Computed::List(x), Computed::List(y)) if x.len() == y.len() => Computed::List(
            x.iter()
                .zip(y)
                .map(|(x, y)| computed(x, y, t))
                .collect::<Option<Vec<_>>>()?,
        ),
        (Computed::Transform(x), Computed::Transform(y)) => {
            Computed::Transform(transforms(x, y, t)?)
        }
        _ => return None,
    })
}

/// Function-by-function interpolation: the shorter list is padded with identity functions of
/// the longer one's kinds; lists whose kinds differ are discrete.
fn transforms(a: &[TransformFn], b: &[TransformFn], t: i32) -> Option<Vec<TransformFn>> {
    let len = a.len().max(b.len());
    let pick = |list: &[TransformFn], other: &[TransformFn], i: usize| {
        list.get(i)
            .copied()
            .or_else(|| other.get(i).map(|f| f.identity()))
    };
    (0..len)
        .map(|i| {
            let (x, y) = (pick(a, b, i)?, pick(b, a, i)?);
            Some(match (x, y) {
                (
                    TransformFn::Translate { x: ax, y: ay },
                    TransformFn::Translate { x: bx, y: by },
                ) => TransformFn::Translate {
                    x: offset(ax, bx, t)?,
                    y: offset(ay, by, t)?,
                },
                (TransformFn::Scale { x: ax, y: ay }, TransformFn::Scale { x: bx, y: by }) => {
                    TransformFn::Scale {
                        x: fixed::mix(ax, bx, t),
                        y: fixed::mix(ay, by, t),
                    }
                }
                (TransformFn::Rotate(x), TransformFn::Rotate(y)) => {
                    TransformFn::Rotate(fixed::mix(x, y, t))
                }
                _ => return None,
            })
        })
        .collect()
}

fn offset(a: Offset, b: Offset, t: i32) -> Option<Offset> {
    Some(match (a, b) {
        (Offset::Px(x), Offset::Px(y)) => Offset::Px(fixed::mix(x, y, t)),
        (Offset::Fraction(x), Offset::Fraction(y)) => Offset::Fraction(fixed::mix(x, y, t)),
        // A zero offset is zero in either unit.
        (Offset::Px(0), Offset::Fraction(y)) => Offset::Fraction(fixed::mix(0, y, t)),
        (Offset::Fraction(x), Offset::Px(0)) => Offset::Fraction(fixed::mix(x, 0, t)),
        (Offset::Fraction(0), Offset::Px(y)) => Offset::Px(fixed::mix(0, y, t)),
        (Offset::Px(x), Offset::Fraction(0)) => Offset::Px(fixed::mix(x, 0, t)),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn timing(duration_ms: i32, delay_ms: i32, iterations: Iterations) -> Timing {
        Timing {
            duration_ms,
            delay_ms,
            iterations,
            direction: Direction::Normal,
            fill: FillMode::None,
        }
    }

    #[test]
    fn phases_are_exact_on_step_boundaries() {
        // 1 s at 60 Hz: step 30 is exactly half way.
        let t = timing(1_000, 0, Iterations::Finite(2 * ONE));
        assert_eq!(t.sample(30, 60).progress, Some(ONE / 2));
        assert_eq!(
            t.sample(60, 60).progress,
            Some(0),
            "second iteration starts"
        );
        let ended = t.sample(120, 60);
        assert_eq!(
            ended,
            Sample {
                progress: None,
                running: false
            }
        );
        let filled = Timing {
            fill: FillMode::Forwards,
            ..t
        };
        assert_eq!(filled.sample(120, 60).progress, Some(ONE));
        assert_eq!(filled.sample(10_000, 60).progress, Some(ONE));
    }

    #[test]
    fn delays_fill_modes_and_directions() {
        let base = Timing {
            fill: FillMode::Backwards,
            direction: Direction::Reverse,
            ..timing(1_000, 500, Iterations::Finite(ONE))
        };
        assert_eq!(
            base.sample(0, 60).progress,
            Some(ONE),
            "reverse starts at 100%"
        );
        assert!(base.sample(0, 60).running);
        let negative = timing(1_000, -250, Iterations::Finite(ONE));
        assert_eq!(negative.sample(0, 60).progress, Some(ONE / 4));
        let alternate = Timing {
            direction: Direction::Alternate,
            fill: FillMode::Both,
            ..timing(1_000, 0, Iterations::Finite(2 * ONE))
        };
        assert_eq!(alternate.sample(75, 60).progress, Some(ONE * 3 / 4));
        assert_eq!(alternate.sample(120, 60).progress, Some(0), "ends reversed");
        let half = Timing {
            fill: FillMode::Forwards,
            ..timing(1_000, 0, Iterations::Finite(ONE * 3 / 2))
        };
        assert_eq!(half.sample(600, 60).progress, Some(ONE / 2));
    }

    #[test]
    fn zero_durations_and_reduced_motion() {
        let zero = Timing {
            fill: FillMode::Both,
            ..timing(0, 0, Iterations::Finite(ONE))
        };
        assert_eq!(
            zero.sample(0, 60),
            Sample {
                progress: Some(ONE),
                running: false
            }
        );
        let zero_infinite = Timing {
            fill: FillMode::Forwards,
            ..timing(0, 0, Iterations::Infinite)
        };
        assert_eq!(zero_infinite.sample(5, 60).progress, Some(ONE));
        let infinite = timing(2_000, 0, Iterations::Infinite);
        assert!(infinite.sample(1_000_000, 60).running);
        assert_eq!(
            infinite.reduced(),
            Sample {
                progress: Some(0),
                running: false
            }
        );
        assert_eq!(
            timing(2_000, 0, Iterations::Finite(ONE)).reduced().progress,
            None
        );
    }

    #[test]
    fn values_interpolate_in_their_own_space() {
        let p = |c| AnimValue::Prop(c);
        assert_eq!(
            interpolate(&p(Computed::Px(0)), &p(Computed::Px(10 * ONE)), ONE / 4),
            p(Computed::Px(10 * ONE / 4))
        );
        assert_eq!(
            interpolate(&p(Computed::Int(0)), &p(Computed::Int(3)), ONE / 2),
            p(Computed::Int(2)),
            "integers round half to even"
        );
        assert_eq!(
            interpolate(
                &p(Computed::Keyword("hidden")),
                &p(Computed::Keyword("visible")),
                ONE / 2
            ),
            p(Computed::Keyword("visible"))
        );
        assert_eq!(
            interpolate(
                &p(Computed::Transform(vec![])),
                &p(Computed::Transform(vec![TransformFn::Rotate(90 * ONE)])),
                ONE / 2
            ),
            p(Computed::Transform(vec![TransformFn::Rotate(45 * ONE)]))
        );
        let red = [255, 0, 0, 255];
        let blue = [0, 0, 255, 255];
        assert_eq!(
            interpolate(&p(Computed::Color(red)), &p(Computed::Color(blue)), ONE / 2),
            p(Computed::Color(mix_color(
                MixSpace::Oklab,
                red,
                blue,
                ONE / 2
            )))
        );
    }
}
