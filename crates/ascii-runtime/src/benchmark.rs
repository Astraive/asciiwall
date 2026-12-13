//! Reproducible cold, warm and repeated benchmark reporting.
//!
//! [`run_benchmark`] drives a caller-supplied [`BenchmarkWorkload`] through separate cold and warm
//! trial phases and emits one versioned [`BenchmarkReport`]. The harness measures and records; it
//! never ships a benchmark-only runtime path, never loosens a budget, and never reports a value it
//! did not observe.
//!
//! # Method
//!
//! * At least [`MIN_TRIALS`] cold trials and [`MIN_TRIALS`] warm trials are required. A cold trial
//!   calls [`BenchmarkWorkload::prepare`] with [`Phase::Cold`] (the workload must discard every
//!   cache it owns) and measures from the first frame with no warmup. A warm trial prepares with
//!   [`Phase::Warm`], runs `warmup_frames` unrecorded frames, then measures. Cold and warm results
//!   are never pooled.
//! * Timing distributions come from [`RuntimeMetrics`] (nearest-rank percentiles with sample
//!   counts). Outliers are preserved and annotated, never trimmed.
//! * Every trial records a digest of the produced cell output so timing can be paired with a
//!   quality artifact; [`compare_reports`] refuses to call a run with different output "faster".
//! * Provenance carries separate hashes for environment, source fixture, settings, font, codec and
//!   shader so a changed input cannot be compared without a label.
//! * Provisional goals (30 FPS interval, density conversion p95 8 ms, rendering p95 4 ms) are
//!   recorded as met, missed or not measured, never hidden. They are design budgets for a declared
//!   reference machine, not guarantees, and not regression thresholds.
//!
//! # Content
//!
//! The report holds numbers, digests, enumerated labels and operator-declared descriptors. Source
//! pixels and cell output bytes are never serialized; cell output is returned separately in
//! [`BenchmarkReport::artifacts`], which is skipped by serialization.

use std::time::Instant;

use ascii_core::{BudgetKind, CancellationToken, Error, MalformedReason};
use serde::Serialize;

use crate::metrics::{
    ClockDomain, FrameOutcome, GpuTimestampSupport, MetricsReport, RuntimeMetrics, SAMPLE_WINDOW,
    StartupPhase,
};

/// Version of the benchmark report layout.
pub const BENCHMARK_SCHEMA_VERSION: u32 = 1;
/// Minimum number of trials per phase.
pub const MIN_TRIALS: u32 = 5;
/// Maximum number of trials per phase.
pub const MAX_TRIALS: u32 = 64;
/// Maximum measured frames per trial; equals the metrics sample window so no sample is evicted.
pub const MAX_FRAMES_PER_TRIAL: u32 = SAMPLE_WINDOW as u32;
/// Maximum unrecorded warmup frames per warm trial.
pub const MAX_WARMUP_FRAMES: u32 = 100_000;
/// Maximum size of one quality artifact.
pub const MAX_ARTIFACT_BYTES: usize = 16 * 1024 * 1024;
/// Maximum length of one declared descriptor string.
pub const MAX_DESCRIPTOR_BYTES: usize = 256;

/// Provisional Balanced 30 FPS presentation interval.
pub const GOAL_FRAME_INTERVAL_NS: u64 = 33_333_333;
/// Provisional density-conversion p95 goal.
pub const GOAL_CONVERSION_P95_NS: u64 = 8_000_000;
/// Provisional GPU rendering p95 goal.
pub const GOAL_RENDERING_P95_NS: u64 = 4_000_000;

/// A sample is an outlier when it exceeds this multiple of the trial median.
const OUTLIER_FACTOR: u64 = 3;

/// Trial phase.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// Every cache owned by the workload has been discarded.
    Cold,
    /// Caches are populated and `warmup_frames` have run.
    Warm,
}

/// What kind of machine produced the numbers.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EnvironmentKind {
    /// A named, declared reference machine.
    ReferenceMachine,
    /// A CI virtual machine: valid for algorithm and report regressions only.
    VirtualRunner,
}

/// Operator-declared environment. Every field is required and non-empty; use an explicit word such
/// as `none` rather than leaving a field blank.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Environment {
    pub kind: EnvironmentKind,
    pub hardware: String,
    pub os_build: String,
    pub compositor: String,
    pub gpu: String,
    pub gpu_driver_backend: String,
    pub power_mode: String,
    pub display_layout: String,
    pub display_resolution: String,
    pub display_refresh: String,
    pub thermal_conditions: String,
    pub background_conditions: String,
}

/// Source fixture identity. Pixels are never carried; only the rights-cleared content hash.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Fixture {
    pub name: String,
    /// Lowercase hex SHA-256 of the fixture bytes.
    pub sha256: String,
    pub rights_cleared: bool,
}

/// Declared workload settings.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Settings {
    pub columns: u32,
    pub rows: u32,
    pub scene: String,
    pub seed: u64,
    pub fit: String,
    pub font: String,
    pub codec_build: String,
    pub shader_revision: String,
    pub engine_revision: String,
    /// Remaining matcher/density/colour settings, canonically formatted by the caller.
    pub other: String,
}

/// Trial plan.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct TrialPlan {
    pub cold_trials: u32,
    pub warm_trials: u32,
    pub warmup_frames: u32,
    pub frames_per_trial: u32,
}

/// Full benchmark specification.
#[derive(Clone, Debug)]
pub struct BenchmarkSpec {
    pub name: String,
    pub environment: Environment,
    pub fixture: Fixture,
    pub settings: Settings,
    pub plan: TrialPlan,
    /// Whether the platform exposes GPU timestamp queries.
    pub gpu_timestamps: GpuTimestampSupport,
}

/// A workload driven by the harness through the real engine stages.
pub trait BenchmarkWorkload {
    /// Prepares one trial. `Phase::Cold` must discard every cache the workload owns. An error
    /// (for example `TemporarilyUnavailable` for missing native hardware) aborts the run; an
    /// unavailable device is never a passing benchmark.
    fn prepare(&mut self, phase: Phase) -> Result<(), Error>;

    /// Produces one frame and reports its stage timings.
    fn run_frame(&mut self, frame: u32) -> Result<FrameSample, Error>;

    /// Cell output of the most recent measured frame, for quality comparison.
    fn cell_output(&self) -> &[u8];
}

/// Stage timings of one frame, measured by the workload around the real engine stages.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameSample {
    /// Conversion or simulation time, when conversion ran for this frame.
    pub conversion_ns: Option<u64>,
    /// CPU submission time.
    pub cpu_submit_ns: u64,
    /// GPU execution time from a timestamp query, when available.
    pub gpu_ns: Option<u64>,
}

/// Cell output kept next to a trial for quality comparison. Not serialized.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QualityArtifact {
    pub phase: Phase,
    pub trial: u32,
    pub digest: String,
    pub bytes: Vec<u8>,
}

/// Provenance hashes. Each covers only the named inputs.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ProvenanceHashes {
    pub environment: String,
    pub source: String,
    pub settings: String,
    pub font: String,
    pub codec: String,
    pub shader: String,
}

/// Provenance of a report.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Provenance {
    pub hash_algorithm: &'static str,
    pub environment: Environment,
    pub fixture: Fixture,
    pub settings: Settings,
    pub hashes: ProvenanceHashes,
}

/// Measurement method and policy, recorded verbatim in every report.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Method {
    pub plan: TrialPlan,
    pub cold_warmup_frames: u32,
    pub frame_timing: &'static str,
    pub percentiles: &'static str,
    pub outlier_policy: &'static str,
    pub phases_pooled: bool,
}

/// Outlier annotation for one distribution. Outliers are preserved in the samples, only counted.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct OutlierNote {
    pub median_ns: Option<u64>,
    pub threshold_ns: Option<u64>,
    pub over_threshold: u64,
    pub max_ns: Option<u64>,
}

/// Quality record of one trial.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct QualityRecord {
    pub cell_output_digest: String,
    pub cell_output_bytes: u64,
}

/// One measured trial.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct TrialReport {
    pub phase: Phase,
    pub index: u32,
    pub measured_frames: u32,
    /// Frames on which conversion ran.
    pub conversion_ticks: u64,
    /// Conversion ticks after the first measured frame (zero for a static scene).
    pub conversion_ticks_after_first: u64,
    pub frame_outliers: OutlierNote,
    pub conversion_outliers: OutlierNote,
    pub thermal_note: String,
    pub quality: QualityRecord,
    pub metrics: MetricsReport,
}

/// Cross-trial distribution of one per-trial percentile.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct TrialSpread {
    pub trials: u32,
    pub min: Option<u64>,
    pub median: Option<u64>,
    pub max: Option<u64>,
}

/// Per-phase summary across trials.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct PhaseSummary {
    pub phase: Phase,
    pub trials: u32,
    pub conversion_p95_ns: TrialSpread,
    pub frame_p95_ns: TrialSpread,
    pub gpu_p95_ns: TrialSpread,
    pub quality_consistent: bool,
}

/// A measurement the harness could not or did not make.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Limitation {
    pub key: &'static str,
    pub detail: String,
}

/// Outcome of a comparison against a provisional goal.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum GoalStatus {
    Met { actual_ns: u64 },
    Missed { actual_ns: u64 },
    NotMeasured { reason: &'static str },
}

/// A provisional goal and what was observed against it. Goals are never regression thresholds.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct GoalCheck {
    pub phase: Phase,
    pub goal: &'static str,
    pub goal_ns: u64,
    pub provisional: bool,
    pub status: GoalStatus,
}

/// The versioned benchmark report.
#[derive(Clone, Debug, Serialize)]
pub struct BenchmarkReport {
    pub schema_version: u32,
    pub metrics_schema_version: u32,
    pub name: String,
    pub provenance: Provenance,
    pub method: Method,
    pub trials: Vec<TrialReport>,
    pub summaries: Vec<PhaseSummary>,
    pub limitations: Vec<Limitation>,
    pub goals: Vec<GoalCheck>,
    /// Cell outputs for quality review; never serialized into the metric JSON.
    #[serde(skip)]
    pub artifacts: Vec<QualityArtifact>,
}

impl BenchmarkReport {
    /// Serializes the content-free metric report.
    #[must_use]
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }

    /// Summary for one phase.
    #[must_use]
    pub fn summary(&self, phase: Phase) -> Option<&PhaseSummary> {
        self.summaries.iter().find(|summary| summary.phase == phase)
    }
}

/// Provenance field that differs between two reports.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Mismatch {
    SchemaVersion,
    Environment,
    Source,
    Settings,
    Font,
    Codec,
    Shader,
}

/// Why two reports cannot be compared.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ComparisonError {
    /// One or more provenance hashes differ; the comparison would be apples-to-oranges.
    Incomparable(Vec<Mismatch>),
}

impl core::fmt::Display for ComparisonError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str("reports have different provenance and are not comparable")
    }
}

impl std::error::Error for ComparisonError {}

/// Result of comparing two comparable reports.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Comparison {
    /// Cell outputs match across every trial of both reports.
    pub quality_equivalent: bool,
    /// Engine revisions differ (the usual reason to compare).
    pub engine_revision_differs: bool,
}

impl Comparison {
    /// A speedup may be claimed only for equivalent output.
    #[must_use]
    pub const fn speedup_claim_allowed(self) -> bool {
        self.quality_equivalent
    }
}

/// Checks that two reports were produced from the same environment, fixture, settings, font,
/// codec and shader, and whether their quality artifacts are equivalent.
pub fn compare_reports(
    baseline: &BenchmarkReport,
    candidate: &BenchmarkReport,
) -> Result<Comparison, ComparisonError> {
    let (a, b) = (&baseline.provenance.hashes, &candidate.provenance.hashes);
    let mut mismatches = Vec::new();
    for (differs, mismatch) in [
        (
            baseline.schema_version != candidate.schema_version,
            Mismatch::SchemaVersion,
        ),
        (a.environment != b.environment, Mismatch::Environment),
        (a.source != b.source, Mismatch::Source),
        (a.settings != b.settings, Mismatch::Settings),
        (a.font != b.font, Mismatch::Font),
        (a.codec != b.codec, Mismatch::Codec),
        (a.shader != b.shader, Mismatch::Shader),
    ] {
        if differs {
            mismatches.push(mismatch);
        }
    }
    if !mismatches.is_empty() {
        return Err(ComparisonError::Incomparable(mismatches));
    }
    let digest = baseline
        .trials
        .first()
        .map(|trial| trial.quality.cell_output_digest.as_str());
    let quality_equivalent = baseline
        .trials
        .iter()
        .chain(&candidate.trials)
        .all(|trial| Some(trial.quality.cell_output_digest.as_str()) == digest);
    Ok(Comparison {
        quality_equivalent,
        engine_revision_differs: baseline.provenance.settings.engine_revision
            != candidate.provenance.settings.engine_revision,
    })
}

const HASH_ALGORITHM: &str = "fnv1a64";

/// Length-prefixed FNV-1a 64 over fields; provenance identity, not a security boundary.
fn hash_fields(fields: &[&[u8]]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut absorb = |bytes: &[u8]| {
        for byte in bytes {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    };
    for field in fields {
        absorb(&(field.len() as u64).to_le_bytes());
        absorb(field);
    }
    format!("{HASH_ALGORITHM}:{hash:016x}")
}

fn hash_strs(fields: &[&str]) -> String {
    let bytes: Vec<&[u8]> = fields.iter().map(|field| field.as_bytes()).collect();
    hash_fields(&bytes)
}

fn invalid() -> Error {
    Error::Malformed(MalformedReason::InvalidConfiguration)
}

fn descriptor(value: &str) -> Result<(), Error> {
    if value.trim().is_empty() || value.len() > MAX_DESCRIPTOR_BYTES {
        return Err(invalid());
    }
    Ok(())
}

fn preflight(spec: &BenchmarkSpec) -> Result<(), Error> {
    let environment = &spec.environment;
    let settings = &spec.settings;
    for value in [
        &spec.name,
        &environment.hardware,
        &environment.os_build,
        &environment.compositor,
        &environment.gpu,
        &environment.gpu_driver_backend,
        &environment.power_mode,
        &environment.display_layout,
        &environment.display_resolution,
        &environment.display_refresh,
        &environment.thermal_conditions,
        &environment.background_conditions,
        &spec.fixture.name,
        &settings.scene,
        &settings.fit,
        &settings.font,
        &settings.codec_build,
        &settings.shader_revision,
        &settings.engine_revision,
    ] {
        descriptor(value)?;
    }
    if settings.other.len() > MAX_DESCRIPTOR_BYTES * 4 {
        return Err(invalid());
    }
    let sha = &spec.fixture.sha256;
    if sha.len() != 64
        || !sha
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(Error::MissingAsset);
    }
    if !spec.fixture.rights_cleared {
        return Err(Error::PermissionDenied);
    }
    if settings.columns == 0 || settings.rows == 0 {
        return Err(Error::Malformed(MalformedReason::EmptyDimensions));
    }
    let plan = spec.plan;
    if plan.cold_trials < MIN_TRIALS || plan.warm_trials < MIN_TRIALS {
        return Err(invalid());
    }
    if plan.cold_trials > MAX_TRIALS
        || plan.warm_trials > MAX_TRIALS
        || plan.frames_per_trial == 0
        || plan.frames_per_trial > MAX_FRAMES_PER_TRIAL
        || plan.warmup_frames == 0
    {
        return Err(if plan.frames_per_trial == 0 || plan.warmup_frames == 0 {
            invalid()
        } else {
            Error::BudgetExceeded(BudgetKind::WorkUnits)
        });
    }
    if plan.warmup_frames > MAX_WARMUP_FRAMES {
        return Err(Error::BudgetExceeded(BudgetKind::WorkUnits));
    }
    Ok(())
}

fn provenance(spec: &BenchmarkSpec) -> Provenance {
    let e = &spec.environment;
    let s = &spec.settings;
    let environment = hash_strs(&[
        match e.kind {
            EnvironmentKind::ReferenceMachine => "reference",
            EnvironmentKind::VirtualRunner => "virtual",
        },
        &e.hardware,
        &e.os_build,
        &e.compositor,
        &e.gpu,
        &e.gpu_driver_backend,
        &e.power_mode,
        &e.display_layout,
        &e.display_resolution,
        &e.display_refresh,
    ]);
    let plan = spec.plan;
    let settings = hash_strs(&[
        &s.columns.to_string(),
        &s.rows.to_string(),
        &s.scene,
        &s.seed.to_string(),
        &s.fit,
        &s.other,
        &plan.warmup_frames.to_string(),
        &plan.frames_per_trial.to_string(),
    ]);
    Provenance {
        hash_algorithm: HASH_ALGORITHM,
        environment: e.clone(),
        fixture: spec.fixture.clone(),
        settings: s.clone(),
        hashes: ProvenanceHashes {
            environment,
            source: hash_strs(&[&spec.fixture.sha256]),
            settings,
            font: hash_strs(&[&s.font]),
            codec: hash_strs(&[&s.codec_build]),
            shader: hash_strs(&[&s.shader_revision]),
        },
    }
}

fn outliers(samples: &[u64]) -> OutlierNote {
    if samples.is_empty() {
        return OutlierNote {
            median_ns: None,
            threshold_ns: None,
            over_threshold: 0,
            max_ns: None,
        };
    }
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    let median = sorted[(sorted.len() - 1) / 2];
    let threshold = median.saturating_mul(OUTLIER_FACTOR);
    OutlierNote {
        median_ns: Some(median),
        threshold_ns: Some(threshold),
        over_threshold: sorted.iter().filter(|sample| **sample > threshold).count() as u64,
        max_ns: sorted.last().copied(),
    }
}

fn nanos(duration: std::time::Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

fn spread(values: &mut [u64], trials: u32) -> TrialSpread {
    values.sort_unstable();
    TrialSpread {
        trials,
        min: values.first().copied(),
        median: values.get(values.len().saturating_sub(1) / 2).copied(),
        max: values.last().copied(),
    }
}

/// Runs the benchmark with the wall clock.
///
/// # Errors
///
/// Returns a typed error for an invalid or unlicensed spec, a cancelled run, an exceeded bound, or
/// any workload failure (including an unavailable device). No partial report is returned.
pub fn run_benchmark(
    spec: &BenchmarkSpec,
    workload: &mut dyn BenchmarkWorkload,
    cancellation: &CancellationToken,
) -> Result<BenchmarkReport, Error> {
    let origin = Instant::now();
    run_benchmark_with_clock(spec, workload, cancellation, &mut || {
        nanos(origin.elapsed())
    })
}

/// Runs the benchmark with an injected monotonic nanosecond clock (used by tests).
///
/// # Errors
///
/// See [`run_benchmark`].
pub fn run_benchmark_with_clock(
    spec: &BenchmarkSpec,
    workload: &mut dyn BenchmarkWorkload,
    cancellation: &CancellationToken,
    clock: &mut dyn FnMut() -> u64,
) -> Result<BenchmarkReport, Error> {
    preflight(spec)?;
    let mut trials = Vec::new();
    let mut artifacts = Vec::new();
    for (phase, count) in [
        (Phase::Cold, spec.plan.cold_trials),
        (Phase::Warm, spec.plan.warm_trials),
    ] {
        for index in 0..count {
            let (trial, artifact) = run_trial(spec, workload, cancellation, clock, phase, index)?;
            trials.push(trial);
            artifacts.push(artifact);
        }
    }
    let summaries = [Phase::Cold, Phase::Warm]
        .map(|phase| summarize(phase, &trials))
        .to_vec();
    let goals = [Phase::Cold, Phase::Warm]
        .iter()
        .flat_map(|phase| goal_checks(*phase, &trials))
        .collect();
    Ok(BenchmarkReport {
        schema_version: BENCHMARK_SCHEMA_VERSION,
        metrics_schema_version: crate::metrics::METRICS_SCHEMA_VERSION,
        name: spec.name.clone(),
        provenance: provenance(spec),
        method: Method {
            plan: spec.plan,
            cold_warmup_frames: 0,
            frame_timing: "wall clock around each run_frame call (end to end, CPU side)",
            percentiles: "nearest rank over every measured frame of one trial",
            outlier_policy: "preserved in distributions; samples above 3x trial median counted",
            phases_pooled: false,
        },
        trials,
        summaries,
        limitations: limitations(spec),
        goals,
        artifacts,
    })
}

fn run_trial(
    spec: &BenchmarkSpec,
    workload: &mut dyn BenchmarkWorkload,
    cancellation: &CancellationToken,
    clock: &mut dyn FnMut() -> u64,
    phase: Phase,
    index: u32,
) -> Result<(TrialReport, QualityArtifact), Error> {
    let check = || {
        if cancellation.is_cancelled() {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    };
    check()?;
    let prepare_start = clock();
    workload.prepare(phase)?;
    let prepare_ns = clock().saturating_sub(prepare_start);
    let mut frame_counter = 0u32;
    if phase == Phase::Warm {
        for _ in 0..spec.plan.warmup_frames {
            check()?;
            workload.run_frame(frame_counter)?;
            frame_counter = frame_counter.wrapping_add(1);
        }
    }
    let mut metrics = RuntimeMetrics::new(spec.gpu_timestamps);
    let _ = metrics.record_startup(StartupPhase::Import, prepare_ns);
    let mut frame_samples = Vec::new();
    let mut conversion_samples = Vec::new();
    let mut ticks = 0u64;
    let mut ticks_after_first = 0u64;
    for measured in 0..spec.plan.frames_per_trial {
        check()?;
        let start = clock();
        let sample = workload.run_frame(frame_counter)?;
        let elapsed = clock().saturating_sub(start);
        frame_counter = frame_counter.wrapping_add(1);
        if measured == 0 {
            let _ = metrics.record_startup(StartupPhase::FirstValidFrame, elapsed);
        }
        metrics.record_cpu_time_per_frame(elapsed);
        frame_samples.push(elapsed);
        metrics
            .record_cpu_submit(ClockDomain::CpuMonotonic, sample.cpu_submit_ns)
            .map_err(|_| invalid())?;
        if let Some(conversion) = sample.conversion_ns {
            metrics.record_conversion(conversion);
            conversion_samples.push(conversion);
            ticks += 1;
            if measured > 0 {
                ticks_after_first += 1;
            }
        }
        if let Some(gpu) = sample.gpu_ns {
            // Rejected unless the spec declared timestamp support: CPU time is never relabelled.
            metrics
                .record_gpu_execution(ClockDomain::GpuTimestamp, gpu)
                .map_err(|_| invalid())?;
        }
        metrics.record_frame(FrameOutcome::OnTime);
    }
    let output = workload.cell_output();
    if output.len() > MAX_ARTIFACT_BYTES {
        return Err(Error::BudgetExceeded(BudgetKind::FrameBytes));
    }
    let digest = hash_fields(&[output]);
    let artifact = QualityArtifact {
        phase,
        trial: index,
        digest: digest.clone(),
        bytes: output.to_vec(),
    };
    let trial = TrialReport {
        phase,
        index,
        measured_frames: spec.plan.frames_per_trial,
        conversion_ticks: ticks,
        conversion_ticks_after_first: ticks_after_first,
        frame_outliers: outliers(&frame_samples),
        conversion_outliers: outliers(&conversion_samples),
        thermal_note: format!(
            "declared: {}; background: {}; harness does not sample temperature",
            spec.environment.thermal_conditions, spec.environment.background_conditions
        ),
        quality: QualityRecord {
            cell_output_digest: digest,
            cell_output_bytes: output.len() as u64,
        },
        metrics: metrics.report(),
    };
    Ok((trial, artifact))
}

fn summarize(phase: Phase, trials: &[TrialReport]) -> PhaseSummary {
    let selected: Vec<&TrialReport> = trials.iter().filter(|t| t.phase == phase).collect();
    let count = selected.len() as u32;
    let collect = |pick: &dyn Fn(&TrialReport) -> Option<u64>| -> TrialSpread {
        let mut values: Vec<u64> = selected.iter().filter_map(|t| pick(t)).collect();
        spread(&mut values, count)
    };
    let digest = selected
        .first()
        .map(|t| t.quality.cell_output_digest.as_str());
    PhaseSummary {
        phase,
        trials: count,
        conversion_p95_ns: collect(&|t| t.metrics.conversion.p95),
        frame_p95_ns: collect(&|t| t.metrics.cpu_time_per_frame.p95),
        gpu_p95_ns: collect(&|t| match &t.metrics.gpu_execution {
            crate::metrics::GpuExecutionReport::Available { timing, .. } => timing.p95,
            crate::metrics::GpuExecutionReport::Unavailable { .. } => None,
        }),
        quality_consistent: selected
            .iter()
            .all(|t| Some(t.quality.cell_output_digest.as_str()) == digest),
    }
}

fn goal_checks(phase: Phase, trials: &[TrialReport]) -> Vec<GoalCheck> {
    let summary = summarize(phase, trials);
    let check =
        |goal: &'static str, goal_ns: u64, worst: Option<u64>, reason: &'static str| GoalCheck {
            phase,
            goal,
            goal_ns,
            provisional: true,
            status: match worst {
                Some(actual_ns) if actual_ns <= goal_ns => GoalStatus::Met { actual_ns },
                Some(actual_ns) => GoalStatus::Missed { actual_ns },
                None => GoalStatus::NotMeasured { reason },
            },
        };
    // The worst trial is compared so one bad trial is never averaged away.
    vec![
        check(
            "frame_interval_p95_30fps",
            GOAL_FRAME_INTERVAL_NS,
            summary.frame_p95_ns.max,
            "no_frames",
        ),
        check(
            "density_conversion_p95",
            GOAL_CONVERSION_P95_NS,
            summary.conversion_p95_ns.max,
            "no_conversion_samples",
        ),
        check(
            "gpu_rendering_p95",
            GOAL_RENDERING_P95_NS,
            summary.gpu_p95_ns.max,
            "gpu_timestamps_unavailable",
        ),
    ]
}

fn limitations(spec: &BenchmarkSpec) -> Vec<Limitation> {
    let mut list = Vec::new();
    if let GpuTimestampSupport::Unsupported(reason) = spec.gpu_timestamps {
        list.push(Limitation {
            key: "gpu_timestamps_unavailable",
            detail: format!(
                "{reason}; timings are end-to-end CPU-side and are not GPU execution time"
            ),
        });
    }
    list.push(Limitation {
        key: "energy_not_instrumented",
        detail: "no energy or GPU residency measurement; no battery claim is made".to_owned(),
    });
    list.push(Limitation {
        key: "thermal_not_sampled",
        detail: "thermal state is operator-declared, not sampled by the harness".to_owned(),
    });
    if spec.environment.kind == EnvironmentKind::VirtualRunner {
        list.push(Limitation {
            key: "virtual_runner",
            detail: "valid for algorithm and report regressions only; not authoritative for GPU, energy or reference-machine goals".to_owned(),
        });
    }
    list.push(Limitation {
        key: "goals_provisional",
        detail: "30 FPS interval, conversion p95 8 ms and rendering p95 4 ms are provisional reference-machine goals, not guarantees or regression thresholds".to_owned(),
    });
    list
}
