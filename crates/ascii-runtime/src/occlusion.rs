//! Estimated per-output window coverage and fullscreen pause with hysteresis (WIN-002, D09).
//!
//! [`coverage`] estimates how much of one output is covered by application windows from the
//! union of the eligible rectangles that [`WindowTracker::obstacles`] clips to that output.
//! Overlaps are counted once, so two overlapping 60 percent windows never report 120 percent,
//! and the result always lies in `[0, 1]`.
//!
//! # Estimated, never exact
//!
//! Window rectangles do not describe transparency, rounded corners, holes, drop shadows or
//! unknown workspace membership, so every result is an *estimate*. Missing information is kept
//! explicit: [`CoverageStatus::Unknown`] is neither fully covered nor fully visible. Unknown
//! coverage never acquires a pause; the configured [`UnknownPolicy`] only decides how long an
//! existing pause may be held before it is released. Records that are no longer fresh (they are
//! fading after a missed confirmation or a feed loss) do not count as covering, so expired data
//! decays instead of holding a false permanent pause.
//!
//! # Hysteresis
//!
//! [`CoverageHysteresis`] pauses only after the estimate stays at or above
//! [`CoverageThresholds::pause_at`] for [`CoverageThresholds::pause_after_ns`] and resumes only
//! after it stays below [`CoverageThresholds::resume_below`] for
//! [`CoverageThresholds::resume_after_ns`]. The defaults (98 percent for 1000 ms, below 90
//! percent for 300 ms) are tunable heuristics, not operating-system guarantees.
//!
//! # Fullscreen
//!
//! Fullscreen state is independent from geometry: [`WindowTracker::fullscreen`] works on
//! state-only feeds that report output membership. [`FullscreenMode::PerOutput`] pauses only the
//! output a fullscreen window is on; [`FullscreenMode::AnyOutput`] pauses every evaluated output
//! while any output reports fullscreen. The separate global "pause all outputs when this
//! application runs" rule is [`PauseReason::ApplicationRule`], owned by the rule engine, not by
//! this module.
//!
//! # Composition
//!
//! [`OcclusionPolicy`] is the single producer of the per-output [`PauseReason::Coverage`] and
//! [`PauseReason::Fullscreen`] reasons in a [`PauseArbiter`] (PWR-001). Those reasons rank below
//! user pause, lock, suspend and host safety, so releasing them never resumes a manually paused
//! or locked output. The module stores only opaque monitor identities, ratios and timestamps; it
//! holds no window titles, process names or content.

use core::fmt;

use ascii_core::Generation;
use ascii_core::MonitorId;
use ascii_core::coordinates::{OutputTransform, SurfaceRect};
use ascii_core::events::MonotonicInstant;

use crate::power::{ArbiterError, PauseArbiter, PauseReason, ReasonScope};
use crate::windows::{
    FullscreenSignal, GeometryConfidence, WindowError, WindowFeedCapability, WindowTracker,
};

/// Default number of outputs an [`OcclusionPolicy`] tracks.
pub const DEFAULT_MAX_OUTPUTS: usize = 16;

/// Why coverage for an output cannot be estimated.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UnknownCoverage {
    /// No window feed is available.
    NoFeed,
    /// The feed reports window state only; there are no rectangles to estimate from.
    StateOnly,
    /// A geometry feed was lost and its remaining influence is decaying.
    FeedLost,
    /// The session is locked and the window snapshot was cleared.
    Locked,
    /// Workspace or unlock membership is being rebuilt.
    Rebuilding,
}

/// Coverage of one output, always labelled as an estimate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CoverageStatus {
    /// Estimated fraction of the output surface covered by the union of eligible rectangles.
    Estimated {
        /// Covered fraction in `[0, 1]`; overlaps are counted once.
        fraction: f64,
        /// `Native` only when every counted rectangle was reported natively with known
        /// minimized, cloaked and workspace state; otherwise `Estimated`.
        basis: GeometryConfidence,
        /// Fresh rectangles included in the union.
        windows: usize,
        /// Included rectangles whose confidence or visibility state is not fully known.
        uncertain_windows: usize,
        /// Rectangles excluded because their data is fading (stale or feed loss).
        decaying_windows: usize,
    },
    /// Coverage cannot be estimated; it is neither fully covered nor fully visible.
    Unknown(UnknownCoverage),
}

impl CoverageStatus {
    /// Returns the estimated fraction, or `None` when coverage is unknown.
    #[must_use]
    pub const fn fraction(self) -> Option<f64> {
        match self {
            Self::Estimated { fraction, .. } => Some(fraction),
            Self::Unknown(_) => None,
        }
    }
}

/// Estimated coverage for one output.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CoverageEstimate {
    /// Output the estimate describes.
    pub output: MonitorId,
    /// Estimated fraction or the reason it is unknown.
    pub status: CoverageStatus,
}

/// Estimates the covered fraction of one output from the union of eligible window rectangles.
///
/// Eligible rectangles are those [`WindowTracker::obstacles`] reports (known bounds, not known
/// minimized or cloaked, not on another known workspace) whose data is still fresh. Unknown
/// geometry, state-only feeds, lock, feed loss and workspace rebuilds report
/// [`CoverageStatus::Unknown`] instead of a fabricated value.
pub fn coverage(
    tracker: &WindowTracker,
    output: &OutputTransform,
    current_generation: Generation,
    now: MonotonicInstant,
) -> Result<CoverageEstimate, WindowError> {
    // Validates the topology generation before anything else.
    let obstacles = tracker.obstacles(output, current_generation, now)?;
    let unknown = |reason| {
        Ok(CoverageEstimate {
            output: output.monitor_id(),
            status: CoverageStatus::Unknown(reason),
        })
    };
    if tracker.is_locked() {
        return unknown(UnknownCoverage::Locked);
    }
    match tracker.capability() {
        WindowFeedCapability::Geometry => {}
        WindowFeedCapability::StateOnly => return unknown(UnknownCoverage::StateOnly),
        WindowFeedCapability::Unavailable if tracker.loss_reason().is_some() => {
            return unknown(UnknownCoverage::FeedLost);
        }
        WindowFeedCapability::Unavailable => return unknown(UnknownCoverage::NoFeed),
    }
    if tracker.is_rebuilding() {
        return unknown(UnknownCoverage::Rebuilding);
    }
    let workspace_known = tracker.current_workspace().is_some();
    let mut rects = Vec::with_capacity(obstacles.len());
    let mut uncertain_windows = 0;
    let mut decaying_windows = 0;
    for obstacle in &obstacles {
        if obstacle.weight < 1.0 {
            decaying_windows += 1;
            continue;
        }
        let state = tracker
            .window(obstacle.key.handle())
            .map(crate::windows::TrackedWindow::state);
        let state_known = state.is_some_and(|state| {
            state.minimized.is_some()
                && state.cloaked.is_some()
                && (!workspace_known || state.workspace.is_some())
        });
        if obstacle.confidence != GeometryConfidence::Native || !state_known {
            uncertain_windows += 1;
        }
        rects.push(obstacle.surface);
    }
    let (width, height) = output.surface_dimensions();
    Ok(CoverageEstimate {
        output: output.monitor_id(),
        status: CoverageStatus::Estimated {
            fraction: union_coverage(&rects, width, height),
            basis: if uncertain_windows == 0 {
                GeometryConfidence::Native
            } else {
                GeometryConfidence::Estimated
            },
            windows: rects.len(),
            uncertain_windows,
            decaying_windows,
        },
    })
}

/// Returns the fraction of a `width` x `height` surface covered by the union of `rects`.
///
/// Rectangles are clipped to the surface first; overlapping area is counted once. The union is
/// exact for axis-aligned rectangles (coordinate compression with merged intervals), and the
/// result is clamped to `[0, 1]`. A non-finite or empty surface yields `0`.
#[must_use]
pub fn union_coverage(rects: &[SurfaceRect], width: f64, height: f64) -> f64 {
    if !(width.is_finite() && height.is_finite() && width > 0.0 && height > 0.0) {
        return 0.0;
    }
    let clipped: Vec<(f64, f64, f64, f64)> = rects
        .iter()
        .filter_map(|rect| {
            let left = rect.left().clamp(0.0, width);
            let top = rect.top().clamp(0.0, height);
            let right = (rect.left() + rect.width()).clamp(0.0, width);
            let bottom = (rect.top() + rect.height()).clamp(0.0, height);
            (right > left && bottom > top).then_some((left, top, right, bottom))
        })
        .collect();
    if clipped.is_empty() {
        return 0.0;
    }
    let mut xs: Vec<f64> = clipped
        .iter()
        .flat_map(|&(left, _, right, _)| [left, right])
        .collect();
    xs.sort_by(f64::total_cmp);
    xs.dedup();
    let mut area = 0.0;
    let mut spans: Vec<(f64, f64)> = Vec::with_capacity(clipped.len());
    for pair in xs.windows(2) {
        let (x0, x1) = (pair[0], pair[1]);
        let slab = x1 - x0;
        if slab <= 0.0 {
            continue;
        }
        spans.clear();
        spans.extend(
            clipped
                .iter()
                .filter(|&&(left, _, right, _)| left <= x0 && right >= x1)
                .map(|&(_, top, _, bottom)| (top, bottom)),
        );
        if spans.is_empty() {
            continue;
        }
        spans.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut covered = 0.0;
        let (mut start, mut end) = spans[0];
        for &(top, bottom) in &spans[1..] {
            if top > end {
                covered += end - start;
                start = top;
                end = bottom;
            } else if bottom > end {
                end = bottom;
            }
        }
        covered += end - start;
        area += slab * covered;
    }
    (area / (width * height)).clamp(0.0, 1.0)
}

/// Tunable coverage-pause thresholds; heuristics, not operating-system guarantees.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CoverageThresholds {
    /// Estimated fraction at or above which a pause becomes pending.
    pub pause_at: f64,
    /// How long the estimate must stay at or above `pause_at` before pausing.
    pub pause_after_ns: u64,
    /// Estimated fraction below which a resume becomes pending.
    pub resume_below: f64,
    /// How long the estimate must stay below `resume_below` before resuming.
    pub resume_after_ns: u64,
}

impl Default for CoverageThresholds {
    fn default() -> Self {
        Self {
            pause_at: 0.98,
            pause_after_ns: 1_000_000_000,
            resume_below: 0.90,
            resume_after_ns: 300_000_000,
        }
    }
}

impl CoverageThresholds {
    /// Requires `0 < resume_below <= pause_at <= 1`, both finite.
    pub fn validate(&self) -> Result<(), OcclusionError> {
        let ratio = |value: f64| value.is_finite() && value > 0.0 && value <= 1.0;
        if !ratio(self.pause_at) || !ratio(self.resume_below) || self.resume_below > self.pause_at {
            return Err(OcclusionError::InvalidConfig);
        }
        Ok(())
    }
}

/// Conservative handling of unknown coverage or fullscreen state.
///
/// Unknown never acquires a pause. The policy only decides how long an already active pause may
/// be held while the state is unknown.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UnknownPolicy {
    /// Release an active visibility pause as soon as the state becomes unknown.
    Release,
    /// Keep the current state for at most `max_hold_ns`, then release.
    HoldCurrent {
        /// Upper bound on how long unknown data may hold a pause.
        max_hold_ns: u64,
    },
}

impl Default for UnknownPolicy {
    fn default() -> Self {
        Self::HoldCurrent {
            max_hold_ns: 2_000_000_000,
        }
    }
}

/// Whether and how fullscreen windows pause outputs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FullscreenMode {
    /// Fullscreen windows never pause.
    Disabled,
    /// Pause only the output a fullscreen window is on.
    PerOutput,
    /// Pause every evaluated output while any output reports a fullscreen window.
    AnyOutput,
}

/// Configuration of an [`OcclusionPolicy`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OcclusionConfig {
    /// Whether estimated coverage may pause an output.
    pub coverage_enabled: bool,
    /// Coverage thresholds.
    pub thresholds: CoverageThresholds,
    /// Fullscreen behaviour.
    pub fullscreen: FullscreenMode,
    /// Handling of unknown coverage and fullscreen state.
    pub unknown: UnknownPolicy,
    /// Maximum outputs evaluated at once.
    pub max_outputs: usize,
}

impl Default for OcclusionConfig {
    fn default() -> Self {
        Self {
            coverage_enabled: true,
            thresholds: CoverageThresholds::default(),
            fullscreen: FullscreenMode::PerOutput,
            unknown: UnknownPolicy::default(),
            max_outputs: DEFAULT_MAX_OUTPUTS,
        }
    }
}

impl OcclusionConfig {
    /// Validates thresholds and bounds.
    pub fn validate(&self) -> Result<(), OcclusionError> {
        self.thresholds.validate()?;
        if self.max_outputs == 0 {
            return Err(OcclusionError::InvalidConfig);
        }
        Ok(())
    }
}

/// Failure while evaluating visibility pauses.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OcclusionError {
    /// Thresholds or bounds are invalid.
    InvalidConfig,
    /// More outputs were supplied than `max_outputs`, or the same output twice.
    InvalidOutputs,
    /// The window tracker rejected the query (for example a stale topology generation).
    Window(WindowError),
    /// The pause arbiter rejected an update.
    Arbiter(ArbiterError),
}

impl From<WindowError> for OcclusionError {
    fn from(error: WindowError) -> Self {
        Self::Window(error)
    }
}

impl From<ArbiterError> for OcclusionError {
    fn from(error: ArbiterError) -> Self {
        Self::Arbiter(error)
    }
}

impl fmt::Display for OcclusionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig => formatter.write_str("invalid occlusion configuration"),
            Self::InvalidOutputs => formatter.write_str("too many or duplicate outputs"),
            Self::Window(error) => write!(formatter, "window metadata unavailable: {error:?}"),
            Self::Arbiter(error) => write!(formatter, "pause arbiter rejected update: {error}"),
        }
    }
}

impl std::error::Error for OcclusionError {}

/// Returns `true` once `since` has been held for `duration_ns`; starts or restarts the timer.
///
/// A timestamp from another epoch or earlier than `since` restarts the timer, so a clock
/// discontinuity can only delay a transition, never shortcut it.
fn held(since: &mut Option<MonotonicInstant>, now: MonotonicInstant, duration_ns: u64) -> bool {
    let start = *since.get_or_insert(now);
    match now.duration_since(start) {
        Some(elapsed) => elapsed >= duration_ns,
        None => {
            *since = Some(now);
            duration_ns == 0
        }
    }
}

/// Bounded hold of an active pause while its input is unknown.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct UnknownHold {
    since: Option<MonotonicInstant>,
}

impl UnknownHold {
    /// Returns whether an active pause may be kept.
    fn keep(&mut self, policy: UnknownPolicy, now: MonotonicInstant) -> bool {
        match policy {
            UnknownPolicy::Release => false,
            UnknownPolicy::HoldCurrent { max_hold_ns } => !held(&mut self.since, now, max_hold_ns),
        }
    }

    fn reset(&mut self) {
        self.since = None;
    }
}

/// Per-output coverage pause state with timed thresholds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CoverageHysteresis {
    thresholds: CoverageThresholds,
    unknown: UnknownPolicy,
    paused: bool,
    above_since: Option<MonotonicInstant>,
    below_since: Option<MonotonicInstant>,
    hold: UnknownHold,
}

impl CoverageHysteresis {
    /// Creates an unpaused hysteresis state.
    pub fn new(
        thresholds: CoverageThresholds,
        unknown: UnknownPolicy,
    ) -> Result<Self, OcclusionError> {
        thresholds.validate()?;
        Ok(Self {
            thresholds,
            unknown,
            paused: false,
            above_since: None,
            below_since: None,
            hold: UnknownHold::default(),
        })
    }

    /// Returns whether coverage currently requests a pause.
    #[must_use]
    pub const fn is_paused(&self) -> bool {
        self.paused
    }

    /// Feeds one coverage observation and returns whether coverage requests a pause.
    pub fn observe(&mut self, status: CoverageStatus, now: MonotonicInstant) -> bool {
        let Some(fraction) = status.fraction() else {
            // Unknown is neither covered nor visible: never start a pause, and hold an existing
            // one only as long as the policy allows.
            self.above_since = None;
            self.below_since = None;
            if self.paused && !self.hold.keep(self.unknown, now) {
                self.paused = false;
                self.hold.reset();
            }
            return self.paused;
        };
        self.hold.reset();
        if self.paused {
            self.above_since = None;
            if fraction < self.thresholds.resume_below {
                if held(&mut self.below_since, now, self.thresholds.resume_after_ns) {
                    self.paused = false;
                    self.below_since = None;
                }
            } else {
                self.below_since = None;
            }
        } else {
            self.below_since = None;
            if fraction >= self.thresholds.pause_at {
                if held(&mut self.above_since, now, self.thresholds.pause_after_ns) {
                    self.paused = true;
                    self.above_since = None;
                }
            } else {
                self.above_since = None;
            }
        }
        self.paused
    }
}

/// Per-output visibility evaluation, for status and diagnostics.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OutputVisibility {
    /// Estimated coverage of the output.
    pub coverage: CoverageEstimate,
    /// Fullscreen signal for the output.
    pub fullscreen: FullscreenSignal,
    /// Whether the coverage reason is asserted for the output.
    pub coverage_paused: bool,
    /// Whether the fullscreen reason is asserted for the output.
    pub fullscreen_paused: bool,
    /// Whether an active pause is currently held only by the unknown policy.
    pub held_by_unknown_policy: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct OutputState {
    output: MonitorId,
    coverage: CoverageHysteresis,
    fullscreen_paused: bool,
    fullscreen_hold: UnknownHold,
    asserted_coverage: bool,
    asserted_fullscreen: bool,
}

/// Single producer of the per-output `Coverage` and `Fullscreen` pause reasons.
#[derive(Clone, Debug)]
pub struct OcclusionPolicy {
    config: OcclusionConfig,
    outputs: Vec<OutputState>,
    next_sequence: u64,
}

impl OcclusionPolicy {
    /// Creates a policy; validates the configuration.
    pub fn new(config: OcclusionConfig) -> Result<Self, OcclusionError> {
        config.validate()?;
        Ok(Self {
            config,
            outputs: Vec::new(),
            next_sequence: 1,
        })
    }

    /// Returns the configuration.
    #[must_use]
    pub const fn config(&self) -> &OcclusionConfig {
        &self.config
    }

    fn sequence(&mut self) -> u64 {
        let sequence = self.next_sequence;
        self.next_sequence += 1;
        sequence
    }

    fn assert_reason(
        &mut self,
        arbiter: &mut PauseArbiter,
        reason: PauseReason,
        output: MonitorId,
        present: bool,
    ) -> Result<(), OcclusionError> {
        let sequence = self.sequence();
        arbiter.update(reason, ReasonScope::Output(output), present, sequence)?;
        Ok(())
    }

    /// Evaluates every output and updates the arbiter's `Coverage` and `Fullscreen` reasons.
    ///
    /// Outputs that were evaluated before but are missing from `outputs` have their reasons
    /// released and their state dropped. Releasing these reasons never clears another reason.
    pub fn evaluate(
        &mut self,
        tracker: &WindowTracker,
        outputs: &[OutputTransform],
        current_generation: Generation,
        now: MonotonicInstant,
        arbiter: &mut PauseArbiter,
    ) -> Result<Vec<OutputVisibility>, OcclusionError> {
        if outputs.len() > self.config.max_outputs {
            return Err(OcclusionError::InvalidOutputs);
        }
        for (index, output) in outputs.iter().enumerate() {
            if outputs[..index]
                .iter()
                .any(|other| other.monitor_id() == output.monitor_id())
            {
                return Err(OcclusionError::InvalidOutputs);
            }
        }
        let mut estimates = Vec::with_capacity(outputs.len());
        for output in outputs {
            estimates.push((
                coverage(tracker, output, current_generation, now)?,
                tracker.fullscreen(output, current_generation, now)?,
            ));
        }

        let removed: Vec<OutputState> = self
            .outputs
            .iter()
            .filter(|state| !outputs.iter().any(|o| o.monitor_id() == state.output))
            .copied()
            .collect();
        self.outputs
            .retain(|state| outputs.iter().any(|o| o.monitor_id() == state.output));
        for state in removed {
            if state.asserted_coverage {
                self.assert_reason(arbiter, PauseReason::Coverage, state.output, false)?;
            }
            if state.asserted_fullscreen {
                self.assert_reason(arbiter, PauseReason::Fullscreen, state.output, false)?;
            }
        }

        let any_fullscreen = estimates
            .iter()
            .any(|(_, signal)| *signal == FullscreenSignal::Active);
        let mut report = Vec::with_capacity(outputs.len());
        for (estimate, signal) in estimates {
            let id = estimate.output;
            let index = match self.outputs.iter().position(|state| state.output == id) {
                Some(index) => index,
                None => {
                    self.outputs.push(OutputState {
                        output: id,
                        coverage: CoverageHysteresis::new(
                            self.config.thresholds,
                            self.config.unknown,
                        )?,
                        fullscreen_paused: false,
                        fullscreen_hold: UnknownHold::default(),
                        asserted_coverage: false,
                        asserted_fullscreen: false,
                    });
                    self.outputs.len() - 1
                }
            };
            let mut state = self.outputs[index];

            let coverage_paused = if self.config.coverage_enabled {
                state.coverage.observe(estimate.status, now)
            } else {
                false
            };

            let fullscreen_signal = match self.config.fullscreen {
                FullscreenMode::Disabled => FullscreenSignal::Inactive,
                FullscreenMode::PerOutput => signal,
                FullscreenMode::AnyOutput if any_fullscreen => FullscreenSignal::Active,
                FullscreenMode::AnyOutput => signal,
            };
            state.fullscreen_paused = match fullscreen_signal {
                FullscreenSignal::Active => {
                    state.fullscreen_hold.reset();
                    true
                }
                FullscreenSignal::Inactive => {
                    state.fullscreen_hold.reset();
                    false
                }
                FullscreenSignal::Unknown => {
                    let keep = state.fullscreen_paused
                        && state.fullscreen_hold.keep(self.config.unknown, now);
                    if !keep {
                        state.fullscreen_hold.reset();
                    }
                    keep
                }
            };

            if coverage_paused != state.asserted_coverage {
                self.assert_reason(arbiter, PauseReason::Coverage, id, coverage_paused)?;
                state.asserted_coverage = coverage_paused;
            }
            if state.fullscreen_paused != state.asserted_fullscreen {
                self.assert_reason(
                    arbiter,
                    PauseReason::Fullscreen,
                    id,
                    state.fullscreen_paused,
                )?;
                state.asserted_fullscreen = state.fullscreen_paused;
            }
            self.outputs[index] = state;

            let held_by_unknown_policy = (coverage_paused
                && matches!(estimate.status, CoverageStatus::Unknown(_)))
                || (state.fullscreen_paused && fullscreen_signal == FullscreenSignal::Unknown);
            report.push(OutputVisibility {
                coverage: estimate,
                fullscreen: signal,
                coverage_paused,
                fullscreen_paused: state.fullscreen_paused,
                held_by_unknown_policy,
            });
        }
        Ok(report)
    }
}
