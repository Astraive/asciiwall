//! Adaptive quality policy with reversible, hysteretic decisions (PERF-005).
//!
//! The policy reduces only the five *marked adaptive controls* ([`Control`]): presentation FPS,
//! analysis resolution (grid columns), quality candidate count, optional postprocessing level and
//! monitoring frequency. It never owns, reads or rewrites the source palette, random seed,
//! semantic generator parameters, saved requested settings or presets: those travel through
//! [`PinnedSettings`] as opaque values and are echoed back byte-for-byte in every
//! [`QualityDecision`]. Requested values live in [`QualityValues`] and are never mutated; the
//! decision reports requested and effective values and the reason separately.
//!
//! # Tuning windows (proposed, evidence-tuned values go in [`QualityConfig`])
//!
//! One call to [`QualityPolicy::update`] is one *evaluation window*. The measured cost is the
//! largest of the metrics' `cpu_time_per_frame` p95 and the sum of the per-category p95 values
//! (so cheap glyph matching cannot hide an expensive decoder or monitoring loop), further raised
//! by the summed cost of the outputs that actually do work. Declared budgets are
//! [`QualityConfig::deadline_ns`]; unmeasured targets remain goals and are never invented.
//!
//! * Overload: cost above the deadline, or at least `drop_overload_permille` late/dropped frames
//!   in the window. `overload_windows` consecutive overloaded windows degrade exactly one control
//!   by one step. Sustained overload therefore degrades at most one step per `overload_windows`
//!   evaluations.
//! * Recovery: cost at or below `recover_percent` of the deadline with a low late/dropped ratio.
//!   `recovery_windows` consecutive such windows restore one control one step toward its
//!   requested value; recovery is deliberately slower than degradation.
//! * Dead band: between the recovery threshold and the deadline the policy holds and resets both
//!   streaks, so alternating near-threshold metrics can never accumulate either streak and the
//!   policy cannot oscillate. Every change also resets both streaks.
//! * Degradation order: postprocessing, monitoring frequency, candidate count, analysis
//!   resolution, presentation FPS. Recovery runs in the reverse order. A step is `max(1, v/4)`.
//! * Missing or invalid metrics hold the current effective values (no degradation and no
//!   recovery) with reason [`DecisionReason::MissingMetrics`].
//!
//! Pause and session lifecycle are owned by the power arbiter: a non-live [`EffectiveMode`] or a
//! static source yields zero scheduled FPS and no continuous work, and quality recovery can never
//! turn a paused output back on. External ceilings (from `effective_budget`) clamp the reported
//! effective values without being counted as quality reductions.
//!
//! Decisions are traced in a bounded ring ([`QualityPolicy::trace`]) of numeric, content-free
//! entries so oscillation and irreversible quality loss can be diagnosed.

use std::collections::VecDeque;

use crate::metrics::{MetricsReport, RuntimeMetrics, TimingSummary, WorkCategory};
use crate::power::{EffectiveMode, RenderBudget, SourceMotion};

/// Maximum retained trace entries.
pub const TRACE_CAPACITY: usize = 128;
/// Maximum outputs considered per evaluation; extra outputs are ignored conservatively as busy.
pub const MAX_OUTPUTS: usize = 16;

/// The explicitly marked adaptive controls, in degradation order.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum Control {
    /// Optional postprocessing level.
    Postprocessing,
    /// Background monitoring frequency (Hz).
    MonitoringFrequency,
    /// Quality candidate count.
    CandidateCount,
    /// Analysis resolution, expressed as grid columns.
    AnalysisResolution,
    /// Presentation frames per second.
    PresentationFps,
}

impl Control {
    /// Degradation order; recovery walks it in reverse.
    pub const ORDER: [Self; 5] = [
        Self::Postprocessing,
        Self::MonitoringFrequency,
        Self::CandidateCount,
        Self::AnalysisResolution,
        Self::PresentationFps,
    ];

    /// Stable key for traces.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Postprocessing => "postprocessing",
            Self::MonitoringFrequency => "monitoring_frequency",
            Self::CandidateCount => "candidate_count",
            Self::AnalysisResolution => "analysis_resolution",
            Self::PresentationFps => "presentation_fps",
        }
    }
}

/// Values of the five adaptive controls.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct QualityValues {
    /// Presentation FPS; zero means no continuous rendering.
    pub fps: u16,
    /// Analysis grid columns.
    pub columns: u16,
    /// Quality candidate count.
    pub candidates: u16,
    /// Optional postprocessing level; zero disables it.
    pub postprocess: u16,
    /// Background monitoring frequency in Hz; zero disables it.
    pub monitoring_hz: u16,
}

impl QualityValues {
    /// Reads one control.
    #[must_use]
    pub const fn get(&self, control: Control) -> u16 {
        match control {
            Control::Postprocessing => self.postprocess,
            Control::MonitoringFrequency => self.monitoring_hz,
            Control::CandidateCount => self.candidates,
            Control::AnalysisResolution => self.columns,
            Control::PresentationFps => self.fps,
        }
    }

    fn set(&mut self, control: Control, value: u16) {
        match control {
            Control::Postprocessing => self.postprocess = value,
            Control::MonitoringFrequency => self.monitoring_hz = value,
            Control::CandidateCount => self.candidates = value,
            Control::AnalysisResolution => self.columns = value,
            Control::PresentationFps => self.fps = value,
        }
    }
}

/// Which controls are explicitly marked adaptive.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AdaptiveControls {
    flags: [bool; 5],
}

impl AdaptiveControls {
    /// Every control is marked adaptive.
    pub const ALL: Self = Self { flags: [true; 5] };
    /// No control is adaptive.
    pub const NONE: Self = Self { flags: [false; 5] };

    /// Returns a copy with `control` marked or unmarked.
    #[must_use]
    pub const fn with(mut self, control: Control, adaptive: bool) -> Self {
        self.flags[control as usize] = adaptive;
        self
    }

    /// Whether `control` is marked adaptive.
    #[must_use]
    pub const fn is_adaptive(&self, control: Control) -> bool {
        self.flags[control as usize]
    }
}

/// Opaque values the policy must never change. They are echoed in every decision.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct PinnedSettings {
    /// Hash/identity of the source palette.
    pub palette: u64,
    /// Random seed.
    pub seed: u64,
    /// Hash of semantic generator parameters.
    pub semantic: u64,
}

/// Built-in profiles with their proposed starting caps.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum QualityProfile {
    /// 20 FPS, 160 columns.
    Quiet,
    /// 30 FPS, 240 columns.
    Balanced,
    /// 60 FPS, 320 columns.
    Performance,
    /// 10 FPS (or static), 120 columns.
    Battery,
    /// Event driven, grid chosen from the image.
    Static,
}

/// Aggregate resource demand checked against a profile, in addition to column count.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ResourceDemand {
    /// Total grid cells across the output.
    pub cells: u32,
    /// Live textures.
    pub textures: u16,
    /// Live particles.
    pub particles: u32,
    /// Decoder instances.
    pub decoders: u16,
}

/// Caps of one profile. Cell, texture, particle and decoder ceilings are proposed, unmeasured
/// implementation decisions; the FPS and column numbers come from the performance document.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ProfileCaps {
    /// Animation FPS cap (zero: event driven).
    pub fps: u16,
    /// Starting/maximum columns; `None` when the grid is chosen from the content.
    pub columns: Option<u16>,
    /// Total cell ceiling.
    pub max_cells: u32,
    /// Texture ceiling.
    pub max_textures: u16,
    /// Particle ceiling.
    pub max_particles: u32,
    /// Decoder instance ceiling.
    pub max_decoders: u16,
}

/// A profile ceiling was exceeded.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CapExceeded {
    /// Too many grid cells.
    Cells,
    /// Too many textures.
    Textures,
    /// Too many particles.
    Particles,
    /// Too many decoders.
    Decoders,
}

impl QualityProfile {
    /// Caps of this profile.
    #[must_use]
    pub const fn caps(self) -> ProfileCaps {
        match self {
            Self::Quiet => ProfileCaps {
                fps: 20,
                columns: Some(160),
                max_cells: 12_800,
                max_textures: 8,
                max_particles: 1_000,
                max_decoders: 1,
            },
            Self::Balanced => ProfileCaps {
                fps: 30,
                columns: Some(240),
                max_cells: 28_800,
                max_textures: 16,
                max_particles: 5_000,
                max_decoders: 2,
            },
            Self::Performance => ProfileCaps {
                fps: 60,
                columns: Some(320),
                max_cells: 51_200,
                max_textures: 32,
                max_particles: 20_000,
                max_decoders: 4,
            },
            Self::Battery => ProfileCaps {
                fps: 10,
                columns: Some(120),
                max_cells: 7_200,
                max_textures: 4,
                max_particles: 500,
                max_decoders: 1,
            },
            Self::Static => ProfileCaps {
                fps: 0,
                columns: None,
                max_cells: 51_200,
                max_textures: 8,
                max_particles: 0,
                max_decoders: 1,
            },
        }
    }
}

impl ProfileCaps {
    /// Checks aggregate demand, not just columns.
    ///
    /// # Errors
    /// Returns the first exceeded ceiling.
    pub const fn admits(&self, demand: ResourceDemand) -> Result<(), CapExceeded> {
        if demand.cells > self.max_cells {
            Err(CapExceeded::Cells)
        } else if demand.textures > self.max_textures {
            Err(CapExceeded::Textures)
        } else if demand.particles > self.max_particles {
            Err(CapExceeded::Particles)
        } else if demand.decoders > self.max_decoders {
            Err(CapExceeded::Decoders)
        } else {
            Ok(())
        }
    }
}

/// Derives grid rows from content and cell aspect (never a square-grid assumption). Returns
/// `None` for a zero dimension or when the row count does not fit `u16`.
#[must_use]
pub fn rows_for(columns: u16, content: (u32, u32), cell: (u32, u32)) -> Option<u16> {
    let (content_w, content_h) = content;
    let (cell_w, cell_h) = cell;
    if columns == 0 || content_w == 0 || content_h == 0 || cell_w == 0 || cell_h == 0 {
        return None;
    }
    let numerator = u128::from(columns) * u128::from(content_h) * u128::from(cell_w);
    let denominator = u128::from(content_w) * u128::from(cell_h);
    let rows = ((numerator * 2 + denominator) / (denominator * 2)).max(1);
    u16::try_from(rows).ok()
}

/// Reduces `columns` until `columns * rows <= max_cells`, deriving rows from the aspects.
/// Returns `(columns, rows)`, or `None` when no grid fits.
#[must_use]
pub fn grid_within_cells(
    mut columns: u16,
    content: (u32, u32),
    cell: (u32, u32),
    max_cells: u32,
) -> Option<(u16, u16)> {
    while columns > 0 {
        let rows = rows_for(columns, content, cell)?;
        if u32::from(columns) * u32::from(rows) <= max_cells {
            return Some((columns, rows));
        }
        columns = columns.saturating_sub((columns / 10).max(1));
    }
    None
}

/// Hysteresis and threshold configuration.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct QualityConfig {
    /// Declared per-frame cost budget in nanoseconds.
    pub deadline_ns: u64,
    /// Recovery threshold as a percentage of the deadline (1..=99).
    pub recover_percent: u8,
    /// Consecutive overloaded windows before one degradation step.
    pub overload_windows: u32,
    /// Consecutive recovered windows before one restoration step.
    pub recovery_windows: u32,
    /// Late+dropped frames per mille of a window that count as overload.
    pub drop_overload_permille: u16,
    /// Late+dropped frames per mille at or below which a window may count as recovered.
    pub drop_recover_permille: u16,
    /// Minimum frames in a window before the drop ratio is trusted.
    pub min_frames_for_drop_ratio: u64,
}

impl QualityConfig {
    /// Proposed defaults for a 30 FPS (33.3 ms) deadline; tune with evidence.
    #[must_use]
    pub const fn for_deadline(deadline_ns: u64) -> Self {
        Self {
            deadline_ns,
            recover_percent: 80,
            overload_windows: 3,
            recovery_windows: 10,
            drop_overload_permille: 200,
            drop_recover_permille: 50,
            min_frames_for_drop_ratio: 8,
        }
    }
}

/// Construction failures.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QualityError {
    /// A threshold, window or deadline is unusable.
    InvalidConfig,
    /// A minimum exceeds the requested value of its control.
    MinimumAboveRequested(Control),
}

impl core::fmt::Display for QualityError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::InvalidConfig => formatter.write_str("invalid quality configuration"),
            Self::MinimumAboveRequested(control) => {
                write!(formatter, "minimum above requested for {}", control.key())
            }
        }
    }
}

impl std::error::Error for QualityError {}

/// Whether an output is demonstrably not visible. Only trustworthy evidence proves occlusion;
/// transparent or unknown windows count as visible.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VisibilityEvidence {
    /// Visible.
    Visible,
    /// Fully covered by opaque windows, from a trustworthy feed.
    TrustedOccluded,
    /// Unknown, transparent or estimated: treated as visible.
    Unknown,
}

/// Per-output input to a global decision.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OutputLoad {
    /// Effective mode from the pause arbiter (not owned here).
    pub mode: EffectiveMode,
    /// Visibility evidence.
    pub visibility: VisibilityEvidence,
    /// Measured per-frame cost of this output (conversion, decode share, postprocess), if known.
    pub cost_ns: Option<u64>,
}

impl OutputLoad {
    fn does_work(&self) -> bool {
        matches!(self.mode, EffectiveMode::Playing | EffectiveMode::Throttled)
            && self.visibility != VisibilityEvidence::TrustedOccluded
    }
}

/// Extra inputs beyond [`RuntimeMetrics`].
#[derive(Clone, Copy, Debug)]
pub struct QualityContext<'a> {
    /// Whether the source changes over time.
    pub source: SourceMotion,
    /// Per-output loads; empty means one implicit active output.
    pub outputs: &'a [OutputLoad],
    /// External ceiling from the power policy (`effective_budget(..).effective`); a zero column
    /// count means no column ceiling.
    pub ceiling: Option<RenderBudget>,
}

impl QualityContext<'_> {
    /// An animated source with one implicit output and no ceiling.
    #[must_use]
    pub const fn new() -> Self {
        QualityContext {
            source: SourceMotion::Animated,
            outputs: &[],
            ceiling: None,
        }
    }
}

impl Default for QualityContext<'_> {
    fn default() -> Self {
        Self::new()
    }
}

/// Why a decision was made.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DecisionReason {
    /// One control was reduced because of sustained overload.
    Degraded(Control),
    /// One control was restored toward its requested value after sustained recovery.
    Restored(Control),
    /// Effective equals the target; nothing to do.
    Stable,
    /// Overload is building but has not lasted `overload_windows`.
    OverloadPending,
    /// Recovery is building but has not lasted `recovery_windows`.
    RecoveryPending,
    /// Cost is between the recovery threshold and the deadline.
    DeadBand,
    /// Overloaded, but every marked control is already at its minimum.
    AtFloor,
    /// Metrics were missing or invalid; current values held.
    MissingMetrics,
    /// No output is doing work (paused, static, suspended or trustworthy-occluded).
    NoActiveWork,
    /// The source is static; no continuous work is scheduled.
    StaticSource,
}

/// One policy decision. `requested` is exposed separately from `effective`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct QualityDecision {
    /// Evaluation sequence number.
    pub sequence: u64,
    /// Requested values (never mutated).
    pub requested: QualityValues,
    /// Values the runtime should use: adaptive values clamped by ceilings.
    pub effective: QualityValues,
    /// Reason for this decision.
    pub reason: DecisionReason,
    /// Whether an external ceiling is lowering any effective value.
    pub ceiling_limited: bool,
    /// FPS to actually schedule: zero when no output may work or the source is static.
    pub scheduled_fps: u16,
    /// Whether any continuous timer or decode loop is justified.
    pub continuous_work: bool,
    /// Pinned settings, echoed unchanged.
    pub pinned: PinnedSettings,
}

impl QualityDecision {
    /// Whether `control` is currently below its requested value.
    #[must_use]
    pub fn reduced(&self, control: Control) -> bool {
        self.effective.get(control) < self.requested.get(control)
    }
}

/// A numeric, content-free trace entry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TraceEntry {
    /// Evaluation sequence number.
    pub sequence: u64,
    /// Decision reason.
    pub reason: DecisionReason,
    /// Measured cost, if any.
    pub cost_ns: Option<u64>,
    /// Effective values after the decision.
    pub effective: QualityValues,
}

#[derive(Clone, Copy, Debug, Default)]
struct FrameBaseline {
    generation: u64,
    total: u64,
    bad: u64,
}

/// The adaptive quality policy state machine.
#[derive(Debug)]
pub struct QualityPolicy {
    config: QualityConfig,
    adaptive: AdaptiveControls,
    requested: QualityValues,
    minimum: QualityValues,
    pinned: PinnedSettings,
    current: QualityValues,
    overload_streak: u32,
    recovery_streak: u32,
    sequence: u64,
    baseline: Option<FrameBaseline>,
    trace: VecDeque<TraceEntry>,
}

fn step_down(value: u16, minimum: u16) -> u16 {
    if value <= minimum {
        value
    } else {
        minimum.max(value - (value / 4).max(1))
    }
}

fn step_up(value: u16, target: u16, requested: u16) -> u16 {
    if value >= target {
        value
    } else {
        target.min(value.saturating_add((requested / 4).max(1)))
    }
}

fn p95(summary: &TimingSummary) -> Option<u64> {
    summary.p95
}

fn measured_cost(report: &MetricsReport) -> Option<u64> {
    let frame = p95(&report.cpu_time_per_frame);
    let mut categories: Option<u64> = None;
    for category in WorkCategory::ALL {
        if let Some(entry) = report.categories.get(category.key())
            && let Some(value) = p95(&entry.timing)
        {
            categories = Some(categories.unwrap_or(0).saturating_add(value));
        }
    }
    match (frame, categories) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    }
}

impl QualityPolicy {
    /// Creates a policy.
    ///
    /// # Errors
    /// [`QualityError::InvalidConfig`] for a zero deadline/window or out-of-range thresholds, and
    /// [`QualityError::MinimumAboveRequested`] when a minimum exceeds its requested value.
    pub fn new(
        config: QualityConfig,
        adaptive: AdaptiveControls,
        requested: QualityValues,
        minimum: QualityValues,
        pinned: PinnedSettings,
    ) -> Result<Self, QualityError> {
        if config.deadline_ns == 0
            || config.recover_percent == 0
            || config.recover_percent >= 100
            || config.overload_windows == 0
            || config.recovery_windows == 0
            || config.drop_overload_permille == 0
            || config.drop_overload_permille > 1000
            || config.drop_recover_permille >= config.drop_overload_permille
        {
            return Err(QualityError::InvalidConfig);
        }
        for control in Control::ORDER {
            if minimum.get(control) > requested.get(control) {
                return Err(QualityError::MinimumAboveRequested(control));
            }
        }
        Ok(Self {
            config,
            adaptive,
            requested,
            minimum,
            pinned,
            current: requested,
            overload_streak: 0,
            recovery_streak: 0,
            sequence: 0,
            baseline: None,
            trace: VecDeque::with_capacity(TRACE_CAPACITY),
        })
    }

    /// Requested values.
    #[must_use]
    pub const fn requested(&self) -> QualityValues {
        self.requested
    }

    /// Bounded decision trace, oldest first.
    pub fn trace(&self) -> impl Iterator<Item = &TraceEntry> {
        self.trace.iter()
    }

    /// Evaluates one window with an animated source, one implicit output and no ceiling.
    pub fn update(&mut self, metrics: &RuntimeMetrics) -> QualityDecision {
        self.update_with(metrics, &QualityContext::new())
    }

    /// Evaluates one window with explicit source, per-output and ceiling context.
    pub fn update_with(
        &mut self,
        metrics: &RuntimeMetrics,
        context: &QualityContext<'_>,
    ) -> QualityDecision {
        let report = metrics.report();
        let (drop_over, drop_ok) = self.frame_health(&report);
        self.evaluate(measured_cost(&report), drop_over, drop_ok, context)
    }

    fn frame_health(&mut self, report: &MetricsReport) -> (bool, bool) {
        let total = report
            .frames
            .on_time
            .saturating_add(report.frames.late)
            .saturating_add(report.frames.dropped);
        let bad = report.frames.late.saturating_add(report.frames.dropped);
        let previous = self.baseline.replace(FrameBaseline {
            generation: report.generation,
            total,
            bad,
        });
        let Some(previous) = previous else {
            return (false, true);
        };
        if previous.generation != report.generation || total < previous.total || bad < previous.bad
        {
            return (false, true);
        }
        let delta_total = total - previous.total;
        let delta_bad = bad - previous.bad;
        if delta_total < self.config.min_frames_for_drop_ratio {
            return (false, delta_bad == 0);
        }
        let permille = delta_bad.saturating_mul(1000) / delta_total;
        (
            permille >= u64::from(self.config.drop_overload_permille),
            permille <= u64::from(self.config.drop_recover_permille),
        )
    }

    fn ceiling_clamp(&self, context: &QualityContext<'_>) -> QualityValues {
        let mut values = self.current;
        if let Some(ceiling) = context.ceiling {
            values.fps = values.fps.min(ceiling.fps);
            if ceiling.columns != 0 {
                values.columns = values.columns.min(ceiling.columns);
            }
        }
        values
    }

    fn target(&self, context: &QualityContext<'_>) -> QualityValues {
        let mut target = self.requested;
        if let Some(ceiling) = context.ceiling {
            target.fps = target.fps.min(ceiling.fps);
            if ceiling.columns != 0 {
                target.columns = target.columns.min(ceiling.columns);
            }
        }
        target
    }

    fn evaluate(
        &mut self,
        measured: Option<u64>,
        drop_over: bool,
        drop_ok: bool,
        context: &QualityContext<'_>,
    ) -> QualityDecision {
        self.sequence = self.sequence.saturating_add(1);
        let active: Vec<&OutputLoad> = context
            .outputs
            .iter()
            .take(MAX_OUTPUTS)
            .filter(|output| output.does_work())
            .collect();
        let any_active = context.outputs.is_empty() || !active.is_empty();
        let mut known_output_cost: Option<u64> = None;
        for output in &active {
            if let Some(cost) = output.cost_ns {
                known_output_cost = Some(known_output_cost.unwrap_or(0).saturating_add(cost));
            }
        }
        let cost = match (measured, known_output_cost) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };

        let reason = if context.source == SourceMotion::StaticImage {
            self.reset_streaks();
            DecisionReason::StaticSource
        } else if !any_active {
            self.reset_streaks();
            DecisionReason::NoActiveWork
        } else if let Some(cost) = cost {
            self.step(cost, drop_over, drop_ok, context)
        } else {
            self.reset_streaks();
            DecisionReason::MissingMetrics
        };

        let effective = self.ceiling_clamp(context);
        let ceiling_limited = Control::ORDER
            .iter()
            .any(|&c| effective.get(c) < self.current.get(c));
        let live = any_active && context.source == SourceMotion::Animated;
        let scheduled_fps = if live { effective.fps } else { 0 };
        let decision = QualityDecision {
            sequence: self.sequence,
            requested: self.requested,
            effective,
            reason,
            ceiling_limited,
            scheduled_fps,
            continuous_work: scheduled_fps > 0,
            pinned: self.pinned,
        };
        if self.trace.len() == TRACE_CAPACITY {
            self.trace.pop_front();
        }
        self.trace.push_back(TraceEntry {
            sequence: self.sequence,
            reason,
            cost_ns: cost,
            effective,
        });
        decision
    }

    fn reset_streaks(&mut self) {
        self.overload_streak = 0;
        self.recovery_streak = 0;
    }

    fn step(
        &mut self,
        cost: u64,
        drop_over: bool,
        drop_ok: bool,
        context: &QualityContext<'_>,
    ) -> DecisionReason {
        let recover_limit = self.config.deadline_ns / 100 * u64::from(self.config.recover_percent);
        let over = cost > self.config.deadline_ns || drop_over;
        let under = cost <= recover_limit && drop_ok;
        if over {
            self.recovery_streak = 0;
            self.overload_streak = self.overload_streak.saturating_add(1);
            if self.overload_streak < self.config.overload_windows {
                return DecisionReason::OverloadPending;
            }
            self.reset_streaks();
            for control in Control::ORDER {
                if !self.adaptive.is_adaptive(control) {
                    continue;
                }
                let value = self.current.get(control);
                let lowered = step_down(value, self.minimum.get(control));
                if lowered < value {
                    self.current.set(control, lowered);
                    return DecisionReason::Degraded(control);
                }
            }
            DecisionReason::AtFloor
        } else if under {
            self.overload_streak = 0;
            let target = self.target(context);
            let pending = Control::ORDER.iter().rev().copied().find(|&control| {
                self.adaptive.is_adaptive(control)
                    && self.current.get(control) < target.get(control)
            });
            let Some(control) = pending else {
                self.recovery_streak = 0;
                return DecisionReason::Stable;
            };
            self.recovery_streak = self.recovery_streak.saturating_add(1);
            if self.recovery_streak < self.config.recovery_windows {
                return DecisionReason::RecoveryPending;
            }
            self.reset_streaks();
            let restored = step_up(
                self.current.get(control),
                target.get(control),
                self.requested.get(control),
            );
            self.current.set(control, restored);
            DecisionReason::Restored(control)
        } else {
            self.reset_streaks();
            DecisionReason::DeadBand
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_are_bounded_and_never_cross_limits() {
        assert_eq!(step_down(60, 10), 45);
        assert_eq!(step_down(2, 1), 1);
        assert_eq!(step_down(10, 10), 10);
        assert_eq!(step_up(45, 60, 60), 60);
        assert_eq!(step_up(1, 3, 3), 2);
        assert_eq!(step_up(60, 60, 60), 60);
    }

    #[test]
    fn rows_follow_aspect_not_squares() {
        assert_eq!(rows_for(160, (1920, 1080), (1, 2)), Some(45));
        assert_eq!(rows_for(0, (1920, 1080), (1, 2)), None);
        assert_eq!(rows_for(10, (0, 1), (1, 2)), None);
    }
}
