//! CSS `transform`, `transform-origin`, `opacity` and `mix-blend-mode` on the cell grid
//! (SDK-004).
//!
//! A transform never resamples glyphs. It is applied as an *inverse cell-sampling* transform:
//! for every destination cell, the cell centre is mapped back through the inverse transform in
//! physical-pixel layout space, and the source cell containing that point (the nearest cell)
//! is copied. Because the map works in physical pixels rather than in cells, a rotation stays
//! isotropic on non-square cells (MON-004) and a glyph is never stretched: each destination
//! cell shows exactly one whole source glyph.
//!
//! The transform list composes as CSS does, `T(origin) * f1 * ... * fn * T(-origin)`, so the
//! inverse applied to a destination point is `T(-origin)`, then `f1^-1` to `fn^-1`, then
//! `T(origin)`. Every step is fixed point: the linear part in Q32.32, offsets in Q16.16
//! pixels, sine and cosine from the pinned table of `ascii_program` (rotation angles are
//! reduced modulo 360 degrees first, so `rotate(32767deg)` is exact). A zero scale makes the
//! layer invisible, as a singular CSS transform does.
//!
//! The painted cell is then composited with the FX-007 kernel: `opacity` is the composite
//! opacity and `mix-blend-mode` selects the mode (`normal` is `over`, `plus-lighter` is `add`,
//! `multiply` is `multiply`).

use ascii_core::{Error, MalformedReason};
use ascii_package::CompositeMode;
use ascii_program::color::sin_cos_degrees_q30;
use ascii_program::fixed::{self, ONE};

use super::{CellBox, Computed, ComputedStyle};
use crate::effects::composite::composite_cell;
use crate::nodes::{CharCell, CharFrame};
use crate::viewport::{Axis, ViewportMetrics};

/// One length of a transform: Q16.16 physical pixels, or a Q16.16 fraction of the element's
/// own box (a plain percentage).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Offset {
    Px(i32),
    Fraction(i32),
}

impl Offset {
    /// Resolves against an extent in Q16.16 pixels.
    #[must_use]
    pub fn resolve(self, extent_q16: i32) -> i64 {
        match self {
            Self::Px(px) => i64::from(px),
            Self::Fraction(fraction) => i64::from(fixed::mul(fraction, extent_q16)),
        }
    }
}

/// One transform function, with its lengths computed.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum TransformFn {
    Translate {
        x: Offset,
        y: Offset,
    },
    /// Q16.16 factors.
    Scale {
        x: i32,
        y: i32,
    },
    /// Q16.16 degrees, clockwise (y down).
    Rotate(i32),
}

impl TransformFn {
    /// The identity function of the same kind (used to pad lists for interpolation).
    #[must_use]
    pub const fn identity(self) -> Self {
        match self {
            Self::Translate { .. } => Self::Translate {
                x: Offset::Px(0),
                y: Offset::Px(0),
            },
            Self::Scale { .. } => Self::Scale { x: ONE, y: ONE },
            Self::Rotate(_) => Self::Rotate(0),
        }
    }

    #[must_use]
    pub const fn is_identity(self) -> bool {
        matches!(
            self,
            Self::Translate {
                x: Offset::Px(0) | Offset::Fraction(0),
                y: Offset::Px(0) | Offset::Fraction(0),
            } | Self::Scale { x: ONE, y: ONE }
                | Self::Rotate(0)
        )
    }
}

/// A 2-D affine map: `x' = a x + b y + tx`, `y' = c x + d y + ty`; the linear part in
/// Q32.32, the offsets in Q16.16 pixels.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Affine {
    a: i128,
    b: i128,
    c: i128,
    d: i128,
    tx: i128,
    ty: i128,
}

const Q32: i128 = 1 << 32;

impl Affine {
    const IDENTITY: Self = Self {
        a: Q32,
        b: 0,
        c: 0,
        d: Q32,
        tx: 0,
        ty: 0,
    };

    fn translate(tx: i64, ty: i64) -> Self {
        Self {
            tx: i128::from(tx),
            ty: i128::from(ty),
            ..Self::IDENTITY
        }
    }

    /// `self` after `first` (apply `first`, then `self`).
    fn after(self, first: Self) -> Self {
        let mul = |x: i128, y: i128| fixed::round_shift128(x * y, 32);
        Self {
            a: mul(self.a, first.a) + mul(self.b, first.c),
            b: mul(self.a, first.b) + mul(self.b, first.d),
            c: mul(self.c, first.a) + mul(self.d, first.c),
            d: mul(self.c, first.b) + mul(self.d, first.d),
            tx: mul(self.a, first.tx) + mul(self.b, first.ty) + self.tx,
            ty: mul(self.c, first.tx) + mul(self.d, first.ty) + self.ty,
        }
    }

    fn apply(self, x: i128, y: i128) -> (i128, i128) {
        (
            fixed::round_shift128(self.a * x + self.b * y, 32) + self.tx,
            fixed::round_shift128(self.c * x + self.d * y, 32) + self.ty,
        )
    }
}

/// How one layer (or widget subtree) is painted onto what lies below it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Paint {
    /// The element's box in cells.
    pub box_cells: CellBox,
    pub transform: Vec<TransformFn>,
    /// `transform-origin` relative to the box's top-left corner.
    pub origin: [Offset; 2],
    /// Q16.16 in `0..=1`.
    pub opacity: i32,
    pub mode: CompositeMode,
}

impl Paint {
    /// The paint of a computed style.
    #[must_use]
    pub fn of(style: &ComputedStyle) -> Self {
        Self {
            box_cells: style.box_cells(),
            transform: style.transform().to_vec(),
            origin: style.transform_origin(),
            opacity: style.opacity(),
            mode: style.blend_mode(),
        }
    }

    /// Whether the transform maps every cell onto itself.
    #[must_use]
    pub fn is_identity(&self) -> bool {
        self.transform.iter().all(|f| f.is_identity())
    }

    /// The composite opacity in the FX-007 Q8 scale (`0..=256`).
    #[must_use]
    pub fn opacity_q8(&self) -> u16 {
        let scaled = fixed::round_shift(i64::from(self.opacity.clamp(0, ONE)) * 256, 16);
        u16::try_from(scaled).unwrap_or(256)
    }

    /// The inverse map from destination to source pixels (Q16.16), or `None` for a singular
    /// (zero-scale) transform.
    fn inverse(&self, metrics: ViewportMetrics) -> Option<Affine> {
        let px = |cells: i64, axis| i64::from(metrics.cells_to_px_q16(cells, axis));
        let (left, top) = (px(self.box_cells.x, Axis::X), px(self.box_cells.y, Axis::Y));
        let (width, height) = (
            metrics.cells_to_px_q16(self.box_cells.width, Axis::X),
            metrics.cells_to_px_q16(self.box_cells.height, Axis::Y),
        );
        let origin_x = left + self.origin[0].resolve(width);
        let origin_y = top + self.origin[1].resolve(height);
        let mut map = Affine::translate(-origin_x, -origin_y);
        for function in &self.transform {
            let step = match *function {
                TransformFn::Translate { x, y } => {
                    Affine::translate(-x.resolve(width), -y.resolve(height))
                }
                TransformFn::Scale { x, y } => {
                    if x == 0 || y == 0 {
                        return None;
                    }
                    Affine {
                        a: (1_i128 << 48) / i128::from(x),
                        d: (1_i128 << 48) / i128::from(y),
                        ..Affine::IDENTITY
                    }
                }
                TransformFn::Rotate(degrees) => {
                    // The inverse of a clockwise rotation by `t` is a rotation by `-t`.
                    let (sin, cos) = sin_cos_degrees_q30(i64::from(degrees));
                    let (sin, cos) = (i128::from(sin) << 2, i128::from(cos) << 2);
                    Affine {
                        a: cos,
                        b: sin,
                        c: -sin,
                        d: cos,
                        tx: 0,
                        ty: 0,
                    }
                }
            };
            map = step.after(map);
        }
        Some(Affine::translate(origin_x, origin_y).after(map))
    }
}

/// Paints `source`, the element rendered into a grid the size of its box, onto `dest` (the
/// full output grid) through the element's transform, opacity and blend mode. Destination
/// cells outside `clip` (in cells; `None` for the whole grid) are left untouched.
///
/// # Errors
///
/// A `source` grid that is not the size of the box, or a `dest` grid that does not match
/// `metrics`.
pub fn paint(
    dest: &mut CharFrame,
    metrics: ViewportMetrics,
    paint: &Paint,
    source: &CharFrame,
    clip: Option<CellBox>,
) -> Result<(), Error> {
    let invalid = || Error::Malformed(MalformedReason::InvalidConfiguration);
    let b = paint.box_cells;
    if i64::from(source.grid().columns()) != b.width
        || i64::from(source.grid().rows()) != b.height
        || dest.grid().columns() != metrics.columns()
        || dest.grid().rows() != metrics.rows()
    {
        return Err(invalid());
    }
    let opacity = paint.opacity_q8();
    if opacity == 0 || b.width <= 0 || b.height <= 0 {
        return Ok(());
    }
    let (columns, rows) = (i64::from(metrics.columns()), i64::from(metrics.rows()));
    let clip = clip.unwrap_or(CellBox {
        x: 0,
        y: 0,
        width: columns,
        height: rows,
    });
    let (x0, y0) = (clip.x.max(0), clip.y.max(0));
    let (x1, y1) = (
        (clip.x + clip.width).min(columns),
        (clip.y + clip.height).min(rows),
    );
    let cells = dest.cells_mut();
    let mut put = |x: i64, y: i64, over: CharCell| {
        let slot = &mut cells[(y * columns + x) as usize];
        *slot = composite_cell(*slot, over, paint.mode, opacity);
    };
    let src_cell = |sx: i64, sy: i64| -> Option<CharCell> {
        ((0..b.width).contains(&sx) && (0..b.height).contains(&sy))
            .then(|| source.cells()[(sy * b.width + sx) as usize])
    };
    if paint.is_identity() {
        for y in y0.max(b.y)..y1.min(b.y + b.height) {
            for x in x0.max(b.x)..x1.min(b.x + b.width) {
                if let Some(cell) = src_cell(x - b.x, y - b.y) {
                    put(x, y, cell);
                }
            }
        }
        return Ok(());
    }
    let Some(inverse) = paint.inverse(metrics) else {
        return Ok(());
    };
    let (width, height) = (
        i128::from(metrics.width_px()),
        i128::from(metrics.height_px()),
    );
    let q16 = i128::from(ONE);
    for y in y0..y1 {
        // Cell centre in Q16.16 physical pixels: (row + 1/2) * height / rows.
        let cy = fixed::div_round((2 * i128::from(y) + 1) * height * q16, 2 * i128::from(rows));
        for x in x0..x1 {
            let cx = fixed::div_round(
                (2 * i128::from(x) + 1) * width * q16,
                2 * i128::from(columns),
            );
            let (sx, sy) = inverse.apply(cx, cy);
            // The source cell containing the point.
            let gx = fixed::div_floor(sx * i128::from(columns), width * q16);
            let gy = fixed::div_floor(sy * i128::from(rows), height * q16);
            let (lx, ly) = (gx - i128::from(b.x), gy - i128::from(b.y));
            if let (Ok(lx), Ok(ly)) = (i64::try_from(lx), i64::try_from(ly))
                && let Some(cell) = src_cell(lx, ly)
            {
                put(x, y, cell);
            }
        }
    }
    Ok(())
}

/// The composite mode of a `mix-blend-mode` keyword.
#[must_use]
pub fn blend_mode(keyword: Option<&str>) -> CompositeMode {
    match keyword {
        Some("plus-lighter") => CompositeMode::Add,
        Some("multiply") => CompositeMode::Multiply,
        _ => CompositeMode::Over,
    }
}

/// `transform-origin` from a computed list (`Num` fractions, `Px` offsets, keywords).
pub(super) fn origin_of(value: Option<&Computed>) -> [Offset; 2] {
    let term = |value: Option<&Computed>| match value {
        Some(Computed::Num(fraction)) => Offset::Fraction(*fraction),
        Some(Computed::Px(px)) => Offset::Px(*px),
        Some(Computed::Keyword("left" | "start")) => Offset::Fraction(0),
        Some(Computed::Keyword("right" | "end")) => Offset::Fraction(ONE),
        _ => Offset::Fraction(ONE / 2),
    };
    match value {
        Some(Computed::List(items)) => [term(items.first()), term(items.get(1))],
        Some(single) => [term(Some(single)), Offset::Fraction(ONE / 2)],
        None => [Offset::Fraction(ONE / 2); 2],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::params::SceneDimensions;
    use crate::viewport::SceneViewport;

    fn metrics(columns: u32, rows: u32, width: u32, height: u32) -> ViewportMetrics {
        let viewport = SceneViewport::new(width, height).unwrap();
        let dimensions = SceneDimensions::new(columns, rows)
            .unwrap()
            .with_viewport(viewport)
            .unwrap();
        ViewportMetrics::new(dimensions, (8, 16))
    }

    fn bar(width: i64) -> CharFrame {
        let cells = (0..width)
            .map(|x| CharCell {
                ch: char::from(b'a' + (x % 26) as u8),
                fg: [255; 4],
                bg: [0; 4],
            })
            .collect();
        CharFrame::try_new(ascii_core::GridSize::new(width as u32, 1), cells).unwrap()
    }

    fn paint_bar(m: ViewportMetrics, transform: Vec<TransformFn>, box_cells: CellBox) -> String {
        let mut dest = CharFrame::filled(
            ascii_core::GridSize::new(m.columns(), m.rows()),
            CharCell::BLANK,
        )
        .unwrap();
        let p = Paint {
            box_cells,
            transform,
            origin: [Offset::Fraction(ONE / 2); 2],
            opacity: ONE,
            mode: CompositeMode::Over,
        };
        paint(&mut dest, m, &p, &bar(box_cells.width), None).unwrap();
        dest.cells()
            .chunks(m.columns() as usize)
            .map(|row| row.iter().map(|c| c.ch).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn rotation_is_isotropic_on_tall_cells() {
        // 20x20 cells of 8x16 px: a 9-cell bar (72 x 16 px) rotated 90 degrees is 16 x 72 px:
        // two columns of 8 px and 4 or 5 rows of 16 px, never 9 rows.
        let m = metrics(20, 20, 160, 320);
        let out = paint_bar(
            m,
            vec![TransformFn::Rotate(90 * ONE)],
            CellBox {
                x: 6,
                y: 10,
                width: 9,
                height: 1,
            },
        );
        let painted_rows = out.lines().filter(|l| l.trim() != "").count();
        assert!((4..=5).contains(&painted_rows), "{out}");
        assert!(
            out.lines().all(|l| l.trim().chars().count() <= 2),
            "two columns wide: {out}"
        );
        // Clockwise: the bar's left end ends up on top.
        let top = out.lines().find(|l| l.trim() != "").unwrap();
        assert_eq!(top.trim(), "aa", "{out}");
    }

    #[test]
    fn identity_and_zero_scale() {
        let m = metrics(10, 3, 80, 48);
        let b = CellBox {
            x: 2,
            y: 1,
            width: 4,
            height: 1,
        };
        assert_eq!(
            paint_bar(m, vec![], b).lines().nth(1).unwrap(),
            "  abcd    "
        );
        assert_eq!(
            paint_bar(m, vec![TransformFn::Rotate(360 * ONE)], b)
                .lines()
                .nth(1)
                .unwrap(),
            "  abcd    "
        );
        assert!(
            paint_bar(m, vec![TransformFn::Scale { x: 0, y: ONE }], b)
                .chars()
                .all(|c| c == ' ' || c == '\n')
        );
        // A huge angle is reduced modulo one turn: 32760 = 91 * 360.
        assert_eq!(
            paint_bar(m, vec![TransformFn::Rotate(32_760 * ONE)], b),
            paint_bar(m, vec![], b)
        );
    }

    #[test]
    fn scale_repeats_whole_glyphs() {
        let m = metrics(12, 3, 96, 48);
        let out = paint_bar(
            m,
            vec![TransformFn::Scale { x: 2 * ONE, y: ONE }],
            CellBox {
                x: 4,
                y: 1,
                width: 4,
                height: 1,
            },
        );
        assert_eq!(out.lines().nth(1).unwrap(), "  aabbccdd  ");
    }
}
