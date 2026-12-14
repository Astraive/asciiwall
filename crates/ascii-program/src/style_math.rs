//! Typed arithmetic of style expressions, shared by compile-time folding (`ascii-author`) and
//! runtime evaluation (`ascii-scene::style`), so both produce bit-identical results.
//!
//! A style expression is a bounded postfix sequence over [`ExprOp`]. Its operands are computed
//! scalars: dimensionless Q16.16 numbers, exact integers, lengths in physical pixels (Q16.16),
//! angles in degrees (Q16.16), times in milliseconds and sRGBA8 colours. The compiler performs
//! dimensional analysis before it emits an expression (length times length, length plus number
//! and division by a length are compile errors); [`apply`] repeats the check and returns `None`
//! for an ill-typed operation, which the engine treats as invalid at computed-value time.
//!
//! Operand order: binary ops pop `[a, b]` and compute `a op b`; `clamp` pops `[min, value,
//! max]` (CSS order, and `min` wins when `min > max`); the colour mixes pop `[a, b, weight]`
//! with `weight` the Q16.16 share of `b`.

use crate::color::{self, MixSpace, Rgba8};
use crate::fixed;
use crate::style::ExprOp;

/// A computed operand or result of a style expression.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Scalar {
    /// Dimensionless Q16.16.
    Num(i32),
    /// Exact integer.
    Int(i32),
    /// Physical pixels, Q16.16.
    Px(i32),
    /// Degrees, Q16.16.
    Deg(i32),
    /// Milliseconds.
    Ms(i32),
    Color(Rgba8),
}

impl Scalar {
    /// The dimension of the scalar.
    #[must_use]
    pub const fn dimension(self) -> Dimension {
        match self {
            Self::Num(_) => Dimension::Number,
            Self::Int(_) => Dimension::Integer,
            Self::Px(_) => Dimension::Length,
            Self::Deg(_) => Dimension::Angle,
            Self::Ms(_) => Dimension::Time,
            Self::Color(_) => Dimension::Color,
        }
    }
}

/// The dimension of a style value.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Dimension {
    Number,
    Integer,
    Length,
    Angle,
    Time,
    Color,
}

/// CSS `clamp(min, value, max)`: `max(min, min(value, max))`, so `min` wins when `min > max`.
#[must_use]
pub fn clamp_css<T: Ord + Copy>(min: T, value: T, max: T) -> T {
    let upper = if value < max { value } else { max };
    if upper < min { min } else { upper }
}

fn scale_ms(ms: i32, factor: i32) -> i32 {
    fixed::saturate(
        fixed::div_round_half_even(i128::from(ms) * i128::from(factor), 1 << 16)
            .clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64,
    )
}

fn divide_ms(ms: i32, divisor: i32) -> i32 {
    fixed::saturate(
        fixed::div_round_half_even(i128::from(ms) << 16, i128::from(divisor))
            .clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64,
    )
}

fn int_div(a: i32, b: i32) -> i32 {
    fixed::saturate(fixed::div_round_half_even(i128::from(a), i128::from(b)) as i64)
}

/// The dimensionless-number variants that scale a dimensioned operand.
fn as_factor(scalar: Scalar) -> Option<i32> {
    match scalar {
        Scalar::Num(value) => Some(value),
        _ => None,
    }
}

/// Applies `op` to `args` (in stack order). `None` when the arity or the dimensions do not fit.
#[must_use]
pub fn apply(op: ExprOp, args: &[Scalar]) -> Option<Scalar> {
    use Scalar::{Color, Deg, Int, Ms, Num, Px};
    if args.len() != op.arity() {
        return None;
    }
    let same = |a: Scalar, b: Scalar, f: fn(i32, i32) -> i32, fi: fn(i32, i32) -> i32| match (a, b)
    {
        (Num(x), Num(y)) => Some(Num(f(x, y))),
        (Px(x), Px(y)) => Some(Px(f(x, y))),
        (Deg(x), Deg(y)) => Some(Deg(f(x, y))),
        (Int(x), Int(y)) => Some(Int(fi(x, y))),
        (Ms(x), Ms(y)) => Some(Ms(fi(x, y))),
        _ => None,
    };
    match op {
        ExprOp::Add => same(args[0], args[1], fixed::add, i32::saturating_add),
        ExprOp::Sub => same(args[0], args[1], fixed::sub, i32::saturating_sub),
        ExprOp::Min => same(args[0], args[1], i32::min, i32::min),
        ExprOp::Max => same(args[0], args[1], i32::max, i32::max),
        ExprOp::Neg => match args[0] {
            Num(x) => Some(Num(fixed::neg(x))),
            Px(x) => Some(Px(fixed::neg(x))),
            Deg(x) => Some(Deg(fixed::neg(x))),
            Int(x) => Some(Int(x.saturating_neg())),
            Ms(x) => Some(Ms(x.saturating_neg())),
            Color(_) => None,
        },
        ExprOp::Mul => match (args[0], args[1]) {
            (Int(x), Int(y)) => Some(Int(x.saturating_mul(y))),
            (Num(x), Num(y)) => Some(Num(fixed::mul(x, y))),
            (Px(x), f) | (f, Px(x)) => as_factor(f).map(|f| Px(fixed::mul(x, f))),
            (Deg(x), f) | (f, Deg(x)) => as_factor(f).map(|f| Deg(fixed::mul(x, f))),
            (Ms(x), f) | (f, Ms(x)) => as_factor(f).map(|f| Ms(scale_ms(x, f))),
            _ => None,
        },
        ExprOp::Div => match (args[0], args[1]) {
            (Int(x), Int(y)) => Some(Int(int_div(x, y))),
            (Num(x), Num(y)) => Some(Num(fixed::div(x, y))),
            (Px(x), Num(y)) => Some(Px(fixed::div(x, y))),
            (Deg(x), Num(y)) => Some(Deg(fixed::div(x, y))),
            (Ms(x), Num(y)) => Some(Ms(divide_ms(x, y))),
            _ => None,
        },
        ExprOp::Clamp => match (args[0], args[1], args[2]) {
            (Num(a), Num(b), Num(c)) => Some(Num(clamp_css(a, b, c))),
            (Px(a), Px(b), Px(c)) => Some(Px(clamp_css(a, b, c))),
            (Deg(a), Deg(b), Deg(c)) => Some(Deg(clamp_css(a, b, c))),
            (Int(a), Int(b), Int(c)) => Some(Int(clamp_css(a, b, c))),
            (Ms(a), Ms(b), Ms(c)) => Some(Ms(clamp_css(a, b, c))),
            _ => None,
        },
        ExprOp::MixSrgb | ExprOp::MixOklab | ExprOp::MixOklch => {
            let space = match op {
                ExprOp::MixSrgb => MixSpace::Srgb,
                ExprOp::MixOklab => MixSpace::Oklab,
                _ => MixSpace::Oklch,
            };
            match (args[0], args[1], args[2]) {
                (Color(a), Color(b), Num(weight)) => Some(Color(color::mix(space, a, b, weight))),
                _ => None,
            }
        }
    }
}

/// Evaluates a postfix sequence whose leaves were already resolved to scalars. `None` when the
/// sequence is ill-formed (stack underflow, more than `max_stack` entries, not exactly one
/// result) or an operation is ill-typed.
pub fn evaluate<I>(tokens: I, max_stack: usize) -> Option<Scalar>
where
    I: IntoIterator<Item = Token>,
{
    let mut stack: Vec<Scalar> = Vec::with_capacity(max_stack.min(16));
    for token in tokens {
        match token {
            Token::Value(scalar) => {
                if stack.len() >= max_stack {
                    return None;
                }
                stack.push(scalar);
            }
            Token::Op(op) => {
                let arity = op.arity();
                if stack.len() < arity {
                    return None;
                }
                let at = stack.len() - arity;
                let result = apply(op, &stack[at..])?;
                stack.truncate(at);
                stack.push(result);
            }
        }
    }
    if stack.len() == 1 { stack.pop() } else { None }
}

/// A resolved postfix token.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Token {
    Value(Scalar),
    Op(ExprOp),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixed::ONE;

    #[test]
    fn dimensional_analysis_matches_css_calc() {
        use Scalar::*;
        assert_eq!(
            apply(ExprOp::Add, &[Px(10 * ONE), Px(2 * ONE)]),
            Some(Px(12 * ONE))
        );
        assert_eq!(apply(ExprOp::Add, &[Px(ONE), Num(ONE)]), None);
        assert_eq!(
            apply(ExprOp::Mul, &[Num(2 * ONE), Px(10 * ONE)]),
            Some(Px(20 * ONE))
        );
        assert_eq!(apply(ExprOp::Mul, &[Px(ONE), Px(ONE)]), None);
        assert_eq!(apply(ExprOp::Div, &[Px(ONE), Px(ONE)]), None);
        assert_eq!(apply(ExprOp::Div, &[Px(ONE), Num(0)]), Some(Px(0)));
        assert_eq!(apply(ExprOp::Mul, &[Ms(1000), Num(ONE / 2)]), Some(Ms(500)));
        assert_eq!(apply(ExprOp::Div, &[Int(7), Int(2)]), Some(Int(4)));
        assert_eq!(apply(ExprOp::Mul, &[Int(2), Num(ONE)]), None);
        assert_eq!(
            apply(ExprOp::Clamp, &[Px(5 * ONE), Px(ONE), Px(3 * ONE)]),
            Some(Px(5 * ONE)),
            "min wins over max"
        );
        assert_eq!(apply(ExprOp::Neg, &[Color([0; 4])]), None);
        assert_eq!(apply(ExprOp::Add, &[Px(ONE)]), None);
        assert_eq!(
            apply(
                ExprOp::MixSrgb,
                &[
                    Color([255, 0, 0, 255]),
                    Color([0, 0, 255, 255]),
                    Num(ONE / 2)
                ]
            ),
            Some(Color([128, 0, 128, 255]))
        );
    }

    #[test]
    fn postfix_evaluation_is_bounded() {
        use Scalar::*;
        let tokens = [
            Token::Value(Px(ONE)),
            Token::Value(Num(3 * ONE)),
            Token::Op(ExprOp::Mul),
            Token::Value(Px(2 * ONE)),
            Token::Op(ExprOp::Add),
        ];
        assert_eq!(evaluate(tokens, 16), Some(Px(5 * ONE)));
        assert_eq!(evaluate([Token::Op(ExprOp::Neg)], 16), None);
        assert_eq!(
            evaluate([Token::Value(Num(0)), Token::Value(Num(0))], 16),
            None
        );
        assert_eq!(evaluate([Token::Value(Num(0)); 3], 2), None);
    }
}
