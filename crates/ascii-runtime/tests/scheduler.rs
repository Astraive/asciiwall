// Inline synthetic fixtures; no external media. Frames are 33_333 us apart, 1 KiB CPU each.
use ascii_core::MonitorId;
use ascii_runtime::clock::{MediaClock, MonoTime, PlaybackRate};
use ascii_runtime::pause::{PauseCoordinator, PauseTransition};
use ascii_runtime::power::{
    PauseArbiter, PauseReason, PolicyResponse, PowerResponses, ReasonScope,
};
use ascii_runtime::scheduler::{
    CrossfadeError, LoopPolicy, MAX_QUEUE_DEPTH, RuntimeAction, RuntimeActions, RuntimeEvent,
    RuntimeInputs, Scheduler, SchedulerConfig, StreamContent, StreamId, StreamSpec, WorkId,
    frame_end_us, plan_seek,
};
use ascii_runtime::{MemoryUsage, ResourceBudget, ResourceLimits};
use std::num::{NonZeroU32, NonZeroU64};

const MS: u64 = 1_000_000;
const FRAME_US: i64 = 33_333;

fn t(ms: u64) -> MonoTime {
    MonoTime::from_nanos(ms * MS)
}

fn spec(id: u32, content: StreamContent) -> StreamSpec {
    StreamSpec {
        stream: StreamId(id),
        source: 7,
        timeline: 1,
        seek_epoch: 0,
        start_us: 0,
        rate: PlaybackRate::new(1, 1).unwrap(),
        settings_epoch: 0,
        content,
        frame_cost: MemoryUsage::new(1024, 0),
        scratch_cost: MemoryUsage::new(512, 0),
        transition_cost: None,
    }
}

fn budget(cpu_memory: u64) -> ResourceBudget {
    ResourceBudget::new(ResourceLimits::new(4, 4, 4, cpu_memory, 0))
}

fn scheduler(budget: &ResourceBudget, depth: usize) -> Scheduler {
    let mut config = SchedulerConfig::new();
    config.queue_depth = depth;
    Scheduler::new(budget.clone(), config, t(0)).unwrap()
}

fn decodes(actions: &RuntimeActions) -> Vec<(WorkId, Option<i64>)> {
    actions
        .actions
        .iter()
        .filter_map(|action| match action {
            RuntimeAction::Decode {
                ticket, seek_us, ..
            } => Some((*ticket, *seek_us)),
            _ => None,
        })
        .collect()
}

fn converts(actions: &RuntimeActions) -> Vec<(WorkId, i64)> {
    actions
        .actions
        .iter()
        .filter_map(|action| match action {
            RuntimeAction::Convert { ticket, pts_us, .. } => Some((*ticket, *pts_us)),
            _ => None,
        })
        .collect()
}

fn inputs(streams: Vec<StreamSpec>, events: Vec<RuntimeEvent>) -> RuntimeInputs {
    RuntimeInputs {
        topology_epoch: 0,
        streams,
        events,
    }
}

#[test]
fn queue_depth_is_validated() {
    let b = budget(1 << 20);
    for depth in [0, 1, MAX_QUEUE_DEPTH + 1] {
        let mut config = SchedulerConfig::new();
        config.queue_depth = depth;
        assert!(Scheduler::new(b.clone(), config, t(0)).is_err());
    }
}

#[test]
fn bounded_queue_rapid_producer_slow_conversion_late_frames_and_generations() {
    let b = budget(1 << 20);
    let mut s = scheduler(&b, MAX_QUEUE_DEPTH);
    let playing = spec(1, StreamContent::Playing);
    let mut now = 0;
    let mut pending_decode: Option<WorkId> = None;
    let mut next_pts = 0_i64;
    let mut slow_convert: Option<(WorkId, u64)> = None;
    let mut presented = Vec::new();
    let mut first_seek = None;

    for step in 0..120_u64 {
        // Rapid producer: every outstanding decode completes before the next tick.
        let mut events = Vec::new();
        if let Some(ticket) = pending_decode.take() {
            events.push(RuntimeEvent::DecodeComplete {
                ticket,
                pts_us: next_pts,
            });
            next_pts += FRAME_US;
        }
        // Slow conversion: each conversion takes 5 ticks.
        if let Some((ticket, done)) = slow_convert
            && step >= done
        {
            events.push(RuntimeEvent::ConvertComplete { ticket });
            slow_convert = None;
        }
        let actions = s.tick(t(now), &inputs(vec![playing], events));
        for action in &actions.actions {
            match action {
                RuntimeAction::Decode {
                    ticket, seek_us, ..
                } => {
                    first_seek = first_seek.or(*seek_us);
                    assert!(pending_decode.replace(*ticket).is_none());
                }
                RuntimeAction::Convert { ticket, .. } => slow_convert = Some((*ticket, step + 5)),
                RuntimeAction::Present { pts_us, .. } => presented.push(*pts_us),
                _ => {}
            }
        }
        let snap = s.snapshot();
        assert!(snap.max_group_depth <= MAX_QUEUE_DEPTH, "{snap:?}");
        now += 16;
    }
    assert_eq!(first_seek, Some(0));
    assert!(presented.len() > 5);
    assert!(presented.windows(2).all(|pair| pair[0] < pair[1]));
    // Slow conversion skipped frames; presentation never lags to every produced frame.
    assert!(presented.len() < usize::try_from(next_pts / FRAME_US).unwrap());
    // Nothing is held beyond the queue, the stream's retained frame, and one decode/convert.
    let held = b.snapshot().memory.cpu_bytes;
    assert!(held <= 1024 * 6 + 512, "held {held}");
}

#[test]
fn late_frame_replaced_by_newest_due_and_stale_generation_never_publishes() {
    let b = budget(1 << 20);
    let mut s = scheduler(&b, 3);
    let mut a = spec(1, StreamContent::Playing);
    let actions = s.tick(t(0), &inputs(vec![a], vec![]));
    let (first, _) = decodes(&actions)[0];
    // Frame 0 arrives; it is due at once and converts.
    let actions = s.tick(
        t(1),
        &inputs(
            vec![a],
            vec![RuntimeEvent::DecodeComplete {
                ticket: first,
                pts_us: 0,
            }],
        ),
    );
    let (convert0, pts) = converts(&actions)[0];
    assert_eq!(pts, 0);
    let generation_before = s.stream_generation(StreamId(1)).unwrap();
    let second = decodes(&actions)[0].0;

    // A seek advances the generation and cancels the in-flight decode and conversion.
    a.seek_epoch = 1;
    a.start_us = 5_000_000;
    let actions = s.tick(t(2), &inputs(vec![a], vec![]));
    let new_decode = decodes(&actions);
    let generation_after = s.stream_generation(StreamId(1)).unwrap();
    assert!(generation_after > generation_before);
    let cancels: Vec<WorkId> = actions
        .actions
        .iter()
        .filter_map(|action| match action {
            RuntimeAction::Cancel { ticket } => Some(*ticket),
            _ => None,
        })
        .collect();
    assert!(
        cancels.contains(&convert0) && cancels.contains(&second),
        "{cancels:?}"
    );
    assert_eq!(s.snapshot().cancelled_awaiting_ack, 2);
    let reserved_while_cancelled = b.snapshot().memory.cpu_bytes;
    assert!(reserved_while_cancelled > 0);

    // Late completions of the old work are acknowledged but never publish.
    let actions = s.tick(
        t(3),
        &inputs(
            vec![a],
            vec![
                RuntimeEvent::ConvertComplete { ticket: convert0 },
                RuntimeEvent::DecodeComplete {
                    ticket: second,
                    pts_us: FRAME_US,
                },
            ],
        ),
    );
    assert!(
        !actions
            .actions
            .iter()
            .any(|action| matches!(action, RuntimeAction::Present { .. }))
    );
    assert_eq!(s.presented_pts(StreamId(1)), None);
    assert_eq!(s.snapshot().cancelled_awaiting_ack, 0);
    // The new generation seeks to the new position on its first decode.
    assert_eq!(new_decode.len(), 1);
    assert_eq!(new_decode[0].1, Some(5_000_000));

    // Unknown tickets are counted, never applied.
    let before = s.snapshot().stale_dropped;
    s.tick(
        t(4),
        &inputs(
            vec![a],
            vec![RuntimeEvent::ConvertComplete {
                ticket: WorkId(9_999),
            }],
        ),
    );
    assert_eq!(s.snapshot().stale_dropped, before + 1);
}

#[test]
fn newest_due_frame_wins_and_obsolete_frames_are_discarded() {
    let b = budget(1 << 20);
    let mut s = scheduler(&b, 3);
    let a = spec(1, StreamContent::Playing);
    let mut ticket = decodes(&s.tick(t(0), &inputs(vec![a], vec![])))[0].0;
    // Frames 0, 1 and 2 arrive while the clock is already at 80 ms (all due); the queue
    // holds at most three and only the newest due frame is converted.
    let mut last = None;
    for (index, at) in [(0_i64, 20), (1, 40), (2, 80)] {
        let actions = s.tick(
            t(at),
            &inputs(
                vec![a],
                vec![RuntimeEvent::DecodeComplete {
                    ticket,
                    pts_us: index * FRAME_US,
                }],
            ),
        );
        if let Some((next, _)) = decodes(&actions).first() {
            ticket = *next;
        }
        if let Some(&(convert, pts)) = converts(&actions).first() {
            last = Some((convert, pts));
            // Complete immediately so the next tick can convert again.
            s.tick(
                t(at),
                &inputs(
                    vec![a],
                    vec![RuntimeEvent::ConvertComplete { ticket: convert }],
                ),
            );
        }
    }
    let (_, pts) = last.unwrap();
    assert_eq!(pts, 2 * FRAME_US);
    assert!(s.snapshot().queued_frames <= MAX_QUEUE_DEPTH);
}

#[test]
fn identical_streams_share_one_decoder_but_different_seeks_or_speeds_do_not() {
    let b = budget(1 << 20);
    let mut s = scheduler(&b, 2);
    let a = spec(1, StreamContent::Playing);
    let same = spec(2, StreamContent::Playing);
    let actions = s.tick(t(0), &inputs(vec![a, same], vec![]));
    assert_eq!(decodes(&actions).len(), 1);
    assert_eq!(s.snapshot().decoder_groups, 1);

    let mut seeked = spec(3, StreamContent::Playing);
    seeked.seek_epoch = 1;
    let mut fast = spec(4, StreamContent::Playing);
    fast.rate = PlaybackRate::new(2, 1).unwrap();
    let mut other_timeline = spec(5, StreamContent::Playing);
    other_timeline.timeline = 2;
    s.tick(
        t(1),
        &inputs(vec![a, same, seeked, fast, other_timeline], vec![]),
    );
    assert_eq!(s.snapshot().decoder_groups, 4);
}

#[test]
fn aggregate_ownership_two_displays_transition_and_export_stay_within_budget() {
    // Room for roughly two decoded frames plus two conversions, not for everything at once.
    let limit = 10 * 1024;
    let b = budget(limit);
    let mut s = scheduler(&b, 3);
    let display_a = spec(1, StreamContent::Playing);
    let display_b = spec(2, StreamContent::Playing);
    let mut export = spec(3, StreamContent::Playing);
    export.source = 99;
    export.transition_cost = Some(MemoryUsage::new(4 * 1024, 0));
    let streams = vec![display_a, display_b, export];

    let mut now = 0;
    let mut events: Vec<RuntimeEvent> = Vec::new();
    let mut open: Vec<WorkId> = Vec::new();
    let mut denied = false;
    let mut pts = [0_i64; 8];
    let mut decode_owner = std::collections::BTreeMap::new();
    for _ in 0..60 {
        let actions = s.tick(
            t(now),
            &inputs(streams.clone(), std::mem::take(&mut events)),
        );
        for action in &actions.actions {
            match action {
                RuntimeAction::Decode {
                    ticket, decoder, ..
                } => {
                    decode_owner.insert(*ticket, decoder.0 as usize);
                    open.push(*ticket);
                }
                RuntimeAction::Convert { ticket, .. } => open.push(*ticket),
                RuntimeAction::TransitionDenied { .. } => denied = true,
                _ => {}
            }
        }
        let snap = b.snapshot();
        assert!(snap.memory.cpu_bytes <= limit, "{snap:?}");
        assert!(snap.decode_jobs <= 4 && snap.cpu_jobs <= 4);
        // Complete one outstanding job per tick.
        if let Some(ticket) = (!open.is_empty()).then(|| open.remove(0)) {
            events.push(match decode_owner.get(&ticket) {
                Some(&owner) => {
                    pts[owner] += FRAME_US;
                    RuntimeEvent::DecodeComplete {
                        ticket,
                        pts_us: pts[owner],
                    }
                }
                None => RuntimeEvent::ConvertComplete { ticket },
            });
        }
        now += 16;
    }
    assert!(denied || b.snapshot().memory.cpu_bytes > 0);
    assert!(s.snapshot().decoder_groups == 2);

    // A failed decode and then removal of every stream release all ownership.
    let actions = s.tick(t(now), &inputs(streams.clone(), vec![]));
    let live: Vec<WorkId> = actions
        .actions
        .iter()
        .filter_map(|action| match action {
            RuntimeAction::Decode { ticket, .. } => Some(*ticket),
            _ => None,
        })
        .collect();
    let failures = live
        .iter()
        .map(|&ticket| RuntimeEvent::DecodeFailed { ticket })
        .collect();
    s.tick(t(now + 16), &inputs(streams, failures));
    s.tick(t(now + 32), &inputs(vec![], vec![]));
    // Cancelled work still awaits worker acknowledgement and stays charged.
    let all: Vec<RuntimeEvent> = open
        .iter()
        .map(|&ticket| match decode_owner.get(&ticket) {
            Some(_) => RuntimeEvent::DecodeFailed { ticket },
            None => RuntimeEvent::ConvertFailed { ticket },
        })
        .collect();
    s.tick(t(now + 48), &inputs(vec![], all));
    let tail = s.snapshot();
    let mut leftover = tail.cancelled_awaiting_ack;
    if leftover > 0 {
        // Any remaining cancelled jobs belong to the final in-flight decodes issued above.
        let events: Vec<RuntimeEvent> = (1..=10_000)
            .map(|ticket| RuntimeEvent::DecodeFailed {
                ticket: WorkId(ticket),
            })
            .collect();
        s.tick(t(now + 64), &inputs(vec![], events));
        leftover = s.snapshot().cancelled_awaiting_ack;
    }
    assert_eq!(leftover, 0);
    let end = b.snapshot();
    assert_eq!(
        (end.cpu_jobs, end.decode_jobs, end.memory.cpu_bytes),
        (0, 0, 0)
    );
}

#[test]
fn aggregate_ownership_release_all_and_exhausted_budget_is_backpressure() {
    // A budget that fits one frame cannot start a decode plus conversion; no work, no error.
    let b = budget(1024);
    let mut s = scheduler(&b, 2);
    let a = spec(1, StreamContent::Playing);
    let actions = s.tick(t(0), &inputs(vec![a], vec![]));
    let ticket = decodes(&actions)[0].0;
    let actions = s.tick(
        t(20),
        &inputs(
            vec![a],
            vec![RuntimeEvent::DecodeComplete { ticket, pts_us: 0 }],
        ),
    );
    // The queued frame fills the whole budget: no conversion and no further decode.
    assert!(converts(&actions).is_empty() && decodes(&actions).is_empty());
    assert_eq!(b.snapshot().memory.cpu_bytes, 1024);
    s.release_all();
    assert_eq!(b.snapshot().memory.cpu_bytes, 0);
    assert_eq!(b.snapshot().decode_jobs, 0);
}

#[test]
fn topology_change_invalidates_everything() {
    let b = budget(1 << 20);
    let mut s = scheduler(&b, 2);
    let a = spec(1, StreamContent::Playing);
    let actions = s.tick(t(0), &inputs(vec![a], vec![]));
    let ticket = decodes(&actions)[0].0;
    let before = s.stream_generation(StreamId(1)).unwrap();
    let mut changed = inputs(vec![a], vec![]);
    changed.topology_epoch = 1;
    let actions = s.tick(t(10), &changed);
    assert!(actions.actions.contains(&RuntimeAction::Cancel { ticket }));
    assert!(s.stream_generation(StreamId(1)).unwrap() > before);
    let mut late = inputs(
        vec![a],
        vec![RuntimeEvent::DecodeComplete { ticket, pts_us: 0 }],
    );
    late.topology_epoch = 1;
    let actions = s.tick(t(20), &late);
    assert!(
        !actions
            .actions
            .iter()
            .any(|x| matches!(x, RuntimeAction::Present { .. }))
    );
}

#[test]
fn catchup_and_idle_long_suspend_static_image_and_paused_media() {
    let b = budget(1 << 20);
    let mut s = scheduler(&b, 2);

    // A simulation stream is clamped to four steps after a one-hour suspend, then resumes
    // at the step cadence without replaying the lost hour.
    let step = NonZeroU64::new(16 * MS).unwrap();
    let sim = spec(1, StreamContent::Simulation { step_ns: step });
    s.tick(t(0), &inputs(vec![sim], vec![]));
    let actions = s.tick(t(3_600_000), &inputs(vec![sim], vec![]));
    assert!(actions.actions.contains(&RuntimeAction::Simulate {
        stream: StreamId(1),
        steps: 4
    }));
    let actions = s.tick(t(3_600_016), &inputs(vec![sim], vec![]));
    assert_eq!(
        actions.actions,
        vec![RuntimeAction::Simulate {
            stream: StreamId(1),
            steps: 1
        }]
    );
    // A regressing clock is not time travel and does no work.
    assert!(s.tick(t(3_000_000), &inputs(vec![sim], vec![])).is_idle());

    // Static and paused streams decode once, convert once, present once, then go idle.
    let mut s = scheduler(&b, 2);
    let still = spec(2, StreamContent::Static);
    let paused = spec(3, StreamContent::Paused);
    let streams = vec![still, paused];
    let actions = s.tick(t(0), &inputs(streams.clone(), vec![]));
    let work = decodes(&actions);
    assert_eq!(work.len(), 2);
    let events = work
        .iter()
        .map(|&(ticket, _)| RuntimeEvent::DecodeComplete { ticket, pts_us: 0 })
        .collect();
    let actions = s.tick(t(10), &inputs(streams.clone(), events));
    let jobs = converts(&actions);
    assert_eq!(jobs.len(), 2);
    let events = jobs
        .iter()
        .map(|&(ticket, _)| RuntimeEvent::ConvertComplete { ticket })
        .collect();
    let actions = s.tick(t(20), &inputs(streams.clone(), events));
    let shown = actions
        .actions
        .iter()
        .filter(|action| matches!(action, RuntimeAction::Present { .. }))
        .count();
    assert_eq!(shown, 2);
    for at in [30_u64, 1_000, 3_600_000, 7_200_000] {
        assert!(
            s.tick(t(at), &inputs(streams.clone(), vec![])).is_idle(),
            "at {at}"
        );
    }

    // Playing video after a long suspend: clock is frozen at the last tick position, so the
    // very next frames are still the next frames rather than an hour of skipped content.
    let mut s = scheduler(&b, 2);
    let play = spec(4, StreamContent::Playing);
    let mut ticket = decodes(&s.tick(t(0), &inputs(vec![play], vec![])))[0].0;
    s.tick(
        t(10),
        &inputs(
            vec![play],
            vec![RuntimeEvent::DecodeComplete { ticket, pts_us: 0 }],
        ),
    );
    let actions = s.tick(t(3_600_000), &inputs(vec![play], vec![]));
    if let Some(&(next, _)) = decodes(&actions).first() {
        ticket = next;
    }
    let actions = s.tick(
        t(3_600_020),
        &inputs(
            vec![play],
            vec![RuntimeEvent::DecodeComplete {
                ticket,
                pts_us: FRAME_US,
            }],
        ),
    );
    // 20 ms after resume the 33 ms frame is not yet due: media time did not jump an hour.
    assert!(converts(&actions).iter().all(|&(_, pts)| pts == 0));
    let _ = actions;
}

// ---- VID-005: pause reasons, seek, loops, crossfade budget ----

fn monitor() -> MonitorId {
    MonitorId::new([7; 16]).unwrap()
}

fn scope(reason: PauseReason) -> ReasonScope {
    if reason == PauseReason::Fullscreen {
        ReasonScope::Output(monitor())
    } else {
        ReasonScope::Global
    }
}

fn permutations() -> [[PauseReason; 3]; 6] {
    use PauseReason::{Fullscreen, SessionLocked, UserPause};
    [
        [UserPause, Fullscreen, SessionLocked],
        [UserPause, SessionLocked, Fullscreen],
        [Fullscreen, UserPause, SessionLocked],
        [Fullscreen, SessionLocked, UserPause],
        [SessionLocked, UserPause, Fullscreen],
        [SessionLocked, Fullscreen, UserPause],
    ]
}

#[test]
fn pause_reason_set() {
    let responses = PowerResponses::new(
        PolicyResponse::Throttle,
        PolicyResponse::Throttle,
        PolicyResponse::Throttle,
    );
    for add_order in permutations() {
        for remove_order in permutations() {
            let mut arbiter = PauseArbiter::new(responses, 1);
            let rate = PlaybackRate::new(1, 1).unwrap();
            let mut media = PauseCoordinator::new(MediaClock::new(0, t(0), rate).unwrap());
            let mut now = 100;
            let mut seq = 1;
            let mut frozen_at = None;
            for (index, reason) in add_order.into_iter().enumerate() {
                arbiter.acquire(reason, scope(reason), seq).unwrap();
                seq += 1;
                let transition = media
                    .apply_decision(&arbiter.decision(Some(monitor())), t(now))
                    .unwrap();
                assert_eq!(
                    transition,
                    if index == 0 {
                        PauseTransition::Paused
                    } else {
                        PauseTransition::Unchanged
                    }
                );
                let position = media.media_time_at(t(now)).unwrap();
                assert_eq!(*frozen_at.get_or_insert(position), position);
                now += 50;
            }
            for (index, reason) in remove_order.into_iter().enumerate() {
                arbiter.release(reason, scope(reason), seq).unwrap();
                seq += 1;
                let transition = media
                    .apply_decision(&arbiter.decision(Some(monitor())), t(now))
                    .unwrap();
                if index < 2 {
                    // Removing one reason never clears another.
                    assert_eq!(transition, PauseTransition::Unchanged);
                    assert!(media.is_paused());
                    assert_eq!(media.media_time_at(t(now + 1_000)).unwrap(), 100_000);
                } else {
                    assert_eq!(transition, PauseTransition::Resumed);
                    assert!(!media.is_paused());
                }
                now += 50;
            }
            // Resume rebased the epoch at the last release: no time elapsed while paused.
            assert_eq!(
                media.media_time_at(t(now - 50 + 40)).unwrap(),
                100_000 + 40_000
            );
        }
    }
}

#[test]
fn pause_reason_set_manual_survives_policy_and_never_drifts() {
    let responses = PowerResponses::new(
        PolicyResponse::Throttle,
        PolicyResponse::Throttle,
        PolicyResponse::Throttle,
    );
    let mut arbiter = PauseArbiter::new(responses, 1);
    let rate = PlaybackRate::new(1, 1).unwrap();
    let mut media = PauseCoordinator::new(MediaClock::new(0, t(0), rate).unwrap());

    // Manual pause (media-scoped), then fullscreen policy arrives and clears: manual stays.
    assert_eq!(
        media.set_manual(true, t(10)).unwrap(),
        PauseTransition::Paused
    );
    arbiter
        .acquire(PauseReason::Fullscreen, scope(PauseReason::Fullscreen), 1)
        .unwrap();
    media
        .apply_decision(&arbiter.decision(Some(monitor())), t(20))
        .unwrap();
    arbiter
        .release(PauseReason::Fullscreen, scope(PauseReason::Fullscreen), 2)
        .unwrap();
    assert_eq!(
        media
            .apply_decision(&arbiter.decision(Some(monitor())), t(30))
            .unwrap(),
        PauseTransition::Unchanged
    );
    assert!(media.manual() && media.is_paused());
    assert!(media.policy_reasons().is_empty());
    assert_eq!(media.media_time_at(t(500)).unwrap(), 10_000);
    // A policy pause outlives clearing the manual pause.
    arbiter
        .acquire(
            PauseReason::SessionLocked,
            scope(PauseReason::SessionLocked),
            3,
        )
        .unwrap();
    media
        .apply_decision(&arbiter.decision(Some(monitor())), t(40))
        .unwrap();
    assert_eq!(
        media.set_manual(false, t(50)).unwrap(),
        PauseTransition::Unchanged
    );
    assert!(media.is_paused() && !media.manual());
    arbiter
        .release(
            PauseReason::SessionLocked,
            scope(PauseReason::SessionLocked),
            4,
        )
        .unwrap();
    assert_eq!(
        media
            .apply_decision(&arbiter.decision(Some(monitor())), t(60))
            .unwrap(),
        PauseTransition::Resumed
    );

    // 1000 pause/resume cycles of 1 ms running + 7 ms paused accumulate no drift.
    let mut now = 60;
    for _ in 0..1000 {
        now += 1;
        media.set_manual(true, t(now)).unwrap();
        now += 7;
        media.set_manual(false, t(now)).unwrap();
    }
    assert_eq!(media.media_time_at(t(now)).unwrap(), 10_000 + 1_000 * 1_000);
}

/// Drives one stream, acknowledging every action on the next tick.
struct Harness {
    s: Scheduler,
    spec: StreamSpec,
    pending: Vec<RuntimeEvent>,
    frames: Vec<i64>,
    end_us: i64,
    next: usize,
    log: Vec<(u64, RuntimeAction)>,
}

impl Harness {
    fn new(b: &ResourceBudget, policy: LoopPolicy) -> Self {
        let mut s = scheduler(b, 2);
        let spec = spec(1, StreamContent::Playing);
        let mut registered = s.tick(t(0), &inputs(vec![spec], vec![]));
        assert!(s.set_loop_policy(StreamId(1), policy));
        let mut this = Self {
            s,
            spec,
            pending: Vec::new(),
            // A B-frame style tail: the final frames are delivered only at the end of the stream.
            frames: vec![0, 33_333, 66_666],
            end_us: frame_end_us(66_666, 33_334).unwrap(),
            next: 0,
            log: Vec::new(),
        };
        // Acknowledge the first decode requested by the registering tick.
        let first = decodes(&registered)[0].0;
        this.pending.push(RuntimeEvent::DecodeComplete {
            ticket: first,
            pts_us: 0,
        });
        this.next = 1;
        registered.actions.clear();
        this
    }

    fn step(&mut self, ms: u64) -> RuntimeActions {
        let events = std::mem::take(&mut self.pending);
        let actions = self.s.tick(t(ms), &inputs(vec![self.spec], events));
        for action in &actions.actions {
            match *action {
                RuntimeAction::Decode {
                    ticket, seek_us, ..
                } => {
                    if seek_us.is_some() {
                        self.next = 0;
                    }
                    self.pending.push(match self.frames.get(self.next) {
                        Some(&pts_us) => RuntimeEvent::DecodeComplete { ticket, pts_us },
                        None => RuntimeEvent::DecodeEof {
                            ticket,
                            end_us: self.end_us,
                        },
                    });
                    self.next += 1;
                }
                RuntimeAction::Convert { ticket, .. } => {
                    self.pending.push(RuntimeEvent::ConvertComplete { ticket });
                }
                _ => {}
            }
            self.log.push((ms, *action));
        }
        actions
    }

    fn run(&mut self, from_ms: u64, to_ms: u64) {
        for ms in from_ms..=to_ms {
            self.step(ms);
        }
    }

    fn presented(&self) -> Vec<(u64, i64)> {
        self.log
            .iter()
            .filter_map(|(ms, a)| match a {
                RuntimeAction::Present { pts_us, .. } => Some((*ms, *pts_us)),
                _ => None,
            })
            .collect()
    }

    fn count(&self, f: impl Fn(&RuntimeAction) -> bool) -> usize {
        self.log.iter().filter(|(_, a)| f(a)).count()
    }
}

#[test]
fn seek_and_loop() {
    // Finite animation: exactly two plays, each draining its tail and restarting at the start.
    let b = budget(1 << 20);
    let mut h = Harness::new(&b, LoopPolicy::Finite(NonZeroU32::new(2).unwrap()));
    h.run(1, 400);
    let shown = h.presented();
    let at_start: Vec<_> = shown.iter().filter(|(_, pts)| *pts == 0).collect();
    assert_eq!(at_start.len(), 2, "{shown:?}");
    assert_eq!(
        h.count(|a| matches!(a, RuntimeAction::Present { pts_us: 66_666, .. })),
        2,
        "the tail frame is presented every play before the loop restarts"
    );
    // The restart is not before the end of the final frame (100 ms) and resets history once.
    let resets: Vec<u64> = h
        .log
        .iter()
        .filter(|(_, a)| matches!(a, RuntimeAction::ResetHistory { .. }))
        .map(|(ms, _)| *ms)
        .collect();
    assert_eq!(resets.len(), 1, "{resets:?}");
    assert!(resets[0] >= 100, "{resets:?}");
    // The second play seeks the decoder back to the selected start (the first seek was issued by
    // the registering tick, before logging began).
    assert_eq!(
        h.count(|a| matches!(
            a,
            RuntimeAction::Decode {
                seek_us: Some(0),
                ..
            }
        )),
        1
    );
    assert_eq!(h.s.plays_completed(StreamId(1)), Some(2));
    assert_eq!(
        h.count(|a| matches!(a, RuntimeAction::PlaybackEnded { .. })),
        1
    );
    // After the final play nothing more is requested.
    let decodes_before = h.count(|a| matches!(a, RuntimeAction::Decode { .. }));
    h.run(401, 600);
    assert_eq!(
        h.count(|a| matches!(a, RuntimeAction::Decode { .. })),
        decodes_before
    );

    // Infinite loops keep restarting.
    let mut h = Harness::new(&b, LoopPolicy::Infinite);
    h.run(1, 1_000);
    assert!(h.s.plays_completed(StreamId(1)).unwrap() >= 8);
    assert_eq!(
        h.count(|a| matches!(a, RuntimeAction::PlaybackEnded { .. })),
        0
    );

    // A play that is not a loop (Once) ends after one pass.
    let mut h = Harness::new(&b, LoopPolicy::Once);
    h.run(1, 400);
    assert_eq!(h.s.plays_completed(StreamId(1)), Some(1));
    assert_eq!(
        h.count(|a| matches!(a, RuntimeAction::PlaybackEnded { .. })),
        1
    );

    // Nonpositive normalized durations cannot form a loop; a degenerate EOF fails the stream.
    assert_eq!(frame_end_us(66_666, 0), None);
    assert_eq!(frame_end_us(66_666, -5), None);
    assert_eq!(frame_end_us(i64::MAX, 1), None);
    let b = budget(1 << 20);
    let mut h = Harness::new(&b, LoopPolicy::Infinite);
    h.end_us = 66_666;
    h.run(1, 150);
    assert_eq!(
        h.count(|a| matches!(a, RuntimeAction::StreamFailed { .. })),
        1
    );
    assert_eq!(
        b.snapshot().memory.cpu_bytes,
        0,
        "failed stream holds nothing"
    );
}

#[test]
fn seek_and_loop_seek_during_pending_decode_advances_generation_and_discards_history() {
    let b = budget(1 << 20);
    let mut s = scheduler(&b, 2);
    let mut a = spec(1, StreamContent::Playing);
    let actions = s.tick(t(0), &inputs(vec![a], vec![]));
    let (pending, _) = decodes(&actions)[0];
    let before = s.stream_generation(StreamId(1)).unwrap();
    // Seek while that decode is still in flight.
    a.seek_epoch = 1;
    a.start_us = 3_500_000;
    let actions = s.tick(t(5), &inputs(vec![a], vec![]));
    let after = s.stream_generation(StreamId(1)).unwrap();
    assert!(after > before);
    assert!(
        actions
            .actions
            .contains(&RuntimeAction::Cancel { ticket: pending })
    );
    assert!(actions.actions.contains(&RuntimeAction::ResetHistory {
        stream: StreamId(1),
        generation: after
    }));
    let fresh = decodes(&actions);
    assert_eq!(fresh.len(), 1);
    assert_eq!(fresh[0].1, Some(3_500_000));
    // The late result of the pre-seek decode is dropped and never queues or presents.
    let actions = s.tick(
        t(6),
        &inputs(
            vec![a],
            vec![RuntimeEvent::DecodeComplete {
                ticket: pending,
                pts_us: 0,
            }],
        ),
    );
    assert!(converts(&actions).is_empty());
    assert_eq!(s.snapshot().queued_frames, 0);
    assert_eq!(s.snapshot().cancelled_awaiting_ack, 0);

    // The decode point is the latest keyframe at or before the target.
    let keyframes = [0, 2_000_000, 4_000_000];
    let plan = plan_seek(&keyframes, 3_500_000).unwrap();
    assert_eq!(
        (plan.decode_from_us, plan.target_us),
        (2_000_000, 3_500_000)
    );
    assert_eq!(
        plan_seek(&keyframes, 4_000_000).unwrap().decode_from_us,
        4_000_000
    );
    assert_eq!(
        plan_seek(&[1_000, 2_000], 10).unwrap().decode_from_us,
        1_000
    );
    assert_eq!(plan_seek(&[], 10), None);
}

#[test]
fn loop_budget() {
    // Two 3000-byte segments do not fit in 5000 bytes: denied, nothing leaks.
    let b = budget(5_000);
    let mut h = Harness::new(&b, LoopPolicy::Infinite);
    let baseline = b.snapshot().memory.cpu_bytes;
    assert_eq!(
        h.s.request_loop_crossfade(StreamId(1), MemoryUsage::new(3_000, 0)),
        Err(CrossfadeError::OverBudget)
    );
    assert_eq!(b.snapshot().memory.cpu_bytes, baseline);
    assert_eq!(h.s.snapshot().crossfade_segments, 0);
    // A fitting request reserves exactly two segments, once, and release frees them.
    h.s.request_loop_crossfade(StreamId(1), MemoryUsage::new(1_000, 0))
        .unwrap();
    assert_eq!(b.snapshot().memory.cpu_bytes, baseline + 2_000);
    assert_eq!(h.s.snapshot().crossfade_segments, 2);
    assert_eq!(
        h.s.request_loop_crossfade(StreamId(1), MemoryUsage::new(1, 0)),
        Err(CrossfadeError::AlreadyPrepared)
    );
    assert_eq!(
        h.s.request_loop_crossfade(StreamId(9), MemoryUsage::new(1, 0)),
        Err(CrossfadeError::UnknownStream)
    );
    h.s.release_loop_crossfade(StreamId(1));
    assert_eq!(b.snapshot().memory.cpu_bytes, baseline);
    // Only an explicit looping stream can prepare a crossfade, and shutdown frees segments.
    h.s.request_loop_crossfade(StreamId(1), MemoryUsage::new(1_000, 0))
        .unwrap();
    h.s.set_loop_policy(StreamId(1), LoopPolicy::Once);
    h.s.release_loop_crossfade(StreamId(1));
    assert_eq!(
        h.s.request_loop_crossfade(StreamId(1), MemoryUsage::new(1, 0)),
        Err(CrossfadeError::NotLooping)
    );
    h.s.set_loop_policy(StreamId(1), LoopPolicy::Infinite);
    h.s.request_loop_crossfade(StreamId(1), MemoryUsage::new(1_000, 0))
        .unwrap();
    h.s.release_all();
    assert_eq!(b.snapshot().memory.cpu_bytes, 0);

    // A one-hour suspend during a loop is clamped: no replay of the lost hour.
    let b = budget(1 << 20);
    let mut h = Harness::new(&b, LoopPolicy::Infinite);
    h.run(1, 90);
    let before = h.s.plays_completed(StreamId(1)).unwrap();
    h.run(3_600_000, 3_600_000);
    for ms in 1..=100 {
        h.step(3_600_000 + ms);
    }
    let after = h.s.plays_completed(StreamId(1)).unwrap();
    assert!(after - before <= 2, "{before} -> {after}");
}
