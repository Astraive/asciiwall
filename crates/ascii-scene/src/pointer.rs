//! Scene-side pointer reactions with bounded timing and history (INT-001).
//!
//! [`PointerReactions::step`] is called exactly once per fixed simulation step with the pointer
//! state the host coalesced for that step (latest position plus ordered button transitions), so
//! a 1000 Hz feed never raises the simulation rate. Velocity is integrated over the fixed step
//! duration, never as an impulse per host message, and is clamped. A stall, teleport, output
//! change, feed resumption or explicit reset (pause, lock, reattach) clears the trail so no
//! interpolation spans the gap. Button presses create effects through a token bucket refilled by
//! simulation time, so a click storm cannot create unbounded effects; a repeated press of an
//! already held button recovers the missed release. Preview-only input is labeled as such.
//!
//! All state is fixed-size: no allocation happens per step and no raw device data is retained.

use ascii_core::MonitorId;

use crate::snapshots::{NormalizedButtonEvent, NormalizedPoint};

/// Maximum trail points retained.
pub const MAX_TRAIL_POINTS: usize = 64;
/// Maximum button transitions considered in one simulation step.
pub const MAX_STEP_BUTTON_EVENTS: usize = 32;
const KNOWN_BUTTONS: u8 = 0x1f;
const MILLI: u32 = 1000;

/// Invalid reaction configuration.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PointerReactionError {
    /// Trail length must be `1..=MAX_TRAIL_POINTS`.
    TrailLength,
    /// Stall threshold, speed limit and effect rate must be nonzero.
    ZeroLimit,
    /// Effect burst must be nonzero.
    ZeroBurst,
}

/// Bounds for pointer reactions.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PointerReactionConfig {
    trail_points: usize,
    max_speed_q16_per_second: u32,
    stall_ms: u32,
    teleport_q16: u16,
    effect_burst: u8,
    effects_per_second: u16,
}

impl PointerReactionConfig {
    /// Validates bounds.
    ///
    /// # Errors
    /// Rejects an empty or oversized trail, zero limits and a zero burst.
    pub const fn new(
        trail_points: usize,
        max_speed_q16_per_second: u32,
        stall_ms: u32,
        teleport_q16: u16,
        effect_burst: u8,
        effects_per_second: u16,
    ) -> Result<Self, PointerReactionError> {
        if trail_points == 0 || trail_points > MAX_TRAIL_POINTS {
            return Err(PointerReactionError::TrailLength);
        }
        if max_speed_q16_per_second == 0 || stall_ms == 0 || effects_per_second == 0 {
            return Err(PointerReactionError::ZeroLimit);
        }
        if effect_burst == 0 {
            return Err(PointerReactionError::ZeroBurst);
        }
        Ok(Self {
            trail_points,
            max_speed_q16_per_second,
            stall_ms,
            teleport_q16,
            effect_burst,
            effects_per_second,
        })
    }

    /// Defaults: 16-point trail, four scene widths per second, 250 ms stall, half-scene teleport,
    /// four-effect burst refilled at eight effects per second.
    #[must_use]
    pub const fn standard() -> Self {
        Self {
            trail_points: 16,
            max_speed_q16_per_second: 4 * 65_536,
            stall_ms: 250,
            teleport_q16: 32_768,
            effect_burst: 4,
            effects_per_second: 8,
        }
    }
}

/// Availability of the pointer feed for this step.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PointerFeed {
    /// Consented global observation.
    Global,
    /// Synthetic editor-local preview; global observation is not enabled.
    PreviewOnly,
    /// Feed denied, revoked, locked, paused or otherwise unavailable.
    Unavailable,
}

/// Pointer state coalesced by the host for one simulation step.
#[derive(Clone, Copy, Debug)]
pub struct PointerInput<'a> {
    /// Monotonic time of the newest sample in this step.
    pub at_ms: u64,
    pub feed: PointerFeed,
    pub output: Option<MonitorId>,
    /// Latest known scene position; unknown stays `None`.
    pub position: Option<NormalizedPoint>,
    /// Button transitions in arrival order.
    pub buttons: &'a [NormalizedButtonEvent],
}

/// Why the trail was reset this step.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TrailReset {
    /// The pointer jumped beyond the teleport distance.
    Teleport,
    /// The pointer moved to another output.
    OutputChanged,
    /// The feed resumed after being unavailable or unknown.
    FeedResumed,
    /// No sample arrived within the stall threshold.
    Stall,
    /// The feed became unavailable or the host reset interaction state.
    Cleared,
}

/// Result of one simulation step.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PointerReactionStep {
    /// Position used for this step, if known.
    pub position: Option<NormalizedPoint>,
    /// Clamped velocity in Q0.16 scene units per second.
    pub velocity_q16_per_second: (i32, i32),
    /// Trail reset applied this step.
    pub trail_reset: Option<TrailReset>,
    /// Effects created by presses this step.
    pub effects: u8,
    /// Presses that were rate-limited, malformed or beyond the per-step bound.
    pub effects_suppressed: u8,
    /// Missed releases recovered this step.
    pub recovered_releases: u8,
    /// Buttons held after this step.
    pub held_buttons: u8,
    /// Input came from a synthetic preview, not global observation.
    pub preview_only: bool,
}

/// Counters for audit and tests.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PointerReactionStats {
    pub steps: u64,
    pub trail_resets: u64,
    pub effects: u64,
    pub effects_suppressed: u64,
}

/// Fixed-size pointer reaction state for one scene.
#[derive(Clone, Debug)]
pub struct PointerReactions {
    config: PointerReactionConfig,
    trail: [NormalizedPoint; MAX_TRAIL_POINTS],
    trail_head: usize,
    trail_len: usize,
    last: Option<(MonitorId, NormalizedPoint, u64)>,
    held: u8,
    tokens_milli: u32,
    stats: PointerReactionStats,
}

impl PointerReactions {
    /// Creates empty reaction state with a full effect bucket.
    #[must_use]
    pub const fn new(config: PointerReactionConfig) -> Self {
        Self {
            config,
            trail: [NormalizedPoint::new(0, 0); MAX_TRAIL_POINTS],
            trail_head: 0,
            trail_len: 0,
            last: None,
            held: 0,
            tokens_milli: config.effect_burst as u32 * MILLI,
            stats: PointerReactionStats {
                steps: 0,
                trail_resets: 0,
                effects: 0,
                effects_suppressed: 0,
            },
        }
    }

    /// Clears trail, last position and held buttons (pause, lock, reattach, feed withdrawal).
    /// Returns true when any interaction state was retained.
    pub fn reset(&mut self) -> bool {
        let retained = self.trail_len > 0 || self.last.is_some() || self.held != 0;
        self.trail_len = 0;
        self.trail_head = 0;
        self.last = None;
        self.held = 0;
        if retained {
            self.stats.trail_resets = self.stats.trail_resets.saturating_add(1);
        }
        retained
    }

    /// Trail points, oldest first.
    pub fn trail(&self) -> impl Iterator<Item = NormalizedPoint> + '_ {
        let start = (self.trail_head + MAX_TRAIL_POINTS - self.trail_len) % MAX_TRAIL_POINTS;
        (0..self.trail_len).map(move |offset| self.trail[(start + offset) % MAX_TRAIL_POINTS])
    }

    /// Number of retained trail points.
    #[must_use]
    pub const fn trail_len(&self) -> usize {
        self.trail_len
    }

    /// Buttons currently held.
    #[must_use]
    pub const fn held_buttons(&self) -> u8 {
        self.held
    }

    /// Audit counters.
    #[must_use]
    pub const fn stats(&self) -> PointerReactionStats {
        self.stats
    }

    /// Advances one fixed simulation step of `step_ms` (zero is treated as one millisecond).
    pub fn step(&mut self, step_ms: u32, input: &PointerInput<'_>) -> PointerReactionStep {
        let step_ms = step_ms.max(1);
        self.stats.steps = self.stats.steps.saturating_add(1);
        self.refill(step_ms);
        let preview_only = input.feed == PointerFeed::PreviewOnly;
        if input.feed == PointerFeed::Unavailable {
            let cleared = self.reset();
            return PointerReactionStep {
                position: None,
                velocity_q16_per_second: (0, 0),
                trail_reset: cleared.then_some(TrailReset::Cleared),
                effects: 0,
                effects_suppressed: 0,
                recovered_releases: 0,
                held_buttons: 0,
                preview_only: false,
            };
        }

        let mut reset = None;
        let mut velocity = (0, 0);
        match (input.output.zip(input.position), self.last) {
            (Some((output, position)), Some((last_output, last_position, last_at))) => {
                let gap = input.at_ms.saturating_sub(last_at);
                if last_output != output {
                    reset = Some(TrailReset::OutputChanged);
                } else if gap > u64::from(self.config.stall_ms) {
                    reset = Some(TrailReset::Stall);
                } else if distance_exceeds(last_position, position, self.config.teleport_q16) {
                    reset = Some(TrailReset::Teleport);
                } else {
                    velocity = self.velocity(last_position, position, step_ms);
                }
                if reset.is_some() {
                    self.clear_trail();
                }
                self.last = Some((output, position, input.at_ms));
                self.push_trail(position);
            }
            (Some((output, position)), None) => {
                // First sample, or the first after withdrawal/reset: never interpolate across it.
                reset = Some(TrailReset::FeedResumed);
                self.clear_trail();
                self.last = Some((output, position, input.at_ms));
                self.push_trail(position);
            }
            (None, _) => {
                // Unknown position: keep no stale location for interaction.
                if self.last.take().is_some() || self.trail_len > 0 {
                    self.clear_trail();
                    reset = Some(TrailReset::Cleared);
                }
            }
        }
        if reset.is_some() {
            self.stats.trail_resets = self.stats.trail_resets.saturating_add(1);
        }

        let (effects, suppressed, recovered) = self.buttons(input.buttons);
        PointerReactionStep {
            position: self.last.map(|(_, position, _)| position),
            velocity_q16_per_second: velocity,
            trail_reset: reset,
            effects,
            effects_suppressed: suppressed,
            recovered_releases: recovered,
            held_buttons: self.held,
            preview_only,
        }
    }

    fn refill(&mut self, step_ms: u32) {
        let cap = u32::from(self.config.effect_burst) * MILLI;
        let added = u32::from(self.config.effects_per_second).saturating_mul(step_ms);
        self.tokens_milli = self.tokens_milli.saturating_add(added).min(cap);
    }

    fn velocity(&self, from: NormalizedPoint, to: NormalizedPoint, step_ms: u32) -> (i32, i32) {
        let limit = i64::from(self.config.max_speed_q16_per_second);
        let per_second = |a: u16, b: u16| -> i32 {
            let delta = i64::from(b) - i64::from(a);
            let speed = delta * 1000 / i64::from(step_ms);
            // Bounded by the clamp, so the narrowing cannot truncate.
            speed.clamp(-limit, limit) as i32
        };
        (
            per_second(from.x_q16(), to.x_q16()),
            per_second(from.y_q16(), to.y_q16()),
        )
    }

    fn buttons(&mut self, events: &[NormalizedButtonEvent]) -> (u8, u8, u8) {
        let mut effects = 0u8;
        let mut suppressed = 0u8;
        let mut recovered = 0u8;
        for (index, event) in events.iter().enumerate() {
            let mask = event.button();
            let valid = mask != 0 && mask & !KNOWN_BUTTONS == 0 && mask.is_power_of_two();
            if index >= MAX_STEP_BUTTON_EVENTS || !valid {
                if event.pressed() {
                    suppressed = suppressed.saturating_add(1);
                }
                continue;
            }
            if !event.pressed() {
                self.held &= !mask;
                continue;
            }
            if self.held & mask != 0 {
                // A press while held means its release was missed: recover, then press again.
                recovered = recovered.saturating_add(1);
            }
            self.held |= mask;
            if self.tokens_milli >= MILLI {
                self.tokens_milli -= MILLI;
                effects = effects.saturating_add(1);
            } else {
                suppressed = suppressed.saturating_add(1);
            }
        }
        self.stats.effects = self.stats.effects.saturating_add(u64::from(effects));
        self.stats.effects_suppressed = self
            .stats
            .effects_suppressed
            .saturating_add(u64::from(suppressed));
        (effects, suppressed, recovered)
    }

    fn clear_trail(&mut self) {
        self.trail_len = 0;
        self.trail_head = 0;
    }

    fn push_trail(&mut self, point: NormalizedPoint) {
        self.trail[self.trail_head] = point;
        self.trail_head = (self.trail_head + 1) % MAX_TRAIL_POINTS;
        self.trail_len = (self.trail_len + 1).min(self.config.trail_points);
    }
}

fn distance_exceeds(a: NormalizedPoint, b: NormalizedPoint, limit: u16) -> bool {
    let dx = u64::from(a.x_q16().abs_diff(b.x_q16()));
    let dy = u64::from(a.y_q16().abs_diff(b.y_q16()));
    dx * dx + dy * dy > u64::from(limit) * u64::from(limit)
}
