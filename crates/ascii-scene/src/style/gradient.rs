//! Computed CSS gradients, sampled at cell centres in exact fixed point.
//!
//! Colours interpolate in premultiplied sRGB through [`ascii_program::color::mix`], the
//! function compile-time `color-mix(in srgb, ...)` folding uses. Geometry follows CSS Images 3
//! with the subset the compiler accepts: linear gradients by angle (`to <side>` is lowered to an
//! angle), radial `circle`/`ellipse` at the farthest corner from the centre, and conic gradients
//! from an angle around the centre.

use ascii_program::color::{self, MixSpace, Rgba8};
use ascii_program::fixed::{self, ONE};

/// A colour stop position before fix-up.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum StopPosition {
    /// A fraction of the gradient line, Q16.16 (`50%` is `0.5`).
    Fraction(i32),
    /// Physical pixels along the gradient line, Q16.16.
    Px(i32),
}

/// The gradient's geometry.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum GradientShape {
    /// Direction in Q16.16 degrees: `0` points up, `90` right.
    Linear { angle: i32 },
    /// Farthest-corner circle or ellipse centred on the box.
    Radial { circle: bool },
    /// Starting angle in Q16.16 degrees (clockwise from up), centred on the box.
    Conic { from: i32 },
}

/// A computed gradient.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct Gradient {
    pub shape: GradientShape,
    pub stops: Vec<(Rgba8, Option<StopPosition>)>,
}

impl Gradient {
    /// Length of the gradient line in Q16.16 pixels for a box of `w` x `h` Q16.16 pixels.
    fn line_length(&self, w: i64, h: i64) -> i64 {
        match self.shape {
            GradientShape::Linear { angle } => {
                let (sin, cos) = color::sin_cos_degrees_q30(i64::from(angle));
                (i128::from(w) * i128::from(sin.abs()) + i128::from(h) * i128::from(cos.abs()))
                    .div_euclid(1 << 30) as i64
            }
            GradientShape::Radial { circle } => {
                let (hw, hh) = (w / 2, h / 2);
                if circle {
                    fixed::isqrt((hw as u128).pow(2) + (hh as u128).pow(2)) as i64
                } else {
                    // The farthest-corner ellipse keeps the box aspect: rx = hw * sqrt(2).
                    fixed::isqrt(2 * (hw as u128).pow(2)) as i64
                }
            }
            GradientShape::Conic { .. } => i64::from(ONE),
        }
    }

    /// Stop positions as Q16.16 fractions after CSS fix-up (first 0, last 1, monotonic,
    /// unpositioned runs evenly spaced).
    fn fixed_stops(&self, line: i64) -> Vec<(Rgba8, i64)> {
        let count = self.stops.len();
        let mut positions: Vec<Option<i64>> = self
            .stops
            .iter()
            .map(|(_, position)| {
                position.map(|position| match position {
                    StopPosition::Fraction(value) => i64::from(value),
                    StopPosition::Px(px) => {
                        if line <= 0 {
                            0
                        } else {
                            fixed::div_round_half_even(i128::from(px) << 16, i128::from(line))
                                as i64
                        }
                    }
                })
            })
            .collect();
        if let Some(first) = positions.first_mut()
            && first.is_none()
        {
            *first = Some(0);
        }
        if let Some(last) = positions.last_mut()
            && last.is_none()
        {
            *last = Some(i64::from(ONE));
        }
        let mut highest = i64::MIN;
        for position in positions.iter_mut().flatten() {
            highest = highest.max(*position);
            *position = highest;
        }
        let mut index = 0;
        while index < count {
            if positions[index].is_some() {
                index += 1;
                continue;
            }
            let start = index - 1;
            let mut end = index;
            while positions[end].is_none() {
                end += 1;
            }
            let (from, to) = (positions[start].unwrap_or(0), positions[end].unwrap_or(0));
            let span = (end - start) as i64;
            for (offset, slot) in positions[start + 1..end].iter_mut().enumerate() {
                let step = offset as i64 + 1;
                *slot = Some(
                    from + fixed::div_round_half_even(
                        i128::from(to - from) * i128::from(step),
                        i128::from(span),
                    ) as i64,
                );
            }
            index = end;
        }
        self.stops
            .iter()
            .zip(positions)
            .map(|((rgba, _), position)| (*rgba, position.unwrap_or(0)))
            .collect()
    }

    fn color_at(stops: &[(Rgba8, i64)], t: i64) -> Rgba8 {
        let Some(&(first, first_at)) = stops.first() else {
            return [0, 0, 0, 0];
        };
        if t <= first_at {
            return first;
        }
        for pair in stops.windows(2) {
            let ((a, at_a), (b, at_b)) = (pair[0], pair[1]);
            if t < at_b {
                if at_b <= at_a {
                    return b;
                }
                let weight =
                    fixed::div_round_half_even(i128::from(t - at_a) << 16, i128::from(at_b - at_a));
                return color::mix(MixSpace::Srgb, a, b, weight as i32);
            }
        }
        stops.last().map_or(first, |(rgba, _)| *rgba)
    }

    /// The gradient parameter `t` (Q16.16) at `(x, y)` Q16.16 pixels inside a `w` x `h` box.
    fn parameter(&self, x: i64, y: i64, w: i64, h: i64, line: i64) -> i64 {
        let (dx, dy) = (2 * x - w, 2 * y - h); // Twice the offset from the centre.
        match self.shape {
            GradientShape::Linear { angle } => {
                let (sin, cos) = color::sin_cos_degrees_q30(i64::from(angle));
                let projection2 = (i128::from(dx) * i128::from(sin)
                    - i128::from(dy) * i128::from(cos))
                .div_euclid(1 << 30);
                if line <= 0 {
                    return i64::from(ONE / 2);
                }
                fixed::div_round_half_even(projection2 << 15, i128::from(line)) as i64
                    + i64::from(ONE / 2)
            }
            GradientShape::Radial { circle } => {
                let (hw, hh) = (w / 2, h / 2);
                if circle {
                    if line <= 0 {
                        return 0;
                    }
                    let distance2 =
                        fixed::isqrt((dx.unsigned_abs() as u128).pow(2) + (dy.unsigned_abs() as u128).pow(2));
                    fixed::div_round_half_even((distance2 as i128) << 15, i128::from(line)) as i64
                } else {
                    if hw <= 0 || hh <= 0 {
                        return 0;
                    }
                    // t^2 = (dx/2)^2 / (2 hw^2) + (dy/2)^2 / (2 hh^2), in Q32.
                    let term = |d: i64, half: i64| {
                        fixed::div_round_half_even(
                            i128::from(d) * i128::from(d) << 32,
                            8 * i128::from(half) * i128::from(half),
                        )
                    };
                    fixed::isqrt((term(dx, hw) + term(dy, hh)).max(0) as u128) as i64
                }
            }
            GradientShape::Conic { from } => {
                let theta = color::atan2_degrees(dx, -dy);
                let turn = 360 * i64::from(ONE);
                let relative = (theta - i64::from(from)).rem_euclid(turn);
                fixed::div_round_half_even(i128::from(relative) << 16, i128::from(turn)) as i64
            }
        }
    }

    /// Samples the gradient at `(x, y)` Q16.16 pixels from the top-left of a box of `w` x `h`
    /// Q16.16 pixels.
    #[must_use]
    pub fn sample(&self, x: i32, y: i32, w: i32, h: i32) -> Rgba8 {
        let (w, h) = (i64::from(w), i64::from(h));
        let line = self.line_length(w, h);
        let stops = self.fixed_stops(line);
        Self::color_at(&stops, self.parameter(i64::from(x), i64::from(y), w, h, line))
    }

    /// Renders the gradient at the centres of `columns` x `rows` cells of `cell_w` x `cell_h`
    /// Q16.16 pixels, row-major.
    #[must_use]
    pub fn render(&self, columns: u32, rows: u32, cell_w: i32, cell_h: i32) -> Vec<Rgba8> {
        let w = i64::from(columns) * i64::from(cell_w);
        let h = i64::from(rows) * i64::from(cell_h);
        let line = self.line_length(w, h);
        let stops = self.fixed_stops(line);
        let mut out = Vec::with_capacity(columns as usize * rows as usize);
        for row in 0..i64::from(rows) {
            let y = row * i64::from(cell_h) + i64::from(cell_h) / 2;
            for column in 0..i64::from(columns) {
                let x = column * i64::from(cell_w) + i64::from(cell_w) / 2;
                out.push(Self::color_at(&stops, self.parameter(x, y, w, h, line)));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: Rgba8 = [255, 0, 0, 255];
    const BLUE: Rgba8 = [0, 0, 255, 255];

    fn two(shape: GradientShape) -> Gradient {
        Gradient {
            shape,
            stops: vec![(RED, None), (BLUE, None)],
        }
    }

    #[test]
    fn linear_gradients_follow_the_css_line() {
        let down = two(GradientShape::Linear { angle: 180 * ONE });
        let (w, h) = (100 * ONE, 50 * ONE);
        assert_eq!(down.sample(0, 0, w, h), RED);
        assert_eq!(down.sample(0, h, w, h), BLUE);
        assert_eq!(down.sample(10 * ONE, h / 2, w, h), [128, 0, 128, 255]);
        let right = two(GradientShape::Linear { angle: 90 * ONE });
        assert_eq!(right.sample(w / 4, 0, w, h), [191, 0, 64, 255]);
        let cells = right.render(4, 1, ONE, ONE);
        assert_eq!(cells[0], [223, 0, 32, 255]);
        assert_eq!(cells[3], [32, 0, 223, 255]);
    }

    #[test]
    fn stops_are_fixed_up_like_css() {
        let gradient = Gradient {
            shape: GradientShape::Linear { angle: 90 * ONE },
            stops: vec![
                (RED, Some(StopPosition::Fraction(ONE / 4))),
                ([0, 255, 0, 255], None),
                (BLUE, Some(StopPosition::Fraction(ONE / 8))),
            ],
        };
        let stops = gradient.fixed_stops(100 * i64::from(ONE));
        assert_eq!(
            stops.iter().map(|(_, at)| *at).collect::<Vec<_>>(),
            vec![16_384, 16_384, 16_384]
        );
        assert_eq!(gradient.sample(10 * ONE, 0, 100 * ONE, ONE), RED);
        assert_eq!(gradient.sample(90 * ONE, 0, 100 * ONE, ONE), BLUE);
        let px = Gradient {
            shape: GradientShape::Linear { angle: 90 * ONE },
            stops: vec![(RED, Some(StopPosition::Px(25 * ONE))), (BLUE, None)],
        };
        assert_eq!(px.sample(20 * ONE, 0, 100 * ONE, ONE), RED);
    }

    #[test]
    fn radial_and_conic_gradients_are_centred() {
        let (w, h) = (100 * ONE, 100 * ONE);
        let circle = two(GradientShape::Radial { circle: true });
        assert_eq!(circle.sample(w / 2, h / 2, w, h), RED);
        assert_eq!(circle.sample(0, 0, w, h), BLUE);
        let ellipse = two(GradientShape::Radial { circle: false });
        assert_eq!(ellipse.sample(w, h, w, h), BLUE);
        assert_eq!(ellipse.sample(w / 2, h / 2, w, h), RED);
        let conic = two(GradientShape::Conic { from: 0 });
        assert_eq!(conic.sample(w / 2, 0, w, h), RED);
        assert_eq!(conic.sample(w / 2, h, w, h), [128, 0, 128, 255]);
        let transparent = Gradient {
            shape: GradientShape::Linear { angle: 90 * ONE },
            stops: vec![(RED, None), ([0, 0, 255, 0], None)],
        };
        // Premultiplied interpolation keeps the hue while fading.
        assert_eq!(transparent.sample(50 * ONE, 0, 100 * ONE, ONE), [255, 0, 0, 128]);
    }
}
