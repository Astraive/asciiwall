//! Fixed-point colour science shared by the compiler and the engine (SDK-003).
//!
//! Every colour the style system produces is sRGBA8, the cell colour model. Conversions to and
//! from linear light, OKLab and OKLCh, the CSS `hsl()`/`hwb()` constructors and `color-mix()`
//! run on integers only: a pinned sRGB transfer table, pinned OKLab matrices, an exact integer
//! cube root and a pinned CORDIC table for hue angles. The compiler folds constant colours with
//! exactly these functions and the style evaluator mixes runtime colours with them, so a colour
//! folded at compile time equals the same colour computed at runtime on every machine.
//!
//! Internal precision is Q20 (`1 << 20` is 1.0) for unit components and lightness, Q30 for
//! matrix coefficients and CORDIC results, and Q16.16 degrees at the API.

use crate::fixed::{ONE, div_round_half_even as rhe};

/// An sRGBA8 colour: red, green, blue, alpha.
pub type Rgba8 = [u8; 4];

/// Q20 one: the precision of linear light, OKLab components and unit fractions.
pub const UNIT: i64 = 1 << 20;

/// Pinned sRGB transfer table: the linear light of each 8-bit sRGB value in Q20, rounded half
/// to even from the exact IEC 61966-2-1 curve.
pub const SRGB_TO_LINEAR: [u32; 256] = [
    0, 318, 637, 955, 1273, 1591, 1910, 2228, 2546, 2864, 3183, 3509, 3855, 4220, 4605, 5009, 5433,
    5878, 6343, 6828, 7335, 7863, 8413, 8984, 9578, 10193, 10832, 11492, 12176, 12883, 13614,
    14368, 15145, 15947, 16773, 17624, 18499, 19399, 20324, 21274, 22250, 23251, 24278, 25331,
    26410, 27516, 28648, 29807, 30993, 32205, 33445, 34713, 36008, 37331, 38681, 40060, 41467,
    42903, 44367, 45860, 47381, 48932, 50512, 52121, 53760, 55428, 57127, 58855, 60613, 62402,
    64221, 66071, 67951, 69862, 71805, 73778, 75783, 77819, 79886, 81985, 84117, 86280, 88475,
    90702, 92962, 95254, 97579, 99937, 102328, 104751, 107208, 109698, 112222, 114779, 117370,
    119994, 122653, 125345, 128072, 130833, 133628, 136458, 139323, 142222, 145156, 148125, 151130,
    154169, 157244, 160355, 163501, 166683, 169900, 173154, 176443, 179769, 183131, 186530, 189964,
    193436, 196944, 200489, 204072, 207691, 211347, 215041, 218772, 222540, 226346, 230190, 234071,
    237991, 241948, 245944, 249978, 254050, 258161, 262310, 266498, 270724, 274990, 279294, 283637,
    288020, 292442, 296903, 301404, 305944, 310523, 315143, 319802, 324502, 329241, 334021, 338840,
    343700, 348601, 353542, 358523, 363546, 368609, 373713, 378858, 384044, 389271, 394539, 399849,
    405201, 410594, 416028, 421504, 427022, 432582, 438184, 443828, 449515, 455243, 461014, 466827,
    472683, 478582, 484523, 490507, 496534, 502604, 508717, 514873, 521072, 527315, 533601, 539930,
    546303, 552720, 559181, 565685, 572234, 578826, 585462, 592143, 598868, 605637, 612451, 619309,
    626211, 633159, 640151, 647188, 654270, 661397, 668569, 675786, 683048, 690356, 697709, 705108,
    712552, 720042, 727577, 735159, 742786, 750459, 758178, 765944, 773755, 781613, 789517, 797468,
    805465, 813509, 821599, 829736, 837920, 846151, 854429, 862753, 871125, 879545, 888011, 896525,
    905086, 913695, 922351, 931055, 939807, 948606, 957453, 966349, 975292, 984283, 993323,
    1002411, 1011547, 1020731, 1029964, 1039246, 1048576,
];

/// Pinned CORDIC table: `atan(2^-i)` as a binary angle (`2^32` is one full turn).
pub const CORDIC_ATAN: [i64; 31] = [
    536_870_912,
    316_933_406,
    167_458_907,
    85_004_756,
    42_667_331,
    21_354_465,
    10_679_838,
    5_340_245,
    2_670_163,
    1_335_087,
    667_544,
    333_772,
    166_886,
    83_443,
    41_722,
    20_861,
    10_430,
    5_215,
    2_608,
    1_304,
    652,
    326,
    163,
    81,
    41,
    20,
    10,
    5,
    3,
    1,
    1,
];

/// CORDIC gain correction for 31 iterations, Q30.
pub const CORDIC_GAIN_Q30: i64 = 652_032_874;

/// Pinned OKLab matrices (Björn Ottosson's sRGB-derived coefficients), Q30.
pub const LMS_FROM_LINEAR: [[i64; 3]; 3] = [
    [442_619_434, 575_882_676, 55_239_714],
    [227_529_649, 730_895_571, 115_316_604],
    [94_814_047, 302_493_299, 676_434_479],
];
/// OKLab from cube-rooted LMS, Q30.
pub const LAB_FROM_LMS: [[i64; 3]; 3] = [
    [225_973_536, 852_140_608, -4_372_327],
    [2_123_859_712, -2_607_681_024, 483_821_312],
    [27_814_248, 840_494_784, -868_308_992],
];
/// Cube-rooted LMS from OKLab, Q30.
pub const LMS_FROM_LAB: [[i64; 3]; 3] = [
    [1_073_741_824, 425_564_448, 231_717_520],
    [1_073_741_824, -113_345_632, -68_562_896],
    [1_073_741_824, -96_082_904, -1_386_722_048],
];
/// Linear sRGB from LMS, Q30.
pub const LINEAR_FROM_LMS: [[i64; 3]; 3] = [
    [4_377_368_028, -3_551_628_277, 248_002_073],
    [-1_361_974_937, 2_802_205_672, -366_488_911],
    [-4_505_513, -755_289_986, 1_833_537_324],
];

/// FNV-1a fingerprint of every pinned colour table. It is part of IR version 1: a table change
/// changes this value and needs a new IR version.
#[must_use]
pub fn table_fingerprint() -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut feed = |value: i64| {
        for byte in value.to_le_bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    SRGB_TO_LINEAR.iter().for_each(|v| feed(i64::from(*v)));
    CORDIC_ATAN.iter().for_each(|v| feed(*v));
    feed(CORDIC_GAIN_Q30);
    for matrix in [LMS_FROM_LINEAR, LAB_FROM_LMS, LMS_FROM_LAB, LINEAR_FROM_LMS] {
        matrix.iter().flatten().for_each(|v| feed(*v));
    }
    hash
}

// --- unit fractions ---------------------------------------------------------------------------

/// An 8-bit channel as a Q20 unit fraction.
#[must_use]
pub fn u8_to_unit(channel: u8) -> i64 {
    rhe(i128::from(channel) * i128::from(UNIT), 255) as i64
}

/// A Q20 unit fraction as an 8-bit channel, clamped to `0..=255` and rounded half to even.
#[must_use]
pub fn unit_to_u8(unit: i64) -> u8 {
    let scaled = rhe(i128::from(unit) * 255, i128::from(UNIT));
    scaled.clamp(0, 255) as u8
}

/// The linear light of an 8-bit sRGB channel, Q20.
#[must_use]
pub fn srgb8_to_linear(channel: u8) -> i64 {
    i64::from(SRGB_TO_LINEAR[usize::from(channel)])
}

/// The nearest 8-bit sRGB channel of a Q20 linear value (clamped to the gamut; ties to even).
#[must_use]
pub fn linear_to_srgb8(linear: i64) -> u8 {
    if linear <= 0 {
        return 0;
    }
    if linear >= UNIT {
        return 255;
    }
    // Largest index whose table value is <= linear (the table is strictly increasing).
    let (mut low, mut high) = (0usize, 255usize);
    while low < high {
        let middle = (low + high).div_ceil(2);
        if i64::from(SRGB_TO_LINEAR[middle]) <= linear {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    let below = i64::from(SRGB_TO_LINEAR[low]);
    let above = i64::from(SRGB_TO_LINEAR[low + 1]);
    let twice = 2 * linear;
    if twice > below + above || (twice == below + above && low % 2 == 1) {
        (low + 1) as u8
    } else {
        low as u8
    }
}

// --- angles -----------------------------------------------------------------------------------

const TURN_DEG_Q16: i64 = 360 * ONE as i64;

/// Normalizes Q16.16 degrees into `0..360`.
#[must_use]
pub fn normalize_degrees(degrees: i64) -> i64 {
    degrees.rem_euclid(TURN_DEG_Q16)
}

fn degrees_to_binary(degrees_q16: i64) -> u32 {
    let normalized = normalize_degrees(degrees_q16);
    (rhe(i128::from(normalized) << 16, 360) as u64 & 0xffff_ffff) as u32
}

fn binary_to_degrees(angle: u32) -> i64 {
    normalize_degrees(rhe(i128::from(angle) * 360, 1 << 16) as i64)
}

/// Sine and cosine of a binary angle, Q30.
fn sin_cos_binary(angle: u32) -> (i64, i64) {
    const QUARTER: i64 = 1 << 30;
    const HALF: i64 = 1 << 31;
    let mut z = i64::from(angle as i32);
    let mut flip = false;
    if z > QUARTER {
        z -= HALF;
        flip = true;
    } else if z < -QUARTER {
        z += HALF;
        flip = true;
    }
    let (mut x, mut y) = (CORDIC_GAIN_Q30, 0i64);
    for (shift, step) in CORDIC_ATAN.iter().enumerate() {
        let (dx, dy) = (y >> shift, x >> shift);
        if z >= 0 {
            x -= dx;
            y += dy;
            z -= step;
        } else {
            x += dx;
            y -= dy;
            z += step;
        }
    }
    if flip { (-y, -x) } else { (y, x) }
}

/// Sine and cosine of Q16.16 degrees, Q30.
#[must_use]
pub fn sin_cos_degrees_q30(degrees_q16: i64) -> (i64, i64) {
    sin_cos_binary(degrees_to_binary(degrees_q16))
}

/// Sine and cosine of Q16.16 degrees, Q16.16 (rounded half to even).
#[must_use]
pub fn sin_cos_degrees(degrees_q16: i32) -> (i32, i32) {
    let (sin, cos) = sin_cos_degrees_q30(i64::from(degrees_q16));
    (
        rhe(i128::from(sin), 1 << 14) as i32,
        rhe(i128::from(cos), 1 << 14) as i32,
    )
}

/// `atan2(y, x)` in Q16.16 degrees within `0..360` (0 for the origin). Exact integer CORDIC.
#[must_use]
pub fn atan2_degrees(y: i64, x: i64) -> i64 {
    if x == 0 && y == 0 {
        return 0;
    }
    let (mut x, mut y) = (i128::from(x), i128::from(y));
    // Scale up for precision; the CORDIC gain (< 1.65) must not overflow.
    let magnitude = x.abs().max(y.abs());
    let shift = (100 - (128 - magnitude.leading_zeros() as i32)).clamp(0, 100) as u32;
    x <<= shift;
    y <<= shift;
    let mut z: i64 = 0;
    if x < 0 {
        x = -x;
        y = -y;
        z = 1 << 31;
    }
    for (index, step) in CORDIC_ATAN.iter().enumerate() {
        let (dx, dy) = (y >> index, x >> index);
        if y > 0 {
            x += dx;
            y -= dy;
            z += step;
        } else {
            x -= dx;
            y += dy;
            z -= step;
        }
    }
    binary_to_degrees((z as u64 & 0xffff_ffff) as u32)
}

// --- OKLab ------------------------------------------------------------------------------------

/// An OKLab colour, Q20 (`l` in `0..=1`, `a` and `b` roughly `-0.4..=0.4`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Oklab {
    pub l: i64,
    pub a: i64,
    pub b: i64,
}

/// An OKLCh colour: Q20 lightness and chroma, Q16.16 hue degrees in `0..360`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Oklch {
    pub l: i64,
    pub c: i64,
    pub h: i64,
}

fn apply(matrix: &[[i64; 3]; 3], v: [i64; 3]) -> [i64; 3] {
    let row = |r: &[i64; 3]| {
        let sum: i128 = r
            .iter()
            .zip(v)
            .map(|(c, x)| i128::from(*c) * i128::from(x))
            .sum();
        rhe(sum, 1 << 30) as i64
    };
    [row(&matrix[0]), row(&matrix[1]), row(&matrix[2])]
}

/// Exact integer cube root of a Q20 value, rounded to nearest (sign preserving).
#[must_use]
pub fn cbrt_unit(value: i64) -> i64 {
    // Inputs are clamped to +/-1024.0 so the search below stays inside u128.
    let value = value.clamp(-(1 << 30), 1 << 30);
    let negative = value < 0;
    let n = u128::from(value.unsigned_abs()) << 40;
    let (mut low, mut high) = (0u128, 1u128 << 24);
    while low < high {
        let middle = (low + high).div_ceil(2);
        if middle * middle * middle <= n {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    let twice = 2 * low + 1;
    let root = if twice * twice * twice <= 8 * n {
        low + 1
    } else {
        low
    };
    let root = root as i64;
    if negative { -root } else { root }
}

fn cube_unit(value: i64) -> i64 {
    // +/-64.0 keeps the cube inside i128; real OKLab components are far smaller.
    let v = i128::from(value.clamp(-(1 << 26), 1 << 26));
    rhe(v * v * v, 1 << 40) as i64
}

/// OKLab of linear sRGB (Q20 channels).
#[must_use]
pub fn linear_to_oklab(linear: [i64; 3]) -> Oklab {
    let lms = apply(&LMS_FROM_LINEAR, linear);
    let roots = [cbrt_unit(lms[0]), cbrt_unit(lms[1]), cbrt_unit(lms[2])];
    let [l, a, b] = apply(&LAB_FROM_LMS, roots);
    Oklab { l, a, b }
}

/// Linear sRGB (Q20 channels, possibly out of gamut) of an OKLab colour.
#[must_use]
pub fn oklab_to_linear(lab: Oklab) -> [i64; 3] {
    let roots = apply(&LMS_FROM_LAB, [lab.l, lab.a, lab.b]);
    let lms = [
        cube_unit(roots[0]),
        cube_unit(roots[1]),
        cube_unit(roots[2]),
    ];
    apply(&LINEAR_FROM_LMS, lms)
}

/// OKLab of an sRGBA8 colour (alpha ignored).
#[must_use]
pub fn srgb8_to_oklab(color: Rgba8) -> Oklab {
    linear_to_oklab([
        srgb8_to_linear(color[0]),
        srgb8_to_linear(color[1]),
        srgb8_to_linear(color[2]),
    ])
}

/// The sRGBA8 colour of an OKLab colour, gamut-clipped per channel, with `alpha`.
#[must_use]
pub fn oklab_to_srgb8(lab: Oklab, alpha: u8) -> Rgba8 {
    let [r, g, b] = oklab_to_linear(lab);
    [
        linear_to_srgb8(r),
        linear_to_srgb8(g),
        linear_to_srgb8(b),
        alpha,
    ]
}

/// OKLCh of an OKLab colour.
#[must_use]
pub fn oklab_to_oklch(lab: Oklab) -> Oklch {
    let chroma_squared =
        i128::from(lab.a) * i128::from(lab.a) + i128::from(lab.b) * i128::from(lab.b);
    let root = crate::fixed::isqrt(chroma_squared.unsigned_abs());
    let c = if (2 * root + 1) * (2 * root + 1) <= 4 * chroma_squared.unsigned_abs() {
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

/// CSS `hsl()`: hue in Q16.16 degrees, saturation and lightness as Q20 unit fractions.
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
    // h / 30 in Q20.
    let h30 = rhe(i128::from(normalize_degrees(hue_q16)) << 4, 30) as i64;
    let channel = |n: i64| {
        let k = (n * UNIT + h30).rem_euclid(12 * UNIT);
        let t = (k - 3 * UNIT).min(9 * UNIT - k).clamp(-UNIT, UNIT);
        l - rhe(i128::from(chroma) * i128::from(t), i128::from(UNIT)) as i64
    };
    [channel(0), channel(8), channel(4)]
}

/// CSS `hwb()`: hue in Q16.16 degrees, whiteness and blackness as Q20 unit fractions.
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

/// Chroma below which an OKLCh hue is powerless (achromatic), Q20.
pub const ACHROMATIC_CHROMA: i64 = 1 << 8;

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
    // Q36: Q20 alpha times Q16 weight.
    let alpha_sum = alpha_a * s + alpha_b * t;
    if alpha_sum == 0 {
        return [0, 0, 0, 0];
    }
    let alpha = rhe(alpha_sum * 255, 1i128 << 36).clamp(0, 255) as u8;
    // A premultiplied component mix, divided back by the mixed alpha: Q20 result.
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
    fn srgb_table_matches_the_transfer_curve_and_round_trips() {
        for (index, value) in SRGB_TO_LINEAR.iter().enumerate() {
            let f = index as f64 / 255.0;
            let exact = if f <= 0.04045 {
                f / 12.92
            } else {
                ((f + 0.055) / 1.055).powf(2.4)
            };
            assert!(
                (f64::from(*value) - exact * UNIT as f64).abs() <= 1.0,
                "{index}"
            );
            assert_eq!(linear_to_srgb8(i64::from(*value)), index as u8);
        }
        assert!(SRGB_TO_LINEAR.windows(2).all(|pair| pair[0] < pair[1]));
        assert_eq!(linear_to_srgb8(-5), 0);
        assert_eq!(linear_to_srgb8(UNIT * 2), 255);
    }

    #[test]
    fn cordic_angles_are_accurate() {
        for step in 0..720 {
            let degrees = step * (ONE as i64) / 2 - 90 * ONE as i64;
            let (sin, cos) = sin_cos_degrees_q30(degrees);
            let radians = (degrees as f64 / f64::from(ONE)).to_radians();
            assert!(
                (sin as f64 / f64::from(1 << 30) - radians.sin()).abs() < 1e-7,
                "{step}"
            );
            assert!(
                (cos as f64 / f64::from(1 << 30) - radians.cos()).abs() < 1e-7,
                "{step}"
            );
            let back = atan2_degrees(sin, cos);
            let expected = normalize_degrees(degrees);
            let diff = (back - expected)
                .abs()
                .min(TURN_DEG_Q16 - (back - expected).abs());
            assert!(diff <= 2, "{step}: {back} vs {expected}");
        }
        assert_eq!(atan2_degrees(0, 0), 0);
        assert_eq!(atan2_degrees(0, 5), 0);
        assert_eq!(atan2_degrees(7, 0), 90 * i64::from(ONE));
        assert_eq!(atan2_degrees(0, -3), 180 * i64::from(ONE));
        assert_eq!(sin_cos_degrees(90 * ONE), (ONE, 0));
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
        assert_eq!(cbrt_unit(UNIT), UNIT);
        assert_eq!(cbrt_unit(-UNIT / 8), -UNIT / 2);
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

    #[test]
    fn pinned_tables_have_a_recorded_fingerprint() {
        assert_eq!(table_fingerprint(), PINNED_FINGERPRINT);
    }

    const PINNED_FINGERPRINT: u64 = 5_544_565_826_736_574_800;
}
