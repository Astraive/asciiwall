//! Deterministic, bounded final-output transition kernels (FX-013).
//!
//! Every kernel blends two *final* premultiplied RGBA8 frames. A glyph index, atlas, or surface
//! reference never crosses the boundary, so a transition between different grid sizes or font
//! tables cannot read a foreign atlas: each source is resampled (nearest) to the output extent.
//! All arithmetic is integer (Q16 phase), so results are bit-identical on every host and for a
//! fixed seed. Per-cell morphs are only allowed through [`check_cell_morph`].
//!
//! Registry mapping: the v1 `transition.in/out` enum is `none/fade/dissolve/scanline/cascade/
//! radial/glitch`. `dissolve` is expanded to ordered, seeded-random, or noise dissolve by the
//! internal [`DissolveVariant`] extension (not a new v1 enum value); the eighth family
//! ("random-seeded reveal") is the `Random` variant.

use std::fmt;

/// Longest permitted transition duration in milliseconds (registry range `0..=5000`).
pub const MAX_DURATION_MS: u32 = 5000;
/// Registry default duration in milliseconds.
pub const DEFAULT_DURATION_MS: u32 = 350;
/// Duration cap for the reduced-motion short opacity change.
pub const REDUCED_MOTION_DURATION_MS: u32 = 150;
/// Largest output extent accepted per axis.
pub const MAX_EXTENT: u32 = 16_384;
/// Largest accepted output pixel count (bounds allocation).
pub const MAX_PIXELS: u64 = 64 * 1024 * 1024;

const ONE: u32 = 65_536;

/// Visual transition families.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum TransitionKind {
    /// Opacity cross-fade.
    Fade,
    /// Bayer-ordered dissolve by cell.
    OrderedDissolve,
    /// Seeded random reveal by cell.
    RandomReveal,
    /// Soft-edged wipe along the direction, quantized to cell lines.
    Scanline,
    /// Per-cell staggered fade along the direction.
    Cascade,
    /// Soft-edged circular reveal (outward for `*-to-right/bottom`, inward otherwise).
    Radial,
    /// Smooth seeded value-noise dissolve.
    NoiseDissolve,
    /// Restrained row-band glitch with bounded horizontal displacement.
    Glitch,
}

impl TransitionKind {
    /// All eight families.
    pub const ALL: [Self; 8] = [
        Self::Fade,
        Self::OrderedDissolve,
        Self::RandomReveal,
        Self::Scanline,
        Self::Cascade,
        Self::Radial,
        Self::NoiseDissolve,
        Self::Glitch,
    ];

    /// Maps a registry `transition.in/out` value to a kernel; `Ok(None)` is `none`.
    ///
    /// # Errors
    /// Returns [`TransitionError::UnknownSetting`] for a value outside the v1 enum.
    pub fn from_setting(
        value: &str,
        dissolve: DissolveVariant,
    ) -> Result<Option<Self>, TransitionError> {
        Ok(Some(match value {
            "none" => return Ok(None),
            "fade" => Self::Fade,
            "dissolve" => match dissolve {
                DissolveVariant::Ordered => Self::OrderedDissolve,
                DissolveVariant::Random => Self::RandomReveal,
                DissolveVariant::Noise => Self::NoiseDissolve,
            },
            "scanline" => Self::Scanline,
            "cascade" => Self::Cascade,
            "radial" => Self::Radial,
            "glitch" => Self::Glitch,
            _ => return Err(TransitionError::UnknownSetting),
        }))
    }
}

/// Internal expansion of the registry `dissolve` value.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DissolveVariant {
    /// Bayer-ordered glyph dissolve (default).
    #[default]
    Ordered,
    /// Seeded random reveal.
    Random,
    /// Noise dissolve.
    Noise,
}

/// Easing curve.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Easing {
    /// Identity.
    Linear,
    /// Quadratic ease-in.
    EaseIn,
    /// Quadratic ease-out.
    EaseOut,
    /// Quadratic ease-in-out.
    EaseInOut,
}

impl Easing {
    /// Parses a registry `transition.easing` value.
    #[must_use]
    pub fn from_setting(value: &str) -> Option<Self> {
        match value {
            "linear" => Some(Self::Linear),
            "ease-in" => Some(Self::EaseIn),
            "ease-out" => Some(Self::EaseOut),
            "ease-in-out" => Some(Self::EaseInOut),
            _ => None,
        }
    }

    /// Maps Q16 time in `0..=65536` to Q16 progress in `0..=65536` (monotonic, endpoints fixed).
    #[must_use]
    pub fn apply(self, t: u32) -> u32 {
        let t = t.min(ONE);
        let sq = |v: u32| ((u64::from(v) * u64::from(v)) >> 16) as u32;
        match self {
            Self::Linear => t,
            Self::EaseIn => sq(t),
            Self::EaseOut => ONE - sq(ONE - t),
            Self::EaseInOut => {
                if t < ONE / 2 {
                    sq(t) * 2
                } else {
                    ONE - sq(ONE - t) * 2
                }
            }
        }
    }
}

/// Wipe/cascade/radial direction.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Direction {
    /// Left edge first.
    LeftToRight,
    /// Right edge first.
    RightToLeft,
    /// Top edge first.
    TopToBottom,
    /// Bottom edge first.
    BottomToTop,
}

impl Direction {
    /// Parses a registry `transition.direction` value.
    #[must_use]
    pub fn from_setting(value: &str) -> Option<Self> {
        match value {
            "left-to-right" => Some(Self::LeftToRight),
            "right-to-left" => Some(Self::RightToLeft),
            "top-to-bottom" => Some(Self::TopToBottom),
            "bottom-to-top" => Some(Self::BottomToTop),
            _ => None,
        }
    }
}

/// Motion policy applied before a transition starts.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MotionPolicy {
    /// Configured transition.
    Full,
    /// Platform reduced-motion: short opacity change only; zero stays immediate.
    Reduced,
    /// Safe preset: aggressive glitch is replaced by a fade.
    Safe,
}

/// Typed transition failures.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransitionError {
    /// Duration above [`MAX_DURATION_MS`].
    DurationOutOfRange,
    /// Registry value outside the v1 enum.
    UnknownSetting,
    /// Zero, oversized, or overflowing extent / mismatched buffer length.
    InvalidFrame,
    /// Cell size of zero.
    InvalidCell,
    /// Cell morph requested across incompatible grids or font tables.
    IncompatibleMorph,
}

impl fmt::Display for TransitionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::DurationOutOfRange => "transition duration exceeds 5000 ms",
            Self::UnknownSetting => "unknown transition setting value",
            Self::InvalidFrame => "invalid or oversized transition frame",
            Self::InvalidCell => "transition cell size must be nonzero",
            Self::IncompatibleMorph => "per-cell morph requires compatible grids and a glyph remap",
        })
    }
}

impl std::error::Error for TransitionError {}

/// Validated transition parameters.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TransitionParams {
    kind: TransitionKind,
    duration_ms: u32,
    easing: Easing,
    direction: Direction,
    seed: u64,
    cell: (u32, u32),
    background: Option<[u8; 4]>,
}

impl TransitionParams {
    /// Creates parameters with a 350 ms default duration, 8x16 cells, and no background color.
    #[must_use]
    pub fn new(kind: TransitionKind, seed: u64) -> Self {
        Self {
            kind,
            duration_ms: DEFAULT_DURATION_MS,
            easing: Easing::EaseInOut,
            direction: Direction::LeftToRight,
            seed,
            cell: (8, 16),
            background: None,
        }
    }

    /// Sets the duration; zero is immediate.
    ///
    /// # Errors
    /// Returns [`TransitionError::DurationOutOfRange`] above 5000 ms.
    pub fn with_duration_ms(mut self, duration_ms: u32) -> Result<Self, TransitionError> {
        if duration_ms > MAX_DURATION_MS {
            return Err(TransitionError::DurationOutOfRange);
        }
        self.duration_ms = duration_ms;
        Ok(self)
    }

    /// Sets the easing curve.
    #[must_use]
    pub fn with_easing(mut self, easing: Easing) -> Self {
        self.easing = easing;
        self
    }

    /// Sets the direction.
    #[must_use]
    pub fn with_direction(mut self, direction: Direction) -> Self {
        self.direction = direction;
        self
    }

    /// Sets the cell size in output pixels used by per-cell kernels.
    ///
    /// # Errors
    /// Returns [`TransitionError::InvalidCell`] for a zero dimension.
    pub fn with_cell(mut self, width: u32, height: u32) -> Result<Self, TransitionError> {
        if width == 0 || height == 0 {
            return Err(TransitionError::InvalidCell);
        }
        self.cell = (width, height);
        Ok(self)
    }

    /// Sets a straight sRGBA8 color that stands in for a missing (absent) layer instead of
    /// transparency, for the optional background-color behavior.
    #[must_use]
    pub fn with_background(mut self, rgba: [u8; 4]) -> Self {
        self.background = Some(rgba);
        self
    }

    /// Returns the kernel family.
    #[must_use]
    pub const fn kind(&self) -> TransitionKind {
        self.kind
    }

    /// Returns the duration in milliseconds.
    #[must_use]
    pub const fn duration_ms(&self) -> u32 {
        self.duration_ms
    }

    /// Applies a motion policy: reduced motion becomes a short fade, safe disables glitch.
    #[must_use]
    pub fn with_policy(mut self, policy: MotionPolicy) -> Self {
        match policy {
            MotionPolicy::Full => {}
            MotionPolicy::Reduced => {
                self.kind = TransitionKind::Fade;
                self.duration_ms = self.duration_ms.min(REDUCED_MOTION_DURATION_MS);
            }
            MotionPolicy::Safe => {
                if self.kind == TransitionKind::Glitch {
                    self.kind = TransitionKind::Fade;
                }
            }
        }
        self
    }

    /// Q16 eased progress at `elapsed_ms`; zero duration is complete immediately (no division).
    #[must_use]
    pub fn progress(&self, elapsed_ms: u64) -> u32 {
        if self.duration_ms == 0 || elapsed_ms >= u64::from(self.duration_ms) {
            return ONE;
        }
        let t = ((elapsed_ms << 16) / u64::from(self.duration_ms)) as u32;
        self.easing.apply(t)
    }
}

/// An owned premultiplied RGBA8 final-output frame.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Frame {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

impl Frame {
    /// Creates a frame, validating extent and buffer length.
    ///
    /// # Errors
    /// Returns [`TransitionError::InvalidFrame`] for zero/oversized extents or a wrong length.
    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> Result<Self, TransitionError> {
        check_extent(width, height)?;
        if rgba.len() as u64 != u64::from(width) * u64::from(height) * 4 {
            return Err(TransitionError::InvalidFrame);
        }
        Ok(Self {
            width,
            height,
            rgba,
        })
    }

    /// Creates a solid frame from a straight sRGBA8 color (premultiplied on entry).
    ///
    /// # Errors
    /// Returns [`TransitionError::InvalidFrame`] for zero/oversized extents.
    pub fn solid(width: u32, height: u32, straight: [u8; 4]) -> Result<Self, TransitionError> {
        check_extent(width, height)?;
        let px = premultiply(straight);
        let mut rgba = Vec::with_capacity((width as usize) * (height as usize) * 4);
        for _ in 0..u64::from(width) * u64::from(height) {
            rgba.extend_from_slice(&px);
        }
        Ok(Self {
            width,
            height,
            rgba,
        })
    }

    /// Width in pixels.
    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Height in pixels.
    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Premultiplied RGBA8 bytes.
    #[must_use]
    pub fn pixels(&self) -> &[u8] {
        &self.rgba
    }

    fn at(&self, x: u32, y: u32, out_w: u32, out_h: u32) -> [u8; 4] {
        // Nearest-neighbor resample to the output extent; never reads outside the buffer.
        let sx = ((u64::from(x) * u64::from(self.width)) / u64::from(out_w)) as u32;
        let sy = ((u64::from(y) * u64::from(self.height)) / u64::from(out_h)) as u32;
        let i = ((sy.min(self.height - 1) as usize) * self.width as usize
            + sx.min(self.width - 1) as usize)
            * 4;
        [
            self.rgba[i],
            self.rgba[i + 1],
            self.rgba[i + 2],
            self.rgba[i + 3],
        ]
    }
}

fn check_extent(width: u32, height: u32) -> Result<(), TransitionError> {
    if width == 0
        || height == 0
        || width > MAX_EXTENT
        || height > MAX_EXTENT
        || u64::from(width) * u64::from(height) > MAX_PIXELS
    {
        return Err(TransitionError::InvalidFrame);
    }
    Ok(())
}

fn premultiply(c: [u8; 4]) -> [u8; 4] {
    let a = u32::from(c[3]);
    let m = |v: u8| ((u32::from(v) * a + 127) / 255) as u8;
    [m(c[0]), m(c[1]), m(c[2]), c[3]]
}

fn mix(old: [u8; 4], new: [u8; 4], coverage: u32) -> [u8; 4] {
    let mut out = [0u8; 4];
    for i in 0..4 {
        let v = u32::from(old[i]) * (255 - coverage) + u32::from(new[i]) * coverage;
        out[i] = ((v + 127) / 255) as u8;
    }
    out
}

fn hash(seed: u64, a: u32, b: u32) -> u32 {
    let mut z = seed ^ (u64::from(a) << 32 | u64::from(b)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    ((z ^ (z >> 31)) >> 32) as u32
}

fn h16(seed: u64, a: u32, b: u32) -> u32 {
    hash(seed, a, b) >> 16
}

const BAYER8: [[u8; 8]; 8] = [
    [0, 32, 8, 40, 2, 34, 10, 42],
    [48, 16, 56, 24, 50, 18, 58, 26],
    [12, 44, 4, 36, 14, 46, 6, 38],
    [60, 28, 52, 20, 62, 30, 54, 22],
    [3, 35, 11, 43, 1, 33, 9, 41],
    [51, 19, 59, 27, 49, 17, 57, 25],
    [15, 47, 7, 39, 13, 45, 5, 37],
    [63, 31, 55, 23, 61, 29, 53, 21],
];

/// Q16 threshold in `[0, 65536)` for a cell; the cell shows the new frame when `progress > it`.
fn value_noise(seed: u64, cx: u32, cy: u32) -> u32 {
    // Two-octave bilinear lattice noise at 4- and 2-cell scale, in 0..65535.
    let octave = |scale: u32, salt: u64| -> u32 {
        let (gx, gy) = (cx / scale, cy / scale);
        let (fx, fy) = ((cx % scale) * 65_536 / scale, (cy % scale) * 65_536 / scale);
        let v = |x: u32, y: u32| u64::from(h16(seed ^ salt, x, y));
        let lerp = |a: u64, b: u64, t: u32| (a * u64::from(65_536 - t) + b * u64::from(t)) >> 16;
        let top = lerp(v(gx, gy), v(gx + 1, gy), fx);
        let bot = lerp(v(gx, gy + 1), v(gx + 1, gy + 1), fx);
        lerp(top, bot, fy) as u32
    };
    ((octave(4, 0x1111) * 2 + octave(2, 0x2222)) / 3).min(65_535)
}

fn isqrt(n: u64) -> u64 {
    if n < 2 {
        return n;
    }
    let mut x = n;
    let mut y = x.div_ceil(2);
    while y < x {
        x = y;
        y = (x + n / x) / 2;
    }
    x
}

/// Soft edge coverage 0..=255 for position `u` (Q16) against an edge that sweeps past `1+band`.
fn soft_edge(progress: u32, u: u32) -> u32 {
    const BAND: u64 = (ONE / 8) as u64;
    let edge = u64::from(progress) * (u64::from(ONE) + BAND) / u64::from(ONE);
    if edge <= u64::from(u) {
        return 0;
    }
    ((edge - u64::from(u)) * 255 / BAND).min(255) as u32
}

fn axis_u(direction: Direction, x: u32, y: u32, w: u32, h: u32) -> u32 {
    let q = |v: u32, n: u32| {
        ((u64::from(v) * u64::from(ONE) + u64::from(ONE) / 2) / u64::from(n)) as u32
    };
    let q = |v: u32, n: u32| q(v, n).min(ONE - 1);
    match direction {
        Direction::LeftToRight => q(x, w),
        Direction::RightToLeft => ONE - 1 - q(x, w),
        Direction::TopToBottom => q(y, h),
        Direction::BottomToTop => ONE - 1 - q(y, h),
    }
}

/// Returns `(coverage 0..=255 of the new frame, new-frame x displacement)` for one pixel.
fn kernel(p: &TransitionParams, progress: u32, x: u32, y: u32, w: u32, h: u32) -> (u32, i64) {
    let (cw, ch) = p.cell;
    let (cx, cy) = (x / cw, y / ch);
    let seed = p.seed;
    let hard = |threshold: u32| if progress > threshold { 255 } else { 0 };
    match p.kind {
        TransitionKind::Fade => (((u64::from(progress) * 255) >> 16) as u32, 0),
        TransitionKind::OrderedDissolve => {
            let b = u32::from(BAYER8[(cy % 8) as usize][(cx % 8) as usize]);
            (hard(b * 1024 + 512), 0)
        }
        TransitionKind::RandomReveal => (hard(h16(seed, cx, cy)), 0),
        TransitionKind::NoiseDissolve => (hard(value_noise(seed, cx, cy)), 0),
        TransitionKind::Scanline => {
            // Quantize the sweep coordinate to whole cell lines along the wipe axis.
            let (qx, qy) = ((cx * cw).min(w - 1), (cy * ch).min(h - 1));
            (soft_edge(progress, axis_u(p.direction, qx, qy, w, h)), 0)
        }
        TransitionKind::Cascade => {
            let (qx, qy) = ((cx * cw).min(w - 1), (cy * ch).min(h - 1));
            let u = u64::from(axis_u(p.direction, qx, qy, w, h));
            let jitter = u64::from(h16(seed, cx, cy));
            // Delay in [0, 65536): 3/4 positional, 1/4 jitter; each cell fades over 1/4 of time.
            let delay = (u * 3 + jitter) / 4;
            let start = delay * 3 / 4;
            let p64 = u64::from(progress);
            (
                if p64 <= start {
                    0
                } else {
                    ((p64 - start) * 4 * 255 / u64::from(ONE)).min(255) as u32
                },
                0,
            )
        }
        TransitionKind::Radial => {
            let (hx, hy) = (i64::from(w) * 2, i64::from(h) * 2);
            let (dx, dy) = (
                (i64::from(x) * 4 + 2 - hx).abs(),
                (i64::from(y) * 4 + 2 - hy).abs(),
            );
            let (dx, dy) = (dx.unsigned_abs(), dy.unsigned_abs());
            let max = isqrt(
                hx.unsigned_abs() * hx.unsigned_abs() + hy.unsigned_abs() * hy.unsigned_abs(),
            )
            .max(1);
            let d =
                (isqrt(dx * dx + dy * dy) * u64::from(ONE) / max).min(u64::from(ONE) - 1) as u32;
            let u = match p.direction {
                Direction::LeftToRight | Direction::TopToBottom => d,
                Direction::RightToLeft | Direction::BottomToTop => ONE - 1 - d,
            };
            (soft_edge(progress, u), 0)
        }
        TransitionKind::Glitch => {
            // Row bands about two cells tall; each reveals at its own time, displaced while live.
            let band = y / (ch * 2);
            let start = h16(seed, band, 0x6C17) * 9 / 10;
            let window = ONE / 10;
            if progress <= start {
                (0, 0)
            } else if progress >= start + window {
                (255, 0)
            } else {
                let max_shift = i64::from((w / 16).max(1));
                let span = (max_shift * 2 + 1) as u32;
                let shift = i64::from(h16(seed, band, 0x5417) % span) - max_shift;
                (255, shift)
            }
        }
    }
}

/// Blends `outgoing` into `incoming` at `elapsed_ms` over an `out_w` x `out_h` output.
///
/// `None` for either side is the absent layer: transparent (the OS desktop shows through), or the
/// configured background color. Sources of any extent are resampled to the output extent, so no
/// glyph index, atlas, or surface of one source is ever interpreted against another.
///
/// # Errors
/// Returns [`TransitionError::InvalidFrame`] for an invalid output extent.
pub fn blend(
    params: &TransitionParams,
    outgoing: Option<&Frame>,
    incoming: Option<&Frame>,
    out_w: u32,
    out_h: u32,
    elapsed_ms: u64,
) -> Result<Frame, TransitionError> {
    check_extent(out_w, out_h)?;
    let progress = params.progress(elapsed_ms);
    let absent = params.background.map_or([0; 4], premultiply);
    let mut rgba = Vec::with_capacity((out_w as usize) * (out_h as usize) * 4);
    for y in 0..out_h {
        for x in 0..out_w {
            let (cov, dx) = kernel(params, progress, x, y, out_w, out_h);
            let old = outgoing.map_or(absent, |f| f.at(x, y, out_w, out_h));
            let px = match cov {
                0 => old,
                _ => {
                    let nx = (i64::from(x) + dx).clamp(0, i64::from(out_w) - 1) as u32;
                    let new = incoming.map_or(absent, |f| f.at(nx, y, out_w, out_h));
                    if cov == 255 { new } else { mix(old, new, cov) }
                }
            };
            rgba.extend_from_slice(&px);
        }
    }
    Frame::new(out_w, out_h, rgba)
}

/// Deterministic bake timestamp: elapsed milliseconds of frame `index` at `fps`, independent of
/// wall-clock event timing. Returns `None` for `fps == 0`.
#[must_use]
pub fn bake_time_ms(fps: u32, index: u64) -> Option<u64> {
    (fps != 0).then(|| index.saturating_mul(1000) / u64::from(fps))
}

/// Identity of a cell grid and the font table its glyph indices refer to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GridSignature {
    /// Columns.
    pub columns: u32,
    /// Rows.
    pub rows: u32,
    /// Font table identity.
    pub font: u64,
}

/// Permits a per-cell morph only for identical dimensions, and for a different font table only
/// with an explicit glyph remap.
///
/// # Errors
/// Returns [`TransitionError::IncompatibleMorph`] otherwise; callers fall back to [`blend`].
pub fn check_cell_morph(
    from: GridSignature,
    to: GridSignature,
    has_glyph_remap: bool,
) -> Result<(), TransitionError> {
    if from.columns != to.columns || from.rows != to.rows {
        return Err(TransitionError::IncompatibleMorph);
    }
    if from.font != to.font && !has_glyph_remap {
        return Err(TransitionError::IncompatibleMorph);
    }
    Ok(())
}

/// Pixels held by one blended output plus its two retained sources, for overlap admission.
#[must_use]
pub fn overlap_bytes(outgoing: (u32, u32), incoming: (u32, u32), output: (u32, u32)) -> u64 {
    let b = |(w, h): (u32, u32)| u64::from(w) * u64::from(h) * 4;
    b(outgoing) + b(incoming) + b(output)
}
