//! Deterministic bake jobs evaluated on a synthetic rational timeline.
//!
//! A bake is a pure function of its validated [`BakeSpec`] and the evaluator it drives: no wall
//! clock, sleep, thread scheduling, encoder throughput or UI timing is read anywhere in this module.
//! Frame `n` sits at exactly `start + n / fps` seconds (computed with integer rationals) and maps
//! to fixed simulation step `floor(n * hz / fps)` counted from the bake start. [`run_bake`]
//! evaluates every intermediate simulation step in order, one at a time, before rendering each
//! frame, so a slow or fast encoder cannot skip a stateful step or a permitted event.
//!
//! Interaction is an explicit policy: none, a synthetic demonstration, or a caller-supplied event
//! track that has been explicitly permitted and validated before the job starts. There is
//! deliberately no live-capture variant; nothing here observes the desktop, windows, pointer or
//! keyboard of the user session.

use ascii_core::{BudgetKind, CancellationToken, Error, MalformedReason};

use crate::clock::Rational;

/// Version of the timeline/step-mapping algorithm recorded in every spec and receipt.
pub const BAKE_ALGORITHM_VERSION: u32 = 1;
/// Maximum frames in one bake job.
pub const MAX_BAKE_FRAMES: u64 = 1 << 24;
/// Maximum fixed simulation steps in one bake job.
pub const MAX_BAKE_STEPS: u64 = 1 << 28;
/// Maximum events in a supplied event track (matches the scene export bound).
pub const MAX_EVENT_TRACK_EVENTS: u32 = 65_536;
/// Maximum output pixel edge and grid edge accepted by a spec.
pub const MAX_OUTPUT_PIXELS: u32 = 16_384;
pub const MAX_GRID_CELLS: u32 = 4_096;
/// Highest accepted simulation rate.
pub const MAX_SIMULATION_HZ: u16 = 240;

/// Why a bake specification was rejected. Every variant is detected before any step runs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BakeSpecError {
    ZeroOrOversizedResolution,
    ZeroOrOversizedGrid,
    UnsupportedAlgorithmVersion,
    InvalidSimulationRate,
    /// Start/end are not ordered (`start < end`) or a denominator is zero.
    UnorderedRange,
    /// The range needs more frames/steps than the job bounds allow, or the arithmetic overflows.
    UnrepresentableTimeline,
    /// An event track was supplied without explicit permission.
    EventTrackNotPermitted,
    /// The event track has too many events.
    EventTrackTooLarge,
    /// Event steps are not in non-decreasing order.
    EventTrackUnordered,
    /// An event is scheduled after the last simulated step and would be skipped.
    EventAfterEnd,
}

impl core::fmt::Display for BakeSpecError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str(match self {
            Self::ZeroOrOversizedResolution => "output resolution is zero or too large",
            Self::ZeroOrOversizedGrid => "cell grid is zero or too large",
            Self::UnsupportedAlgorithmVersion => "unsupported bake algorithm version",
            Self::InvalidSimulationRate => "simulation rate is out of range",
            Self::UnorderedRange => "bake start/end are not an ordered, finite range",
            Self::UnrepresentableTimeline => "timeline is not representable within job bounds",
            Self::EventTrackNotPermitted => "event track was not explicitly permitted",
            Self::EventTrackTooLarge => "event track exceeds the event budget",
            Self::EventTrackUnordered => "event track steps are not ordered",
            Self::EventAfterEnd => "event track has events after the baked range",
        })
    }
}

impl std::error::Error for BakeSpecError {}

impl From<BakeSpecError> for Error {
    fn from(error: BakeSpecError) -> Self {
        match error {
            BakeSpecError::EventTrackNotPermitted => Self::PermissionDenied,
            BakeSpecError::EventTrackTooLarge => Self::BudgetExceeded(BudgetKind::WorkUnits),
            BakeSpecError::UnrepresentableTimeline => Self::SizeOverflow,
            _ => Self::Malformed(MalformedReason::InvalidConfiguration),
        }
    }
}

/// Non-negative rational time in seconds: `ticks / denominator`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BakeTime {
    ticks: u64,
    denominator: u32,
}

impl BakeTime {
    /// A zero denominator is not finite and is rejected.
    pub fn new(ticks: u64, denominator: u32) -> Result<Self, BakeSpecError> {
        if denominator == 0 {
            return Err(BakeSpecError::UnorderedRange);
        }
        Ok(Self { ticks, denominator })
    }

    #[must_use]
    pub const fn ticks(self) -> u64 {
        self.ticks
    }

    #[must_use]
    pub const fn denominator(self) -> u32 {
        self.denominator
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RendererBackend {
    Cpu,
    Gpu,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ColorTarget {
    Srgb8,
    AnsiTruecolor,
    Ansi256,
    Ansi16,
    PlainText,
}

/// Explicit consent for a caller-supplied event track. There is no `Default`: callers must name it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EventTrackPermission {
    Granted,
    NotGranted,
}

/// Metadata of an event track, validated before the job starts. The events themselves stay with
/// the evaluator; this records their digest, count and last step.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EventTrackManifest {
    digest: [u8; 32],
    event_count: u32,
    last_step: Option<u64>,
    permission: EventTrackPermission,
}

impl EventTrackManifest {
    /// `event_steps` lists the fixed step of every event in track order.
    pub fn new(
        digest: [u8; 32],
        event_steps: &[u64],
        permission: EventTrackPermission,
    ) -> Result<Self, BakeSpecError> {
        if permission != EventTrackPermission::Granted {
            return Err(BakeSpecError::EventTrackNotPermitted);
        }
        let event_count = u32::try_from(event_steps.len())
            .ok()
            .filter(|count| *count <= MAX_EVENT_TRACK_EVENTS)
            .ok_or(BakeSpecError::EventTrackTooLarge)?;
        if event_steps.windows(2).any(|pair| pair[0] > pair[1]) {
            return Err(BakeSpecError::EventTrackUnordered);
        }
        Ok(Self {
            digest,
            event_count,
            last_step: event_steps.last().copied(),
            permission,
        })
    }

    #[must_use]
    pub const fn digest(self) -> [u8; 32] {
        self.digest
    }

    #[must_use]
    pub const fn event_count(self) -> u32 {
        self.event_count
    }
}

/// How live interaction is represented in the bake. No variant observes the user session.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InteractionPolicy {
    /// No interaction (the default stance for every bake).
    None,
    /// A built-in synthetic demonstration chosen by the evaluator, identified by a stable id.
    SyntheticDemonstration { demonstration_id: u32 },
    /// An explicitly supplied, permitted and validated event track.
    EventTrack(EventTrackManifest),
}

/// Unvalidated bake parameters. Call [`BakeSpec::new`] to validate.
#[derive(Clone, Copy, Debug)]
pub struct BakeParameters {
    pub input_digest: [u8; 32],
    pub output_pixels: (u32, u32),
    pub grid: (u32, u32),
    pub font_identity: [u8; 32],
    pub algorithm_version: u32,
    pub seed: u32,
    pub start: BakeTime,
    pub end: BakeTime,
    pub fps: Rational,
    pub simulation_hz: u16,
    pub renderer: RendererBackend,
    pub color_target: ColorTarget,
    pub effect_settings_digest: [u8; 32],
    pub interaction: InteractionPolicy,
}

/// A validated bake specification: every field a replay needs, plus its derived frame count.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BakeSpec {
    input_digest: [u8; 32],
    output_pixels: (u32, u32),
    grid: (u32, u32),
    font_identity: [u8; 32],
    algorithm_version: u32,
    seed: u32,
    start: BakeTime,
    end: BakeTime,
    fps: Rational,
    simulation_hz: u16,
    renderer: RendererBackend,
    color_target: ColorTarget,
    effect_settings_digest: [u8; 32],
    interaction: InteractionPolicy,
    frame_count: u64,
}

impl BakeSpec {
    pub fn new(parameters: BakeParameters) -> Result<Self, BakeSpecError> {
        let BakeParameters {
            input_digest,
            output_pixels,
            grid,
            font_identity,
            algorithm_version,
            seed,
            start,
            end,
            fps,
            simulation_hz,
            renderer,
            color_target,
            effect_settings_digest,
            interaction,
        } = parameters;
        let in_bounds =
            |(a, b): (u32, u32), max: u32| (1..=max).contains(&a) && (1..=max).contains(&b);
        if !in_bounds(output_pixels, MAX_OUTPUT_PIXELS) {
            return Err(BakeSpecError::ZeroOrOversizedResolution);
        }
        if !in_bounds(grid, MAX_GRID_CELLS) {
            return Err(BakeSpecError::ZeroOrOversizedGrid);
        }
        if algorithm_version == 0 || algorithm_version > BAKE_ALGORITHM_VERSION {
            return Err(BakeSpecError::UnsupportedAlgorithmVersion);
        }
        if !(1..=MAX_SIMULATION_HZ).contains(&simulation_hz) {
            return Err(BakeSpecError::InvalidSimulationRate);
        }
        // start < end, compared exactly: s_t / s_d < e_t / e_d.
        let start_scaled = u128::from(start.ticks) * u128::from(end.denominator);
        let end_scaled = u128::from(end.ticks) * u128::from(start.denominator);
        if start_scaled >= end_scaled {
            return Err(BakeSpecError::UnorderedRange);
        }
        // frames = ceil((end - start) * fps), all in u128 (operands < 2^64 * 2^32 * 2^32).
        let numerator = (end_scaled - start_scaled)
            .checked_mul(u128::from(fps.numerator()))
            .ok_or(BakeSpecError::UnrepresentableTimeline)?;
        let denominator = u128::from(start.denominator)
            * u128::from(end.denominator)
            * u128::from(fps.denominator());
        let frames = numerator.div_ceil(denominator);
        let frame_count = u64::try_from(frames)
            .ok()
            .filter(|frames| *frames <= MAX_BAKE_FRAMES)
            .ok_or(BakeSpecError::UnrepresentableTimeline)?;
        let spec = Self {
            input_digest,
            output_pixels,
            grid,
            font_identity,
            algorithm_version,
            seed,
            start,
            end,
            fps,
            simulation_hz,
            renderer,
            color_target,
            effect_settings_digest,
            interaction,
            frame_count,
        };
        let final_step = spec.step_for_frame(frame_count - 1);
        if final_step > MAX_BAKE_STEPS {
            return Err(BakeSpecError::UnrepresentableTimeline);
        }
        if let InteractionPolicy::EventTrack(manifest) = interaction {
            if manifest.permission != EventTrackPermission::Granted {
                return Err(BakeSpecError::EventTrackNotPermitted);
            }
            if manifest.last_step.is_some_and(|step| step > final_step) {
                return Err(BakeSpecError::EventAfterEnd);
            }
        }
        Ok(spec)
    }

    /// `floor(frame * hz / fps)`: the fixed simulation step reached when `frame` is rendered.
    #[must_use]
    pub fn step_for_frame(&self, frame: u64) -> u64 {
        // Operands: frame < 2^24, fps.denominator < 2^32, hz < 2^8: far below u128 limits.
        let numerator =
            u128::from(frame) * u128::from(self.fps.denominator()) * u128::from(self.simulation_hz);
        (numerator / u128::from(self.fps.numerator())) as u64
    }

    #[must_use]
    pub const fn frame_count(&self) -> u64 {
        self.frame_count
    }

    #[must_use]
    pub fn final_step(&self) -> u64 {
        self.step_for_frame(self.frame_count - 1)
    }

    /// Exact, reduced timestamp of `frame` in seconds as `(numerator, denominator)`.
    #[must_use]
    pub fn timestamp_for_frame(&self, frame: u64) -> (u128, u128) {
        let start_den = u128::from(self.start.denominator);
        let fps_num = u128::from(self.fps.numerator());
        let numerator = u128::from(self.start.ticks) * fps_num
            + u128::from(frame) * u128::from(self.fps.denominator()) * start_den;
        let denominator = start_den * fps_num;
        let divisor = gcd(numerator, denominator);
        (numerator / divisor, denominator / divisor)
    }

    #[must_use]
    pub const fn seed(&self) -> u32 {
        self.seed
    }

    #[must_use]
    pub const fn simulation_hz(&self) -> u16 {
        self.simulation_hz
    }

    #[must_use]
    pub const fn interaction(&self) -> InteractionPolicy {
        self.interaction
    }

    #[must_use]
    pub const fn algorithm_version(&self) -> u32 {
        self.algorithm_version
    }

    #[must_use]
    pub const fn font_identity(&self) -> [u8; 32] {
        self.font_identity
    }

    #[must_use]
    pub const fn input_digest(&self) -> [u8; 32] {
        self.input_digest
    }

    #[must_use]
    pub const fn effect_settings_digest(&self) -> [u8; 32] {
        self.effect_settings_digest
    }

    #[must_use]
    pub const fn output_pixels(&self) -> (u32, u32) {
        self.output_pixels
    }

    #[must_use]
    pub const fn grid(&self) -> (u32, u32) {
        self.grid
    }

    #[must_use]
    pub const fn renderer(&self) -> RendererBackend {
        self.renderer
    }

    #[must_use]
    pub const fn color_target(&self) -> ColorTarget {
        self.color_target
    }

    #[must_use]
    pub const fn fps(&self) -> Rational {
        self.fps
    }

    #[must_use]
    pub const fn start(&self) -> BakeTime {
        self.start
    }

    #[must_use]
    pub const fn end(&self) -> BakeTime {
        self.end
    }
}

fn gcd(mut a: u128, mut b: u128) -> u128 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a.max(1)
}

/// Position of one frame on the synthetic timeline.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BakeFrame {
    pub index: u64,
    /// Fixed simulation step that must have been applied before this frame renders.
    pub step_index: u64,
    /// Exact reduced timestamp in seconds, `(numerator, denominator)`.
    pub timestamp: (u128, u128),
}

/// Stateful scene side of a bake. Methods are called strictly in timeline order.
pub trait BakeEvaluator {
    /// What one rendered frame hands to the encoder (for example a minimal readback).
    type Output;

    /// Applies exactly one fixed simulation step (absolute index `step_index`, starting at 1),
    /// including any permitted events scheduled for it. Called once per step, never skipped.
    fn advance_step(&mut self, step_index: u64) -> Result<(), Error>;

    /// Runs conversion (as required), effects, render and minimal readback for `frame`.
    fn render_frame(&mut self, frame: &BakeFrame) -> Result<Self::Output, Error>;
}

/// Encoding side of a bake. Its speed has no influence on what the evaluator computes.
pub trait BakeEncoder<Output> {
    fn encode(&mut self, frame: &BakeFrame, output: Output) -> Result<(), Error>;
}

/// Limitations a baked output carries and a receipt must disclose.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BakeLimitation {
    /// Font and glyph density are fixed at bake time and cannot be changed afterwards.
    FontAndDensityBaked,
    /// Source detail beyond the baked grid/resolution is not recoverable from the output.
    SourceDetailNotRecoverable,
    /// The output is not editable as the original package/project.
    NotEditable,
    /// Live interaction is not retained; only the recorded policy is.
    LiveInteractionNotRetained,
}

const LIMITATIONS: [BakeLimitation; 4] = [
    BakeLimitation::FontAndDensityBaked,
    BakeLimitation::SourceDetailNotRecoverable,
    BakeLimitation::NotEditable,
    BakeLimitation::LiveInteractionNotRetained,
];

/// What a completed bake did, and the limitations of its output.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BakeReceipt {
    pub spec: BakeSpec,
    pub frames_encoded: u64,
    pub steps_evaluated: u64,
}

impl BakeReceipt {
    #[must_use]
    pub const fn limitations(&self) -> &'static [BakeLimitation] {
        &LIMITATIONS
    }
}

/// Runs the whole job. The spec is already validated; cancellation is polled before every step
/// and frame, and no partial receipt is returned on failure.
pub fn run_bake<E: BakeEvaluator, N: BakeEncoder<E::Output>>(
    spec: &BakeSpec,
    evaluator: &mut E,
    encoder: &mut N,
    cancellation: &CancellationToken,
) -> Result<BakeReceipt, Error> {
    let mut applied_step = 0_u64;
    for index in 0..spec.frame_count {
        let step_index = spec.step_for_frame(index);
        while applied_step < step_index {
            if cancellation.is_cancelled() {
                return Err(Error::Cancelled);
            }
            applied_step += 1;
            evaluator.advance_step(applied_step)?;
        }
        if cancellation.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let frame = BakeFrame {
            index,
            step_index,
            timestamp: spec.timestamp_for_frame(index),
        };
        let output = evaluator.render_frame(&frame)?;
        encoder.encode(&frame, output)?;
    }
    Ok(BakeReceipt {
        spec: *spec,
        frames_encoded: spec.frame_count,
        steps_evaluated: applied_step,
    })
}
