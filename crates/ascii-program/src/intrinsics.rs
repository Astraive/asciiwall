//! Colour, glyph-ramp and random intrinsics of IR version 1 (SDK-002).
//!
//! Colours are sRGBA8 packed as `0xRRGGBBAA` (the cell colour model). Channel inputs are
//! Q16.16 values clamped to `[0, 1]` and rounded half to even to 8 bits. Oklab mixing decodes
//! sRGB through the pinned transfer table, converts with Ottosson's pinned matrices in fixed
//! point, interpolates in Oklab and re-encodes to the nearest sRGB code. Every function is
//! total and integer-only.

use crate::fixed::{ONE, clamp, div_round, round_shift, round_shift128};
use crate::noise::{self, finalize};
use crate::tables::{
    OKLAB_M1_INV_Q30, OKLAB_M1_Q30, OKLAB_M2_INV_Q30, OKLAB_M2_Q30, SRGB_TO_LINEAR_Q24,
};

/// Packs `r, g, b, a` bytes into `0xRRGGBBAA`.
#[inline]
#[must_use]
pub const fn pack(rgba: [u8; 4]) -> u32 {
    u32::from_be_bytes(rgba)
}

/// Unpacks `0xRRGGBBAA` into `r, g, b, a` bytes.
#[inline]
#[must_use]
pub const fn unpack(color: u32) -> [u8; 4] {
    color.to_be_bytes()
}

/// A Q16.16 channel in `[0, 1]` to 8 bits, rounded half to even.
#[inline]
#[must_use]
pub const fn channel(value: i32) -> u8 {
    div_round(clamp(value, 0, ONE) as i128 * 255, ONE as i128) as u8
}

/// `color.rgba(r, g, b, a)`.
#[must_use]
pub const fn rgba(r: i32, g: i32, b: i32, a: i32) -> u32 {
    pack([channel(r), channel(g), channel(b), channel(a)])
}

/// `color.rgb(r, g, b)`, opaque.
#[must_use]
pub const fn rgb(r: i32, g: i32, b: i32) -> u32 {
    rgba(r, g, b, ONE)
}

/// Per-channel sRGB interpolation (alpha included), `t` clamped to `[0, 1]`.
#[must_use]
pub fn mix_srgb(a: u32, b: u32, t: i32) -> u32 {
    let t = i64::from(clamp(t, 0, ONE));
    let (a, b) = (unpack(a), unpack(b));
    let mut out = [0_u8; 4];
    for channel in 0..4 {
        let from = i64::from(a[channel]);
        let to = i64::from(b[channel]);
        out[channel] = (from + round_shift((to - from) * t, 16)).clamp(0, 255) as u8;
    }
    pack(out)
}

fn apply(matrix: &[[i64; 3]; 3], v: [i64; 3]) -> [i64; 3] {
    let mut out = [0_i64; 3];
    for (row, slot) in matrix.iter().zip(out.iter_mut()) {
        let sum: i128 = row
            .iter()
            .zip(v)
            .map(|(m, x)| i128::from(*m) * i128::from(x))
            .sum();
        *slot = round_shift128(sum, 30).clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64;
    }
    out
}

/// Signed cube root of a Q8.24 value, as Q8.24 (`cbrt(v / 2^24) * 2^24`), by bisection.
fn cbrt_q24(value: i64) -> i64 {
    let magnitude = value.unsigned_abs().min(1 << 40);
    let target = u128::from(magnitude) << 48;
    let (mut lo, mut hi) = (0_u128, 1_u128 << 30);
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if mid * mid * mid <= target {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let root = lo as i64;
    if value < 0 { -root } else { root }
}

fn cube_q24(value: i64) -> i64 {
    let v = i128::from(value.clamp(-(1 << 30), 1 << 30));
    round_shift128(v * v * v, 48).clamp(-(1 << 40), 1 << 40) as i64
}

pub(crate) fn to_oklab(color: [u8; 4]) -> [i64; 3] {
    let linear = [0, 1, 2].map(|channel| i64::from(SRGB_TO_LINEAR_Q24[color[channel] as usize]));
    let lms = apply(&OKLAB_M1_Q30, linear).map(cbrt_q24);
    apply(&OKLAB_M2_Q30, lms)
}

/// Nearest 8-bit sRGB code of a Q8.24 linear value (exact inverse of the decode table).
pub(crate) fn encode_linear(value: i64) -> u8 {
    if value <= 0 {
        return 0;
    }
    if value >= i64::from(SRGB_TO_LINEAR_Q24[255]) {
        return 255;
    }
    let value = value as u32;
    let upper = SRGB_TO_LINEAR_Q24.partition_point(|entry| *entry < value);
    let lower = upper.saturating_sub(1);
    let below = value - SRGB_TO_LINEAR_Q24[lower];
    let above = SRGB_TO_LINEAR_Q24[upper] - value;
    // Ties go to the even code.
    if below < above || (below == above && lower % 2 == 0) {
        lower as u8
    } else {
        upper as u8
    }
}

pub(crate) fn from_oklab(lab: [i64; 3]) -> [u8; 3] {
    let lms = apply(&OKLAB_M2_INV_Q30, lab).map(cube_q24);
    apply(&OKLAB_M1_INV_Q30, lms).map(encode_linear)
}

/// Interpolation in Oklab (perceptual), alpha interpolated linearly; `t` clamped to `[0, 1]`.
#[must_use]
pub fn mix_oklab(a: u32, b: u32, t: i32) -> u32 {
    let t = clamp(t, 0, ONE);
    if t == 0 {
        return a;
    }
    if t == ONE {
        return b;
    }
    let (ca, cb) = (unpack(a), unpack(b));
    let (la, lb) = (to_oklab(ca), to_oklab(cb));
    let mut lab = [0_i64; 3];
    for axis in 0..3 {
        lab[axis] = la[axis] + round_shift((lb[axis] - la[axis]) * i64::from(t), 16);
    }
    let rgb = from_oklab(lab);
    let alpha = mix_srgb(a, b, t) & 0xff;
    pack([rgb[0], rgb[1], rgb[2], alpha as u8])
}

/// `glyph.ramp(t)`: the ramp index nearest `t * (len - 1)`, `t` clamped to `[0, 1]`.
#[must_use]
pub const fn glyph_ramp(t: i32, len: u16) -> i32 {
    if len <= 1 {
        return 0;
    }
    let scaled = clamp(t, 0, ONE) as i64 * (len as i64 - 1);
    round_shift(scaled, 16) as i32
}

/// `rand.hash(key)`: a keyed 32-bit hash under the layer seed.
#[must_use]
pub const fn hash(seed: u64, key: i32) -> i32 {
    (finalize(seed ^ (key as u32 as u64).wrapping_mul(noise::SPLITMIX_INCREMENT)) >> 32) as i32
}

/// `rand.unit(key)`: a keyed value in `[0, 1)` under the layer seed.
#[must_use]
pub const fn unit(seed: u64, key: i32) -> i32 {
    (finalize(!seed ^ (key as u32 as u64).wrapping_mul(noise::SPLITMIX_INCREMENT)) >> 48) as i32
}

/// `rand.range(lo, hi)`: the next stream value scaled into `[lo, hi)` (or `[hi, lo]` when `hi < lo`).
#[must_use]
pub fn range(state: &mut u64, lo: i32, hi: i32) -> i32 {
    let unit = (noise::next(state) >> 48) as i64;
    let span = i64::from(hi) - i64::from(lo);
    (i64::from(lo) + ((span * unit) >> 16)) as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn srgb_to_linear(code: u8) -> f64 {
        let c = f64::from(code) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    }

    fn linear_to_srgb(value: f64) -> f64 {
        let v = value.clamp(0.0, 1.0);
        let c = if v <= 0.003_130_8 {
            v * 12.92
        } else {
            1.055 * v.powf(1.0 / 2.4) - 0.055
        };
        c * 255.0
    }

    /// f64 reference Oklab mix (Ottosson).
    fn reference_mix(a: [u8; 4], b: [u8; 4], t: f64) -> [f64; 3] {
        let lab = |c: [u8; 4]| {
            let (r, g, b) = (
                srgb_to_linear(c[0]),
                srgb_to_linear(c[1]),
                srgb_to_linear(c[2]),
            );
            let l = (0.412_221_470_8 * r + 0.536_332_536_3 * g + 0.051_445_992_9 * b).cbrt();
            let m = (0.211_903_498_2 * r + 0.680_699_545_1 * g + 0.107_396_956_6 * b).cbrt();
            let s = (0.088_302_461_9 * r + 0.281_718_837_6 * g + 0.629_978_700_5 * b).cbrt();
            [
                0.210_454_255_3 * l + 0.793_617_785 * m - 0.004_072_046_8 * s,
                1.977_998_495_1 * l - 2.428_592_205 * m + 0.450_593_709_9 * s,
                0.025_904_037_1 * l + 0.782_771_766_2 * m - 0.808_675_766 * s,
            ]
        };
        let (x, y) = (lab(a), lab(b));
        let mixed = [0, 1, 2].map(|i| x[i] + (y[i] - x[i]) * t);
        let l_ = mixed[0] + 0.396_337_777_4 * mixed[1] + 0.215_803_757_3 * mixed[2];
        let m_ = mixed[0] - 0.105_561_345_8 * mixed[1] - 0.063_854_172_8 * mixed[2];
        let s_ = mixed[0] - 0.089_484_177_5 * mixed[1] - 1.291_485_548 * mixed[2];
        let (l, m, s) = (l_.powi(3), m_.powi(3), s_.powi(3));
        [
            linear_to_srgb(4.076_741_662_1 * l - 3.307_711_591_3 * m + 0.230_969_929_2 * s),
            linear_to_srgb(-1.268_438_004_6 * l + 2.609_757_401_1 * m - 0.341_319_396_5 * s),
            linear_to_srgb(-0.004_196_086_3 * l - 0.703_418_614_7 * m + 1.707_614_701 * s),
        ]
    }

    #[test]
    fn channels_round_half_to_even_and_clamp() {
        assert_eq!(channel(-ONE), 0);
        assert_eq!(channel(2 * ONE), 255);
        assert_eq!(channel(ONE / 2), 128); // 127.5 -> 128 (even)
        assert_eq!(rgb(ONE, 0, ONE / 2), 0xff00_80ff);
        assert_eq!(rgba(0, 0, 0, 0), 0);
    }

    #[test]
    fn srgb_mix_interpolates_every_channel() {
        assert_eq!(mix_srgb(0x0000_00ff, 0xffff_ffff, ONE / 2), 0x8080_80ff);
        assert_eq!(mix_srgb(0x1020_3040, 0x5060_7080, 0), 0x1020_3040);
        assert_eq!(mix_srgb(0x1020_3040, 0x5060_7080, ONE * 3), 0x5060_7080);
    }

    #[test]
    fn oklab_mix_tracks_the_f64_reference() {
        let colors: [u32; 6] = [
            0xff00_00ff,
            0x00ff_00ff,
            0x0000_ffff,
            0xffff_ffff,
            0x0000_00ff,
            0x7fe0_c0ff,
        ];
        for a in colors {
            for b in colors {
                for t in [0, ONE / 4, ONE / 2, 3 * ONE / 4, ONE] {
                    let got = unpack(mix_oklab(a, b, t));
                    let want = reference_mix(unpack(a), unpack(b), f64::from(t) / 65_536.0);
                    for channel in 0..3 {
                        assert!(
                            (f64::from(got[channel]) - want[channel]).abs() <= 1.0,
                            "{a:08x} {b:08x} t={t}: {got:?} vs {want:?}"
                        );
                    }
                }
            }
        }
        // Endpoints are exact and every sRGB code round-trips through the encoder.
        for code in 0..=255_u8 {
            assert_eq!(
                encode_linear(i64::from(SRGB_TO_LINEAR_Q24[code as usize])),
                code
            );
        }
    }

    #[test]
    fn glyph_ramp_and_random_helpers_are_total() {
        assert_eq!(glyph_ramp(ONE, 10), 9);
        assert_eq!(glyph_ramp(-ONE, 10), 0);
        assert_eq!(glyph_ramp(ONE / 2, 3), 1);
        assert_eq!(glyph_ramp(ONE, 0), 0);
        let mut state = 42;
        for _ in 0..1_000 {
            let value = range(&mut state, -ONE, ONE);
            assert!((-ONE..ONE).contains(&value));
            let reversed = range(&mut state, ONE, -ONE);
            assert!((-ONE..=ONE).contains(&reversed));
        }
        assert_eq!(range(&mut state, i32::MIN, i32::MIN), i32::MIN);
        // The widest span stays in range (no overflow in the scaling).
        let extreme = range(&mut state, i32::MIN, i32::MAX);
        assert!(extreme < i32::MAX);
        assert!((0..ONE).contains(&unit(1, 2)));
        assert_ne!(hash(1, 2), hash(1, 3));
    }
}
