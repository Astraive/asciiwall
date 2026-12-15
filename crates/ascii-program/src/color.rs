//! CSS colour science shared by the compiler and the engine (SDK-003).
//!
//! Every colour the style system produces is sRGBA8, the cell colour model. The CSS
//! `hsl()`/`hwb()` constructors, OKLab/OKLCh and `color-mix()` run on integers only and reuse
//! the IR version 1 math library: the pinned sRGB transfer table and Ottosson's OKLab matrices
//! of [`crate::tables`] through the same conversions as the VM's `color.mixOklab`
//! ([`crate::intrinsics`]), and the pinned sine and arctangent tables of [`crate::fixed`] for
//! hue angles. Those tables are covered by [`crate::fixed::TABLES_FINGERPRINT`]. The compiler
//! folds constant colours with exactly these functions and the style evaluator mixes runtime
//! colours with them, so a colour folded at compile time equals the same colour computed at
//! runtime on every machine.
//!
//! Unit components, linear light and OKLab are Q8.24 (`1 << 24` is 1.0), matching the
//! intrinsics; trigonometry is Q2.30; angles are Q16.16 degrees at the API.

use crate::fixed::{self, ONE, PI_Q30, div_round as rhe};
use crate::intrinsics;
use crate::tables::SRGB_TO_LINEAR_Q24;

/// An sRGBA8 colour: red, green, blue, alpha.
pub type Rgba8 = [u8; 4];

/// Fractional bits of [`UNIT`].
pub const UNIT_BITS: u32 = 24;

/// Q8.24 one: the precision of linear light, OKLab components and unit fractions.
pub const UNIT: i64 = 1 << UNIT_BITS;

// --- unit fractions ---------------------------------------------------------------------------

/// An 8-bit channel as a Q8.24 unit fraction.
#[must_use]
pub fn u8_to_unit(channel: u8) -> i64 {
    rhe(i128::from(channel) * i128::from(UNIT), 255) as i64
}

/// A Q8.24 unit fraction as an 8-bit channel, clamped to `0..=255` and rounded half to even.
#[must_use]
pub fn unit_to_u8(unit: i64) -> u8 {
    let scaled = rhe(i128::from(unit) * 255, i128::from(UNIT));
    scaled.clamp(0, 255) as u8
}

/// The linear light of an 8-bit sRGB channel, Q8.24 (the pinned IEC 61966-2-1 table).
#[must_use]
pub fn srgb8_to_linear(channel: u8) -> i64 {
    i64::from(SRGB_TO_LINEAR_Q24[usize::from(channel)])
}

/// The nearest 8-bit sRGB channel of a Q8.24 linear value (clamped to the gamut; ties to even).
#[must_use]
pub fn linear_to_srgb8(linear: i64) -> u8 {
    intrinsics::encode_linear(linear)
}

// --- angles -----------------------------------------------------------------------------------

const TURN_DEG_Q16: i64 = 360 * ONE as i64;

/// Normalizes Q16.16 degrees into `0..360`.
#[must_use]
pub fn normalize_degrees(degrees: i64) -> i64 {
    degrees.rem_euclid(TURN_DEG_Q16)
}

/// Q16.16 degrees as a binary angle (one turn is `2^32`), rounded half to even.
fn degrees_to_binary(degrees_q16: i64) -> u32 {
    let normalized = normalize_degrees(degrees_q16);
    (rhe(i128::from(normalized) << 16, 360) as u64 & 0xffff_ffff) as u32
}

/// Sine and cosine of Q16.16 degrees, Q2.30 (the pinned quarter-wave table).
#[must_use]
pub fn sin_cos_degrees_q30(degrees_q16: i64) -> (i64, i64) {
    fixed::sin_cos_turn_q30(degrees_to_binary(degrees_q16))
}

/// Sine and cosine of Q16.16 degrees, Q16.16 (rounded half to even).
#[must_use]
pub fn sin_cos_degrees(degrees_q16: i32) -> (i32, i32) {
    let (sin, cos) = sin_cos_degrees_q30(i64::from(degrees_q16));
    (
        fixed::round_shift(sin, 14) as i32,
        fixed::round_shift(cos, 14) as i32,
    )
}

/// `atan2(y, x)` in Q16.16 degrees within `0..360` (0 for the origin), from the pinned
/// arctangent table.
#[must_use]
pub fn atan2_degrees(y: i64, x: i64) -> i64 {
    let radians_q30 = fixed::atan2_q30(y, x);
    normalize_degrees(rhe(i128::from(radians_q30) * (180 << 16), i128::from(PI_Q30)) as i64)
}

// --- OKLab ------------------------------------------------------------------------------------

/// An OKLab colour, Q8.24 (`l` in `0..=1`, `a` and `b` roughly `-0.4..=0.4`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Oklab {
    pub l: i64,
    pub a: i64,
    pub b: i64,
}

/// An OKLCh colour: Q8.24 lightness and chroma, Q16.16 hue degrees in `0..360`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Oklch {
    pub l: i64,
    pub c: i64,
    pub h: i64,
}

/// OKLab of an sRGBA8 colour (alpha ignored), exactly as the VM's `color.mixOklab` sees it.
#[must_use]
pub fn srgb8_to_oklab(color: Rgba8) -> Oklab {
    let [l, a, b] = intrinsics::to_oklab(color);
    Oklab { l, a, b }
}

/// The sRGBA8 colour of an OKLab colour, gamut-clipped per channel, with `alpha`.
#[must_use]
pub fn oklab_to_srgb8(lab: Oklab, alpha: u8) -> Rgba8 {
    let [r, g, b] = intrinsics::from_oklab([lab.l, lab.a, lab.b]);
    [r, g, b, alpha]
}

/// OKLCh of an OKLab colour.
#[must_use]
pub fn oklab_to_oklch(lab: Oklab) -> Oklch {
    let squared = (i128::from(lab.a) * i128::from(lab.a) + i128::from(lab.b) * i128::from(lab.b))
        .unsigned_abs();
    let root = squared.isqrt();
    // Round to nearest: (r + 1/2)^2 = r^2 + r + 1/4, and ties are impossible.
    let c = if squared - root * root > root {
        root + 1
    } else {
        root
    } as i64;
    Oklch {
        l: lab.l,
        c,
        h: atan2_degrees(lab.b, lab.a),
    }
}

/// OKLab of an OKLCh colour.
#[must_use]
pub fn oklch_to_oklab(lch: Oklch) -> Oklab {
    let (sin, cos) = sin_cos_degrees_q30(lch.h);
    Oklab {
        l: lch.l,
        a: rhe(i128::from(lch.c) * i128::from(cos), 1 << 30) as i64,
        b: rhe(i128::from(lch.c) * i128::from(sin), 1 << 30) as i64,
    }
}

// --- CSS constructors -------------------------------------------------------------------------

/// CSS `hsl()`: hue in Q16.16 degrees, saturation and lightness as Q8.24 unit fractions.
#[must_use]
pub fn hsl_to_srgb8(hue_q16: i64, saturation: i64, lightness: i64, alpha: u8) -> Rgba8 {
    let [r, g, b] = hsl_units(hue_q16, saturation, lightness);
    [unit_to_u8(r), unit_to_u8(g), unit_to_u8(b), alpha]
}

fn hsl_units(hue_q16: i64, saturation: i64, lightness: i64) -> [i64; 3] {
    let s = saturation.clamp(0, UNIT);
    let l = lightness.clamp(0, UNIT);
    let chroma = rhe(
        i128::from(s) * i128::from(l.min(UNIT - l)),
        i128::from(UNIT),
    ) as i64;
    // h / 30 in Q8.24.
    let h30 = rhe(i128::from(normalize_degrees(hue_q16)) << 8, 30) as i64;
    let channel = |n: i64| {
        let k = (n * UNIT + h30).rem_euclid(12 * UNIT);
        let t = (k - 3 * UNIT).min(9 * UNIT - k).clamp(-UNIT, UNIT);
        l - rhe(i128::from(chroma) * i128::from(t), i128::from(UNIT)) as i64
    };
    [channel(0), channel(8), channel(4)]
}

/// CSS `hwb()`: hue in Q16.16 degrees, whiteness and blackness as Q8.24 unit fractions.
#[must_use]
pub fn hwb_to_srgb8(hue_q16: i64, whiteness: i64, blackness: i64, alpha: u8) -> Rgba8 {
    let w = whiteness.clamp(0, UNIT);
    let k = blackness.clamp(0, UNIT);
    if w + k >= UNIT {
        let gray = unit_to_u8(rhe(i128::from(w) * i128::from(UNIT), i128::from(w + k)) as i64);
        return [gray, gray, gray, alpha];
    }
    let pure = hsl_units(hue_q16, UNIT, UNIT / 2);
    let scale = UNIT - w - k;
    let channel =
        |c: i64| unit_to_u8(rhe(i128::from(c) * i128::from(scale), i128::from(UNIT)) as i64 + w);
    [channel(pure[0]), channel(pure[1]), channel(pure[2]), alpha]
}

// --- color-mix() ------------------------------------------------------------------------------

/// Interpolation space of `color-mix()`.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum MixSpace {
    Srgb,
    Oklab,
    Oklch,
}

/// Chroma below which an OKLCh hue is powerless (achromatic), Q8.24 (about 0.00024).
pub const ACHROMATIC_CHROMA: i64 = 1 << 12;

/// CSS `color-mix(in <space>, a, b)` with `weight` (Q16.16, clamped to `0..=1`) the share of
/// `b`. Components are mixed premultiplied by alpha (hue is not premultiplied), OKLCh hues take
/// the shorter arc and a powerless hue takes the other colour's hue. The result is clipped to
/// the sRGB gamut per channel.
#[must_use]
pub fn mix(space: MixSpace, a: Rgba8, b: Rgba8, weight: i32) -> Rgba8 {
    let t = i128::from(weight.clamp(0, ONE));
    let s = i128::from(ONE) - t;
    let alpha_a = i128::from(u8_to_unit(a[3]));
    let alpha_b = i128::from(u8_to_unit(b[3]));
    // Q40: Q8.24 alpha times Q16.16 weight.
    let alpha_sum = alpha_a * s + alpha_b * t;
    if alpha_sum == 0 {
        return [0, 0, 0, 0];
    }
    let alpha = rhe(alpha_sum * 255, 1i128 << 40).clamp(0, 255) as u8;
    // A premultiplied component mix, divided back by the mixed alpha: Q8.24 result.
    let premix = |ca: i64, cb: i64| -> i64 {
        rhe(
            i128::from(ca) * alpha_a * s + i128::from(cb) * alpha_b * t,
            alpha_sum,
        ) as i64
    };
    match space {
        MixSpace::Srgb => {
            let channel = |i: usize| unit_to_u8(premix(u8_to_unit(a[i]), u8_to_unit(b[i])));
            [channel(0), channel(1), channel(2), alpha]
        }
        MixSpace::Oklab => {
            let (la, lb) = (srgb8_to_oklab(a), srgb8_to_oklab(b));
            let lab = Oklab {
                l: premix(la.l, lb.l),
                a: premix(la.a, lb.a),
                b: premix(la.b, lb.b),
            };
            oklab_to_srgb8(lab, alpha)
        }
        MixSpace::Oklch => {
            let ca = oklab_to_oklch(srgb8_to_oklab(a));
            let cb = oklab_to_oklch(srgb8_to_oklab(b));
            let (ha, hb) = match (ca.c < ACHROMATIC_CHROMA, cb.c < ACHROMATIC_CHROMA) {
                (true, true) => (0, 0),
                (true, false) => (cb.h, cb.h),
                (false, true) => (ca.h, ca.h),
                (false, false) => (ca.h, cb.h),
            };
            let mut delta = hb - ha;
            if delta > TURN_DEG_Q16 / 2 {
                delta -= TURN_DEG_Q16;
            } else if delta < -TURN_DEG_Q16 / 2 {
                delta += TURN_DEG_Q16;
            }
            let hue = normalize_degrees(ha + rhe(i128::from(delta) * t, i128::from(ONE)) as i64);
            let lch = Oklch {
                l: premix(ca.l, cb.l),
                c: premix(ca.c, cb.c),
                h: hue,
            };
            oklab_to_srgb8(oklch_to_oklab(lch), alpha)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit_f64(value: i64) -> f64 {
        value as f64 / UNIT as f64
    }

    #[test]
    fn srgb_conversions_round_trip_through_the_shared_table() {
        for index in 0..=255_u8 {
            assert_eq!(linear_to_srgb8(srgb8_to_linear(index)), index);
            assert_eq!(unit_to_u8(u8_to_unit(index)), index);
        }
        assert_eq!(linear_to_srgb8(-5), 0);
        assert_eq!(linear_to_srgb8(UNIT * 2), 255);
        assert_eq!(srgb8_to_linear(255), UNIT);
    }

    #[test]
    fn degree_angles_use_the_pinned_tables_accurately() {
        for step in 0..720 {
            let degrees = step * (ONE as i64) / 2 - 90 * ONE as i64;
            let (sin, cos) = sin_cos_degrees_q30(degrees);
            let radians = (degrees as f64 / f64::from(ONE)).to_radians();
            // Linear interpolation in a 257-entry quarter wave: within 5e-6.
            assert!(
                (sin as f64 / f64::from(1 << 30) - radians.sin()).abs() < 5e-6,
                "{step}"
            );
            assert!(
                (cos as f64 / f64::from(1 << 30) - radians.cos()).abs() < 5e-6,
                "{step}"
            );
            let back = atan2_degrees(sin, cos);
            let expected = normalize_degrees(degrees);
            let diff = (back - expected)
                .abs()
                .min(TURN_DEG_Q16 - (back - expected).abs());
            // Within 0.001 degrees.
            assert!(diff <= 66, "{step}: {back} vs {expected}");
        }
        assert_eq!(atan2_degrees(0, 0), 0);
        assert_eq!(atan2_degrees(0, 5), 0);
        assert_eq!(atan2_degrees(7, 0), 90 * i64::from(ONE));
        assert_eq!(atan2_degrees(0, -3), 180 * i64::from(ONE));
        assert_eq!(atan2_degrees(-7, 0), 270 * i64::from(ONE));
        assert_eq!(sin_cos_degrees(90 * ONE), (ONE, 0));
        assert_eq!(sin_cos_degrees(180 * ONE), (0, -ONE));
    }

    #[test]
    fn oklab_matches_the_reference_and_round_trips_srgb() {
        let white = srgb8_to_oklab([255, 255, 255, 255]);
        assert!((unit_f64(white.l) - 1.0).abs() < 1e-5);
        assert!(unit_f64(white.a).abs() < 1e-5 && unit_f64(white.b).abs() < 1e-5);
        let red = srgb8_to_oklab([255, 0, 0, 255]);
        assert!((unit_f64(red.l) - 0.627_955).abs() < 1e-4);
        assert!((unit_f64(red.a) - 0.224_863).abs() < 1e-4);
        assert!((unit_f64(red.b) - 0.125_846).abs() < 1e-4);
        let red_lch = oklab_to_oklch(red);
        assert!((red_lch.h as f64 / f64::from(ONE) - 29.2339).abs() < 1e-2);
        for r in (0..=255).step_by(15) {
            for g in (0..=255).step_by(15) {
                for b in (0..=255).step_by(15) {
                    let color = [r as u8, g as u8, b as u8, 255];
                    let lab = srgb8_to_oklab(color);
                    assert_eq!(oklab_to_srgb8(lab, 255), color, "{color:?}");
                    let lch = oklab_to_oklch(lab);
                    assert_eq!(oklab_to_srgb8(oklch_to_oklab(lch), 255), color, "{color:?}");
                }
            }
        }
        // The same conversion as the VM's `color.mixOklab`.
        let mixed = crate::intrinsics::mix_oklab(0xff00_00ff, 0x0000_ffff, ONE / 2);
        let blue_lab = srgb8_to_oklab([0, 0, 255, 255]);
        let half =
            |from: i64, to: i64| from + fixed::round_shift((to - from) * i64::from(ONE / 2), 16);
        let lab_mid = Oklab {
            l: half(red.l, blue_lab.l),
            a: half(red.a, blue_lab.a),
            b: half(red.b, blue_lab.b),
        };
        let ours = oklab_to_srgb8(lab_mid, 255);
        assert_eq!(crate::intrinsics::pack(ours), mixed);
    }

    #[test]
    fn css_constructors_match_the_specification() {
        let deg = |d: i64| d * i64::from(ONE);
        assert_eq!(
            hsl_to_srgb8(deg(120), UNIT, UNIT / 2, 255),
            [0, 255, 0, 255]
        );
        assert_eq!(hsl_to_srgb8(deg(0), UNIT, UNIT / 4, 255), [128, 0, 0, 255]);
        assert_eq!(hsl_to_srgb8(deg(-120), UNIT, UNIT / 2, 9), [0, 0, 255, 9]);
        assert_eq!(
            hsl_to_srgb8(deg(210), 0, UNIT / 2, 255),
            [128, 128, 128, 255]
        );
        assert_eq!(hwb_to_srgb8(deg(0), 0, 0, 255), [255, 0, 0, 255]);
        assert_eq!(hwb_to_srgb8(deg(0), UNIT, UNIT, 255), [128, 128, 128, 255]);
        assert_eq!(
            hwb_to_srgb8(deg(240), UNIT / 5, UNIT / 5, 255),
            [51, 51, 204, 255]
        );
    }

    #[test]
    fn color_mix_premultiplies_and_takes_the_shorter_hue_arc() {
        let red = [255, 0, 0, 255];
        let blue = [0, 0, 255, 255];
        assert_eq!(mix(MixSpace::Srgb, red, blue, ONE / 2), [128, 0, 128, 255]);
        assert_eq!(mix(MixSpace::Srgb, red, blue, 0), red);
        assert_eq!(mix(MixSpace::Srgb, red, blue, ONE), blue);
        assert_eq!(mix(MixSpace::Oklab, red, blue, 0), red);
        assert_eq!(mix(MixSpace::Oklch, red, blue, ONE), blue);
        // Premultiplied: a transparent operand contributes no colour.
        assert_eq!(
            mix(MixSpace::Srgb, [0, 0, 0, 0], blue, ONE / 2),
            [0, 0, 255, 128]
        );
        assert_eq!(
            mix(MixSpace::Srgb, [0, 0, 0, 0], [9, 9, 9, 0], ONE / 2),
            [0, 0, 0, 0]
        );
        // White is achromatic: its hue is powerless, so the mix keeps red's hue.
        let pink = mix(MixSpace::Oklch, red, [255, 255, 255, 255], ONE / 2);
        let pink_lch = oklab_to_oklch(srgb8_to_oklab(pink));
        let red_lch = oklab_to_oklch(srgb8_to_oklab(red));
        // Within 2 degrees: the 8-bit result and the per-channel gamut clip move the hue slightly.
        assert!(
            (pink_lch.h - red_lch.h).abs() < 2 * i64::from(ONE),
            "{pink:?}"
        );
        // Red (29 deg) to blue (264 deg) goes the short way through magenta, not green.
        let mid = mix(MixSpace::Oklch, red, blue, ONE / 2);
        assert!(mid[0] > mid[1] && mid[2] > mid[1], "{mid:?}");
    }
}
