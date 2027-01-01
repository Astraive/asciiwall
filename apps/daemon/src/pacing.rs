// Frame pacing and idle policy of the daemon loop (APP-001, budgets E1, E2, E4, E5 and E8).
//
// The loop never sleeps or spins. After each iteration it computes how long it may block in
// `MsgWaitForMultipleObjectsEx`:
//
// - animating on at least one visible display: until the next frame slot of the fps cap
//   (`playback.fps`, or `power.battery-fps` on battery), on a high-resolution waitable timer;
// - visible but not animating (user pause, static content, a frame that did not change),
//   hidden, or paused by policy: only the coalesced housekeeping timeout (at least one second)
//   or the idle-trim deadline, whichever is first; messages, IPC requests and settings changes
//   wake the loop at once;
// - recovering (no live surface yet, an attach retry pending): the short recovery cadence the
//   Windows host needs.
//
// Frame slots sit on a fixed grid from the first frame, so timer rounding never lowers the
// average rate, and a late frame skips the missed slots instead of bursting to catch up.

use std::time::{Duration, Instant};

/// Coalesced housekeeping while nothing animates (E1: at most one wakeup per second, with room
/// for one wake by the foreground app per period, see `visibility::LOCATION_REST_IDLE`).
pub(crate) const HOUSEKEEPING: Duration = Duration::from_millis(2500);
/// Cadence while the host recovers or a display waits for its first surface.
pub(crate) const RECOVERY_CADENCE: Duration = Duration::from_millis(500);
/// Continuous hidden time before caches and the working set are trimmed (E1).
pub(crate) const TRIM_AFTER_HIDDEN: Duration = Duration::from_secs(30);

/// Paces animation frames to a cap.
#[derive(Clone, Debug)]
pub(crate) struct FramePacer {
    period: Option<Duration>,
    next: Option<Instant>,
    /// Slots skipped because a frame came more than one period late (measurement stats).
    skipped: u64,
}

impl FramePacer {
    /// `fps` zero means no animation frames at all.
    pub(crate) fn new(fps: u32) -> Self {
        Self {
            period: period(fps),
            next: None,
            skipped: 0,
        }
    }

    /// Changes the cap; the next frame may run at once.
    pub(crate) fn set_fps(&mut self, fps: u32) {
        let period = period(fps);
        if period != self.period {
            self.period = period;
            self.next = None;
        }
    }

    /// The current frame period, `None` when the cap is zero.
    pub(crate) fn period(&self) -> Option<Duration> {
        self.period
    }

    /// Forgets the schedule, for example after the wallpaper was hidden: the first frame after a
    /// resume runs at once (E8 resume budget).
    pub(crate) fn reset(&mut self) {
        self.next = None;
    }

    /// Whether an animation frame is due at `now`.
    pub(crate) fn due(&self, now: Instant) -> bool {
        self.period.is_some() && self.next.is_none_or(|next| now >= next)
    }

    /// Records a frame produced at `now` and schedules the next slot on the grid.
    pub(crate) fn frame_done(&mut self, now: Instant) {
        let Some(period) = self.period else {
            return;
        };
        let mut next = self.next.map_or(now + period, |slot| slot + period);
        if next <= now {
            // Late: skip the missed slots instead of presenting a burst.
            let behind = now.duration_since(next);
            let skipped = behind.as_nanos() / period.as_nanos().max(1) + 1;
            next += period * u32::try_from(skipped).unwrap_or(u32::MAX);
            self.skipped = self
                .skipped
                .saturating_add(u64::try_from(skipped).unwrap_or(u64::MAX));
        }
        self.next = Some(next);
    }

    /// Slots skipped so far because frames ran late.
    pub(crate) fn skipped(&self) -> u64 {
        self.skipped
    }

    /// Time until the next slot, zero when due.
    pub(crate) fn until_next(&self, now: Instant) -> Option<Duration> {
        self.period?;
        Some(
            self.next
                .map_or(Duration::ZERO, |next| next.saturating_duration_since(now)),
        )
    }
}

fn period(fps: u32) -> Option<Duration> {
    (fps > 0).then(|| Duration::from_nanos(1_000_000_000 / u64::from(fps.min(240))))
}

/// What the loop is doing, for the wait decision.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LoopState {
    /// At least one visible display advances a time-based scene.
    Animating,
    /// Live, but nothing to animate: paused, hidden, static or zero cap.
    Idle,
    /// No live surface yet, or a display waits for its first surface.
    Recovering,
}

/// How long the loop may block. `None` blocks until a message, IPC wake or settings change.
/// `deadline` is the next one-shot event the loop owes (the idle trim, or a visibility change
/// waiting for its pause or resume delay).
pub(crate) fn wait_timeout(
    state: LoopState,
    pacer: &FramePacer,
    now: Instant,
    deadline: Option<Instant>,
) -> Option<Duration> {
    let base = match state {
        LoopState::Animating => pacer.until_next(now).or(Some(HOUSEKEEPING)),
        LoopState::Idle => Some(HOUSEKEEPING),
        LoopState::Recovering => Some(RECOVERY_CADENCE),
    };
    let trim = deadline.map(|at| at.saturating_duration_since(now));
    match (base, trim) {
        (Some(base), Some(trim)) => Some(base.min(trim)),
        (base, trim) => base.or(trim),
    }
}

/// Tracks continuous hidden time and fires the idle trim once per hidden stretch.
#[derive(Clone, Debug)]
pub(crate) struct IdleTrim {
    after: Duration,
    hidden_since: Option<Instant>,
    trimmed: bool,
    trims: u64,
}

impl Default for IdleTrim {
    fn default() -> Self {
        Self::after(TRIM_AFTER_HIDDEN)
    }
}

impl IdleTrim {
    /// Trims after `after` hidden instead of [`TRIM_AFTER_HIDDEN`]; only the `resuming`
    /// measurement state shortens it.
    pub(crate) fn after(after: Duration) -> Self {
        Self {
            after,
            hidden_since: None,
            trimmed: false,
            trims: 0,
        }
    }

    /// Feeds the current state. Returns true exactly once, when the wallpaper has been hidden
    /// (or paused) without interruption for the trim delay.
    pub(crate) fn observe(&mut self, hidden: bool, now: Instant) -> bool {
        if !hidden {
            self.hidden_since = None;
            self.trimmed = false;
            return false;
        }
        let since = *self.hidden_since.get_or_insert(now);
        if !self.trimmed && now.duration_since(since) >= self.after {
            self.trimmed = true;
            self.trims += 1;
            return true;
        }
        false
    }

    /// When the pending trim is due, if one is pending.
    pub(crate) fn deadline(&self) -> Option<Instant> {
        (!self.trimmed)
            .then_some(self.hidden_since?)
            .map(|since| since + self.after)
    }

    /// How many trims ran.
    pub(crate) fn trims(&self) -> u64 {
        self.trims
    }
}

#[cfg(test)]
mod pacing_tests {
    use super::*;

    #[test]
    fn the_cap_paces_frames_on_a_fixed_grid() {
        let start = Instant::now();
        let mut pacer = FramePacer::new(30);
        let period = pacer.period().unwrap();
        assert!(pacer.due(start));
        pacer.frame_done(start);
        assert!(!pacer.due(start + period / 2));
        assert_eq!(pacer.until_next(start), Some(period));
        // A frame produced a little late keeps the grid: the next slot is still start + 2p.
        let late = start + period + Duration::from_millis(5);
        assert!(pacer.due(late));
        pacer.frame_done(late);
        assert_eq!(pacer.until_next(late), Some(start + 2 * period - late));
        // Over 90 slots (about three simulated seconds) at exact wakeups, exactly 90 frames
        // are produced: the cap is never exceeded and timer rounding never loses a slot.
        let mut pacer = FramePacer::new(30);
        let mut frames = 0;
        let mut now = start;
        while now < start + period * 90 {
            if pacer.due(now) {
                pacer.frame_done(now);
                frames += 1;
            }
            now += pacer.until_next(now).unwrap().max(Duration::from_millis(1));
        }
        assert_eq!(frames, 90);
    }

    #[test]
    fn a_long_stall_skips_missed_slots_instead_of_bursting() {
        let start = Instant::now();
        let mut pacer = FramePacer::new(10);
        pacer.frame_done(start);
        let stalled = start + Duration::from_millis(1_050);
        pacer.frame_done(stalled);
        let next = pacer.until_next(stalled).unwrap();
        assert!(next > Duration::ZERO && next <= Duration::from_millis(100));
    }

    #[test]
    fn a_zero_cap_never_schedules_frames() {
        let now = Instant::now();
        let pacer = FramePacer::new(0);
        assert!(!pacer.due(now));
        assert_eq!(pacer.until_next(now), None);
        assert_eq!(
            wait_timeout(LoopState::Animating, &pacer, now, None),
            Some(HOUSEKEEPING)
        );
    }

    #[test]
    fn idle_waits_only_for_housekeeping_or_the_trim_deadline() {
        let now = Instant::now();
        let pacer = FramePacer::new(30);
        assert_eq!(
            wait_timeout(LoopState::Idle, &pacer, now, None),
            Some(HOUSEKEEPING)
        );
        assert!(
            HOUSEKEEPING >= Duration::from_secs(1),
            "E1: at most one wakeup per second"
        );
        let soon = now + Duration::from_millis(300);
        assert_eq!(
            wait_timeout(LoopState::Idle, &pacer, now, Some(soon)),
            Some(Duration::from_millis(300))
        );
        assert_eq!(
            wait_timeout(LoopState::Recovering, &pacer, now, None),
            Some(RECOVERY_CADENCE)
        );
        assert_eq!(
            wait_timeout(LoopState::Animating, &pacer, now, None),
            Some(Duration::ZERO),
            "a fresh pacer runs the first frame at once"
        );
    }

    #[test]
    fn the_trim_fires_once_per_hidden_stretch_after_thirty_seconds() {
        let start = Instant::now();
        let mut trim = IdleTrim::default();
        assert!(!trim.observe(true, start));
        assert_eq!(trim.deadline(), Some(start + TRIM_AFTER_HIDDEN));
        assert!(!trim.observe(true, start + Duration::from_secs(29)));
        assert!(trim.observe(true, start + TRIM_AFTER_HIDDEN));
        assert!(!trim.observe(true, start + Duration::from_secs(90)));
        assert_eq!(trim.deadline(), None);
        // Becoming visible re-arms it.
        assert!(!trim.observe(false, start + Duration::from_secs(91)));
        assert!(!trim.observe(true, start + Duration::from_secs(92)));
        assert!(trim.observe(true, start + Duration::from_secs(122)));
        assert_eq!(trim.trims(), 2);
    }
}
