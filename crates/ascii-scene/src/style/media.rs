//! `@media` and `@container` feature evaluation (SDK-003): exact integer comparisons of the
//! viewport (or a container layer's cell box) on the MON-004 breakpoint primitives, evaluated
//! only at re-layout.

use ascii_program::Ident;
use ascii_program::style::{Cmp, Condition, Leaf, MediaFeature, Unit};

use super::{CellBox, StyleEnv};
use crate::viewport::{Axis, ContrastPreference, Orientation, RangeCmp, ViewportUnit};

pub(super) fn condition_nodes(
    conditions: &[Condition],
    index: usize,
    out: &mut Vec<(usize, Ident)>,
) {
    match conditions.get(index) {
        Some(Condition::Container { container, .. }) => out.push((index, container.node.clone())),
        Some(Condition::All(children) | Condition::Any(children)) => {
            for child in children {
                condition_nodes(conditions, usize::from(*child), out);
            }
        }
        Some(Condition::Not(child)) => condition_nodes(conditions, usize::from(*child), out),
        _ => {}
    }
}

/// Evaluates one media or container feature (`container`: the container's box in cells).
pub(super) fn media(
    env: StyleEnv,
    feature: MediaFeature,
    cmp: Cmp,
    value: &Leaf,
    container: Option<CellBox>,
) -> bool {
    let m = env.metrics;
    let cmp = match cmp {
        Cmp::Lt => RangeCmp::Lt,
        Cmp::Le => RangeCmp::Le,
        Cmp::Eq => RangeCmp::Eq,
        Cmp::Ge => RangeCmp::Ge,
        Cmp::Gt => RangeCmp::Gt,
    };
    // `cells` follow the feature's axis, like lengths do; `rem`/`lh` are always a cell height
    // and `ch` a cell width.
    let bound_px = |leaf: &Leaf, axis: Axis| -> Option<i32> {
        match leaf {
            Leaf::Len { value, unit } => Some(match unit {
                Unit::Px => *value,
                Unit::Dp => m.resolve_q16(*value, ViewportUnit::Dp),
                Unit::Vw => m.resolve_q16(*value, ViewportUnit::Vw),
                Unit::Vh => m.resolve_q16(*value, ViewportUnit::Vh),
                Unit::Vmin => m.resolve_q16(*value, ViewportUnit::Vmin),
                Unit::Vmax => m.resolve_q16(*value, ViewportUnit::Vmax),
                Unit::Rem | Unit::Lh => m.resolve_q16(*value, ViewportUnit::CellHeight),
                Unit::Cells if axis == Axis::X => m.resolve_q16(*value, ViewportUnit::CellWidth),
                Unit::Cells => m.resolve_q16(*value, ViewportUnit::CellHeight),
                Unit::Ch => m.resolve_q16(*value, ViewportUnit::CellWidth),
                _ => return None,
            }),
            Leaf::Num(0) => Some(0),
            _ => None,
        }
    };
    // Extents as exact rationals: (numerator px, denominator).
    let (w, h): ((i128, i128), (i128, i128)) = match container {
        None => (
            (i128::from(m.width_px()), 1),
            (i128::from(m.height_px()), 1),
        ),
        Some(b) => (
            (
                i128::from(b.width) * i128::from(m.width_px()),
                i128::from(m.columns().max(1)),
            ),
            (
                i128::from(b.height) * i128::from(m.height_px()),
                i128::from(m.rows().max(1)),
            ),
        ),
    };
    let compare = |(num, den): (i128, i128), bound_q16: i32| -> bool {
        cmp.holds((num << 16).cmp(&(i128::from(bound_q16) * den)))
    };
    match feature {
        MediaFeature::Width => bound_px(value, Axis::X).is_some_and(|b| compare(w, b)),
        MediaFeature::Height => bound_px(value, Axis::Y).is_some_and(|b| compare(h, b)),
        MediaFeature::AspectRatio => match value {
            // w/h vs ratio: w_num * h_den * 2^16 vs ratio * h_num * w_den.
            Leaf::Num(ratio) => {
                let left = (w.0 * h.1) << 16;
                let right = i128::from(*ratio) * h.0 * w.1;
                cmp.holds(left.cmp(&right))
            }
            _ => false,
        },
        MediaFeature::Orientation => {
            let wanted = match value {
                Leaf::Kw(k) if k.as_str() == "portrait" => Orientation::Portrait,
                Leaf::Kw(k) if k.as_str() == "landscape" => Orientation::Landscape,
                _ => return false,
            };
            let (wl, hl) = (w.0 * h.1, h.0 * w.1);
            let actual = match wl.cmp(&hl) {
                std::cmp::Ordering::Greater => Orientation::Landscape,
                std::cmp::Ordering::Less => Orientation::Portrait,
                std::cmp::Ordering::Equal => Orientation::Square,
            };
            actual.matches(wanted)
        }
        MediaFeature::Resolution => match value {
            Leaf::Num(dppx) => m.compare_resolution(cmp, *dppx),
            _ => false,
        },
        MediaFeature::PrefersReducedMotion => match value {
            Leaf::Kw(k) => (k.as_str() == "reduce") == env.preferences.reduced_motion,
            _ => false,
        },
        MediaFeature::PrefersContrast => match value {
            Leaf::Kw(k) => {
                k.as_str()
                    == match env.preferences.contrast {
                        ContrastPreference::NoPreference => "no-preference",
                        ContrastPreference::More => "more",
                        ContrastPreference::Less => "less",
                    }
            }
            _ => false,
        },
    }
}
