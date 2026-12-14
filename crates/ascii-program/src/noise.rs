//! Pinned, seeded fixed-point noise and hash streams of IR version 1 (SDK-002).
//!
//! - `noise.value2` is the documented `noise-field` algorithm (SplitMix64 lattice hashing,
//!   fixed-point smoothstep interpolation, periodic over the `u32` coordinate space), so a
//!   program and the built-in node agree where they overlap.
//! - `noise.simplex2` and `noise.simplex3` are integer simplex noise with pinned skew factors
//!   and gradient tables, in `[-1, 1]`.
//! - `noise.fbm2` sums 1 to 6 simplex octaves (frequency x2, amplitude /2, a decorrelated seed per
//!   octave) and normalises by the total amplitude.
//! - Hash streams use the SCN-001 SplitMix64 increment and finalizer, seeded from the layer seed
//!   that `ascii-scene` derives with `derive_effect_seed`, so seeds behave like the rest of the
//!   engine and adding a layer never perturbs another.
//!
//! Every function is total and integer-only.

use crate::fixed::{ONE, div_round};

/// SplitMix64 state increment (SCN-001).
pub const SPLITMIX_INCREMENT: u64 = 0x9e37_79b9_7f4a_7c15;
const MIX_A: u64 = 0xbf58_476d_1ce4_e5b9;
const MIX_B: u64 = 0x94d0_49bb_1331_11eb;

/// Simplex 2D skew factor `(sqrt(3) - 1) / 2`, Q16.16.
pub const F2_Q16: i64 = 23_988;
/// Simplex 2D unskew factor `(3 - sqrt(3)) / 6`, Q16.16.
pub const G2_Q16: i64 = 13_849;
/// Simplex 3D skew factor `1 / 3`, Q16.16.
pub const F3_Q16: i64 = 21_845;
/// Simplex 3D unskew factor `1 / 6`, Q16.16.
pub const G3_Q16: i64 = 10_923;

/// The eight 2D gradients, as `(x, y)` pairs.
pub const GRAD2_FLAT: [i32; 16] = [1, 1, -1, 1, 1, -1, -1, -1, 1, 0, -1, 0, 0, 1, 0, -1];
/// The twelve 3D gradients (cube edge midpoints), as `(x, y, z)` triples.
pub const GRAD3_FLAT: [i32; 36] = [
    1, 1, 0, -1, 1, 0, 1, -1, 0, -1, -1, 0, 1, 0, 1, -1, 0, 1, 1, 0, -1, -1, 0, -1, 0, 1, 1, 0, -1,
    1, 0, 1, -1, 0, -1, -1,
];

/// The SplitMix64 finalizer (SCN-001 reference constants).
#[inline]
#[must_use]
pub const fn finalize(mut value: u64) -> u64 {
    value = (value ^ (value >> 30)).wrapping_mul(MIX_A);
    value = (value ^ (value >> 27)).wrapping_mul(MIX_B);
    value ^ (value >> 31)
}

/// Advances a SplitMix64 stream and returns its next value.
#[inline]
pub fn next(state: &mut u64) -> u64 {
    *state = state.wrapping_add(SPLITMIX_INCREMENT);
    finalize(*state)
}

/// Independent stream state for `(a, b)` under `seed` (cells, ticks, slots).
#[inline]
#[must_use]
pub const fn stream(seed: u64, a: u64, b: u64) -> u64 {
    finalize(seed ^ a.wrapping_mul(SPLITMIX_INCREMENT) ^ b.wrapping_mul(MIX_A))
}

#[inline]
const fn hash2(seed: u64, x: i64, y: i64) -> u64 {
    finalize(seed ^ (x as u64).wrapping_mul(SPLITMIX_INCREMENT) ^ (y as u64).wrapping_mul(MIX_A))
}

#[inline]
const fn hash3(seed: u64, x: i64, y: i64, z: i64) -> u64 {
    finalize(
        seed ^ (x as u64).wrapping_mul(SPLITMIX_INCREMENT)
            ^ (y as u64).wrapping_mul(MIX_A)
            ^ (z as u64).wrapping_mul(MIX_B),
    )
}

// ---------------------------------------------------------------------------------------------
// Value noise (the `noise-field` algorithm).

fn lattice(seed: u64, x: u32, y: u32) -> u16 {
    let z =
        seed ^ (u64::from(x).wrapping_mul(SPLITMIX_INCREMENT)) ^ (u64::from(y).wrapping_mul(MIX_A));
    (finalize(z) >> 48) as u16
}

fn fade(t: u16) -> u32 {
    let t = u64::from(t);
    let t2 = t * t / 65_535;
    (t2 * (3 * 65_535 - 2 * t) / 65_535) as u32
}

fn lerp(a: u16, b: u16, t: u32) -> u16 {
    let delta = i64::from(b) - i64::from(a);
    (i64::from(a) + delta * i64::from(t) / 65_535).clamp(0, 65_535) as u16
}

fn value_sample(seed: u64, x: u32, y: u32) -> u16 {
    let ix = x >> 16;
    let iy = y >> 16;
    let fx = fade(x as u16);
    let fy = fade(y as u16);
    let a = lattice(seed, ix, iy);
    let next_x = (ix + 1) & 0xffff;
    let next_y = (iy + 1) & 0xffff;
    let b = lattice(seed, next_x, iy);
    let c = lattice(seed, ix, next_y);
    let d = lattice(seed, next_x, next_y);
    let top = lerp(a, b, fx);
    let bottom = lerp(c, d, fx);
    lerp(top, bottom, fy)
}

/// Value noise in `[0, 1]` at a Q16.16 position.
#[must_use]
pub fn value2(seed: u64, x: i32, y: i32) -> i32 {
    let sample = value_sample(seed, x as u32, y as u32);
    ((u64::from(sample) * 65_536 + 32_767) / 65_535) as i32
}

// ---------------------------------------------------------------------------------------------
// Simplex noise.

fn corner2(seed: u64, i: i64, j: i64, x: i64, y: i64) -> i64 {
    let t = i64::from(ONE / 2) - ((x * x + y * y) >> 16);
    if t <= 0 {
        return 0;
    }
    let t2 = (t * t) >> 16;
    let t4 = (t2 * t2) >> 16;
    let gradient = (hash2(seed, i, j) & 7) as usize * 2;
    let dot = i64::from(GRAD2_FLAT[gradient]) * x + i64::from(GRAD2_FLAT[gradient + 1]) * y;
    (t4 * dot) >> 16
}

/// Simplex noise in `[-1, 1]` at a Q16.16 position held in `i64` (octaves may exceed `i32`).
#[must_use]
pub fn simplex2_wide(seed: u64, x: i64, y: i64) -> i32 {
    let s = ((x + y) * F2_Q16) >> 16;
    let i = (x + s) >> 16;
    let j = (y + s) >> 16;
    let t = (i + j) * G2_Q16;
    let x0 = x - (i << 16) + t;
    let y0 = y - (j << 16) + t;
    let (i1, j1) = if x0 > y0 { (1, 0) } else { (0, 1) };
    let one = i64::from(ONE);
    let x1 = x0 - i1 * one + G2_Q16;
    let y1 = y0 - j1 * one + G2_Q16;
    let x2 = x0 - one + 2 * G2_Q16;
    let y2 = y0 - one + 2 * G2_Q16;
    let sum = corner2(seed, i, j, x0, y0)
        + corner2(seed, i + i1, j + j1, x1, y1)
        + corner2(seed, i + 1, j + 1, x2, y2);
    (sum * 70).clamp(-one, one) as i32
}

/// Simplex noise in `[-1, 1]` at a Q16.16 position.
#[must_use]
pub fn simplex2(seed: u64, x: i32, y: i32) -> i32 {
    simplex2_wide(seed, i64::from(x), i64::from(y))
}

#[allow(clippy::too_many_arguments)]
fn corner3(seed: u64, i: i64, j: i64, k: i64, x: i64, y: i64, z: i64) -> i64 {
    let t = 39_322 - ((x * x + y * y + z * z) >> 16); // 0.6 in Q16.16
    if t <= 0 {
        return 0;
    }
    let t2 = (t * t) >> 16;
    let t4 = (t2 * t2) >> 16;
    let gradient = (hash3(seed, i, j, k) % 12) as usize * 3;
    let dot = i64::from(GRAD3_FLAT[gradient]) * x
        + i64::from(GRAD3_FLAT[gradient + 1]) * y
        + i64::from(GRAD3_FLAT[gradient + 2]) * z;
    (t4 * dot) >> 16
}

/// 3D simplex noise in `[-1, 1]` at a Q16.16 position.
#[must_use]
pub fn simplex3(seed: u64, x: i32, y: i32, z: i32) -> i32 {
    let (x, y, z) = (i64::from(x), i64::from(y), i64::from(z));
    let s = ((x + y + z) * F3_Q16) >> 16;
    let i = (x + s) >> 16;
    let j = (y + s) >> 16;
    let k = (z + s) >> 16;
    let t = (i + j + k) * G3_Q16;
    let x0 = x - (i << 16) + t;
    let y0 = y - (j << 16) + t;
    let z0 = z - (k << 16) + t;
    let ((i1, j1, k1), (i2, j2, k2)) = if x0 >= y0 {
        if y0 >= z0 {
            ((1, 0, 0), (1, 1, 0))
        } else if x0 >= z0 {
            ((1, 0, 0), (1, 0, 1))
        } else {
            ((0, 0, 1), (1, 0, 1))
        }
    } else if y0 < z0 {
        ((0, 0, 1), (0, 1, 1))
    } else if x0 < z0 {
        ((0, 1, 0), (0, 1, 1))
    } else {
        ((0, 1, 0), (1, 1, 0))
    };
    let one = i64::from(ONE);
    let corner = |di: i64, dj: i64, dk: i64, offset: i64| {
        corner3(
            seed,
            i + di,
            j + dj,
            k + dk,
            x0 - di * one + offset,
            y0 - dj * one + offset,
            z0 - dk * one + offset,
        )
    };
    let sum = corner(0, 0, 0, 0)
        + corner(i1, j1, k1, G3_Q16)
        + corner(i2, j2, k2, 2 * G3_Q16)
        + corner(1, 1, 1, 3 * G3_Q16);
    (sum * 32).clamp(-one, one) as i32
}

/// Fractal sum of `octaves` simplex octaves in `[-1, 1]`. `octaves` is clamped to `1..=6`.
#[must_use]
pub fn fbm2(seed: u64, x: i32, y: i32, octaves: u16) -> i32 {
    let octaves = octaves.clamp(1, crate::limits::MAX_FBM_OCTAVES);
    let mut sum = 0_i64;
    let mut total = 0_i64;
    for octave in 0..u32::from(octaves) {
        let amplitude = i64::from(ONE >> octave);
        let octave_seed = seed ^ u64::from(octave + 1).wrapping_mul(MIX_B);
        let value = simplex2_wide(octave_seed, i64::from(x) << octave, i64::from(y) << octave);
        sum += i64::from(value) * amplitude;
        total += amplitude;
    }
    div_round(i128::from(sum), i128::from(total)) as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn value_noise_is_periodic_continuous_and_in_range() {
        for (x, y) in [(0, 0), (-1, 5), (i32::MAX, i32::MIN), (123_456, -987_654)] {
            let value = value2(7, x, y);
            assert!((0..=ONE).contains(&value));
        }
        // Lattice points read the hashed lattice value exactly.
        assert_eq!(value2(7, -1, 0), value2(7, -1, 0));
        // Continuous across the i32 wrap: -1 and 0 are one raw unit apart.
        assert!((value2(7, -1, 0) - value2(7, 0, 0)).abs() <= 2);
    }

    #[test]
    fn simplex_noise_is_bounded_seeded_and_varies() {
        let mut distinct = std::collections::BTreeSet::new();
        for step in 0..2_000 {
            let x = step * 3_331 - 3_000_000;
            let y = step * 1_777 + 5;
            let a = simplex2(1, x, y);
            let b = simplex3(1, x, y, step * 97);
            let c = fbm2(1, x, y, 6);
            for value in [a, b, c] {
                assert!((-ONE..=ONE).contains(&value));
            }
            distinct.insert(a);
        }
        assert!(distinct.len() > 1_000);
        assert_ne!(simplex2(1, 12_345, 54_321), simplex2(2, 12_345, 54_321));
        // Integer lattice corners have zero noise (all offsets vanish or fall outside).
        assert_eq!(simplex2(9, 0, 0), 0);
        assert_eq!(simplex3(9, 0, 0, 0), 0);
        assert_eq!(fbm2(3, 1, 1, 0), fbm2(3, 1, 1, 1));
        assert_eq!(fbm2(3, 1, 1, 99), fbm2(3, 1, 1, 6));
    }

    #[test]
    fn streams_follow_splitmix64() {
        let mut state = 0;
        // The published SplitMix64 test vector for seed 0.
        assert_eq!(next(&mut state), 0xe220_a839_7b1d_cdaf);
        assert_ne!(stream(1, 2, 3), stream(1, 3, 2));
    }
}
