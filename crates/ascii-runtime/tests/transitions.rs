//! FX-013 controller contracts: bounded states, newest-wins, transactional commit, exit policy.

use ascii_runtime::clock::MonoTime;
use ascii_runtime::transition::*;

const MS: u64 = 1_000_000;

fn t(ms: u64) -> MonoTime {
    MonoTime::from_nanos(ms * MS)
}

fn scene(id: u64, bytes: u64, decoders: u32) -> Scene {
    Scene {
        id: SceneId(id),
        generations: Generations {
            atlas: id,
            device: 1,
            surface: id,
        },
        bytes,
        decoders,
    }
}

fn cfg() -> TransitionConfig {
    TransitionConfig::new(1000, 100)
}

fn show(c: &mut TransitionController, s: Scene, now: u64) -> Ticket {
    let k = c.begin_apply();
    // First show is a cut so no entrance transition is left running by the helper.
    c.cut_in(k, s).expect("admitted");
    c.candidate_presented(k).unwrap();
    c.take_commit(k).unwrap();
    let _ = c.tick(t(now));
    k
}

#[test]
fn commit_follows_presentation_and_failure_keeps_assignment() {
    let mut c = TransitionController::new(cfg()).unwrap();
    show(&mut c, scene(1, 100, 1), 0);
    assert_eq!(c.committed(), Some(SceneId(1)));
    // A candidate that fails keeps the old assignment and old wallpaper.
    let k = c.begin_apply();
    assert!(c.is_preparing());
    c.candidate_failed(k);
    assert_eq!(c.committed(), Some(SceneId(1)));
    // Failure after admission but before presentation rolls back to the old scene.
    let k = c.begin_apply();
    c.candidate_ready(k, scene(2, 100, 1)).unwrap();
    assert_eq!(c.take_commit(k), Err(TransitionError::NotPresented));
    let released = c.candidate_failed(k);
    assert_eq!(released.len(), 1);
    assert_eq!(released[0].id, SceneId(2));
    assert_eq!(c.displayed().unwrap().id, SceneId(1));
    assert_eq!(c.committed(), Some(SceneId(1)));
    assert_eq!(c.counters().scenes, 1);
    // Event order: Presented precedes Committed for the first apply.
    let ev = c.events();
    let p = ev.iter().position(|e| *e == Event::Presented(1)).unwrap();
    let m = ev.iter().position(|e| *e == Event::Committed(1)).unwrap();
    assert!(p < m);
}

#[test]
fn overlap_denial_keeps_old_wallpaper_then_retry_succeeds() {
    let mut c = TransitionController::new(TransitionConfig::new(250, 100)).unwrap();
    show(&mut c, scene(1, 100, 1), 0);
    let k = c.begin_apply();
    let big = scene(2, 200, 1);
    let err = c.candidate_ready(k, big).unwrap_err();
    assert_eq!(
        err.error,
        TransitionError::OverlapDenied {
            needed: 400,
            budget: 250
        }
    );
    assert_eq!(err.scene, big);
    assert_eq!(c.displayed().unwrap().id, SceneId(1));
    assert_eq!(c.committed(), Some(SceneId(1)));
    assert_eq!(c.counters().scenes, 1);
    let small = scene(3, 40, 1);
    let adm = c.candidate_ready(k, small).unwrap();
    assert_eq!(adm.mode, Mode::Change);
    assert!(c.counters().bytes <= 250);
}

#[test]
fn overlap_denial_can_cut_in_without_animation() {
    let mut c = TransitionController::new(TransitionConfig::new(150, 100)).unwrap();
    show(&mut c, scene(1, 100, 1), 0);
    let k = c.begin_apply();
    assert!(c.candidate_ready(k, scene(2, 100, 1)).is_err());
    let adm = c.cut_in(k, scene(2, 100, 1)).unwrap();
    assert_eq!(adm.mode, Mode::Cut);
    assert_eq!(adm.released.len(), 1);
    assert_eq!(c.counters().scenes, 1);
}

#[test]
fn timeline_finishes_and_releases_outgoing_decoder() {
    let mut c = TransitionController::new(cfg()).unwrap();
    show(&mut c, scene(1, 100, 1), 0);
    let k = c.begin_apply();
    c.candidate_ready(k, scene(2, 100, 1)).unwrap();
    assert_eq!(c.counters().decoders, 2);
    assert!(c.atlas_generation_retained(1));
    match c.tick(t(100)) {
        Tick::Running(r) => assert_eq!((r.elapsed_ms, r.duration_ms), (100, 350)),
        other => panic!("{other:?}"),
    }
    // A reversed clock is clamped, never underflows.
    assert!(matches!(c.tick(t(50)), Tick::Running(_)));
    match c.tick(t(400)) {
        Tick::Finished(rel) => assert_eq!(rel.len(), 1),
        other => panic!("{other:?}"),
    }
    assert_eq!(c.counters().decoders, 1);
    assert!(!c.atlas_generation_retained(1));
    assert!(c.atlas_generation_retained(2));
    assert_eq!(c.tick(t(500)), Tick::Idle);
}

#[test]
fn pause_freezes_or_completes_by_policy() {
    let mut c = TransitionController::new(cfg()).unwrap();
    show(&mut c, scene(1, 100, 0), 0);
    let k = c.begin_apply();
    c.candidate_ready(k, scene(2, 100, 0)).unwrap();
    let _ = c.tick(t(0));
    c.pause(t(100));
    match c.tick(t(10_000)) {
        Tick::Running(r) => assert_eq!(r.elapsed_ms, 100),
        other => panic!("{other:?}"),
    }
    c.resume(t(10_000));
    match c.tick(t(10_100)) {
        Tick::Running(r) => assert_eq!(r.elapsed_ms, 200),
        other => panic!("{other:?}"),
    }
    let mut cc = cfg();
    cc.pause = PausePolicy::Complete;
    let mut c = TransitionController::new(cc).unwrap();
    show(&mut c, scene(1, 100, 0), 0);
    let k = c.begin_apply();
    c.candidate_ready(k, scene(2, 100, 0)).unwrap();
    assert_eq!(c.pause(t(10)).len(), 1);
    assert_eq!(c.tick(t(11)), Tick::Idle);
}

#[test]
fn mid_transition_policies_stay_within_two_states() {
    for policy in [
        MidTransitionPolicy::Snapshot,
        MidTransitionPolicy::Finish,
        MidTransitionPolicy::Cut,
    ] {
        let mut cc = cfg();
        cc.mid_transition = policy;
        let mut c = TransitionController::new(cc).unwrap();
        show(&mut c, scene(1, 100, 1), 0);
        let k = c.begin_apply();
        c.candidate_ready(k, scene(2, 100, 1)).unwrap();
        let k = c.begin_apply();
        let adm = c.candidate_ready(k, scene(3, 100, 1)).unwrap();
        assert!(c.active_states() <= 2, "{policy:?}");
        assert_eq!(c.displayed().unwrap().id, SceneId(3));
        match policy {
            MidTransitionPolicy::Cut => assert_eq!(adm.mode, Mode::Cut),
            _ => assert_eq!(adm.mode, Mode::Change),
        }
        if policy == MidTransitionPolicy::Snapshot {
            // Scenes 1 and 2 are replaced by one decoder-free snapshot.
            assert_eq!(c.counters().decoders, 1);
        }
    }
}

#[test]
fn rapid_hundred_applies_with_cancellation_return_to_baseline() {
    let mut cc = cfg();
    cc.overlap_budget_bytes = 10_000;
    let mut c = TransitionController::new(cc).unwrap();
    show(&mut c, scene(1, 100, 1), 0);
    let baseline = c.counters();
    let mut now = 0;
    let mut stale = 0;
    for i in 0..100u64 {
        let first = c.begin_apply();
        if i % 3 == 0 {
            // Cancel during preparation: a newer request supersedes the first.
            let second = c.begin_apply();
            let rej = c
                .candidate_ready(first, scene(1000 + i, 100, 1))
                .unwrap_err();
            assert_eq!(rej.error, TransitionError::Stale);
            stale += 1;
            c.candidate_ready(second, scene(2 + i, 100, 1)).unwrap();
            c.candidate_presented(second).unwrap();
        } else {
            c.candidate_ready(first, scene(2 + i, 100, 1)).unwrap();
        }
        now += 50;
        let _ = c.tick(t(now));
        assert!(c.active_states() <= MAX_ACTIVE_STATES);
    }
    assert_eq!(stale, 34);
    assert!(c.peak_active_states() <= 2);
    assert!(c.peak().scenes <= 2);
    let _ = c.tick(t(now + 10_000));
    assert_eq!(c.counters().scenes, baseline.scenes);
    assert_eq!(c.counters().decoders, baseline.decoders);
    assert_eq!(c.counters().bytes, baseline.bytes);
}

#[test]
fn zero_duration_and_reduced_motion() {
    let mut cc = cfg();
    cc.duration_ms = 0;
    let mut c = TransitionController::new(cc).unwrap();
    show(&mut c, scene(1, 100, 1), 0);
    let k = c.begin_apply();
    let adm = c.candidate_ready(k, scene(2, 100, 1)).unwrap();
    assert_eq!((adm.mode, adm.duration_ms), (Mode::Cut, 0));
    assert_eq!(c.counters().scenes, 1);

    let mut cc = cfg();
    cc.duration_ms = 5000;
    cc.reduced_motion = true;
    let mut c = TransitionController::new(cc).unwrap();
    show(&mut c, scene(1, 100, 0), 0);
    let k = c.begin_apply();
    assert_eq!(
        c.candidate_ready(k, scene(2, 100, 0)).unwrap().duration_ms,
        150
    );

    // Toggle mid-transition: remainder becomes a short opacity change.
    let mut cc = cfg();
    cc.duration_ms = 5000;
    let mut c = TransitionController::new(cc).unwrap();
    show(&mut c, scene(1, 100, 0), 0);
    let k = c.begin_apply();
    c.candidate_ready(k, scene(2, 100, 0)).unwrap();
    let _ = c.tick(t(1000));
    c.set_reduced_motion(true, t(1000));
    match c.tick(t(1100)) {
        Tick::Running(r) => assert!(r.reduced && r.duration_ms == 150 && r.elapsed_ms == 100),
        other => panic!("{other:?}"),
    }
    assert!(matches!(c.tick(t(1200)), Tick::Finished(_)));
    assert_eq!(
        TransitionController::new(TransitionConfig {
            duration_ms: 5001,
            ..cfg()
        })
        .unwrap_err(),
        TransitionError::DurationOutOfRange
    );
}

#[test]
fn exit_follows_health_pause_and_safety_policy() {
    // Healthy: animates and reveals the OS desktop, not black.
    let mut c = TransitionController::new(cfg()).unwrap();
    show(&mut c, scene(1, 100, 1), 0);
    let out = c.request_exit(HostHealth::Healthy, None, t(0));
    assert!(out.animated && out.reveals_os_desktop);
    assert!(matches!(c.tick(t(400)), Tick::Finished(_)));
    assert_eq!(c.counters().scenes, 0);

    for health in [
        HostHealth::ShuttingDown,
        HostHealth::Locked,
        HostHealth::SurfaceBroken,
    ] {
        let mut c = TransitionController::new(cfg()).unwrap();
        show(&mut c, scene(1, 100, 1), 0);
        let out = c.request_exit(health, None, t(0));
        assert!(!out.animated, "{health:?}");
        assert_eq!(out.released.len(), 1);
        assert_eq!(c.counters().scenes, 0);
    }

    // Exit while paused releases immediately rather than waiting on a frozen clock.
    let mut c = TransitionController::new(cfg()).unwrap();
    show(&mut c, scene(1, 100, 1), 0);
    c.pause(t(0));
    assert!(!c.request_exit(HostHealth::Healthy, None, t(1)).animated);
    assert_eq!(c.counters().scenes, 0);

    // A static fallback is kept; the OS desktop is not revealed.
    let mut c = TransitionController::new(cfg()).unwrap();
    show(&mut c, scene(1, 100, 1), 0);
    let out = c.request_exit(HostHealth::Healthy, Some(scene(9, 10, 0)), t(0));
    assert!(out.animated && !out.reveals_os_desktop);

    // Lock/suspend finishes a running transition at once and skips animation until it ends.
    let mut c = TransitionController::new(cfg()).unwrap();
    show(&mut c, scene(1, 100, 1), 0);
    let k = c.begin_apply();
    c.candidate_ready(k, scene(2, 100, 1)).unwrap();
    assert_eq!(c.enter_safety(t(10)).len(), 1);
    let k = c.begin_apply();
    assert_eq!(
        c.candidate_ready(k, scene(3, 100, 1)).unwrap().mode,
        Mode::Cut
    );
    c.leave_safety();

    // Shutdown never animates or waits.
    assert_eq!(c.shutdown().len(), 1);
    assert_eq!(c.counters(), Counters::default());
}
