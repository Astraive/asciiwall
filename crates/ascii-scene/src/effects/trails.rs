//! Decaying, generation-tagged character trails and the bounded pointer trail.
//!
//! Stage: character-space temporal effect, executed at its position in the stable graph order.
//!
//! # Decay rule
//!
//! Time is quantised to fixed steps of `1/TRAIL_STEPS_PER_SECOND` seconds, so the result does not
//! depend on the host frame rate. With `factor = round(decay * 65536)` each step maps an alpha
//! channel `a` to `(a * factor) >> 16` (truncating). Because `decay <= 0.99` the alpha strictly
//! decreases while non-zero, so history can never be immortal; `decay == 0` is the identity (no
//! history is kept at all) and a trail cell whose foreground and background alpha both reach zero
//! becomes blank and contributes nothing.
//!
//! # History validity
//!
//! History is tagged by source generation, grid, font table and timeline epoch. Any change, a
//! seek backwards in time, or a gap long enough to fully decay the history clears it before the
//! first incompatible frame, so glyphs are never reinterpreted under a different tag.

use std::collections::VecDeque;

use ascii_core::{Error, GridSize, MalformedReason};

use ascii_core::is_supported_single_cell_scalar;

use crate::nodes::{CharCell, CharFrame};

/// Fixed decay steps per second of active simulation time.
pub const TRAIL_STEPS_PER_SECOND: u64 = 60;
/// Largest accepted decay; below one so history always expires.
pub const MAX_TRAIL_DECAY: f64 = 0.99;
/// Registry default decay.
pub const DEFAULT_TRAIL_DECAY: f64 = 0.8;
/// Gaps at least this many steps long clear history (0.99^1024 decays every alpha to zero).
pub const MAX_DECAY_STEPS: u64 = 1024;
/// Hard ceiling for the pointer-trail ring capacity.
pub const MAX_POINTER_TRAIL_CAPACITY: u16 = 256;
/// Hard ceiling for the pointer-trail lifetime in milliseconds.
pub const MAX_POINTER_TRAIL_LIFETIME_MS: u32 = 10_000;
/// Hard ceiling for pointer-trail spacing and teleport distance in cells.
pub const MAX_POINTER_TRAIL_CELLS: u16 = 256;

fn invalid() -> Error {
    Error::Malformed(MalformedReason::InvalidConfiguration)
}

/// Simulation step containing `time_millis`.
#[must_use]
pub const fn step_at(time_millis: u64) -> u64 {
    time_millis.saturating_mul(TRAIL_STEPS_PER_SECOND) / 1000
}

/// Smallest millisecond timestamp that lies in `step`.
#[must_use]
pub const fn millis_for_step(step: u64) -> u64 {
    step.saturating_mul(1000).div_ceil(TRAIL_STEPS_PER_SECOND)
}

/// Validated trail configuration.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TrailConfig {
    enabled: bool,
    decay_q16: u32,
}

impl TrailConfig {
    /// Validates before any resource is allocated: decay must be finite and within `0..=0.99`.
    pub fn new(enabled: bool, decay: f64) -> Result<Self, Error> {
        if !decay.is_finite() || !(0.0..=MAX_TRAIL_DECAY).contains(&decay) {
            return Err(invalid());
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let decay_q16 = (decay * 65536.0).round() as u32;
        Ok(Self { enabled, decay_q16 })
    }

    pub(crate) const fn from_q16(decay_q16: u32) -> Self {
        Self {
            enabled: true,
            decay_q16,
        }
    }

    /// Safe preset: trails off.
    #[must_use]
    pub const fn off() -> Self {
        Self {
            enabled: false,
            decay_q16: 52429,
        }
    }

    /// Soft trail preset: decay 0.8.
    #[must_use]
    pub const fn soft() -> Self {
        Self {
            enabled: true,
            decay_q16: 52429,
        }
    }

    /// Reduced-motion override: trails are disabled without touching any saved setting.
    #[must_use]
    pub const fn effective(self, reduced_motion: bool) -> Self {
        Self {
            enabled: self.enabled && !reduced_motion,
            decay_q16: self.decay_q16,
        }
    }

    #[must_use]
    pub const fn enabled(self) -> bool {
        self.enabled
    }

    /// Decay as Q16 fixed point.
    #[must_use]
    pub const fn decay_q16(self) -> u32 {
        self.decay_q16
    }

    /// True when the operator is the identity and needs no history.
    #[must_use]
    pub const fn is_identity(self) -> bool {
        !self.enabled || self.decay_q16 == 0
    }
}

/// Identity under which retained history is valid.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TrailTag {
    pub source_generation: u64,
    pub grid: GridSize,
    pub font_fingerprint: u64,
    pub timeline_epoch: u64,
}

/// Retained previous output plus the step it was produced at.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TrailHistory {
    frame: CharFrame,
    step: u64,
}

impl TrailHistory {
    pub(crate) fn bytes(&self) -> usize {
        std::mem::size_of_val(self.frame.cells())
    }
}

fn decay_table(decay_q16: u32, steps: u64) -> [u8; 256] {
    let mut table = [0_u8; 256];
    for (alpha, slot) in table.iter_mut().enumerate() {
        #[allow(clippy::cast_possible_truncation)]
        {
            *slot = alpha as u8;
        }
    }
    for _ in 0..steps {
        for slot in &mut table {
            #[allow(clippy::cast_possible_truncation)]
            {
                *slot = ((u32::from(*slot) * decay_q16) >> 16) as u8;
            }
        }
    }
    table
}

/// Blends `input` over decayed history. Returns the output and the history to retain (none when
/// the operator is the identity). Trail cells never overwrite non-blank input cells.
pub(crate) fn blend(
    input: &CharFrame,
    history: Option<&TrailHistory>,
    config: TrailConfig,
    time_millis: u64,
) -> (CharFrame, Option<TrailHistory>) {
    if config.is_identity() {
        return (input.clone(), None);
    }
    let step = step_at(time_millis);
    let mut out = input.clone();
    let usable = history.filter(|history| {
        history.frame.grid() == input.grid()
            && step >= history.step
            && step - history.step < MAX_DECAY_STEPS
    });
    if let Some(history) = usable {
        let table = decay_table(config.decay_q16, step - history.step);
        for (cell, previous) in out.cells.iter_mut().zip(history.frame.cells()) {
            if cell.is_blank() && !previous.is_blank() {
                let fg_alpha = table[usize::from(previous.fg[3])];
                let bg_alpha = table[usize::from(previous.bg[3])];
                if fg_alpha > 0 || bg_alpha > 0 {
                    let mut fg = previous.fg;
                    let mut bg = previous.bg;
                    fg[3] = fg_alpha;
                    bg[3] = bg_alpha;
                    *cell = CharCell {
                        ch: previous.ch,
                        fg,
                        bg,
                    };
                } else {
                    *cell = CharCell::BLANK;
                }
            }
        }
    }
    let retained = TrailHistory {
        frame: out.clone(),
        step,
    };
    (out, Some(retained))
}

/// Standalone trail operator with explicit tag handling (used by previews and bake).
#[derive(Clone, Debug)]
pub struct TrailState {
    config: TrailConfig,
    tag: Option<TrailTag>,
    history: Option<TrailHistory>,
}

impl TrailState {
    #[must_use]
    pub const fn new(config: TrailConfig) -> Self {
        Self {
            config,
            tag: None,
            history: None,
        }
    }

    /// Replaces the configuration; becoming disabled/identity releases history immediately.
    pub fn set_config(&mut self, config: TrailConfig) {
        self.config = config;
        if config.is_identity() {
            self.clear();
        }
    }

    /// Clears all history (privacy/session lock boundary, seek, reset).
    pub fn clear(&mut self) {
        self.history = None;
        self.tag = None;
    }

    /// Applies the operator for one frame at active simulation time `time_millis`.
    pub fn apply(&mut self, input: &CharFrame, tag: TrailTag, time_millis: u64) -> CharFrame {
        if self.tag != Some(tag) {
            self.history = None;
            self.tag = Some(tag);
        }
        let (out, retained) = blend(input, self.history.as_ref(), self.config, time_millis);
        self.history = retained;
        out
    }

    #[must_use]
    pub const fn has_history(&self) -> bool {
        self.history.is_some()
    }

    /// Bytes retained by history.
    #[must_use]
    pub fn history_bytes(&self) -> usize {
        self.history.as_ref().map_or(0, TrailHistory::bytes)
    }
}

/// Validated pointer-trail configuration.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PointerTrailConfig {
    capacity: u16,
    lifetime_ms: u32,
    spacing_cells: u16,
    teleport_cells: u16,
    opacity_q8: u16,
}

impl PointerTrailConfig {
    pub fn new(
        capacity: u16,
        lifetime_ms: u32,
        spacing_cells: u16,
        teleport_cells: u16,
        opacity: f64,
    ) -> Result<Self, Error> {
        if !(1..=MAX_POINTER_TRAIL_CAPACITY).contains(&capacity)
            || !(1..=MAX_POINTER_TRAIL_LIFETIME_MS).contains(&lifetime_ms)
            || !(1..=MAX_POINTER_TRAIL_CELLS).contains(&spacing_cells)
            || !(1..=MAX_POINTER_TRAIL_CELLS).contains(&teleport_cells)
            || !opacity.is_finite()
            || !(0.0..=1.0).contains(&opacity)
        {
            return Err(invalid());
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let opacity_q8 = (opacity * 256.0).round() as u16;
        Ok(Self {
            capacity,
            lifetime_ms,
            spacing_cells,
            teleport_cells,
            opacity_q8,
        })
    }

    /// Safe short trail: 16 points, 400 ms, one-cell spacing.
    #[must_use]
    pub const fn short() -> Self {
        Self {
            capacity: 16,
            lifetime_ms: 400,
            spacing_cells: 1,
            teleport_cells: 32,
            opacity_q8: 154,
        }
    }

    #[must_use]
    pub const fn capacity(self) -> u16 {
        self.capacity
    }

    /// Upper bound on bytes the ring can ever hold.
    #[must_use]
    pub const fn max_bytes(self) -> usize {
        self.capacity as usize * std::mem::size_of::<TrailPoint>()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct TrailPoint {
    column: i32,
    row: i32,
    time_millis: u64,
}

/// Bounded ring buffer of recent pointer cells. A disabled trail allocates nothing.
#[derive(Clone, Debug)]
pub struct PointerTrail {
    config: Option<PointerTrailConfig>,
    points: VecDeque<TrailPoint>,
}

impl PointerTrail {
    /// Disabled trail: no storage.
    #[must_use]
    pub const fn disabled() -> Self {
        Self {
            config: None,
            points: VecDeque::new(),
        }
    }

    #[must_use]
    pub fn new(config: PointerTrailConfig) -> Self {
        Self {
            config: Some(config),
            points: VecDeque::with_capacity(usize::from(config.capacity)),
        }
    }

    /// Releases all storage and disables the trail.
    pub fn release(&mut self) {
        *self = Self::disabled();
    }

    /// Drops all points but keeps the configuration (lock boundary, feed resume).
    pub fn reset(&mut self) {
        self.points.clear();
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.points.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }

    /// Allocated capacity in points (0 when disabled).
    #[must_use]
    pub fn allocated_capacity(&self) -> usize {
        self.points.capacity()
    }

    /// Records a pointer sample. Samples closer than the spacing to the previous kept point are
    /// dropped; a jump beyond the teleport distance or a time reversal restarts interpolation.
    pub fn push(&mut self, column: i32, row: i32, time_millis: u64) {
        let Some(config) = self.config else { return };
        if let Some(last) = self.points.back() {
            let distance = column.abs_diff(last.column).max(row.abs_diff(last.row));
            if time_millis < last.time_millis || distance > u32::from(config.teleport_cells) {
                self.points.clear();
            } else if distance < u32::from(config.spacing_cells) {
                return;
            }
        }
        if self.points.len() >= usize::from(config.capacity) {
            self.points.pop_front();
        }
        self.points.push_back(TrailPoint {
            column,
            row,
            time_millis,
        });
    }

    /// Expires old points, then stamps live points onto blank in-bounds cells with linearly
    /// fading alpha. Returns the number of cells written.
    pub fn stamp(
        &mut self,
        frame: &mut CharFrame,
        time_millis: u64,
        glyph: char,
        rgb: [u8; 3],
    ) -> usize {
        let Some(config) = self.config else { return 0 };
        if !is_supported_single_cell_scalar(glyph) {
            return 0;
        }
        let lifetime = u64::from(config.lifetime_ms);
        while self
            .points
            .front()
            .is_some_and(|point| time_millis.saturating_sub(point.time_millis) >= lifetime)
        {
            self.points.pop_front();
        }
        let columns = frame.grid().columns();
        let mut written = 0;
        for point in &self.points {
            let (Ok(column), Ok(row)) = (u32::try_from(point.column), u32::try_from(point.row))
            else {
                continue;
            };
            if column >= columns || row >= frame.grid().rows() {
                continue;
            }
            let age = time_millis.saturating_sub(point.time_millis);
            let remaining = lifetime.saturating_sub(age);
            let alpha = u64::from(config.opacity_q8) * remaining / lifetime;
            let alpha = u8::try_from(alpha.min(255)).unwrap_or(255);
            let index = row as usize * columns as usize + column as usize;
            if alpha > 0 && frame.cells[index].is_blank() {
                frame.cells[index] = CharCell {
                    ch: glyph,
                    fg: [rgb[0], rgb[1], rgb[2], alpha],
                    bg: [0, 0, 0, 0],
                };
                written += 1;
            }
        }
        written
    }
}
