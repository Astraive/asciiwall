//! Expression and value evaluation for one element (SDK-003): units through
//! [`ViewportMetrics`], `%` and container units against the containing and container boxes,
//! `var()` and parameter leaves, [`ascii_program::style_math`] for expressions, property
//! values, gradients and the cell-snapped layer box.

use std::collections::BTreeMap;

use ascii_program::color::Rgba8;
use ascii_program::fixed::{self, ONE};
use ascii_program::style::{ExprToken, Leaf, StyleFn, Syntax, Term, Unit, Value};
use ascii_program::style_math::{self, Scalar, Token};
use ascii_program::{CustomName, Ident};

use super::transform::{Offset, TransformFn};
use super::{
    CellBox, Computed, ComputedStyle, CustomSlot, CustomValue, Gradient, GradientShape,
    MAX_SUBSTITUTED_TOKENS, ParamValue, StopPosition,
};
use crate::viewport::{Axis, ViewportMetrics, ViewportUnit};

/// What `%` of a property refers to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Basis {
    Width,
    Height,
    FontSize,
}

pub(super) fn basis_of(property: &str) -> Basis {
    match property {
        "top" | "bottom" | "height" | "row-gap" => Basis::Height,
        "font-size" | "letter-spacing" => Basis::FontSize,
        _ => Basis::Width,
    }
}

/// Per-element resolution context.
#[derive(Clone, Copy)]
pub(super) struct Cx<'a> {
    pub(super) metrics: ViewportMetrics,
    pub(super) containing: CellBox,
    pub(super) container: CellBox,
    pub(super) parent_font: i32,
    pub(super) font: i32,
    pub(super) current_color: Rgba8,
    pub(super) customs: &'a BTreeMap<CustomName, CustomSlot>,
    pub(super) params: &'a [(Ident, ParamValue)],
}

pub(super) enum Resolved {
    Scalar(Scalar),
    Keyword(&'static str),
    Glyphs(Vec<char>),
}

impl Cx<'_> {
    fn percent(&self, value: i32, basis: Basis) -> i32 {
        match basis {
            Basis::Width => {
                self.metrics
                    .percent_of_cells_q16(value, self.containing.width, Axis::X)
            }
            Basis::Height => {
                self.metrics
                    .percent_of_cells_q16(value, self.containing.height, Axis::Y)
            }
            Basis::FontSize => fixed::div(fixed::mul(value, self.parent_font), 100 * ONE),
        }
    }

    fn container_percent(&self, value: i32, unit: Unit) -> i32 {
        let (m, c) = (self.metrics, self.container);
        let w = m.percent_of_cells_q16(value, c.width, Axis::X);
        let h = m.percent_of_cells_q16(value, c.height, Axis::Y);
        match unit {
            Unit::Cqw => w,
            Unit::Cqh => h,
            Unit::Cqmin => w.min(h),
            _ => w.max(h),
        }
    }

    fn length(&self, value: i32, unit: Unit, basis: Basis) -> i32 {
        let m = self.metrics;
        match unit {
            Unit::Px => value,
            Unit::Dp => m.resolve_q16(value, ViewportUnit::Dp),
            Unit::Vw => m.resolve_q16(value, ViewportUnit::Vw),
            Unit::Vh => m.resolve_q16(value, ViewportUnit::Vh),
            Unit::Vmin => m.resolve_q16(value, ViewportUnit::Vmin),
            Unit::Vmax => m.resolve_q16(value, ViewportUnit::Vmax),
            Unit::Rem | Unit::Lh => m.resolve_q16(value, ViewportUnit::CellHeight),
            Unit::Ch => m.resolve_q16(value, ViewportUnit::CellWidth),
            Unit::Cells => m.resolve_q16(
                value,
                if basis == Basis::Width {
                    ViewportUnit::CellWidth
                } else {
                    ViewportUnit::CellHeight
                },
            ),
            Unit::Em => fixed::mul(
                value,
                if basis == Basis::FontSize {
                    self.parent_font
                } else {
                    self.font
                },
            ),
            Unit::Percent => self.percent(value, basis),
            Unit::Cqw | Unit::Cqh | Unit::Cqmin | Unit::Cqmax => {
                self.container_percent(value, unit)
            }
        }
    }

    fn param(&self, id: &Ident) -> Option<Scalar> {
        match self.params.iter().find(|(p, _)| p == id).map(|(_, v)| v)? {
            ParamValue::Number(v) => Some(Scalar::Num(*v)),
            ParamValue::Int(v) => Some(Scalar::Int(*v)),
            ParamValue::Color(rgba) => Some(Scalar::Color(*rgba)),
            ParamValue::Bool(_) | ParamValue::Choice(_) => None,
        }
    }

    fn leaf(&self, leaf: &Leaf, basis: Basis) -> Option<Resolved> {
        Some(match leaf {
            Leaf::Num(v) => Resolved::Scalar(Scalar::Num(*v)),
            Leaf::Int(v) => Resolved::Scalar(Scalar::Int(*v)),
            Leaf::Len { value, unit } => {
                Resolved::Scalar(Scalar::Px(self.length(*value, *unit, basis)))
            }
            Leaf::Angle(v) => Resolved::Scalar(Scalar::Deg(*v)),
            Leaf::Ms(v) => Resolved::Scalar(Scalar::Ms(*v)),
            Leaf::Color(rgba) => Resolved::Scalar(Scalar::Color(*rgba)),
            Leaf::Fr(_) => return None,
            Leaf::Kw(keyword) if keyword.as_str() == "currentcolor" => {
                Resolved::Scalar(Scalar::Color(self.current_color))
            }
            Leaf::Kw(keyword) => Resolved::Keyword(keyword.as_str()),
            Leaf::Param(id) => Resolved::Scalar(self.param(id)?),
            Leaf::Var { name, fallback } => {
                let slot = self.customs.get(name)?;
                if !slot.set
                    && let Some(fallback) = fallback
                {
                    return self.leaf(fallback, basis);
                }
                match &slot.value {
                    CustomValue::Scalar(scalar) => Resolved::Scalar(*scalar),
                    CustomValue::Glyphs(glyphs) => Resolved::Glyphs(glyphs.clone()),
                    CustomValue::Deferred(tokens) => Resolved::Scalar(self.tokens(tokens, basis)?),
                }
            }
        })
    }

    fn tokens(&self, tokens: &[ExprToken], basis: Basis) -> Option<Scalar> {
        let mut resolved = Vec::with_capacity(tokens.len());
        for token in tokens {
            resolved.push(match token {
                ExprToken::Op(op) => Token::Op(*op),
                ExprToken::Leaf(leaf) => match self.leaf(leaf, basis)? {
                    Resolved::Scalar(scalar) => Token::Value(scalar),
                    _ => return None,
                },
            });
        }
        style_math::evaluate(resolved, MAX_SUBSTITUTED_TOKENS)
    }

    fn term(&self, term: &Term, basis: Basis) -> Option<Resolved> {
        match term {
            Term::Leaf(leaf) => self.leaf(leaf, basis),
            Term::Expr(tokens) => self.tokens(tokens, basis).map(Resolved::Scalar),
        }
    }

    /// Substitutes `var()` and parameter leaves of a percentage-bearing custom value.
    fn substitute(&self, term: &Term, out: &mut Vec<ExprToken>) -> Option<()> {
        let tokens: Vec<ExprToken> = match term {
            Term::Leaf(leaf) => vec![ExprToken::Leaf(leaf.clone())],
            Term::Expr(tokens) => tokens.clone(),
        };
        for token in tokens {
            match token {
                ExprToken::Leaf(Leaf::Var { name, fallback }) => {
                    let slot = self.customs.get(&name)?;
                    if !slot.set
                        && let Some(fallback) = fallback
                    {
                        self.substitute(&Term::Leaf(*fallback), out)?;
                        continue;
                    }
                    match &slot.value {
                        CustomValue::Scalar(scalar) => {
                            out.push(ExprToken::Leaf(scalar_leaf(*scalar)))
                        }
                        CustomValue::Deferred(inner) => out.extend(inner.iter().cloned()),
                        CustomValue::Glyphs(_) => return None,
                    }
                }
                ExprToken::Leaf(Leaf::Param(id)) => {
                    out.push(ExprToken::Leaf(scalar_leaf(self.param(&id)?)))
                }
                other => out.push(other),
            }
            if out.len() > MAX_SUBSTITUTED_TOKENS {
                return None;
            }
        }
        Some(())
    }
}

pub(super) fn scalar_leaf(scalar: Scalar) -> Leaf {
    match scalar {
        Scalar::Num(v) => Leaf::Num(v),
        Scalar::Int(v) => Leaf::Int(v),
        Scalar::Px(v) => Leaf::Len {
            value: v,
            unit: Unit::Px,
        },
        Scalar::Deg(v) => Leaf::Angle(v),
        Scalar::Ms(v) => Leaf::Ms(v),
        Scalar::Color(rgba) => Leaf::Color(rgba),
    }
}

pub(super) fn uses_percent(term: &Term, customs: &BTreeMap<CustomName, CustomSlot>) -> bool {
    let leaf_uses = |leaf: &Leaf| match leaf {
        Leaf::Len {
            unit: Unit::Percent,
            ..
        } => true,
        Leaf::Var { name, fallback } => {
            customs
                .get(name)
                .is_some_and(|slot| matches!(slot.value, CustomValue::Deferred(_)))
                || fallback.as_deref().is_some_and(|f| {
                    matches!(
                        f,
                        Leaf::Len {
                            unit: Unit::Percent,
                            ..
                        }
                    )
                })
        }
        _ => false,
    };
    match term {
        Term::Leaf(leaf) => leaf_uses(leaf),
        Term::Expr(tokens) => tokens.iter().any(|token| match token {
            ExprToken::Leaf(leaf) => leaf_uses(leaf),
            ExprToken::Op(_) => false,
        }),
    }
}

pub(super) fn computed_of(resolved: Resolved) -> Computed {
    match resolved {
        Resolved::Scalar(Scalar::Num(v)) => Computed::Num(v),
        Resolved::Scalar(Scalar::Int(v)) => Computed::Int(v),
        Resolved::Scalar(Scalar::Px(v)) => Computed::Px(v),
        Resolved::Scalar(Scalar::Deg(v)) => Computed::Deg(v),
        Resolved::Scalar(Scalar::Ms(v)) => Computed::Ms(v),
        Resolved::Scalar(Scalar::Color(rgba)) => Computed::Color(rgba),
        Resolved::Keyword(keyword) => Computed::Keyword(keyword),
        Resolved::Glyphs(glyphs) => Computed::Glyphs(glyphs),
    }
}

pub(super) fn constant_custom(value: &Value) -> CustomValue {
    match value {
        Value::Glyphs(glyphs) => CustomValue::Glyphs(glyphs.clone()),
        Value::Term(Term::Leaf(leaf)) => match leaf {
            Leaf::Num(v) => CustomValue::Scalar(Scalar::Num(*v)),
            Leaf::Int(v) => CustomValue::Scalar(Scalar::Int(*v)),
            Leaf::Len {
                value,
                unit: Unit::Px,
            } => CustomValue::Scalar(Scalar::Px(*value)),
            Leaf::Len { .. } => CustomValue::Deferred(vec![ExprToken::Leaf(leaf.clone())]),
            Leaf::Angle(v) => CustomValue::Scalar(Scalar::Deg(*v)),
            Leaf::Ms(v) => CustomValue::Scalar(Scalar::Ms(*v)),
            Leaf::Color(rgba) => CustomValue::Scalar(Scalar::Color(*rgba)),
            _ => CustomValue::Scalar(Scalar::Num(0)),
        },
        _ => CustomValue::Scalar(Scalar::Num(0)),
    }
}

pub(super) fn custom_value(cx: &Cx<'_>, value: &Value, syntax: Syntax) -> Option<CustomValue> {
    match value {
        Value::Glyphs(glyphs) => Some(CustomValue::Glyphs(glyphs.clone())),
        Value::Term(term) => {
            if matches!(syntax, Syntax::Percentage | Syntax::LengthPercentage)
                && uses_percent(term, cx.customs)
            {
                let mut tokens = Vec::new();
                cx.substitute(term, &mut tokens)?;
                return Some(CustomValue::Deferred(tokens));
            }
            match cx.term(term, Basis::FontSize)? {
                Resolved::Scalar(scalar) => Some(CustomValue::Scalar(scalar)),
                Resolved::Glyphs(glyphs) => Some(CustomValue::Glyphs(glyphs)),
                Resolved::Keyword(_) => None,
            }
        }
        _ => None,
    }
}

pub(super) fn expand_inset(value: &Value, winners: &mut BTreeMap<String, Value>) {
    let terms: Vec<Term> = match value {
        Value::Term(term) => vec![term.clone()],
        Value::List(terms) => terms.clone(),
        _ => return,
    };
    let pick: [usize; 4] = match terms.len() {
        1 => [0, 0, 0, 0],
        2 => [0, 1, 0, 1],
        3 => [0, 1, 2, 1],
        _ => [0, 1, 2, 3],
    };
    for (side, index) in ["top", "right", "bottom", "left"].into_iter().zip(pick) {
        if let Some(term) = terms.get(index) {
            winners.insert(side.to_owned(), Value::Term(term.clone()));
        }
    }
}

/// Expands box shorthands (`padding`, `margin`: 1 to 4 values; `gap`: 1 or 2).
pub(super) fn expand_list(property: &str, items: Vec<Computed>) -> Vec<Computed> {
    let pick: &[usize] = match (property, items.len()) {
        ("gap", 1) => &[0, 0],
        ("padding" | "margin", 1) => &[0, 0, 0, 0],
        ("padding" | "margin", 2) => &[0, 1, 0, 1],
        ("padding" | "margin", 3) => &[0, 1, 2, 1],
        _ => return items,
    };
    pick.iter().map(|i| items[*i].clone()).collect()
}

pub(super) fn compute_property(
    cx: &Cx<'_>,
    property: &'static str,
    value: &Value,
) -> Option<Computed> {
    let basis = basis_of(property);
    if matches!(property, "grid-template-columns" | "grid-template-rows") {
        return tracks(cx, property, value);
    }
    match value {
        Value::Term(Term::Leaf(Leaf::Kw(keyword)))
            if property == "transform" && keyword.as_str() == "none" =>
        {
            Some(Computed::Transform(Vec::new()))
        }
        Value::Call(call) if call.function.is_transform() => {
            transform(cx, std::slice::from_ref(call)).map(Computed::Transform)
        }
        Value::Calls(calls) => transform(cx, calls).map(Computed::Transform),
        Value::Term(term) => {
            if matches!(property, "object-position" | "transform-origin") {
                return object_position(cx, std::slice::from_ref(term));
            }
            let resolved = computed_of(cx.term(term, basis)?);
            Some(match (property, resolved) {
                ("padding" | "margin" | "gap", single) => {
                    Computed::List(expand_list(property, vec![single]))
                }
                ("opacity", Computed::Num(v)) => Computed::Num(v.clamp(0, ONE)),
                (_, other) => other,
            })
        }
        Value::List(terms) => {
            if matches!(property, "object-position" | "transform-origin") {
                return object_position(cx, terms);
            }
            let items = terms
                .iter()
                .enumerate()
                .map(|(position, term)| {
                    // padding/margin/gap: `%` is of the containing width (CSS); gap's row is the height.
                    let basis = if property == "gap" && position == 0 {
                        Basis::Height
                    } else {
                        basis
                    };
                    cx.term(term, basis).map(computed_of)
                })
                .collect::<Option<Vec<_>>>()?;
            Some(Computed::List(expand_list(property, items)))
        }
        Value::Call(call) if call.function.is_gradient() => gradient(cx, call.function, &call.args),
        Value::Glyphs(glyphs) => Some(Computed::Glyphs(glyphs.clone())),
        // Animations and transitions are read from the cascade by the timeline; grid tracks
        // and placements by the overlay layout.
        _ => None,
    }
}

/// Grid tracks: `none`, or a list of fixed lengths (percentages of the containing box), `fr`
/// weights and `auto`.
fn tracks(cx: &Cx<'_>, property: &'static str, value: &Value) -> Option<Computed> {
    let basis = if property == "grid-template-rows" {
        Basis::Height
    } else {
        Basis::Width
    };
    let track = |term: &Term| -> Option<Computed> {
        match term {
            Term::Leaf(Leaf::Fr(weight)) => Some(Computed::Fr(*weight)),
            Term::Leaf(Leaf::Kw(keyword)) => Some(Computed::Keyword(keyword.as_str())),
            other => match computed_of(cx.term(other, basis)?) {
                Computed::Num(0) => Some(Computed::Px(0)),
                px @ Computed::Px(_) => Some(px),
                _ => None,
            },
        }
    };
    match value {
        Value::Term(Term::Leaf(Leaf::Kw(keyword))) if keyword.as_str() == "none" => {
            Some(Computed::Keyword("none"))
        }
        Value::Term(term) => Some(Computed::List(vec![track(term)?])),
        Value::List(terms) => terms
            .iter()
            .map(track)
            .collect::<Option<Vec<_>>>()
            .map(Computed::List),
        _ => None,
    }
}

/// A transform list with its lengths computed. A plain percentage in `translate()` stays a
/// fraction of the element's own box; any other length resolves here.
pub(super) fn transform(
    cx: &Cx<'_>,
    calls: &[ascii_program::style::Call],
) -> Option<Vec<TransformFn>> {
    let offset = |term: &Term, basis: Basis| -> Option<Offset> {
        Some(match term {
            Term::Leaf(Leaf::Len {
                value,
                unit: Unit::Percent,
            }) => Offset::Fraction(fixed::div(*value, 100 * ONE)),
            other => match cx.term(other, basis)? {
                Resolved::Scalar(Scalar::Px(px)) => Offset::Px(px),
                Resolved::Scalar(Scalar::Num(0)) => Offset::Px(0),
                _ => return None,
            },
        })
    };
    let number = |term: &Term| -> Option<i32> {
        match cx.term(term, Basis::Width)? {
            Resolved::Scalar(Scalar::Num(value)) => Some(value),
            Resolved::Scalar(Scalar::Int(value)) => Some(value.saturating_mul(ONE)),
            _ => None,
        }
    };
    calls
        .iter()
        .map(|call| {
            let args = &call.args;
            Some(match call.function {
                StyleFn::Translate => TransformFn::Translate {
                    x: offset(args.first()?, Basis::Width)?,
                    y: args
                        .get(1)
                        .map_or(Some(Offset::Px(0)), |y| offset(y, Basis::Height))?,
                },
                StyleFn::Scale => {
                    let x = number(args.first()?)?;
                    TransformFn::Scale {
                        x,
                        y: args.get(1).map_or(Some(x), number)?,
                    }
                }
                StyleFn::Rotate => match cx.term(args.first()?, Basis::Width)? {
                    Resolved::Scalar(Scalar::Deg(degrees)) => TransformFn::Rotate(degrees),
                    Resolved::Scalar(Scalar::Num(0)) => TransformFn::Rotate(0),
                    _ => return None,
                },
                _ => return None,
            })
        })
        .collect()
}

pub(super) fn object_position(cx: &Cx<'_>, terms: &[Term]) -> Option<Computed> {
    let item = |term: &Term, basis: Basis| -> Option<Computed> {
        Some(match term {
            Term::Leaf(Leaf::Len {
                value,
                unit: Unit::Percent,
            }) => Computed::Num(fixed::div(*value, 100 * ONE)),
            other => computed_of(cx.term(other, basis)?),
        })
    };
    let x = terms
        .first()
        .map_or(Some(Computed::Keyword("center")), |t| item(t, Basis::Width))?;
    let y = terms
        .get(1)
        .map_or(Some(Computed::Keyword("center")), |t| {
            item(t, Basis::Height)
        })?;
    Some(Computed::List(vec![x, y]))
}

pub(super) fn gradient(cx: &Cx<'_>, function: StyleFn, args: &[Term]) -> Option<Computed> {
    let mut args = args.iter().peekable();
    let shape = match function {
        StyleFn::LinearGradient | StyleFn::ConicGradient => {
            let angle = match args.peek() {
                Some(Term::Leaf(Leaf::Angle(angle))) => {
                    let angle = *angle;
                    args.next();
                    Some(angle)
                }
                _ => None,
            };
            if function == StyleFn::LinearGradient {
                GradientShape::Linear {
                    angle: angle.unwrap_or(180 * ONE),
                }
            } else {
                GradientShape::Conic {
                    from: angle.unwrap_or(0),
                }
            }
        }
        _ => {
            let circle = match args.peek() {
                Some(Term::Leaf(Leaf::Kw(keyword)))
                    if matches!(keyword.as_str(), "circle" | "ellipse") =>
                {
                    let circle = keyword.as_str() == "circle";
                    args.next();
                    circle
                }
                _ => false,
            };
            GradientShape::Radial { circle }
        }
    };
    let mut stops: Vec<(Rgba8, Option<StopPosition>)> = Vec::new();
    let mut positions_for_last = 0;
    for arg in args {
        let position = match arg {
            Term::Leaf(Leaf::Len {
                value,
                unit: Unit::Percent,
            }) => Some(StopPosition::Fraction(fixed::div(*value, 100 * ONE))),
            Term::Leaf(Leaf::Len { .. }) => match cx.term(arg, Basis::Width)? {
                Resolved::Scalar(Scalar::Px(px)) => Some(StopPosition::Px(px)),
                _ => return None,
            },
            Term::Leaf(Leaf::Num(0)) => Some(StopPosition::Fraction(0)),
            Term::Leaf(Leaf::Angle(degrees)) => Some(StopPosition::Fraction(fixed::from_ratio(
                i64::from(*degrees),
                360 * i64::from(ONE),
            ))),
            _ => None,
        };
        match position {
            Some(position) => {
                let last = stops.last_mut()?;
                if positions_for_last == 0 {
                    last.1 = Some(position);
                } else {
                    let colour = last.0;
                    stops.push((colour, Some(position)));
                }
                positions_for_last += 1;
            }
            None => {
                let Resolved::Scalar(Scalar::Color(rgba)) = cx.term(arg, Basis::Width)? else {
                    return None;
                };
                stops.push((rgba, None));
                positions_for_last = 0;
            }
        }
    }
    Some(Computed::Gradient(Gradient { shape, stops }))
}

/// The CSS absolute-positioning box of a layer in its containing box, snapped to cells.
pub(super) fn layer_box(
    style: &ComputedStyle,
    metrics: ViewportMetrics,
    containing: CellBox,
) -> CellBox {
    let axis = |start: &str, end: &str, size: &str, cells: i64, axis: Axis| -> (i64, i64) {
        let extent = i64::from(metrics.cells_to_px_q16(cells, axis));
        let (a, b, s) = (
            style.length_px(start).map(i64::from),
            style.length_px(end).map(i64::from),
            style.length_px(size).map(i64::from),
        );
        let (offset, size) = match (a, b, s) {
            (a, b, None) => {
                let offset = a.unwrap_or(0);
                (offset, extent - offset - b.unwrap_or(0))
            }
            (Some(a), _, Some(s)) => (a, s),
            (None, Some(b), Some(s)) => (extent - b - s, s),
            (None, None, Some(s)) => (0, s),
        };
        (
            metrics.snap_position(offset, axis),
            metrics.snap_size(size, axis),
        )
    };
    let (x, width) = axis("left", "right", "width", containing.width, Axis::X);
    let (y, height) = axis("top", "bottom", "height", containing.height, Axis::Y);
    CellBox {
        x: containing.x + x,
        y: containing.y + y,
        width,
        height,
    }
}
