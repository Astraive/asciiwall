use ascii_runtime::clock::MonoTime;
use ascii_runtime::metrics::{
    ClockDomain, FrameOutcome, GpuTimestampSupport, MAX_OPEN_SPANS, METRICS_SCHEMA_VERSION,
    MetricsError, QueueKind, ResetEpoch, ResourceKind, RuntimeMetrics, SAMPLE_WINDOW, StartupPhase,
    WorkCategory,
};
use serde_json::Value;

const NO_QUERY: GpuTimestampSupport = GpuTimestampSupport::Unsupported("timestamp_query_absent");

fn json(metrics: &RuntimeMetrics) -> Value {
    serde_json::from_str(&metrics.report_json()).unwrap()
}

fn key_paths(value: &Value, prefix: &str, out: &mut Vec<String>) {
    if let Value::Object(map) = value {
        for (key, child) in map {
            let path = format!("{prefix}/{key}");
            out.push(path.clone());
            key_paths(child, &path, out);
        }
    }
}

fn workload(metrics: &mut RuntimeMetrics) {
    for (index, category) in WorkCategory::ALL.iter().enumerate() {
        metrics.record_stage(*category, 1_000 * (index as u64 + 1));
    }
    metrics
        .record_cpu_submit(ClockDomain::CpuMonotonic, 500)
        .unwrap();
    metrics.record_frame(FrameOutcome::OnTime);
    metrics.record_cache(true);
    metrics.set_queue_depth(QueueKind::Frame, 3);
}

#[test]
fn known_distribution_has_exact_percentiles_and_counts() {
    let mut metrics = RuntimeMetrics::new(NO_QUERY);
    for value in 1..=100u64 {
        metrics.record_conversion(value * 1_000);
    }
    let report = json(&metrics);
    let conversion = &report["conversion"];
    assert_eq!(conversion["unit"], "ns");
    assert_eq!(conversion["sample_count"], 100);
    assert_eq!(conversion["p50"], 50_000);
    assert_eq!(conversion["p95"], 95_000);
    assert_eq!(conversion["p99"], 99_000);
    assert_eq!(conversion["max"], 100_000);
    // An empty distribution reports no percentiles rather than zero.
    assert!(report["cpu_submit"]["timing"]["p50"].is_null());
}

#[test]
fn no_timestamp_adapter_never_reports_submit_as_gpu_time() {
    let mut metrics = RuntimeMetrics::new(NO_QUERY);
    metrics
        .record_cpu_submit(ClockDomain::CpuMonotonic, 7_000)
        .unwrap();
    assert_eq!(
        metrics.record_gpu_execution(ClockDomain::GpuTimestamp, 1),
        Err(MetricsError::GpuTimestampsUnsupported)
    );
    let report = json(&metrics);
    assert_eq!(report["gpu_execution"]["status"], "unavailable");
    assert_eq!(report["gpu_execution"]["reason"], "timestamp_query_absent");
    assert!(report["gpu_execution"].get("timing").is_none());
    assert_eq!(report["cpu_submit"]["timing"]["p50"], 7_000);
    assert_eq!(report["cpu_submit"]["clock_domain"], "cpu_monotonic");
}

#[test]
fn supported_gpu_timing_is_distinct_and_domain_checked() {
    let mut metrics = RuntimeMetrics::new(GpuTimestampSupport::Supported);
    metrics
        .record_cpu_submit(ClockDomain::CpuMonotonic, 9_000)
        .unwrap();
    metrics
        .record_gpu_execution(ClockDomain::GpuTimestamp, 2_000)
        .unwrap();
    assert_eq!(
        metrics.record_gpu_execution(ClockDomain::CpuMonotonic, 2),
        Err(MetricsError::ClockDomainMismatch)
    );
    assert_eq!(
        metrics.record_cpu_submit(ClockDomain::GpuTimestamp, 2),
        Err(MetricsError::ClockDomainMismatch)
    );
    let report = json(&metrics);
    assert_eq!(report["gpu_execution"]["status"], "available");
    assert_eq!(report["gpu_execution"]["timing"]["p50"], 2_000);
    assert_eq!(report["gpu_execution"]["timing"]["sample_count"], 1);
    assert_eq!(report["cpu_submit"]["timing"]["p50"], 9_000);
}

#[test]
fn counters_and_windows_stay_bounded_and_saturate() {
    let mut metrics = RuntimeMetrics::new(NO_QUERY);
    for value in 0..(SAMPLE_WINDOW as u64 * 3) {
        metrics.record_conversion(value);
    }
    let summary = &json(&metrics)["conversion"];
    assert_eq!(summary["sample_count"], SAMPLE_WINDOW as u64 * 3);
    assert_eq!(summary["retained_samples"], SAMPLE_WINDOW as u64);
    // Only the most recent window is retained.
    assert_eq!(summary["max"], SAMPLE_WINDOW as u64 * 3 - 1);

    metrics.record_stage(WorkCategory::Decoding, u64::MAX);
    metrics.record_stage(WorkCategory::Decoding, 10);
    metrics.record_ipc(u64::MAX, 1);
    metrics.record_ipc(5, 1);
    metrics.add_idle_wakeups(u64::MAX);
    metrics.add_idle_wakeups(1);
    let report = json(&metrics);
    assert_eq!(report["categories"]["decoding"]["total_ns"], u64::MAX);
    assert_eq!(report["traffic"]["ipc_bytes"], u64::MAX);
    assert_eq!(report["idle_wakeups"]["value"], u64::MAX);
}

#[test]
fn nine_categories_report_separately() {
    let mut metrics = RuntimeMetrics::new(NO_QUERY);
    workload(&mut metrics);
    let report = json(&metrics);
    let categories = report["categories"].as_object().unwrap();
    assert_eq!(categories.len(), 9);
    for (index, category) in WorkCategory::ALL.iter().enumerate() {
        let entry = &categories[category.key()];
        assert_eq!(entry["span_count"], 1);
        assert_eq!(entry["total_ns"], 1_000 * (index as u64 + 1));
    }
}

#[test]
fn async_span_is_attributed_once_without_double_counting() {
    let mut metrics = RuntimeMetrics::new(NO_QUERY);
    metrics
        .begin_span(1, WorkCategory::Ipc, MonoTime::from_nanos(100))
        .unwrap();
    assert_eq!(
        metrics.begin_span(1, WorkCategory::Decoding, MonoTime::from_nanos(100)),
        Err(MetricsError::DuplicateSpan)
    );
    assert_eq!(metrics.complete_span(1, MonoTime::from_nanos(600)), Ok(500));
    assert_eq!(
        metrics.complete_span(1, MonoTime::from_nanos(900)),
        Err(MetricsError::UnknownSpan)
    );
    metrics
        .begin_span(2, WorkCategory::Decoding, MonoTime::from_nanos(1_000))
        .unwrap();
    assert_eq!(
        metrics.complete_span(2, MonoTime::from_nanos(10)),
        Err(MetricsError::ClockRegression)
    );
    assert_eq!(metrics.open_span_count(), 1);
    let report = json(&metrics);
    assert_eq!(report["categories"]["ipc"]["total_ns"], 500);
    assert_eq!(report["categories"]["ipc"]["span_count"], 1);
    assert_eq!(report["categories"]["decoding"]["span_count"], 0);

    for id in 100..(100 + MAX_OPEN_SPANS as u64) {
        let _ = metrics.begin_span(id, WorkCategory::Drawing, MonoTime::from_nanos(0));
    }
    assert_eq!(metrics.open_span_count(), MAX_OPEN_SPANS);
    assert_eq!(
        metrics.begin_span(9_999, WorkCategory::Drawing, MonoTime::from_nanos(0)),
        Err(MetricsError::TooManySpans)
    );
}

#[test]
fn resource_ledgers_reconcile_with_lifetime_events() {
    let mut metrics = RuntimeMetrics::new(NO_QUERY);
    assert_eq!(
        metrics.resource_destroyed(ResourceKind::Decoder),
        Err(MetricsError::ResourceUnderflow)
    );
    for _ in 0..3 {
        metrics.resource_created(ResourceKind::Decoder);
    }
    metrics.resource_created(ResourceKind::Atlas);
    metrics.resource_destroyed(ResourceKind::Decoder).unwrap();
    metrics.resource_created(ResourceKind::Process);
    let report = json(&metrics);
    let decoder = &report["resources"]["decoder"];
    assert_eq!(decoder["created"], 3);
    assert_eq!(decoder["destroyed"], 1);
    assert_eq!(decoder["live"], 2);
    assert_eq!(decoder["peak_live"], 3);
    assert_eq!(report["resources"]["atlas"]["live"], 1);
    assert_eq!(report["resources"]["process"]["live"], 1);
    assert_eq!(metrics.live(ResourceKind::Decoder), 2);
}

#[test]
fn cancellation_is_counted_separately_from_on_time_frames() {
    let mut metrics = RuntimeMetrics::new(NO_QUERY);
    metrics.record_frame(FrameOutcome::OnTime);
    metrics.record_frame(FrameOutcome::Late {
        lateness_ns: 4_000_000,
    });
    metrics.record_frame(FrameOutcome::Dropped);
    metrics.record_frame(FrameOutcome::Cancelled);
    metrics
        .begin_span(1, WorkCategory::Simulation, MonoTime::from_nanos(0))
        .unwrap();
    metrics.reset(ResetEpoch::Cancellation);
    let report = json(&metrics);
    assert_eq!(report["frames"]["on_time"], 1);
    assert_eq!(report["frames"]["late"], 1);
    assert_eq!(report["frames"]["dropped"], 1);
    // One cancelled frame plus the abandoned in-flight span.
    assert_eq!(report["frames"]["cancelled"], 2);
    assert_eq!(report["frames"]["lateness"]["p50"], 4_000_000);
    assert_eq!(report["reset_epochs"]["cancellation"], 1);
    assert_eq!(metrics.open_span_count(), 0);
}

#[test]
fn reset_epochs_clear_only_documented_state() {
    let mut metrics = RuntimeMetrics::new(GpuTimestampSupport::Supported);
    workload(&mut metrics);
    metrics.resource_created(ResourceKind::Atlas);
    metrics.set_queue_depth(QueueKind::Decoder, 8);
    metrics.set_queue_depth(QueueKind::Decoder, 2);
    metrics.report_resident_bytes(1_000);
    metrics.report_resident_bytes(400);
    metrics.record_startup(StartupPhase::ColdStart, 5).unwrap();

    metrics.reset(ResetEpoch::Generation);
    let report = json(&metrics);
    assert_eq!(report["generation"], 1);
    assert_eq!(report["categories"]["drawing"]["span_count"], 0);
    assert_eq!(report["frames"]["on_time"], 0);
    assert_eq!(report["traffic"]["cache_hits"], 0);
    // Ledgers and current gauges survive; peaks re-base to current.
    assert_eq!(report["resources"]["atlas"]["live"], 1);
    assert_eq!(report["queues"]["decoder"]["current"], 2);
    assert_eq!(report["queues"]["decoder"]["peak"], 2);
    assert_eq!(report["memory"]["peak_resident"]["value"], 400);
    assert_eq!(report["startup_ns"]["cold_start"]["value"], 5);

    metrics.reset(ResetEpoch::Run);
    let report = json(&metrics);
    assert_eq!(report["resources"]["atlas"]["live"], 0);
    assert_eq!(report["startup_ns"]["cold_start"]["status"], "unavailable");
    assert_eq!(report["reset_epochs"]["run"], 1);
    assert_eq!(report["gpu_execution"]["status"], "available");
}

#[test]
fn missing_instrumentation_is_unavailable_not_zero() {
    let metrics = RuntimeMetrics::new(NO_QUERY);
    let report = json(&metrics);
    for path in [
        &report["allocations"],
        &report["idle_wakeups"],
        &report["process_count"],
        &report["memory"]["resident"],
        &report["memory"]["gpu"],
        &report["startup_ns"]["first_valid_frame"],
        &report["traffic"]["ipc_bytes_per_second"],
    ] {
        assert_eq!(path["status"], "unavailable");
        assert!(path["reason"].is_string());
        assert!(path.get("value").is_none());
    }
}

#[test]
fn startup_latency_records_once() {
    let mut metrics = RuntimeMetrics::new(NO_QUERY);
    metrics.record_startup(StartupPhase::Import, 10).unwrap();
    assert_eq!(
        metrics.record_startup(StartupPhase::Import, 11),
        Err(MetricsError::StartupAlreadyRecorded)
    );
    assert_eq!(json(&metrics)["startup_ns"]["import"]["value"], 10);
}

#[test]
fn keys_are_stable_across_runs_and_content_free() {
    let mut first = RuntimeMetrics::new(NO_QUERY);
    let mut second = RuntimeMetrics::new(NO_QUERY);
    workload(&mut first);
    workload(&mut first);
    workload(&mut second);
    let (a, b) = (json(&first), json(&second));
    assert_eq!(a["schema_version"], METRICS_SCHEMA_VERSION);
    let (mut keys_a, mut keys_b) = (Vec::new(), Vec::new());
    key_paths(&a, "", &mut keys_a);
    key_paths(&b, "", &mut keys_b);
    assert_eq!(keys_a, keys_b);
    // Identical deterministic workloads serialize identically.
    let mut third = RuntimeMetrics::new(NO_QUERY);
    workload(&mut third);
    assert_eq!(second.report_json(), third.report_json());

    let text = first.report_json().to_lowercase();
    for forbidden in ["pixel", "title", "window", "path", "text", "event", "image"] {
        assert!(!text.contains(forbidden), "report mentions {forbidden}");
    }
}
