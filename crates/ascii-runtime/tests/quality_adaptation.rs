use ascii_runtime::metrics::{
    FrameOutcome, GpuTimestampSupport, ResetEpoch, RuntimeMetrics, WorkCategory,
};
use ascii_runtime::quality::{
    AdaptiveControls, CapExceeded, Control, DecisionReason, OutputLoad, PinnedSettings,
    QualityConfig, QualityContext, QualityDecision, QualityError, QualityPolicy, QualityProfile,
    QualityValues, ResourceDemand, VisibilityEvidence, grid_within_cells,
};
use ascii_runtime::{EffectiveMode, RenderBudget, SourceMotion};

const DEADLINE: u64 = 33_000_000;
const OVER: u64 = 40_000_000;
const BAND: u64 = 30_000_000; // between 80% (26.4 ms) and the deadline
const GOOD: u64 = 10_000_000;

const REQUESTED: QualityValues = QualityValues {
    fps: 60,
    columns: 320,
    candidates: 8,
    postprocess: 3,
    monitoring_hz: 20,
};
const MINIMUM: QualityValues = QualityValues {
    fps: 10,
    columns: 80,
    candidates: 1,
    postprocess: 0,
    monitoring_hz: 1,
};
const PINNED: PinnedSettings = PinnedSettings {
    palette: 0xAAAA_5555_AAAA_5555,
    seed: 0x1234_5678_9ABC_DEF0,
    semantic: 0xDEAD_BEEF_CAFE_F00D,
};

fn policy() -> QualityPolicy {
    QualityPolicy::new(
        QualityConfig::for_deadline(DEADLINE),
        AdaptiveControls::ALL,
        REQUESTED,
        MINIMUM,
        PINNED,
    )
    .unwrap()
}

/// Starts a fresh measurement window whose frame cost p95 is `cost_ns`.
fn window(metrics: &mut RuntimeMetrics, cost_ns: u64) {
    metrics.reset(ResetEpoch::Generation);
    for _ in 0..32 {
        metrics.record_cpu_time_per_frame(cost_ns);
    }
}

fn feed(
    policy: &mut QualityPolicy,
    metrics: &mut RuntimeMetrics,
    cost: u64,
    windows: usize,
) -> QualityDecision {
    let mut last = None;
    for _ in 0..windows {
        window(metrics, cost);
        last = Some(policy.update(metrics));
    }
    last.unwrap()
}

fn changed_keys(a: &QualityValues, b: &QualityValues) -> Vec<Control> {
    Control::ORDER
        .iter()
        .copied()
        .filter(|&c| a.get(c) != b.get(c))
        .collect()
}

#[test]
fn spike_is_ignored_and_sustained_overload_degrades_in_order_at_bounded_rate() {
    let mut metrics = RuntimeMetrics::new(GpuTimestampSupport::Unsupported("test"));
    let mut policy = policy();
    // One spike never changes anything.
    assert_eq!(
        feed(&mut policy, &mut metrics, OVER, 1).effective,
        REQUESTED
    );
    assert_eq!(
        feed(&mut policy, &mut metrics, GOOD, 1).effective,
        REQUESTED
    );

    let mut previous = REQUESTED;
    let mut degraded = Vec::new();
    for evaluation in 1..=150 {
        window(&mut metrics, OVER);
        let decision = policy.update(&metrics);
        let changed = changed_keys(&previous, &decision.effective);
        // At most one control per window, and only on every third overloaded window.
        assert!(changed.len() <= 1, "window {evaluation}");
        if evaluation % 3 != 0 {
            assert!(changed.is_empty(), "window {evaluation}");
        }
        if let DecisionReason::Degraded(control) = decision.reason {
            assert_eq!(changed, vec![control]);
            degraded.push(control);
        }
        // Everything pinned or requested is untouched.
        assert_eq!(decision.pinned, PINNED);
        assert_eq!(decision.requested, REQUESTED);
        for control in Control::ORDER {
            assert!(decision.effective.get(control) >= MINIMUM.get(control));
            assert!(decision.effective.get(control) <= REQUESTED.get(control));
        }
        previous = decision.effective;
    }
    // Documented order: a later control never degrades before an earlier one hits its floor.
    let mut seen_rank = 0;
    for control in degraded {
        let rank = Control::ORDER.iter().position(|&c| c == control).unwrap();
        assert!(rank >= seen_rank, "{control:?} degraded out of order");
        seen_rank = rank;
    }
    assert_eq!(previous, MINIMUM, "sustained overload reaches the floor");
    assert_eq!(policy.requested(), REQUESTED);
}

#[test]
fn only_marked_controls_change() {
    let mut metrics = RuntimeMetrics::new(GpuTimestampSupport::Unsupported("test"));
    let adaptive = AdaptiveControls::NONE
        .with(Control::Postprocessing, true)
        .with(Control::MonitoringFrequency, true);
    let mut policy = QualityPolicy::new(
        QualityConfig::for_deadline(DEADLINE),
        adaptive,
        REQUESTED,
        MINIMUM,
        PINNED,
    )
    .unwrap();
    let decision = feed(&mut policy, &mut metrics, OVER, 90);
    assert_eq!(decision.reason, DecisionReason::AtFloor);
    assert_eq!(decision.effective.fps, REQUESTED.fps);
    assert_eq!(decision.effective.columns, REQUESTED.columns);
    assert_eq!(decision.effective.candidates, REQUESTED.candidates);
    assert_eq!(decision.effective.postprocess, MINIMUM.postprocess);
    assert_eq!(decision.effective.monitoring_hz, MINIMUM.monitoring_hz);
}

#[test]
fn alternating_near_threshold_metrics_never_oscillate() {
    let mut metrics = RuntimeMetrics::new(GpuTimestampSupport::Unsupported("test"));
    let mut policy = policy();
    for i in 0..200 {
        let cost = if i % 2 == 0 { OVER } else { BAND };
        window(&mut metrics, cost);
        assert_eq!(policy.update(&metrics).effective, REQUESTED, "window {i}");
    }
    // Alternating over/good also never reaches either streak.
    for i in 0..200 {
        let cost = if i % 2 == 0 { OVER } else { GOOD };
        window(&mut metrics, cost);
        assert_eq!(policy.update(&metrics).effective, REQUESTED, "window {i}");
    }
}

#[test]
fn recovery_is_slow_gradual_and_never_overshoots() {
    let mut metrics = RuntimeMetrics::new(GpuTimestampSupport::Unsupported("test"));
    let mut policy = policy();
    let degraded = feed(&mut policy, &mut metrics, OVER, 12).effective;
    assert_ne!(degraded, REQUESTED);

    // Dead-band windows neither degrade nor recover.
    assert_eq!(
        feed(&mut policy, &mut metrics, BAND, 50).effective,
        degraded
    );

    let mut previous = degraded;
    let mut steps = 0;
    for evaluation in 1..=2000 {
        window(&mut metrics, GOOD);
        let decision = policy.update(&metrics);
        let changed = changed_keys(&previous, &decision.effective);
        assert!(changed.len() <= 1);
        if !changed.is_empty() {
            steps += 1;
            assert!(evaluation % 10 == 0, "recovery only every 10th window");
            for control in Control::ORDER {
                assert!(decision.effective.get(control) >= previous.get(control));
                assert!(decision.effective.get(control) <= REQUESTED.get(control));
            }
        }
        previous = decision.effective;
        if previous == REQUESTED {
            break;
        }
    }
    assert_eq!(previous, REQUESTED);
    assert!(steps > 1, "restoration is gradual");
    assert_eq!(
        feed(&mut policy, &mut metrics, GOOD, 5).reason,
        DecisionReason::Stable
    );
}

#[test]
fn late_and_dropped_frames_count_as_overload() {
    let mut metrics = RuntimeMetrics::new(GpuTimestampSupport::Unsupported("test"));
    let mut policy = policy();
    window(&mut metrics, GOOD);
    policy.update(&metrics); // baseline
    let mut last = None;
    for _ in 0..3 {
        for _ in 0..10 {
            metrics.record_frame(FrameOutcome::Dropped);
        }
        last = Some(policy.update(&metrics));
    }
    assert!(matches!(last.unwrap().reason, DecisionReason::Degraded(_)));
}

#[test]
fn expensive_decode_cannot_hide_behind_cheap_frames() {
    let mut metrics = RuntimeMetrics::new(GpuTimestampSupport::Unsupported("test"));
    let mut policy = policy();
    let mut last = None;
    for _ in 0..3 {
        metrics.reset(ResetEpoch::Generation);
        for _ in 0..32 {
            metrics.record_cpu_time_per_frame(GOOD);
            metrics.record_stage(WorkCategory::Decoding, 30_000_000);
            metrics.record_stage(WorkCategory::BackgroundMonitoring, 10_000_000);
        }
        last = Some(policy.update(&metrics));
    }
    assert!(matches!(last.unwrap().reason, DecisionReason::Degraded(_)));
}

#[test]
fn missing_metrics_hold_conservatively() {
    let mut metrics = RuntimeMetrics::new(GpuTimestampSupport::Unsupported("test"));
    let mut policy = policy();
    let degraded = feed(&mut policy, &mut metrics, OVER, 6).effective;
    assert_ne!(degraded, REQUESTED);
    metrics.reset(ResetEpoch::Run);
    for _ in 0..50 {
        let decision = policy.update(&metrics);
        assert_eq!(decision.reason, DecisionReason::MissingMetrics);
        assert_eq!(decision.effective, degraded);
    }
}

#[test]
fn four_output_trace_and_visibility_inform_global_decision() {
    let mut metrics = RuntimeMetrics::new(GpuTimestampSupport::Unsupported("test"));
    let mut policy = policy();
    let busy = |cost| OutputLoad {
        mode: EffectiveMode::Playing,
        visibility: VisibilityEvidence::Unknown,
        cost_ns: Some(cost),
    };
    // Each output alone is under the recovery threshold; together they overload the deadline.
    let outputs = [busy(9_000_000); 4];
    let context = QualityContext {
        outputs: &outputs,
        ..QualityContext::new()
    };
    let mut last = None;
    for _ in 0..3 {
        window(&mut metrics, GOOD);
        last = Some(policy.update_with(&metrics, &context));
    }
    assert!(matches!(last.unwrap().reason, DecisionReason::Degraded(_)));

    // Trustworthy occlusion removes outputs from the sum; unknown visibility does not.
    let mut fresh = self::policy();
    let mut occluded = outputs;
    for output in occluded.iter_mut().take(3) {
        output.visibility = VisibilityEvidence::TrustedOccluded;
    }
    let context = QualityContext {
        outputs: &occluded,
        ..QualityContext::new()
    };
    for _ in 0..30 {
        window(&mut metrics, GOOD);
        assert_eq!(fresh.update_with(&metrics, &context).effective, REQUESTED);
    }
}

#[test]
fn pause_and_static_source_keep_work_stopped() {
    let mut metrics = RuntimeMetrics::new(GpuTimestampSupport::Unsupported("test"));
    let mut policy = policy();
    window(&mut metrics, GOOD);
    for mode in [
        EffectiveMode::Paused,
        EffectiveMode::Suspended,
        EffectiveMode::Static,
    ] {
        let outputs = [OutputLoad {
            mode,
            visibility: VisibilityEvidence::Visible,
            cost_ns: None,
        }];
        let context = QualityContext {
            outputs: &outputs,
            ..QualityContext::new()
        };
        for _ in 0..40 {
            let decision = policy.update_with(&metrics, &context);
            assert_eq!(decision.reason, DecisionReason::NoActiveWork);
            assert_eq!(decision.scheduled_fps, 0);
            assert!(!decision.continuous_work);
        }
    }
    let context = QualityContext {
        source: SourceMotion::StaticImage,
        ..QualityContext::new()
    };
    let decision = policy.update_with(&metrics, &context);
    assert_eq!(decision.reason, DecisionReason::StaticSource);
    assert_eq!(
        (decision.scheduled_fps, decision.continuous_work),
        (0, false)
    );
    // Playing again resumes only when the arbiter says so.
    assert!(policy.update(&metrics).continuous_work);
}

#[test]
fn ceilings_clamp_without_counting_as_quality_loss_and_recovery_respects_them() {
    let mut metrics = RuntimeMetrics::new(GpuTimestampSupport::Unsupported("test"));
    let mut policy = policy();
    let context = QualityContext {
        ceiling: Some(RenderBudget {
            fps: 10,
            columns: 120,
            rows: 0,
        }),
        ..QualityContext::new()
    };
    window(&mut metrics, GOOD);
    let decision = policy.update_with(&metrics, &context);
    assert_eq!(
        (decision.effective.fps, decision.effective.columns),
        (10, 120)
    );
    assert!(decision.ceiling_limited);
    assert_eq!(decision.requested, REQUESTED);
    // With the ceiling honoured there is nothing to recover; no overshoot above it.
    for _ in 0..50 {
        window(&mut metrics, GOOD);
        let decision = policy.update_with(&metrics, &context);
        assert!(decision.effective.fps <= 10 && decision.effective.columns <= 120);
    }
    // Ceiling lifts: back to requested at once, because the adaptive state never moved.
    assert_eq!(policy.update(&metrics).effective, REQUESTED);
}

#[test]
fn invalid_configuration_is_rejected() {
    let make = |config, minimum| {
        QualityPolicy::new(config, AdaptiveControls::ALL, REQUESTED, minimum, PINNED).err()
    };
    let mut config = QualityConfig::for_deadline(0);
    assert_eq!(make(config, MINIMUM), Some(QualityError::InvalidConfig));
    config = QualityConfig::for_deadline(DEADLINE);
    config.recover_percent = 100;
    assert_eq!(make(config, MINIMUM), Some(QualityError::InvalidConfig));
    config = QualityConfig::for_deadline(DEADLINE);
    config.overload_windows = 0;
    assert_eq!(make(config, MINIMUM), Some(QualityError::InvalidConfig));
    let mut high = MINIMUM;
    high.fps = 61;
    assert_eq!(
        make(QualityConfig::for_deadline(DEADLINE), high),
        Some(QualityError::MinimumAboveRequested(
            Control::PresentationFps
        ))
    );
}

#[test]
fn trace_is_bounded_and_content_free() {
    let mut metrics = RuntimeMetrics::new(GpuTimestampSupport::Unsupported("test"));
    let mut policy = policy();
    feed(&mut policy, &mut metrics, OVER, 300);
    let trace: Vec<_> = policy.trace().collect();
    assert_eq!(trace.len(), ascii_runtime::quality::TRACE_CAPACITY);
    assert!(
        trace
            .windows(2)
            .all(|pair| pair[0].sequence + 1 == pair[1].sequence)
    );
}

#[test]
fn profiles_and_grid_honor_aggregate_caps() {
    let caps = QualityProfile::Balanced.caps();
    assert_eq!((caps.fps, caps.columns), (30, Some(240)));
    assert_eq!(QualityProfile::Quiet.caps().columns, Some(160));
    assert_eq!(QualityProfile::Performance.caps().fps, 60);
    assert_eq!(QualityProfile::Battery.caps().fps, 10);
    assert_eq!(QualityProfile::Static.caps().fps, 0);
    let demand = ResourceDemand {
        cells: 1,
        textures: 1,
        particles: 1,
        decoders: 3,
    };
    assert_eq!(caps.admits(demand), Err(CapExceeded::Decoders));
    // Few columns do not excuse too many cells.
    let demand = ResourceDemand {
        cells: caps.max_cells + 1,
        ..ResourceDemand::default()
    };
    assert_eq!(caps.admits(demand), Err(CapExceeded::Cells));
    let (columns, rows) = grid_within_cells(320, (1920, 1080), (1, 2), 7_200).unwrap();
    assert!(u32::from(columns) * u32::from(rows) <= 7_200);
    assert!(columns < 320);
}
