use ascii_core::{CancellationToken, Error};
use ascii_runtime::benchmark::{
    BENCHMARK_SCHEMA_VERSION, BenchmarkSpec, BenchmarkWorkload, ComparisonError, Environment,
    EnvironmentKind, Fixture, FrameSample, GoalStatus, Mismatch, Phase, Settings, TrialPlan,
    compare_reports, run_benchmark_with_clock,
};
use ascii_runtime::metrics::GpuTimestampSupport;

const SECRET: &str = "SECRET-SOURCE-PIXELS";

struct Workload {
    static_scene: bool,
    gpu: bool,
    output: Vec<u8>,
    fail_prepare: bool,
    cold_prepares: u32,
    frame_conversion_ns: u64,
}

impl Workload {
    fn new() -> Self {
        Self {
            static_scene: false,
            gpu: false,
            output: format!("cells:{SECRET}").into_bytes(),
            fail_prepare: false,
            cold_prepares: 0,
            frame_conversion_ns: 1_000_000,
        }
    }
}

impl BenchmarkWorkload for Workload {
    fn prepare(&mut self, phase: Phase) -> Result<(), Error> {
        if self.fail_prepare {
            return Err(Error::TemporarilyUnavailable);
        }
        if phase == Phase::Cold {
            self.cold_prepares += 1;
        }
        Ok(())
    }

    fn run_frame(&mut self, frame: u32) -> Result<FrameSample, Error> {
        let converted = !self.static_scene || frame == 0;
        Ok(FrameSample {
            conversion_ns: converted.then_some(self.frame_conversion_ns),
            cpu_submit_ns: 500_000,
            gpu_ns: self.gpu.then_some(2_000_000),
        })
    }

    fn cell_output(&self) -> &[u8] {
        &self.output
    }
}

fn spec() -> BenchmarkSpec {
    let text = |value: &str| value.to_owned();
    BenchmarkSpec {
        name: text("fixed-workload"),
        environment: Environment {
            kind: EnvironmentKind::ReferenceMachine,
            hardware: text("ref-box"),
            os_build: text("windows-11-26300"),
            compositor: text("dwm"),
            gpu: text("integrated"),
            gpu_driver_backend: text("dx12"),
            power_mode: text("balanced-ac"),
            display_layout: text("single"),
            display_resolution: text("1920x1080"),
            display_refresh: text("60hz"),
            thermal_conditions: text("idle start, room temperature"),
            background_conditions: text("no other apps"),
        },
        fixture: Fixture {
            name: text("grayscale-ramp"),
            sha256: "ab".repeat(32),
            rights_cleared: true,
        },
        settings: Settings {
            columns: 240,
            rows: 68,
            scene: text("static-image"),
            seed: 7,
            fit: text("cover"),
            font: text("font-a"),
            codec_build: text("codec-1"),
            shader_revision: text("shader-1"),
            engine_revision: text("rev-a"),
            other: text("matcher=density"),
        },
        plan: TrialPlan {
            cold_trials: 5,
            warm_trials: 5,
            warmup_frames: 3,
            frames_per_trial: 20,
        },
        gpu_timestamps: GpuTimestampSupport::Unsupported("timestamp_query_absent"),
    }
}

fn run(
    spec: &BenchmarkSpec,
    workload: &mut Workload,
) -> Result<ascii_runtime::benchmark::BenchmarkReport, Error> {
    let mut now = 0u64;
    run_benchmark_with_clock(spec, workload, &CancellationToken::new(), &mut || {
        now += 1_000;
        now
    })
}

#[test]
fn five_cold_and_five_warm_trials_are_comparable_and_complete() {
    let spec = spec();
    let mut workload = Workload::new();
    let first = run(&spec, &mut workload).unwrap();
    let second = run(&spec, &mut workload).unwrap();
    assert_eq!(first.schema_version, BENCHMARK_SCHEMA_VERSION);
    assert_eq!(first.trials.len(), 10);
    assert_eq!(workload.cold_prepares, 10);
    for phase in [Phase::Cold, Phase::Warm] {
        let summary = first.summary(phase).unwrap();
        assert_eq!(summary.trials, 5);
        assert!(summary.quality_consistent);
    }
    for trial in &first.trials {
        assert_eq!(trial.metrics.cpu_time_per_frame.sample_count, 20);
        assert!(trial.metrics.cpu_time_per_frame.p95.is_some());
        assert!(trial.thermal_note.contains("idle start"));
        assert!(trial.frame_outliers.max_ns.is_some());
    }
    assert!(!first.method.phases_pooled);
    assert_eq!(first.artifacts.len(), 10);
    let comparison = compare_reports(&first, &second).unwrap();
    assert!(comparison.quality_equivalent && comparison.speedup_claim_allowed());
}

#[test]
fn changed_inputs_change_the_matching_hash_and_block_comparison() {
    let base = run(&spec(), &mut Workload::new()).unwrap();
    type Change = (fn(&mut BenchmarkSpec), Mismatch);
    let changes: [Change; 6] = [
        (|s| s.fixture.sha256 = "cd".repeat(32), Mismatch::Source),
        (|s| s.settings.seed = 8, Mismatch::Settings),
        (|s| s.settings.font = "font-b".into(), Mismatch::Font),
        (
            |s| s.settings.codec_build = "codec-2".into(),
            Mismatch::Codec,
        ),
        (
            |s| s.settings.shader_revision = "shader-2".into(),
            Mismatch::Shader,
        ),
        (
            |s| s.environment.gpu = "discrete".into(),
            Mismatch::Environment,
        ),
    ];
    for (change, expected) in changes {
        let mut changed = spec();
        change(&mut changed);
        let other = run(&changed, &mut Workload::new()).unwrap();
        assert_eq!(
            compare_reports(&base, &other).unwrap_err(),
            ComparisonError::Incomparable(vec![expected])
        );
    }
    let mut engine = spec();
    engine.settings.engine_revision = "rev-b".into();
    let other = run(&engine, &mut Workload::new()).unwrap();
    assert!(
        compare_reports(&base, &other)
            .unwrap()
            .engine_revision_differs
    );
}

#[test]
fn lower_quality_output_forbids_a_speedup_claim() {
    let base = run(&spec(), &mut Workload::new()).unwrap();
    let mut degraded = Workload::new();
    degraded.output = b"fewer cells".to_vec();
    let other = run(&spec(), &mut degraded).unwrap();
    let comparison = compare_reports(&base, &other).unwrap();
    assert!(!comparison.speedup_claim_allowed());
}

#[test]
fn unsupported_gpu_and_energy_are_limitations_and_misses_are_recorded() {
    let mut workload = Workload::new();
    workload.frame_conversion_ns = 9_000_000;
    let report = run(&spec(), &mut workload).unwrap();
    let keys: Vec<_> = report.limitations.iter().map(|l| l.key).collect();
    assert!(keys.contains(&"gpu_timestamps_unavailable"));
    assert!(keys.contains(&"energy_not_instrumented"));
    let conversion = report
        .goals
        .iter()
        .find(|g| g.goal == "density_conversion_p95" && g.phase == Phase::Warm)
        .unwrap();
    assert!(conversion.provisional);
    assert_eq!(
        conversion.status,
        GoalStatus::Missed {
            actual_ns: 9_000_000
        }
    );
    let gpu = report
        .goals
        .iter()
        .find(|g| g.goal == "gpu_rendering_p95")
        .unwrap();
    assert!(matches!(gpu.status, GoalStatus::NotMeasured { .. }));
}

#[test]
fn gpu_and_submit_timing_are_distinct_when_supported() {
    let mut supported = spec();
    supported.gpu_timestamps = GpuTimestampSupport::Supported;
    let mut workload = Workload::new();
    workload.gpu = true;
    let report = run(&supported, &mut workload).unwrap();
    let json: serde_json::Value = serde_json::from_str(&report.to_json()).unwrap();
    let trial = &json["trials"][0]["metrics"];
    assert_eq!(trial["cpu_submit"]["timing"]["p95"], 500_000);
    assert_eq!(trial["gpu_execution"]["timing"]["p95"], 2_000_000);
    let gpu = report
        .goals
        .iter()
        .find(|g| g.goal == "gpu_rendering_p95")
        .unwrap();
    assert_eq!(
        gpu.status,
        GoalStatus::Met {
            actual_ns: 2_000_000
        }
    );
    // GPU samples without a declared timestamp capability are refused, not relabelled.
    let mut unsupported = Workload::new();
    unsupported.gpu = true;
    assert!(run(&spec(), &mut unsupported).is_err());
}

#[test]
fn static_scene_has_no_conversion_after_the_first_frame_and_json_is_content_free() {
    let mut workload = Workload::new();
    workload.static_scene = true;
    let report = run(&spec(), &mut workload).unwrap();
    for trial in &report.trials {
        assert_eq!(trial.conversion_ticks_after_first, 0);
        assert!(trial.conversion_ticks <= 1);
    }
    let json = report.to_json();
    assert!(!json.contains(SECRET));
    assert!(report.artifacts[0].bytes.starts_with(b"cells:"));
}

#[test]
fn preflight_and_failure_injection_reject_without_a_report() {
    let mut no_rights = spec();
    no_rights.fixture.rights_cleared = false;
    assert_eq!(
        run(&no_rights, &mut Workload::new()).unwrap_err(),
        Error::PermissionDenied
    );
    let mut no_hash = spec();
    no_hash.fixture.sha256.clear();
    assert_eq!(
        run(&no_hash, &mut Workload::new()).unwrap_err(),
        Error::MissingAsset
    );
    let mut few = spec();
    few.plan.warm_trials = 4;
    assert!(run(&few, &mut Workload::new()).is_err());
    let mut huge = spec();
    huge.plan.frames_per_trial = u32::MAX;
    assert!(matches!(
        run(&huge, &mut Workload::new()),
        Err(Error::BudgetExceeded(_))
    ));
    let mut blank = spec();
    blank.environment.gpu = " ".into();
    assert!(run(&blank, &mut Workload::new()).is_err());
    let mut offline = Workload::new();
    offline.fail_prepare = true;
    assert_eq!(
        run(&spec(), &mut offline).unwrap_err(),
        Error::TemporarilyUnavailable
    );
    let token = CancellationToken::new();
    token.cancel();
    let result = run_benchmark_with_clock(&spec(), &mut Workload::new(), &token, &mut || 0);
    assert_eq!(result.unwrap_err(), Error::Cancelled);
}
