//! `bloom`: restrained pixel-space bloom (bright-pass, blur, combine).
//!
//! Stage: pixel-space effect, executed after rasterisation in stable pass order
//! `bright-pass -> downsample/blur levels (fine to coarse) -> combine`. The operator is a pure
//! integer function of `(RGBA8 pixels, config, plan)`, so wallpaper, preview and deterministic
//! bake share one reference behavior. A GPU presenter must match it within a documented
//! perceptual tolerance; this CPU reference is the exact-hash baseline.
//!
//! # Reference algorithm
//!
//! * Bright pass: `luma = (54 r + 183 g + 19 b) >> 8`; pixels with `luma < 128` contribute
//!   nothing, others are scaled by `k = (luma - 128) * 255 / 127`, `c' = c * k / 255`.
//! * Level `i` (1..=levels) has dimensions `ceil(prev / 2)` (at least 1), built by a 2x2 box
//!   downsample and smoothed with one separable 3-tap box blur (blur scratch plus blurred target per level).
//! * Combine: every level is sampled at its nearest coarse pixel, levels are averaged, scaled by
//!   `weight = round(strength * 256)` (0..=512) and added to the source RGB with saturation at
//!   255 (SDR clamp, HDR is not implied). Alpha is preserved.
//!
//! # Resources
//!
//! Disabled or zero-strength bloom is the exact identity and allocates nothing. Otherwise the only
//! allocation is one scratch buffer holding three RGBA8 targets per level (raw, blur scratch, blurred), whose size is computed by
//! [`BloomPlan::negotiate`] and checked against the [`Budget`] before anything is allocated.
//! [`BloomState::release`] (also called when bloom is disabled) frees every bloom-only buffer.

use ascii_core::{Budget, BudgetKind, Error, MalformedReason};

/// Registry default strength.
pub const DEFAULT_BLOOM_STRENGTH: f64 = 0.2;
/// Largest accepted strength.
pub const MAX_BLOOM_STRENGTH: f64 = 2.0;
/// Most downsample levels ever requested.
pub const MAX_BLOOM_LEVELS: u8 = 4;
/// Largest accepted source edge in pixels (bounds every estimate before allocation).
pub const MAX_BLOOM_DIMENSION: u32 = 16_384;
/// Bytes per pixel of every bloom target (RGBA8, SDR).
pub const BLOOM_BYTES_PER_PIXEL: u64 = 4;
/// Bright-pass luma threshold.
pub const BLOOM_THRESHOLD: u32 = 128;
/// Targets per level: raw, blur scratch, blurred.
const TARGETS_PER_LEVEL: u64 = 3;

fn invalid() -> Error {
    Error::Malformed(MalformedReason::InvalidConfiguration)
}

/// Static descriptor for registry/node-descriptor consumers (no CFG metadata ownership).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BloomDescriptor {
    pub effect_id: &'static str,
    pub stage: &'static str,
    pub pass_order: [&'static str; 3],
    pub is_graph_node: bool,
    pub enabled_key: &'static str,
    pub strength_key: &'static str,
    pub strength_min: f64,
    pub strength_max: f64,
    pub default_strength: f64,
    pub max_levels: u8,
    pub bytes_per_pixel: u64,
    pub allocates_history: bool,
    pub requires_presenter_capability: bool,
}

pub const BLOOM_DESCRIPTOR: BloomDescriptor = BloomDescriptor {
    effect_id: "bloom",
    stage: "pixel-effect",
    pass_order: ["bright-pass", "blur", "combine"],
    is_graph_node: false,
    enabled_key: "effects.bloom.enabled",
    strength_key: "effects.bloom.strength",
    strength_min: 0.0,
    strength_max: MAX_BLOOM_STRENGTH,
    default_strength: DEFAULT_BLOOM_STRENGTH,
    max_levels: MAX_BLOOM_LEVELS,
    bytes_per_pixel: BLOOM_BYTES_PER_PIXEL,
    allocates_history: false,
    requires_presenter_capability: true,
};

/// Safe preset with reset/tooltip text.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BloomPresetDescriptor {
    pub id: &'static str,
    pub enabled: bool,
    pub strength: f64,
    pub tooltip: &'static str,
}

pub const BLOOM_PRESETS: [BloomPresetDescriptor; 2] = [
    BloomPresetDescriptor {
        id: "off",
        enabled: false,
        strength: DEFAULT_BLOOM_STRENGTH,
        tooltip: "No bloom and no extra GPU targets (reset value).",
    },
    BloomPresetDescriptor {
        id: "subtle",
        enabled: true,
        strength: 0.2,
        tooltip: "Restrained glow. Optional higher GPU cost; not available in every presenter.",
    },
];

/// Validated bloom configuration. The saved strength is never mutated by [`Self::effective`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BloomConfig {
    enabled: bool,
    weight_q8: u16,
}

impl BloomConfig {
    /// Rejects nonfinite or out-of-range strength before any resource is allocated.
    pub fn new(enabled: bool, strength: f64) -> Result<Self, Error> {
        if !strength.is_finite() || !(0.0..=MAX_BLOOM_STRENGTH).contains(&strength) {
            return Err(invalid());
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let weight_q8 = (strength * 256.0).round() as u16;
        Ok(Self { enabled, weight_q8 })
    }

    /// Safe baseline: disabled.
    #[must_use]
    pub const fn off() -> Self {
        Self {
            enabled: false,
            weight_q8: 51,
        }
    }

    /// Subtle preset: enabled at strength 0.2.
    #[must_use]
    pub const fn subtle() -> Self {
        Self {
            enabled: true,
            weight_q8: 51,
        }
    }

    /// Builds a named preset, or `None` for an unknown id.
    #[must_use]
    pub fn from_preset(id: &str) -> Option<Self> {
        let preset = BLOOM_PRESETS.iter().find(|preset| preset.id == id)?;
        Self::new(preset.enabled, preset.strength).ok()
    }

    /// Effective configuration: reduced motion or an adaptive optional-postprocessing policy
    /// disable bloom without changing the requested (saved) strength.
    #[must_use]
    pub const fn effective(self, reduced_motion: bool, policy_disabled: bool) -> Self {
        if reduced_motion || policy_disabled {
            Self {
                enabled: false,
                weight_q8: self.weight_q8,
            }
        } else {
            self
        }
    }

    #[must_use]
    pub const fn enabled(self) -> bool {
        self.enabled
    }

    /// Q8 combine weight, `round(strength * 256)` in `0..=512`.
    #[must_use]
    pub const fn weight_q8(self) -> u16 {
        self.weight_q8
    }

    /// True when bloom leaves every frame unchanged and needs no target.
    #[must_use]
    pub const fn is_identity(self) -> bool {
        !self.enabled || self.weight_q8 == 0
    }
}

/// Presenter capability for optional bloom.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BloomCapability {
    Supported,
    Unsupported,
}

/// Outcome of negotiating bloom against capability and budget.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BloomDisposition {
    /// Disabled or zero strength: identity, zero bloom-only bytes.
    Inactive,
    /// Requested but the presenter cannot render it; disclosed, never advertised as active.
    Unsupported,
    /// Active with the planned (possibly reduced) profile.
    Active,
}

/// Bounded, pre-allocation resource plan.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BloomPlan {
    disposition: BloomDisposition,
    width: u32,
    height: u32,
    levels: u8,
    target_bytes: u64,
    work_units: u64,
}

fn level_dims(width: u32, height: u32, level: u8) -> (u32, u32) {
    let (mut w, mut h) = (width, height);
    for _ in 0..level {
        w = w.div_ceil(2).max(1);
        h = h.div_ceil(2).max(1);
    }
    (w, h)
}

fn level_cost(width: u32, height: u32, levels: u8) -> (u64, u64) {
    let (mut bytes, mut work) = (0_u64, u64::from(width) * u64::from(height));
    for level in 1..=levels {
        let (w, h) = level_dims(width, height, level);
        let px = u64::from(w) * u64::from(h);
        bytes += TARGETS_PER_LEVEL * px * BLOOM_BYTES_PER_PIXEL;
        work += 4 * px;
    }
    (bytes, work)
}

impl BloomPlan {
    const fn inactive(disposition: BloomDisposition) -> Self {
        Self {
            disposition,
            width: 0,
            height: 0,
            levels: 0,
            target_bytes: 0,
            work_units: 0,
        }
    }

    /// Plans bloom for a `width x height` source before allocating anything.
    ///
    /// `requested_levels` (1..=4) is the preferred profile. When it would exceed the budget the
    /// plan steps down to fewer levels (a cheaper effective profile); if even one level does not
    /// fit, `BudgetExceeded` is returned. Source frame bytes are checked against
    /// `max_raster_bytes`, bloom-only target bytes against `max_frame_bytes`, and work against
    /// `max_work_units`.
    pub fn negotiate(
        config: BloomConfig,
        capability: BloomCapability,
        width: u32,
        height: u32,
        requested_levels: u8,
        budget: Budget,
    ) -> Result<Self, Error> {
        if width == 0
            || height == 0
            || width > MAX_BLOOM_DIMENSION
            || height > MAX_BLOOM_DIMENSION
            || !(1..=MAX_BLOOM_LEVELS).contains(&requested_levels)
        {
            return Err(invalid());
        }
        if config.is_identity() {
            return Ok(Self::inactive(BloomDisposition::Inactive));
        }
        if capability == BloomCapability::Unsupported {
            return Ok(Self::inactive(BloomDisposition::Unsupported));
        }
        let source = u64::from(width) * u64::from(height) * BLOOM_BYTES_PER_PIXEL;
        if source > budget.max_raster_bytes() {
            return Err(Error::BudgetExceeded(BudgetKind::RasterBytes));
        }
        let mut levels = requested_levels;
        while levels >= 1 {
            let (bytes, work) = level_cost(width, height, levels);
            if bytes <= budget.max_frame_bytes() && work <= budget.max_work_units() {
                return Ok(Self {
                    disposition: BloomDisposition::Active,
                    width,
                    height,
                    levels,
                    target_bytes: bytes,
                    work_units: work,
                });
            }
            levels -= 1;
        }
        let (bytes, _) = level_cost(width, height, 1);
        Err(Error::BudgetExceeded(if bytes > budget.max_frame_bytes() {
            BudgetKind::FrameBytes
        } else {
            BudgetKind::WorkUnits
        }))
    }

    #[must_use]
    pub const fn disposition(self) -> BloomDisposition {
        self.disposition
    }

    /// Levels actually planned (0 when inactive/unsupported).
    #[must_use]
    pub const fn levels(self) -> u8 {
        self.levels
    }

    /// Extra bloom-only target bytes (0 when inactive/unsupported).
    #[must_use]
    pub const fn target_bytes(self) -> u64 {
        self.target_bytes
    }

    #[must_use]
    pub const fn work_units(self) -> u64 {
        self.work_units
    }

    #[must_use]
    pub const fn dimensions(self) -> (u32, u32) {
        (self.width, self.height)
    }
}

/// Owns the bounded, reusable bloom scratch targets.
#[derive(Debug, Default)]
pub struct BloomState {
    scratch: Vec<u8>,
}

impl BloomState {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            scratch: Vec::new(),
        }
    }

    /// Bytes currently held by bloom-only targets.
    #[must_use]
    pub fn allocated_bytes(&self) -> usize {
        self.scratch.capacity()
    }

    /// Frees every bloom-only buffer (called when bloom is disabled or the target is lost).
    pub fn release(&mut self) {
        self.scratch = Vec::new();
    }

    /// Applies bloom in place to `rgba` (`width * height * 4` bytes). Inactive and unsupported
    /// plans leave the pixels untouched and release any held targets.
    pub fn apply(
        &mut self,
        rgba: &mut [u8],
        config: BloomConfig,
        plan: BloomPlan,
    ) -> Result<(), Error> {
        if plan.disposition != BloomDisposition::Active || config.is_identity() {
            self.release();
            return Ok(());
        }
        let (width, height) = plan.dimensions();
        let (w, h) = (width as usize, height as usize);
        if rgba.len() != w * h * 4 {
            return Err(invalid());
        }
        #[allow(clippy::cast_possible_truncation)]
        let needed = plan.target_bytes as usize;
        if self.scratch.len() != needed {
            self.scratch = vec![0; needed];
        }
        bloom_into(rgba, w, h, plan.levels, config.weight_q8, &mut self.scratch);
        Ok(())
    }
}

fn bright(px: &[u8]) -> [u32; 3] {
    let luma = (54 * u32::from(px[0]) + 183 * u32::from(px[1]) + 19 * u32::from(px[2])) >> 8;
    if luma < BLOOM_THRESHOLD {
        return [0; 3];
    }
    let k = (luma - BLOOM_THRESHOLD) * 255 / (255 - BLOOM_THRESHOLD);
    [
        u32::from(px[0]) * k / 255,
        u32::from(px[1]) * k / 255,
        u32::from(px[2]) * k / 255,
    ]
}

/// Separable 3-tap box blur of `src` into `dst` using `tmp`.
fn blur(src: &[u8], tmp: &mut [u8], dst: &mut [u8], w: usize, h: usize) {
    let tap = |buf: &[u8], x: isize, y: isize, c: usize| -> u32 {
        let x = x.clamp(0, w as isize - 1) as usize;
        let y = y.clamp(0, h as isize - 1) as usize;
        u32::from(buf[(y * w + x) * 4 + c])
    };
    for y in 0..h {
        for x in 0..w {
            for c in 0..3 {
                let (xi, yi) = (x as isize, y as isize);
                let v =
                    (tap(src, xi - 1, yi, c) + tap(src, xi, yi, c) + tap(src, xi + 1, yi, c)) / 3;
                #[allow(clippy::cast_possible_truncation)]
                {
                    tmp[(y * w + x) * 4 + c] = v as u8;
                }
            }
            tmp[(y * w + x) * 4 + 3] = 255;
        }
    }
    for y in 0..h {
        for x in 0..w {
            for c in 0..3 {
                let (xi, yi) = (x as isize, y as isize);
                let v =
                    (tap(tmp, xi, yi - 1, c) + tap(tmp, xi, yi, c) + tap(tmp, xi, yi + 1, c)) / 3;
                #[allow(clippy::cast_possible_truncation)]
                {
                    dst[(y * w + x) * 4 + c] = v as u8;
                }
            }
            dst[(y * w + x) * 4 + 3] = 255;
        }
    }
}

fn bloom_into(rgba: &mut [u8], w: usize, h: usize, levels: u8, weight: u16, scratch: &mut [u8]) {
    // Level geometry and offsets into scratch (two targets per level: raw/blurred, tmp).
    let mut dims = Vec::with_capacity(usize::from(levels));
    let mut offsets = Vec::with_capacity(usize::from(levels));
    let mut offset = 0_usize;
    for level in 1..=levels {
        let (lw, lh) = level_dims(w as u32, h as u32, level);
        let (lw, lh) = (lw as usize, lh as usize);
        dims.push((lw, lh));
        offsets.push(offset);
        offset += 3 * lw * lh * 4;
    }
    // Level 1: bright-pass folded into a 2x2 box downsample of the source.
    let (l1w, l1h) = dims[0];
    for y in 0..l1h {
        for x in 0..l1w {
            let mut sum = [0_u32; 3];
            let mut n = 0_u32;
            for dy in 0..2 {
                for dx in 0..2 {
                    let (sx, sy) = (x * 2 + dx, y * 2 + dy);
                    if sx < w && sy < h {
                        let b = bright(&rgba[(sy * w + sx) * 4..]);
                        for c in 0..3 {
                            sum[c] += b[c];
                        }
                        n += 1;
                    }
                }
            }
            let at = offsets[0] + (y * l1w + x) * 4;
            for c in 0..3 {
                #[allow(clippy::cast_possible_truncation)]
                {
                    scratch[at + c] = (sum[c] / n) as u8;
                }
            }
            scratch[at + 3] = 255;
        }
    }
    // Deeper levels: 2x2 box of the previous (unblurred) level.
    for i in 1..usize::from(levels) {
        let ((pw, ph), (lw, lh)) = (dims[i - 1], dims[i]);
        for y in 0..lh {
            for x in 0..lw {
                let mut sum = [0_u32; 3];
                let mut n = 0_u32;
                for dy in 0..2 {
                    for dx in 0..2 {
                        let (sx, sy) = (x * 2 + dx, y * 2 + dy);
                        if sx < pw && sy < ph {
                            let at = offsets[i - 1] + (sy * pw + sx) * 4;
                            for c in 0..3 {
                                sum[c] += u32::from(scratch[at + c]);
                            }
                            n += 1;
                        }
                    }
                }
                let at = offsets[i] + (y * lw + x) * 4;
                for c in 0..3 {
                    #[allow(clippy::cast_possible_truncation)]
                    {
                        scratch[at + c] = (sum[c] / n) as u8;
                    }
                }
                scratch[at + 3] = 255;
            }
        }
    }
    // Blur each level into its second target, in fine-to-coarse order. Deeper levels were already
    // built from raw data above, so blurring in place order does not feed back.
    let mut blurred = Vec::with_capacity(dims.len());
    for i in 0..dims.len() {
        let (lw, lh) = dims[i];
        let len = lw * lh * 4;
        let base = offsets[i];
        let (raw, rest) = scratch[base..base + 3 * len].split_at_mut(len);
        let (tmp, out) = rest.split_at_mut(len);
        blur(raw, tmp, out, lw, lh);
        blurred.push(base + 2 * len);
    }
    // Combine.
    let n = u32::from(levels);
    for y in 0..h {
        for x in 0..w {
            let mut sum = [0_u32; 3];
            for (i, &(lw, lh)) in dims.iter().enumerate() {
                let sx = (x >> (i + 1)).min(lw - 1);
                let sy = (y >> (i + 1)).min(lh - 1);
                let at = blurred[i] + (sy * lw + sx) * 4;
                for c in 0..3 {
                    sum[c] += u32::from(scratch[at + c]);
                }
            }
            let at = (y * w + x) * 4;
            for c in 0..3 {
                let add = (sum[c] / n * u32::from(weight) + 128) >> 8;
                #[allow(clippy::cast_possible_truncation)]
                {
                    rgba[at + c] = (u32::from(rgba[at + c]) + add).min(255) as u8;
                }
            }
        }
    }
}
