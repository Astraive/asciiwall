//! Bounded, versioned runtime metrics for the benchmark harness.
//!
//! The recorder is observational: it never schedules work, performs I/O, or captures content. A
//! report holds only numeric counters, fixed enum labels, and static reason strings; it never holds
//! source pixels, raw desktop events, window titles, paths, or free-form text.
//!
//! # Semantics
//!
//! * Nine [`WorkCategory`] values are accounted separately. An asynchronous boundary is a span
//!   opened with [`RuntimeMetrics::begin_span`] and completed exactly once with
//!   [`RuntimeMetrics::complete_span`]; its duration is attributed only to the category it was
//!   opened under, so a hand-off between stages cannot be counted twice.
//! * CPU submission time and GPU execution time are separate fields with distinct clock domains
//!   ([`ClockDomain`]). GPU execution is `unavailable` with a reason unless
//!   [`GpuTimestampSupport::Supported`] was declared; samples given the wrong clock domain are
//!   rejected, and CPU submit time is never reported as GPU time.
//! * Timing distributions keep at most [`SAMPLE_WINDOW`] most recent samples (nearest-rank
//!   percentiles) plus a saturating total sample count. Counters saturate at `u64::MAX`.
//! * Optional gauges and counters that were never reported serialize as `unavailable`, never zero.
//!
//! # Reset epochs
//!
//! Nothing resets implicitly. [`RuntimeMetrics::reset`] takes a [`ResetEpoch`]:
//! `Cancellation` abandons open spans and counts them as cancelled; `Generation` additionally
//! clears timing windows, frame-outcome, cache, and IPC counters and re-bases peaks to current
//! values while keeping resource lifetime ledgers (so created/destroyed/live still reconcile);
//! `Run` clears everything. Each reset increments the epoch counters in the report.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::clock::MonoTime;

/// Version of the serialized report layout and metric keys.
pub const METRICS_SCHEMA_VERSION: u32 = 1;
/// Maximum retained samples per timing distribution.
pub const SAMPLE_WINDOW: usize = 4096;
/// Maximum concurrently open asynchronous spans.
pub const MAX_OPEN_SPANS: usize = 256;

/// The nine separately accounted kinds of work.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkCategory {
    Decoding,
    Preprocessing,
    GlyphMatching,
    Simulation,
    GpuUpload,
    Drawing,
    Composition,
    Ipc,
    BackgroundMonitoring,
}

impl WorkCategory {
    /// Every category, in report order.
    pub const ALL: [Self; 9] = [
        Self::Decoding,
        Self::Preprocessing,
        Self::GlyphMatching,
        Self::Simulation,
        Self::GpuUpload,
        Self::Drawing,
        Self::Composition,
        Self::Ipc,
        Self::BackgroundMonitoring,
    ];

    /// Stable metric key.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Decoding => "decoding",
            Self::Preprocessing => "preprocessing",
            Self::GlyphMatching => "glyph_matching",
            Self::Simulation => "simulation",
            Self::GpuUpload => "gpu_upload",
            Self::Drawing => "drawing",
            Self::Composition => "composition",
            Self::Ipc => "ipc",
            Self::BackgroundMonitoring => "background_monitoring",
        }
    }

    const fn index(self) -> usize {
        self as usize
    }
}

/// Clock domain of a duration sample. Domains are never mixed.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ClockDomain {
    /// Process-local monotonic CPU clock.
    CpuMonotonic,
    /// Device timestamp-query clock.
    GpuTimestamp,
}

/// Whether the adapter supports GPU timestamp queries.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GpuTimestampSupport {
    Supported,
    /// Unsupported; the static reason is reported verbatim.
    Unsupported(&'static str),
}

/// A resource whose lifetime events must reconcile with its live count.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceKind {
    Decoder,
    Atlas,
    Process,
    QueueEntry,
}

impl ResourceKind {
    const ALL: [Self; 4] = [Self::Decoder, Self::Atlas, Self::Process, Self::QueueEntry];

    const fn index(self) -> usize {
        self as usize
    }
}

/// A queue whose depth is tracked with a high-water mark.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueKind {
    Decoder,
    Frame,
    Control,
}

impl QueueKind {
    const ALL: [Self; 3] = [Self::Decoder, Self::Frame, Self::Control];

    const fn index(self) -> usize {
        self as usize
    }
}

/// One-shot startup latencies.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StartupPhase {
    ColdStart,
    Import,
    FirstValidFrame,
}

impl StartupPhase {
    const ALL: [Self; 3] = [Self::ColdStart, Self::Import, Self::FirstValidFrame];

    const fn index(self) -> usize {
        self as usize
    }
}

/// How a frame ended. Cancelled frames are never counted as on-time presentations.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FrameOutcome {
    OnTime,
    /// Presented late by this many nanoseconds.
    Late {
        lateness_ns: u64,
    },
    Dropped,
    Cancelled,
}

/// Reset scope; see the module documentation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResetEpoch {
    Cancellation,
    Generation,
    Run,
}

/// Typed metric recording failures. A failed call leaves the recorder unchanged.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MetricsError {
    /// The sample's clock domain is not the domain the field requires.
    ClockDomainMismatch,
    /// GPU timestamps were not declared supported.
    GpuTimestampsUnsupported,
    /// A span completed before it began.
    ClockRegression,
    /// The open-span table is full.
    TooManySpans,
    /// The span id is already open.
    DuplicateSpan,
    /// The span id is not open (never begun, already completed, or cancelled).
    UnknownSpan,
    /// A resource was destroyed more times than it was created.
    ResourceUnderflow,
    /// A one-shot startup latency was recorded twice.
    StartupAlreadyRecorded,
}

impl core::fmt::Display for MetricsError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str(match self {
            Self::ClockDomainMismatch => "sample clock domain does not match the metric",
            Self::GpuTimestampsUnsupported => "gpu timestamp queries are not supported",
            Self::ClockRegression => "span completed before it began",
            Self::TooManySpans => "too many open spans",
            Self::DuplicateSpan => "span id is already open",
            Self::UnknownSpan => "span id is not open",
            Self::ResourceUnderflow => "resource destroyed more often than created",
            Self::StartupAlreadyRecorded => "startup latency already recorded",
        })
    }
}

impl std::error::Error for MetricsError {}

/// Bounded most-recent-sample window with a saturating lifetime count.
#[derive(Clone, Debug, Default)]
struct Window {
    samples: Vec<u64>,
    next: usize,
    total: u64,
}

impl Window {
    fn record(&mut self, value: u64) {
        if self.samples.len() < SAMPLE_WINDOW {
            self.samples.push(value);
        } else {
            self.samples[self.next] = value;
            self.next = (self.next + 1) % SAMPLE_WINDOW;
        }
        self.total = self.total.saturating_add(1);
    }

    fn summary(&self) -> TimingSummary {
        let mut sorted = self.samples.clone();
        sorted.sort_unstable();
        TimingSummary {
            unit: "ns",
            sample_count: self.total,
            retained_samples: sorted.len() as u64,
            p50: nearest_rank(&sorted, 50),
            p95: nearest_rank(&sorted, 95),
            p99: nearest_rank(&sorted, 99),
            max: sorted.last().copied(),
        }
    }
}

/// Nearest-rank percentile of an ascending slice.
fn nearest_rank(sorted: &[u64], percentile: usize) -> Option<u64> {
    if sorted.is_empty() {
        return None;
    }
    let rank = (percentile * sorted.len()).div_ceil(100).max(1);
    Some(sorted[rank - 1])
}

#[derive(Clone, Copy, Debug, Default)]
struct Gauge {
    current: u64,
    peak: u64,
}

impl Gauge {
    fn set(&mut self, value: u64) {
        self.current = value;
        self.peak = self.peak.max(value);
    }

    fn rebase(&mut self) {
        self.peak = self.current;
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Ledger {
    created: u64,
    destroyed: u64,
    peak_live: u64,
}

impl Ledger {
    fn live(self) -> u64 {
        self.created.saturating_sub(self.destroyed)
    }
}

#[derive(Clone, Copy, Debug)]
struct OpenSpan {
    category: WorkCategory,
    start_ns: u64,
}

/// Percentile summary of one timing distribution. Percentiles are nearest-rank over the retained
/// window; `sample_count` is the lifetime count since the last clearing epoch.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct TimingSummary {
    pub unit: &'static str,
    pub sample_count: u64,
    pub retained_samples: u64,
    pub p50: Option<u64>,
    pub p95: Option<u64>,
    pub p99: Option<u64>,
    pub max: Option<u64>,
}

/// A metric that is either measured or explicitly unavailable.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Metric<T> {
    Available { value: T },
    Unavailable { reason: &'static str },
}

const NOT_REPORTED: &str = "not_reported";

fn available_or<T>(value: Option<T>, reason: &'static str) -> Metric<T> {
    value.map_or(Metric::Unavailable { reason }, |value| Metric::Available {
        value,
    })
}

/// Per-category accounting.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CategoryReport {
    pub unit: &'static str,
    pub span_count: u64,
    pub total_ns: u64,
    pub timing: TimingSummary,
}

/// CPU submission timing; always on the CPU monotonic clock.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CpuSubmitReport {
    pub clock_domain: ClockDomain,
    pub method: &'static str,
    pub timing: TimingSummary,
}

/// GPU execution timing, present only when timestamp queries are supported.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum GpuExecutionReport {
    Available {
        clock_domain: ClockDomain,
        method: &'static str,
        timing: TimingSummary,
    },
    Unavailable {
        reason: &'static str,
    },
}

/// Frame outcome counters; cancelled frames are separate from on-time presentations.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct FrameReport {
    pub on_time: u64,
    pub late: u64,
    pub dropped: u64,
    pub cancelled: u64,
    pub lateness: TimingSummary,
}

/// Current, peak, and ledger counts for one resource kind.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ResourceReport {
    pub created: u64,
    pub destroyed: u64,
    pub live: u64,
    pub peak_live: u64,
}

/// Queue depth with high-water mark.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct QueueReport {
    pub current: u64,
    pub peak: u64,
}

/// Memory gauges; each is unavailable until reported.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct MemoryReport {
    pub unit: &'static str,
    pub resident: Metric<u64>,
    pub peak_resident: Metric<u64>,
    pub gpu: Metric<u64>,
    pub peak_gpu: Metric<u64>,
}

/// Cache and IPC counters.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct TrafficReport {
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub ipc_bytes: u64,
    pub ipc_busy_ns: u64,
    pub ipc_bytes_per_second: Metric<u64>,
}

/// The versioned, content-free report. Keys are stable across runs.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct MetricsReport {
    pub schema_version: u32,
    pub generation: u64,
    pub reset_epochs: ResetCounts,
    pub startup_ns: BTreeMap<&'static str, Metric<u64>>,
    pub categories: BTreeMap<&'static str, CategoryReport>,
    pub cpu_submit: CpuSubmitReport,
    pub gpu_execution: GpuExecutionReport,
    pub cpu_time_per_frame: TimingSummary,
    pub conversion: TimingSummary,
    pub frames: FrameReport,
    pub memory: MemoryReport,
    pub allocations: Metric<u64>,
    pub idle_wakeups: Metric<u64>,
    pub process_count: Metric<u64>,
    pub queues: BTreeMap<&'static str, QueueReport>,
    pub resources: BTreeMap<&'static str, ResourceReport>,
    pub traffic: TrafficReport,
}

/// How many times each reset scope has occurred.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
pub struct ResetCounts {
    pub cancellation: u64,
    pub generation: u64,
    pub run: u64,
}

/// Bounded runtime metrics recorder.
#[derive(Debug)]
pub struct RuntimeMetrics {
    gpu_support: GpuTimestampSupport,
    generation: u64,
    resets: ResetCounts,
    startup: [Option<u64>; 3],
    category_windows: [Window; 9],
    category_totals: [u64; 9],
    open_spans: BTreeMap<u64, OpenSpan>,
    cpu_submit: Window,
    gpu_execution: Window,
    cpu_time_per_frame: Window,
    conversion: Window,
    lateness: Window,
    frames: [u64; 4],
    resident: Option<Gauge>,
    gpu_memory: Option<Gauge>,
    allocations: Option<u64>,
    idle_wakeups: Option<u64>,
    process_count: Option<u64>,
    queues: [Gauge; 3],
    ledgers: [Ledger; 4],
    cache: [u64; 2],
    ipc: [u64; 2],
}

impl RuntimeMetrics {
    /// Creates an empty recorder for the given GPU timestamp support.
    #[must_use]
    pub fn new(gpu_support: GpuTimestampSupport) -> Self {
        Self {
            gpu_support,
            generation: 0,
            resets: ResetCounts::default(),
            startup: [None; 3],
            category_windows: Default::default(),
            category_totals: [0; 9],
            open_spans: BTreeMap::new(),
            cpu_submit: Window::default(),
            gpu_execution: Window::default(),
            cpu_time_per_frame: Window::default(),
            conversion: Window::default(),
            lateness: Window::default(),
            frames: [0; 4],
            resident: None,
            gpu_memory: None,
            allocations: None,
            idle_wakeups: None,
            process_count: None,
            queues: [Gauge::default(); 3],
            ledgers: [Ledger::default(); 4],
            cache: [0; 2],
            ipc: [0; 2],
        }
    }

    /// Records a synchronous stage duration under exactly one category.
    pub fn record_stage(&mut self, category: WorkCategory, duration_ns: u64) {
        let index = category.index();
        self.category_windows[index].record(duration_ns);
        self.category_totals[index] = self.category_totals[index].saturating_add(duration_ns);
    }

    /// Opens an asynchronous span. The id must be unique among open spans.
    pub fn begin_span(
        &mut self,
        id: u64,
        category: WorkCategory,
        start: MonoTime,
    ) -> Result<(), MetricsError> {
        if self.open_spans.contains_key(&id) {
            return Err(MetricsError::DuplicateSpan);
        }
        if self.open_spans.len() >= MAX_OPEN_SPANS {
            return Err(MetricsError::TooManySpans);
        }
        self.open_spans.insert(
            id,
            OpenSpan {
                category,
                start_ns: start.as_nanos(),
            },
        );
        Ok(())
    }

    /// Completes a span once, attributing its duration only to its opening category.
    pub fn complete_span(&mut self, id: u64, end: MonoTime) -> Result<u64, MetricsError> {
        let span = *self.open_spans.get(&id).ok_or(MetricsError::UnknownSpan)?;
        let duration = end
            .as_nanos()
            .checked_sub(span.start_ns)
            .ok_or(MetricsError::ClockRegression)?;
        self.open_spans.remove(&id);
        self.record_stage(span.category, duration);
        Ok(duration)
    }

    /// Records a CPU command-submission duration (never GPU execution).
    pub fn record_cpu_submit(
        &mut self,
        domain: ClockDomain,
        duration_ns: u64,
    ) -> Result<(), MetricsError> {
        if domain != ClockDomain::CpuMonotonic {
            return Err(MetricsError::ClockDomainMismatch);
        }
        self.cpu_submit.record(duration_ns);
        Ok(())
    }

    /// Records a GPU execution duration from a timestamp query.
    pub fn record_gpu_execution(
        &mut self,
        domain: ClockDomain,
        duration_ns: u64,
    ) -> Result<(), MetricsError> {
        if !matches!(self.gpu_support, GpuTimestampSupport::Supported) {
            return Err(MetricsError::GpuTimestampsUnsupported);
        }
        if domain != ClockDomain::GpuTimestamp {
            return Err(MetricsError::ClockDomainMismatch);
        }
        self.gpu_execution.record(duration_ns);
        Ok(())
    }

    /// Records one conversion or simulation frame duration.
    pub fn record_conversion(&mut self, duration_ns: u64) {
        self.conversion.record(duration_ns);
    }

    /// Records CPU time consumed by one frame.
    pub fn record_cpu_time_per_frame(&mut self, duration_ns: u64) {
        self.cpu_time_per_frame.record(duration_ns);
    }

    /// Records a one-shot startup latency.
    pub fn record_startup(
        &mut self,
        phase: StartupPhase,
        duration_ns: u64,
    ) -> Result<(), MetricsError> {
        let slot = &mut self.startup[phase.index()];
        if slot.is_some() {
            return Err(MetricsError::StartupAlreadyRecorded);
        }
        *slot = Some(duration_ns);
        Ok(())
    }

    /// Counts one frame outcome.
    pub fn record_frame(&mut self, outcome: FrameOutcome) {
        let index = match outcome {
            FrameOutcome::OnTime => 0,
            FrameOutcome::Late { lateness_ns } => {
                self.lateness.record(lateness_ns);
                1
            }
            FrameOutcome::Dropped => 2,
            FrameOutcome::Cancelled => 3,
        };
        self.frames[index] = self.frames[index].saturating_add(1);
    }

    /// Reports current resident CPU memory in bytes; the peak is tracked.
    pub fn report_resident_bytes(&mut self, bytes: u64) {
        self.resident.get_or_insert_with(Gauge::default).set(bytes);
    }

    /// Reports current GPU memory in bytes; the peak is tracked.
    pub fn report_gpu_bytes(&mut self, bytes: u64) {
        self.gpu_memory
            .get_or_insert_with(Gauge::default)
            .set(bytes);
    }

    /// Reports the cumulative allocation count from the allocator hook, when one exists.
    pub fn report_allocations(&mut self, total: u64) {
        self.allocations = Some(total);
    }

    /// Adds idle wakeups observed by a platform counter.
    pub fn add_idle_wakeups(&mut self, count: u64) {
        self.idle_wakeups = Some(self.idle_wakeups.unwrap_or(0).saturating_add(count));
    }

    /// Reports the current process count.
    pub fn report_process_count(&mut self, count: u64) {
        self.process_count = Some(count);
    }

    /// Sets a queue's depth and updates its high-water mark.
    pub fn set_queue_depth(&mut self, queue: QueueKind, depth: u64) {
        self.queues[queue.index()].set(depth);
    }

    /// Counts a cache lookup.
    pub fn record_cache(&mut self, hit: bool) {
        let index = usize::from(!hit);
        self.cache[index] = self.cache[index].saturating_add(1);
    }

    /// Counts transferred IPC bytes and the time the transfer occupied.
    pub fn record_ipc(&mut self, bytes: u64, busy_ns: u64) {
        self.ipc[0] = self.ipc[0].saturating_add(bytes);
        self.ipc[1] = self.ipc[1].saturating_add(busy_ns);
    }

    /// Records a resource creation.
    pub fn resource_created(&mut self, kind: ResourceKind) {
        let ledger = &mut self.ledgers[kind.index()];
        ledger.created = ledger.created.saturating_add(1);
        ledger.peak_live = ledger.peak_live.max(ledger.live());
    }

    /// Records a resource destruction; destroying more than was created is rejected.
    pub fn resource_destroyed(&mut self, kind: ResourceKind) -> Result<(), MetricsError> {
        let ledger = &mut self.ledgers[kind.index()];
        if ledger.live() == 0 {
            return Err(MetricsError::ResourceUnderflow);
        }
        ledger.destroyed = ledger.destroyed.saturating_add(1);
        Ok(())
    }

    /// Returns the live count for one resource kind.
    #[must_use]
    pub fn live(&self, kind: ResourceKind) -> u64 {
        self.ledgers[kind.index()].live()
    }

    /// Number of currently open spans.
    #[must_use]
    pub fn open_span_count(&self) -> usize {
        self.open_spans.len()
    }

    /// Applies a reset epoch; see the module documentation.
    pub fn reset(&mut self, epoch: ResetEpoch) {
        match epoch {
            ResetEpoch::Cancellation => {
                self.resets.cancellation = self.resets.cancellation.saturating_add(1);
                let abandoned = self.open_spans.len() as u64;
                self.open_spans.clear();
                self.frames[3] = self.frames[3].saturating_add(abandoned);
            }
            ResetEpoch::Generation => {
                self.resets.generation = self.resets.generation.saturating_add(1);
                self.generation = self.generation.saturating_add(1);
                self.open_spans.clear();
                self.clear_generation_state();
            }
            ResetEpoch::Run => {
                let resets = ResetCounts {
                    run: self.resets.run.saturating_add(1),
                    ..ResetCounts::default()
                };
                *self = Self::new(self.gpu_support);
                self.resets = resets;
            }
        }
    }

    fn clear_generation_state(&mut self) {
        for window in &mut self.category_windows {
            *window = Window::default();
        }
        self.category_totals = [0; 9];
        self.cpu_submit = Window::default();
        self.gpu_execution = Window::default();
        self.cpu_time_per_frame = Window::default();
        self.conversion = Window::default();
        self.lateness = Window::default();
        self.frames = [0; 4];
        self.cache = [0; 2];
        self.ipc = [0; 2];
        for gauge in self.resident.iter_mut().chain(self.gpu_memory.iter_mut()) {
            gauge.rebase();
        }
        for gauge in &mut self.queues {
            gauge.rebase();
        }
        for ledger in &mut self.ledgers {
            ledger.peak_live = ledger.live();
        }
    }

    /// Builds the versioned, content-free report.
    #[must_use]
    pub fn report(&self) -> MetricsReport {
        let startup_names = ["cold_start", "import", "first_valid_frame"];
        let startup_ns = StartupPhase::ALL
            .iter()
            .map(|phase| {
                (
                    startup_names[phase.index()],
                    available_or(self.startup[phase.index()], NOT_REPORTED),
                )
            })
            .collect();
        let categories = WorkCategory::ALL
            .iter()
            .map(|category| {
                let window = &self.category_windows[category.index()];
                (
                    category.key(),
                    CategoryReport {
                        unit: "ns",
                        span_count: window.total,
                        total_ns: self.category_totals[category.index()],
                        timing: window.summary(),
                    },
                )
            })
            .collect();
        let gpu_execution = match self.gpu_support {
            GpuTimestampSupport::Supported => GpuExecutionReport::Available {
                clock_domain: ClockDomain::GpuTimestamp,
                method: "gpu_timestamp_query",
                timing: self.gpu_execution.summary(),
            },
            GpuTimestampSupport::Unsupported(reason) => GpuExecutionReport::Unavailable { reason },
        };
        let queue_names = ["decoder", "frame", "control"];
        let queues = QueueKind::ALL
            .iter()
            .map(|queue| {
                let gauge = self.queues[queue.index()];
                (
                    queue_names[queue.index()],
                    QueueReport {
                        current: gauge.current,
                        peak: gauge.peak,
                    },
                )
            })
            .collect();
        let resource_names = ["decoder", "atlas", "process", "queue_entry"];
        let resources = ResourceKind::ALL
            .iter()
            .map(|kind| {
                let ledger = self.ledgers[kind.index()];
                (
                    resource_names[kind.index()],
                    ResourceReport {
                        created: ledger.created,
                        destroyed: ledger.destroyed,
                        live: ledger.live(),
                        peak_live: ledger.peak_live,
                    },
                )
            })
            .collect();
        let ipc_rate = (self.ipc[1] > 0)
            .then(|| (u128::from(self.ipc[0]) * 1_000_000_000 / u128::from(self.ipc[1])) as u64);
        MetricsReport {
            schema_version: METRICS_SCHEMA_VERSION,
            generation: self.generation,
            reset_epochs: self.resets,
            startup_ns,
            categories,
            cpu_submit: CpuSubmitReport {
                clock_domain: ClockDomain::CpuMonotonic,
                method: "cpu_monotonic_clock",
                timing: self.cpu_submit.summary(),
            },
            gpu_execution,
            cpu_time_per_frame: self.cpu_time_per_frame.summary(),
            conversion: self.conversion.summary(),
            frames: FrameReport {
                on_time: self.frames[0],
                late: self.frames[1],
                dropped: self.frames[2],
                cancelled: self.frames[3],
                lateness: self.lateness.summary(),
            },
            memory: MemoryReport {
                unit: "bytes",
                resident: available_or(self.resident.map(|g| g.current), NOT_REPORTED),
                peak_resident: available_or(self.resident.map(|g| g.peak), NOT_REPORTED),
                gpu: available_or(self.gpu_memory.map(|g| g.current), NOT_REPORTED),
                peak_gpu: available_or(self.gpu_memory.map(|g| g.peak), NOT_REPORTED),
            },
            allocations: available_or(self.allocations, NOT_REPORTED),
            idle_wakeups: available_or(self.idle_wakeups, NOT_REPORTED),
            process_count: available_or(self.process_count, NOT_REPORTED),
            queues,
            resources,
            traffic: TrafficReport {
                cache_hits: self.cache[0],
                cache_misses: self.cache[1],
                ipc_bytes: self.ipc[0],
                ipc_busy_ns: self.ipc[1],
                ipc_bytes_per_second: available_or(ipc_rate, "no_ipc_busy_time"),
            },
        }
    }

    /// Serializes the report as compact JSON.
    ///
    /// # Panics
    ///
    /// Never in practice: the report contains only maps with static string keys and numbers.
    #[must_use]
    pub fn report_json(&self) -> String {
        serde_json::to_string(&self.report()).expect("metrics report is plain data")
    }
}
