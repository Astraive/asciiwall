//! PERF-004: event-driven idle, paused-video and render-cap behavior of the portable scheduler.
//!
//! These tests drive the deterministic [`Scheduler`] on a simulated monotonic clock. They count
//! scheduler *work requests* (decode, convert, present, simulate); they do not measure CPU, GPU
//! residency, wakeups or power, which need named hardware and host adapters. No absolute 0% CPU
//! or battery claim follows from them.

use ascii_core::coordinates::{
    CharacterGrid, DesktopLogicalRect, DisplayRoutingMode, FitMode, FittedContent, OutputGeometry,
    OutputRotation, OutputScale, OutputTransform, SceneRect, SurfaceRect, TopologySnapshot,
};
use ascii_core::events::{MonotonicEpoch, MonotonicInstant};
use ascii_core::{Generation, MonitorId};
use ascii_runtime::clock::{MonoTime, PlaybackRate};
use ascii_runtime::metrics::{GpuTimestampSupport, Metric, RuntimeMetrics};
use ascii_runtime::occlusion::{OcclusionConfig, OcclusionPolicy};
use ascii_runtime::power::{
    DecoderDirective, EffectiveMode, FrameRetention, LoopDirective, PauseArbiter, PauseReason,
    PolicyResponse, PowerResponses, ReasonScope, RenderBudget, SourceMotion, WorkInput, work_plan,
};
use ascii_runtime::scheduler::{
    DecoderId, RuntimeAction, RuntimeActions, RuntimeEvent, RuntimeInputs, Scheduler,
    SchedulerConfig, StreamContent, StreamId, StreamSpec, WorkId,
};
use ascii_runtime::windows::{
    WindowAttributes, WindowFeedCapability, WindowKey, WindowSnapshotEntry, WindowTracker,
    WindowTrackerConfig,
};
use ascii_runtime::{MemoryUsage, PlaybackPositionPolicy, ResourceBudget, ResourceLimits};
use std::collections::BTreeMap;
use std::num::NonZeroU64;

const MS: u64 = 1_000_000;
const SECOND_NS: u64 = 1_000_000_000;
const WINDOW_NS: u64 = 60 * SECOND_NS;
const FRAME_US: i64 = 33_333;

fn spec(content: StreamContent, start_us: i64, epoch: u64) -> StreamSpec {
    StreamSpec {
        stream: StreamId(1),
        source: 7,
        timeline: 1,
        seek_epoch: 0,
        start_us,
        rate: PlaybackRate::new(1, 1).unwrap(),
        settings_epoch: epoch,
        content,
        frame_cost: MemoryUsage::new(1024, 0),
        scratch_cost: MemoryUsage::new(512, 0),
        transition_cost: None,
    }
}

/// Counters of work the scheduler asked for; the bookkeeping the idle contract is judged on.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct Counters {
    decodes: u64,
    converts: u64,
    presents: u64,
    simulates: u64,
    simulated_steps: u64,
    /// Ticks that returned at least one action.
    busy_ticks: u64,
    ticks: u64,
}

/// Simulated host: acknowledges the previous tick's work at the start of the next tick.
struct Host {
    scheduler: Scheduler,
    budget: ResourceBudget,
    counters: Counters,
    decodes: Vec<(WorkId, DecoderId, Option<i64>)>,
    converts: Vec<WorkId>,
    next_pts: BTreeMap<DecoderId, i64>,
    last: RuntimeActions,
    max_queued: usize,
}

impl Host {
    fn new(depth: usize) -> Self {
        let budget = ResourceBudget::new(ResourceLimits::new(4, 4, 4, 1 << 20, 0));
        let mut config = SchedulerConfig::new();
        config.queue_depth = depth;
        let scheduler = Scheduler::new(budget.clone(), config, MonoTime::from_nanos(0)).unwrap();
        Self {
            scheduler,
            budget,
            counters: Counters::default(),
            decodes: Vec::new(),
            converts: Vec::new(),
            next_pts: BTreeMap::new(),
            last: RuntimeActions::default(),
            max_queued: 0,
        }
    }

    fn tick(&mut self, now_ns: u64, streams: &[StreamSpec]) -> RuntimeActions {
        let mut events = Vec::new();
        for (ticket, decoder, seek) in self.decodes.drain(..) {
            let pts = self.next_pts.entry(decoder).or_insert(0);
            if let Some(seek) = seek {
                *pts = seek;
            }
            events.push(RuntimeEvent::DecodeComplete {
                ticket,
                pts_us: *pts,
            });
            *pts += FRAME_US;
        }
        for ticket in self.converts.drain(..) {
            events.push(RuntimeEvent::ConvertComplete { ticket });
        }
        let inputs = RuntimeInputs {
            topology_epoch: 0,
            streams: streams.to_vec(),
            events,
        };
        let actions = self.scheduler.tick(MonoTime::from_nanos(now_ns), &inputs);
        self.counters.ticks += 1;
        if !actions.is_idle() {
            self.counters.busy_ticks += 1;
        }
        for action in &actions.actions {
            match action {
                RuntimeAction::Decode {
                    ticket,
                    decoder,
                    seek_us,
                    ..
                } => {
                    self.counters.decodes += 1;
                    self.decodes.push((*ticket, *decoder, *seek_us));
                }
                RuntimeAction::Convert { ticket, .. } => {
                    self.counters.converts += 1;
                    self.converts.push(*ticket);
                }
                RuntimeAction::Present { .. } => self.counters.presents += 1,
                RuntimeAction::Simulate { steps, .. } => {
                    self.counters.simulates += 1;
                    self.counters.simulated_steps += u64::from(*steps);
                }
                _ => {}
            }
        }
        self.max_queued = self.max_queued.max(self.scheduler.snapshot().queued_frames);
        self.last = actions.clone();
        actions
    }

    /// Runs ticks every `period_ns` over `[from_ns, from_ns + span_ns)`.
    fn run(&mut self, from_ns: u64, span_ns: u64, period_ns: u64, streams: &[StreamSpec]) {
        let mut at = from_ns;
        while at < from_ns + span_ns {
            self.tick(at, streams);
            at += period_ns;
        }
    }

    fn held_cpu_bytes(&self) -> u64 {
        self.budget.snapshot().memory.cpu_bytes
    }
}

fn delta(after: Counters, before: Counters) -> Counters {
    Counters {
        decodes: after.decodes - before.decodes,
        converts: after.converts - before.converts,
        presents: after.presents - before.presents,
        simulates: after.simulates - before.simulates,
        simulated_steps: after.simulated_steps - before.simulated_steps,
        busy_ticks: after.busy_ticks - before.busy_ticks,
        ticks: after.ticks - before.ticks,
    }
}

#[test]
fn unchanged_static_output_is_event_driven_for_sixty_seconds() {
    // Even a 60 Hz host loop (3,600 ticks) must find nothing to do once the frame is valid.
    let mut host = Host::new(2);
    let still = [spec(StreamContent::Static, 0, 0)];
    host.run(0, 100 * MS, 10 * MS, &still);
    let initial = host.counters;
    assert_eq!(initial.decodes, 1);
    assert_eq!(initial.converts, 1);
    assert_eq!(initial.presents, 1);
    let held = host.held_cpu_bytes();

    host.run(100 * MS, WINDOW_NS, 16 * MS, &still);
    let idle = delta(host.counters, initial);
    assert_eq!(idle.decodes, 0, "decode after initial frame");
    assert_eq!(idle.converts, 0, "conversion after initial frame");
    assert_eq!(idle.presents, 0, "redraw after initial frame");
    assert_eq!(idle.simulates, 0);
    assert_eq!(idle.busy_ticks, 0, "no tick may request work");
    assert!(idle.ticks > 3_700, "the loop really ticked: {}", idle.ticks);
    assert_eq!(host.held_cpu_bytes(), held, "no retained-memory growth");
    assert!(
        host.scheduler.snapshot().queued_frames <= 1,
        "only the retained frame"
    );

    // The portable work plan agrees: no timer, no decoder, work only on invalidation.
    let plan = work_plan(WorkInput {
        motion: SourceMotion::StaticImage,
        mode: EffectiveMode::Playing,
        fps: 30,
        position: PlaybackPositionPolicy::RestoreSavedPosition,
        has_frame: true,
        idle_for_ns: WINDOW_NS,
        release_decoder_after_ns: 5 * SECOND_NS,
    });
    assert!(!plan.has_recurring_work());
    assert_eq!(plan.decoder, DecoderDirective::Release);
    assert_eq!(plan.conversion, LoopDirective::OnInvalidation);
    assert_eq!(plan.render, LoopDirective::OnInvalidation);
    assert_eq!(plan.retention, FrameRetention::LastFrame);
}

#[test]
fn invalidation_wakes_a_static_output_exactly_once() {
    let mut host = Host::new(2);
    let mut still = spec(StreamContent::Static, 0, 0);
    host.run(0, 100 * MS, 10 * MS, &[still]);
    host.run(100 * MS, 10 * SECOND_NS, 100 * MS, &[still]);
    let before = host.counters;

    still.settings_epoch = 1; // a settings change is the invalidating event
    host.run(11 * SECOND_NS, 100 * MS, 10 * MS, &[still]);
    let woke = delta(host.counters, before);
    assert_eq!((woke.decodes, woke.converts, woke.presents), (1, 1, 1));

    let settled = host.counters;
    host.run(12 * SECOND_NS, 30 * SECOND_NS, 16 * MS, &[still]);
    assert_eq!(delta(host.counters, settled).busy_ticks, 0);
}

#[test]
fn paused_video_stops_decoding_and_resume_has_no_catch_up_storm() {
    let mut host = Host::new(3);
    let playing = spec(StreamContent::Playing, 0, 0);
    host.run(0, 2 * SECOND_NS, 16 * MS, &[playing]);
    let played = host.counters;
    assert!(played.decodes > 20 && played.presents > 20, "{played:?}");
    let position_us = host.scheduler.presented_pts(StreamId(1)).unwrap();

    // Pause for 60 s at the presented position. One snapshot frame may be decoded; then the
    // decoder counters must stop and nothing queues or grows.
    let paused = spec(StreamContent::Paused, position_us, 0);
    let pause_start = 2 * SECOND_NS;
    host.run(pause_start, SECOND_NS, 16 * MS, &[paused]); // settle the snapshot
    let settled = host.counters;
    let settled_bytes = host.held_cpu_bytes();
    let settled_snapshot = host.scheduler.snapshot();
    host.max_queued = settled_snapshot.queued_frames;
    host.run(pause_start + SECOND_NS, WINDOW_NS, 16 * MS, &[paused]);
    let idle = delta(host.counters, settled);
    assert_eq!(idle.decodes, 0, "decoder ran while paused");
    assert_eq!(idle.converts, 0);
    assert_eq!(idle.presents, 0);
    assert_eq!(idle.busy_ticks, 0);
    assert_eq!(
        host.max_queued, settled_snapshot.queued_frames,
        "queued frames grew while paused"
    );
    assert_eq!(host.held_cpu_bytes(), settled_bytes, "memory grew");
    assert_eq!(host.scheduler.snapshot(), settled_snapshot);

    // Resume after the 60 s gap: media time continues from the saved position; the bounded
    // queue prevents a decode storm and at most one frame is presented per tick.
    let resume_at = pause_start + SECOND_NS + WINDOW_NS;
    let resumed = spec(StreamContent::Playing, position_us, 0);
    let before = host.counters;
    let mut max_presents_per_tick = 0;
    let mut max_decodes_per_tick = 0;
    for step in 0..30_u64 {
        let before_tick = host.counters;
        host.tick(resume_at + step * 16 * MS, &[resumed]);
        let tick = delta(host.counters, before_tick);
        max_presents_per_tick = max_presents_per_tick.max(tick.presents);
        max_decodes_per_tick = max_decodes_per_tick.max(tick.decodes);
    }
    let burst = delta(host.counters, before);
    assert!(max_presents_per_tick <= 1, "present burst");
    assert!(max_decodes_per_tick <= 1, "decode burst");
    // 30 ticks span 480 ms: a real-time scheduler decodes about 15 frames, never 60 s of them.
    assert!(burst.decodes <= 20, "catch-up storm: {burst:?}");
    assert!(host.max_queued <= 3);
}

#[test]
fn render_cap_is_independent_of_a_144_hz_refresh() {
    // 20 FPS Quiet scene: one simulation step every 50 ms regardless of how often a 144 Hz
    // host asks. Ticks happen every 6.944 ms; work happens at the scene rate only.
    let step = NonZeroU64::new(50 * MS).unwrap();
    let sim = [spec(StreamContent::Simulation { step_ns: step }, 0, 0)];
    let mut host = Host::new(2);
    let period_ns = SECOND_NS / 144;
    host.run(0, WINDOW_NS, period_ns, &sim);
    let c = host.counters;
    assert!(c.ticks >= 8_600, "ticks {}", c.ticks);
    let expected = WINDOW_NS / (50 * MS); // 1,200 steps in 60 s
    assert!(
        c.simulated_steps.abs_diff(expected) <= 2,
        "steps {} vs {expected}",
        c.simulated_steps
    );
    assert_eq!(c.simulates, c.busy_ticks);
    assert!(
        c.busy_ticks <= expected + 2,
        "work follows the cap, not refresh"
    );
    assert!(c.busy_ticks * 6 < c.ticks, "most refresh ticks do no work");

    // The requested budget is untouched and the effective cap is the scene cap.
    let requested = RenderBudget {
        fps: 20,
        columns: 120,
        rows: 40,
    };
    assert!(
        requested
            .min(RenderBudget {
                fps: 144,
                ..requested
            })
            .fps
            == 20
    );
}

fn monitor(byte: u8) -> MonitorId {
    let mut bytes = [0; 16];
    bytes[0] = byte;
    MonitorId::new(bytes).unwrap()
}

fn output() -> OutputTransform {
    let generation = Generation::from_value(1);
    let desktop = DesktopLogicalRect::new(0.0, 0.0, 1000.0, 500.0).unwrap();
    let fitted = FittedContent::new(
        SurfaceRect::new(0.0, 0.0, 1000.0, 500.0).unwrap(),
        SceneRect::new(0.0, 0.0, 1.0, 1.0).unwrap(),
        FitMode::Stretch,
    )
    .unwrap();
    let geometry = OutputGeometry::new(
        monitor(1),
        desktop,
        OutputScale::new(1.0, 1.0).unwrap(),
        OutputRotation::None,
        fitted,
        CharacterGrid::new(80, 25).unwrap(),
    )
    .unwrap();
    TopologySnapshot::<2>::new(generation, DisplayRoutingMode::PerDisplay, &[geometry])
        .unwrap()
        .output_transform(monitor(1), generation)
        .unwrap()
}

fn at(ms: u64) -> MonotonicInstant {
    MonotonicInstant::new(MonotonicEpoch::new(1), ms * MS)
}

#[test]
fn unknown_window_data_never_suppresses_visible_animation() {
    let generation = Generation::from_value(1);
    let responses = PowerResponses::new(
        PolicyResponse::Throttle,
        PolicyResponse::Throttle,
        PolicyResponse::Throttle,
    );
    let outputs = [output()];
    let mut feeds: Vec<WindowTracker> = Vec::new();

    // No feed at all.
    feeds.push(WindowTracker::new(WindowTrackerConfig::default()).unwrap());
    // State-only feed with a window of unknown geometry and state.
    let mut state_only = WindowTracker::new(WindowTrackerConfig::default()).unwrap();
    state_only.set_capability(WindowFeedCapability::StateOnly);
    feeds.push(state_only);
    // Geometry feed whose only window has unknown bounds (for example transparent or opaque to
    // the adapter): it contributes no coverage.
    let mut unknown_bounds = WindowTracker::new(WindowTrackerConfig::default()).unwrap();
    unknown_bounds.set_capability(WindowFeedCapability::Geometry);
    unknown_bounds
        .apply_snapshot(
            &[WindowSnapshotEntry {
                key: WindowKey::new(
                    ascii_runtime::windows::WindowHandle::new(1),
                    Generation::from_value(1),
                ),
                attributes: WindowAttributes::unknown(),
            }],
            at(0),
            at(0),
        )
        .unwrap();
    feeds.push(unknown_bounds);

    let step = NonZeroU64::new(50 * MS).unwrap();
    let sim = [spec(StreamContent::Simulation { step_ns: step }, 0, 0)];
    for (index, tracker) in feeds.iter().enumerate() {
        let mut policy = OcclusionPolicy::new(OcclusionConfig::default()).unwrap();
        let mut arbiter = PauseArbiter::new(responses, 4);
        let mut host = Host::new(2);
        let mut now_ms = 0;
        for _ in 0..1_200 {
            let report = policy
                .evaluate(tracker, &outputs, generation, at(now_ms), &mut arbiter)
                .unwrap();
            assert!(!report[0].coverage_paused, "feed {index} paused coverage");
            assert!(
                !report[0].fullscreen_paused,
                "feed {index} paused fullscreen"
            );
            now_ms += 50;
            host.tick(now_ms * MS, &sim);
        }
        let decision = arbiter.decision(Some(monitor(1)));
        assert_eq!(decision.mode, EffectiveMode::Playing, "feed {index}");
        assert!(host.counters.simulated_steps >= 1_190, "feed {index}");
    }
}

#[test]
fn manual_pause_outranks_automatic_release() {
    let responses = PowerResponses::new(
        PolicyResponse::Pause,
        PolicyResponse::Pause,
        PolicyResponse::Pause,
    );
    let mut arbiter = PauseArbiter::new(responses, 4);
    let scope = ReasonScope::Output(monitor(1));
    arbiter
        .acquire(PauseReason::UserPause, ReasonScope::Global, 1)
        .unwrap();
    arbiter.acquire(PauseReason::Coverage, scope, 2).unwrap();
    arbiter.release(PauseReason::Coverage, scope, 3).unwrap();
    assert_eq!(
        arbiter.decision(Some(monitor(1))).mode,
        EffectiveMode::Paused,
        "auto-resume must not clear a manual pause"
    );
    arbiter
        .acquire(PauseReason::SessionLocked, ReasonScope::Global, 4)
        .unwrap();
    arbiter
        .release(PauseReason::UserPause, ReasonScope::Global, 5)
        .unwrap();
    assert!(
        arbiter
            .active_reasons(Some(monitor(1)))
            .contains(PauseReason::SessionLocked),
        "lock survives clearing the manual pause"
    );
}

#[test]
fn unmeasured_wakeups_are_unavailable_not_zero() {
    let metrics = RuntimeMetrics::new(GpuTimestampSupport::Unsupported("no adapter"));
    let report = metrics.report();
    assert!(
        matches!(report.idle_wakeups, Metric::Unavailable { .. }),
        "{:?}",
        report.idle_wakeups
    );
}
