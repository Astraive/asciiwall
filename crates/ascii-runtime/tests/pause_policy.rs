use std::num::NonZeroU64;

use ascii_runtime::{
    AssignmentController, AssignmentSnapshot, AssignmentState, Blocker, Blockers, PauseAction,
    PausePolicyError, PlaybackPositionPolicy, ReasonCode, ResumeClock, StopKind,
    SurfaceDisposition, SuspendPolicy, SuspendResourcePolicy, TransitionPolicy, pause_action,
};

const PAUSE_REASONS: [Blocker; 9] = [
    Blocker::UserPause,
    Blocker::SessionLocked,
    Blocker::DisplayOff,
    Blocker::FullscreenPolicy,
    Blocker::LowBattery,
    Blocker::BatterySaver,
    Blocker::ThermalPolicy,
    Blocker::HostUnavailable,
    Blocker::ExportContention,
];

fn blockers(reasons: &[Blocker]) -> Blockers {
    let mut blockers = Blockers::default();
    for reason in reasons {
        blockers.insert(*reason);
    }
    blockers
}

fn snapshot(
    state: AssignmentState,
    blockers: Blockers,
    reason: Option<ReasonCode>,
) -> AssignmentSnapshot {
    let mut snapshot = AssignmentController::<()>::new().snapshot();
    snapshot.state = state;
    snapshot.blockers = blockers;
    snapshot.reason = reason;
    snapshot
}

fn suspend_policy() -> SuspendPolicy {
    SuspendPolicy {
        resources: SuspendResourcePolicy::ReleaseExpensive,
        surface: SurfaceDisposition::Release,
    }
}

#[test]
fn clearing_user_pause_preserves_each_other_reason() {
    let mut reasons = blockers(&PAUSE_REASONS);
    reasons.remove(Blocker::UserPause);

    assert!(!reasons.contains(Blocker::UserPause));
    for reason in PAUSE_REASONS
        .into_iter()
        .filter(|reason| *reason != Blocker::UserPause)
    {
        assert!(
            reasons.contains(reason),
            "clearing user pause also cleared {reason:?}"
        );
    }
    assert!(!reasons.is_empty());
}

#[test]
fn stop_action_has_priority_over_any_remaining_pause_reason() {
    let stop_snapshot = snapshot(
        AssignmentState::Stopping,
        blockers(&PAUSE_REASONS),
        Some(ReasonCode::UserStop),
    );

    assert_eq!(
        pause_action(stop_snapshot, suspend_policy()),
        Ok(PauseAction::Stop {
            kind: StopKind::User
        }),
    );
    assert_eq!(
        pause_action(
            snapshot(
                AssignmentState::Stopping,
                Blockers::default(),
                Some(ReasonCode::UserPause)
            ),
            suspend_policy(),
        ),
        Err(PausePolicyError::MissingStopKind),
    );
}

#[test]
fn lock_and_display_off_suspend_without_cosmetic_transition() {
    for (reason, blocker) in [
        (ReasonCode::SessionLocked, Blocker::SessionLocked),
        (ReasonCode::DisplayOff, Blocker::DisplayOff),
    ] {
        let snapshot = snapshot(
            AssignmentState::Suspended,
            blockers(&[blocker]),
            Some(reason),
        );
        assert_eq!(
            pause_action(snapshot, suspend_policy()),
            Ok(PauseAction::Suspend {
                resources: SuspendResourcePolicy::ReleaseExpensive,
                surface: SurfaceDisposition::Release,
                transition: TransitionPolicy::Bypass,
            }),
        );
    }
}

#[test]
fn user_pause_freezes_frame_but_suspend_applies_resource_policy() {
    let paused = snapshot(
        AssignmentState::Paused,
        blockers(&[Blocker::UserPause]),
        Some(ReasonCode::UserPause),
    );
    assert_eq!(
        pause_action(paused, suspend_policy()),
        Ok(PauseAction::FreezeSimulation),
    );

    let suspended = snapshot(
        AssignmentState::Suspended,
        blockers(&[Blocker::HostUnavailable]),
        Some(ReasonCode::HostUnavailable),
    );
    assert_eq!(
        pause_action(
            suspended,
            SuspendPolicy {
                resources: SuspendResourcePolicy::ReleaseExpensive,
                surface: SurfaceDisposition::Retain,
            }
        ),
        Ok(PauseAction::Suspend {
            resources: SuspendResourcePolicy::ReleaseExpensive,
            surface: SurfaceDisposition::Retain,
            transition: TransitionPolicy::Bypass,
        }),
    );

    let throttled = snapshot(
        AssignmentState::Throttled,
        blockers(&[Blocker::BatterySaver]),
        Some(ReasonCode::BatterySaver),
    );
    assert_eq!(
        pause_action(throttled, suspend_policy()),
        Ok(PauseAction::ThrottleRender),
    );
}

#[derive(Clone, Copy)]
struct FakeClock {
    now_ns: u64,
}

impl FakeClock {
    fn advance(&mut self, delta_ns: u64) {
        self.now_ns += delta_ns;
    }
}

#[derive(Clone, Copy)]
struct FakeEvents {
    latest_sequence: u64,
}

impl FakeEvents {
    fn emit(&mut self) -> u64 {
        self.latest_sequence += 1;
        self.latest_sequence
    }
}

#[test]
fn resume_resets_baseline_drops_stale_events_and_clamps_catch_up() {
    let mut fake_clock = FakeClock { now_ns: 100 };
    let mut fake_events = FakeEvents { latest_sequence: 7 };
    let mut clock = ResumeClock::new(
        fake_clock.now_ns,
        fake_events.latest_sequence,
        NonZeroU64::new(25).unwrap(),
    );

    fake_clock.advance(10);
    assert_eq!(clock.tick_delta_ns(fake_clock.now_ns), 10);

    fake_clock.advance(86_400_000_000_000);
    let plan = clock.resume_after_reprobe(
        fake_clock.now_ns,
        fake_events.latest_sequence,
        PlaybackPositionPolicy::RealignToClock,
    );
    assert_eq!(plan.monotonic_baseline_ns, fake_clock.now_ns);
    assert_eq!(plan.discard_external_events_through, 7);
    assert_eq!(plan.position, PlaybackPositionPolicy::RealignToClock);
    assert_eq!(clock.tick_delta_ns(fake_clock.now_ns), 0);

    assert!(!clock.accept_external_event(6));
    assert!(!clock.accept_external_event(7));
    let fresh_event = fake_events.emit();
    assert!(clock.accept_external_event(fresh_event));
    assert!(!clock.accept_external_event(fresh_event));

    fake_clock.advance(1_000);
    assert_eq!(clock.tick_delta_ns(fake_clock.now_ns), 25);
    fake_clock.advance(10);
    assert_eq!(clock.tick_delta_ns(fake_clock.now_ns), 10);
}

#[test]
fn resume_preserves_restore_or_realign_source_policy() {
    let mut clock = ResumeClock::new(10, 0, NonZeroU64::new(1).unwrap());
    let restore = clock.resume_after_reprobe(20, 5, PlaybackPositionPolicy::RestoreSavedPosition);
    assert_eq!(
        restore.position,
        PlaybackPositionPolicy::RestoreSavedPosition
    );

    let realign = clock.resume_after_reprobe(30, 8, PlaybackPositionPolicy::RealignToClock);
    assert_eq!(realign.position, PlaybackPositionPolicy::RealignToClock);
    assert_eq!(realign.monotonic_baseline_ns, 30);
    assert_eq!(realign.discard_external_events_through, 8);
}

#[test]
fn resumed_watermark_never_reaccepts_previously_seen_events() {
    let mut clock = ResumeClock::new(100, 10, NonZeroU64::new(100).unwrap());
    assert!(clock.accept_external_event(20));
    let plan = clock.resume_after_reprobe(200, 15, PlaybackPositionPolicy::RestoreSavedPosition);
    assert_eq!(plan.discard_external_events_through, 20);
    assert!(!clock.accept_external_event(16));
    assert!(!clock.accept_external_event(20));
    assert!(clock.accept_external_event(21));
}

#[test]
fn regressing_tick_does_not_count_elapsed_time_twice() {
    let mut clock = ResumeClock::new(100, 0, NonZeroU64::new(100).unwrap());
    assert_eq!(clock.tick_delta_ns(110), 10);
    assert_eq!(clock.tick_delta_ns(105), 0);
    assert_eq!(clock.tick_delta_ns(110), 0);
    assert_eq!(clock.tick_delta_ns(115), 5);
}

#[test]
fn regressing_resume_does_not_replay_previously_accounted_time() {
    let mut clock = ResumeClock::new(100, 0, NonZeroU64::new(100).unwrap());
    assert_eq!(clock.tick_delta_ns(120), 20);
    let plan = clock.resume_after_reprobe(110, 0, PlaybackPositionPolicy::RealignToClock);
    assert_eq!(plan.monotonic_baseline_ns, 120);
    assert_eq!(clock.tick_delta_ns(120), 0);
    assert_eq!(clock.tick_delta_ns(125), 5);
}

#[test]
fn non_pause_lifecycle_states_are_not_misreported_as_running() {
    let snapshot = snapshot(AssignmentState::Preparing, Blockers::default(), None);
    assert_eq!(
        pause_action(snapshot, suspend_policy()),
        Err(PausePolicyError::LifecycleStateNotControllable),
    );
}

/// PWR-001: explainable pause-reason arbitration over independent, scoped reasons.
mod arbitration {
    use ascii_core::{AssignmentId, CancellationToken, MonitorId};
    use ascii_runtime::{
        ApplyInput, ArbiterError, AssignmentController, AssignmentHost, AssignmentState,
        CompletionOutcome, EffectiveMode, ObserverDirective, PauseAction, PauseArbiter,
        PauseDecision, PauseReason, PolicyResponse, PowerResponses, PriorityTier, ReasonCode,
        ReasonOrigin, ReasonScope, SessionLifecycle, SessionSignal, SignalOutcome,
        SurfaceDisposition, SuspendPolicy, SuspendResourcePolicy, SwitchFailure, SwitchResolution,
        SwitchTransition, TransitionPolicy, pause_action,
    };

    const RESPONSE_SETS: [PowerResponses; 3] = [
        PowerResponses::new(
            PolicyResponse::Throttle,
            PolicyResponse::Throttle,
            PolicyResponse::Throttle,
        ),
        PowerResponses::new(
            PolicyResponse::Static,
            PolicyResponse::Static,
            PolicyResponse::Static,
        ),
        PowerResponses::new(
            PolicyResponse::Static,
            PolicyResponse::Pause,
            PolicyResponse::Throttle,
        ),
    ];

    fn monitor(byte: u8) -> MonitorId {
        MonitorId::new([byte; 16]).expect("nonzero monitor id")
    }

    /// Independent reference precedence table (lower rank wins the explanation).
    fn expected_rank(reason: PauseReason) -> u8 {
        match reason {
            PauseReason::HostFault | PauseReason::InvalidHost => 0,
            PauseReason::SessionLocked | PauseReason::SystemSuspend | PauseReason::DisplaySleep => {
                1
            }
            PauseReason::UserPause => 2,
            PauseReason::ApplicationRule => 3,
            PauseReason::PowerSaver | PauseReason::Battery | PauseReason::Thermal => 4,
            PauseReason::Fullscreen | PauseReason::Coverage => 5,
        }
    }

    /// Independent reference of the mode each reason requests on its own.
    fn expected_mode(reason: PauseReason, responses: PowerResponses) -> EffectiveMode {
        let policy = |response| match response {
            PolicyResponse::Throttle => EffectiveMode::Throttled,
            PolicyResponse::Static => EffectiveMode::Static,
            PolicyResponse::Pause => EffectiveMode::Paused,
        };
        match expected_rank(reason) {
            0 | 1 => EffectiveMode::Suspended,
            2 | 3 | 5 => EffectiveMode::Paused,
            _ => match reason {
                PauseReason::Battery => policy(responses.battery),
                PauseReason::Thermal => policy(responses.thermal),
                _ => policy(responses.power_saver),
            },
        }
    }

    /// Natural scope for a reason on `output`: session-wide facts are global, heuristics are
    /// per-output, everything else is exercised per-output.
    fn natural_scope(reason: PauseReason, output: MonitorId) -> ReasonScope {
        if reason.allows(ReasonScope::Output(output)) {
            ReasonScope::Output(output)
        } else {
            ReasonScope::Global
        }
    }

    fn assert_matches_table(
        decision: &PauseDecision,
        active: &[PauseReason],
        responses: PowerResponses,
    ) {
        let primary = active.iter().copied().min_by_key(|r| expected_rank(*r));
        let mode = active
            .iter()
            .map(|r| expected_mode(*r, responses))
            .max()
            .unwrap_or(EffectiveMode::Playing);
        assert_eq!(decision.mode, mode, "mode for {active:?}");
        assert_eq!(
            decision.reason.map(|detail| expected_rank(detail.reason)),
            primary.map(expected_rank),
            "primary tier for {active:?}"
        );
        assert_eq!(decision.active.len(), active.len(), "active for {active:?}");
        for reason in active {
            assert!(decision.active.contains(*reason), "{reason:?} retained");
        }
        if let Some(mode_reason) = decision.mode_reason {
            assert_eq!(mode_reason.requested_mode, decision.mode);
        }
        let hard = primary.is_some_and(|r| expected_rank(r) <= 1);
        assert_eq!(
            decision.observers,
            if hard {
                ObserverDirective::StopAndClear
            } else {
                ObserverDirective::Allowed
            }
        );
        assert_eq!(
            decision.transition,
            if hard {
                TransitionPolicy::Bypass
            } else {
                TransitionPolicy::AllowConfigured
            }
        );
    }

    /// Every ordered pair of distinct reasons, in every add/remove interleaving, matches the
    /// reference precedence table after each step; removing one never clears the other.
    #[test]
    fn every_reason_pair_clears_independently_in_every_order() {
        let output = monitor(1);
        // Each schedule is a sequence of (which, present) over reasons [a, b].
        let schedules: [[(usize, bool); 4]; 6] = [
            [(0, true), (1, true), (0, false), (1, false)],
            [(0, true), (1, true), (1, false), (0, false)],
            [(1, true), (0, true), (0, false), (1, false)],
            [(1, true), (0, true), (1, false), (0, false)],
            [(0, true), (0, false), (1, true), (1, false)],
            [(1, true), (1, false), (0, true), (0, false)],
        ];
        for responses in RESPONSE_SETS {
            for a in PauseReason::ALL {
                for b in PauseReason::ALL {
                    if a == b {
                        continue;
                    }
                    for schedule in schedules {
                        let mut arbiter = PauseArbiter::new(responses, 4);
                        let pair = [a, b];
                        let mut present = [false, false];
                        for (sequence, (which, on)) in schedule.into_iter().enumerate() {
                            let reason = pair[which];
                            let outcome = arbiter
                                .update(reason, natural_scope(reason, output), on, sequence as u64)
                                .expect("allowed scope");
                            assert!(matches!(outcome, SignalOutcome::Applied { .. }));
                            present[which] = on;
                            let active: Vec<_> = pair
                                .iter()
                                .zip(present)
                                .filter_map(|(reason, on)| on.then_some(*reason))
                                .collect();
                            assert_matches_table(
                                &arbiter.decision(Some(output)),
                                &active,
                                responses,
                            );
                        }
                        assert!(arbiter.decision(Some(output)).is_playing());
                    }
                }
            }
        }
    }

    /// Lock + user + fullscreen + battery: every non-empty subset, released in every order.
    #[test]
    fn lock_user_fullscreen_battery_combinations_never_resume_early() {
        let output = monitor(2);
        let reasons = [
            PauseReason::SessionLocked,
            PauseReason::UserPause,
            PauseReason::Fullscreen,
            PauseReason::Battery,
        ];
        for responses in RESPONSE_SETS {
            for mask in 1_u8..16 {
                let subset: Vec<_> = reasons
                    .iter()
                    .enumerate()
                    .filter_map(|(i, r)| (mask & (1 << i) != 0).then_some(*r))
                    .collect();
                for order in permutations(&subset) {
                    let mut arbiter = PauseArbiter::new(responses, 2);
                    let mut sequence = 0_u64;
                    for reason in &subset {
                        arbiter
                            .acquire(*reason, natural_scope(*reason, output), sequence)
                            .unwrap();
                        sequence += 1;
                    }
                    let mut remaining = subset.clone();
                    assert_matches_table(&arbiter.decision(Some(output)), &remaining, responses);
                    for reason in order {
                        arbiter
                            .release(reason, natural_scope(reason, output), sequence)
                            .unwrap();
                        sequence += 1;
                        remaining.retain(|r| *r != reason);
                        let decision = arbiter.decision(Some(output));
                        assert_matches_table(&decision, &remaining, responses);
                        if remaining.contains(&PauseReason::UserPause)
                            && !remaining.contains(&PauseReason::SessionLocked)
                        {
                            assert_eq!(
                                decision.reason.map(|d| d.reason),
                                Some(PauseReason::UserPause),
                                "removing fullscreen/battery never resumes manual pause"
                            );
                            assert!(decision.mode >= EffectiveMode::Paused);
                        }
                    }
                    assert!(arbiter.decision(Some(output)).is_playing());
                }
            }
        }
    }

    fn permutations(items: &[PauseReason]) -> Vec<Vec<PauseReason>> {
        if items.len() <= 1 {
            return vec![items.to_vec()];
        }
        let mut result = Vec::new();
        for (index, item) in items.iter().enumerate() {
            let mut rest = items.to_vec();
            rest.remove(index);
            for mut tail in permutations(&rest) {
                tail.insert(0, *item);
                result.push(tail);
            }
        }
        result
    }

    #[test]
    fn removing_fullscreen_never_resumes_manual_pause() {
        let output = monitor(3);
        let mut arbiter = PauseArbiter::new(RESPONSE_SETS[0], 1);
        arbiter
            .acquire(PauseReason::UserPause, ReasonScope::Global, 0)
            .unwrap();
        arbiter
            .acquire(PauseReason::Fullscreen, ReasonScope::Output(output), 0)
            .unwrap();
        arbiter
            .release(PauseReason::Fullscreen, ReasonScope::Output(output), 1)
            .unwrap();
        let decision = arbiter.decision(Some(output));
        assert_eq!(decision.mode, EffectiveMode::Paused);
        assert_eq!(decision.reason.unwrap().reason, PauseReason::UserPause);
        assert_eq!(decision.reason.unwrap().origin, ReasonOrigin::User);
        assert_eq!(decision.reason.unwrap().scope, ReasonScope::Global);
    }

    #[test]
    fn stale_duplicate_and_out_of_order_signals_are_ignored() {
        let output = monitor(4);
        let scope = ReasonScope::Output(output);
        let mut arbiter = PauseArbiter::new(RESPONSE_SETS[0], 1);
        assert_eq!(
            arbiter.acquire(PauseReason::Fullscreen, scope, 5),
            Ok(SignalOutcome::Applied { scope })
        );
        // Duplicated delivery of the same notification.
        assert_eq!(
            arbiter.acquire(PauseReason::Fullscreen, scope, 5),
            Ok(SignalOutcome::Stale)
        );
        // A delayed, older "fullscreen ended" cannot clear the newer acquisition.
        assert_eq!(
            arbiter.release(PauseReason::Fullscreen, scope, 3),
            Ok(SignalOutcome::Stale)
        );
        assert!(
            arbiter
                .active_reasons(Some(output))
                .contains(PauseReason::Fullscreen)
        );
        // A newer repeat of the current state changes nothing.
        assert_eq!(
            arbiter.acquire(PauseReason::Fullscreen, scope, 6),
            Ok(SignalOutcome::Unchanged)
        );
        // Releasing a reason that was never acquired leaves the others alone.
        arbiter
            .acquire(PauseReason::UserPause, ReasonScope::Global, 0)
            .unwrap();
        assert_eq!(
            arbiter.release(PauseReason::Coverage, scope, 0),
            Ok(SignalOutcome::Unchanged)
        );
        assert_eq!(arbiter.active_reasons(Some(output)).len(), 2);
    }

    #[test]
    fn one_output_returning_cannot_resume_another() {
        let (left, right) = (monitor(5), monitor(6));
        let mut arbiter = PauseArbiter::new(RESPONSE_SETS[0], 2);
        for output in [left, right] {
            arbiter
                .acquire(PauseReason::Fullscreen, ReasonScope::Output(output), 0)
                .unwrap();
        }
        arbiter
            .acquire(PauseReason::DisplaySleep, ReasonScope::Output(right), 0)
            .unwrap();
        arbiter
            .release(PauseReason::Fullscreen, ReasonScope::Output(left), 1)
            .unwrap();
        assert!(arbiter.decision(Some(left)).is_playing());
        let right_decision = arbiter.decision(Some(right));
        assert_eq!(right_decision.mode, EffectiveMode::Suspended);
        assert!(right_decision.active.contains(PauseReason::Fullscreen));

        // The left output disappearing (or returning) does not touch the right output.
        assert!(arbiter.forget_output(left));
        assert!(!arbiter.forget_output(left));
        assert_eq!(arbiter.decision(Some(right)), right_decision);
        assert!(arbiter.decision(None).is_playing());
    }

    #[test]
    fn safety_and_user_constraints_override_rule_power_and_visibility() {
        let output = monitor(7);
        for responses in RESPONSE_SETS {
            let mut arbiter = PauseArbiter::new(responses, 1);
            for (sequence, reason) in [
                PauseReason::Coverage,
                PauseReason::Battery,
                PauseReason::ApplicationRule,
            ]
            .into_iter()
            .enumerate()
            {
                arbiter
                    .acquire(reason, natural_scope(reason, output), sequence as u64)
                    .unwrap();
            }
            let decision = arbiter.decision(Some(output));
            assert_eq!(
                decision.reason.unwrap().reason,
                PauseReason::ApplicationRule
            );
            assert_eq!(decision.reason.unwrap().origin, ReasonOrigin::UserRule);

            arbiter
                .acquire(PauseReason::UserPause, ReasonScope::Global, 0)
                .unwrap();
            let decision = arbiter.decision(Some(output));
            assert_eq!(decision.reason.unwrap().tier, PriorityTier::User);
            assert_eq!(decision.mode, EffectiveMode::Paused);

            arbiter
                .acquire(PauseReason::HostFault, ReasonScope::Output(output), 0)
                .unwrap();
            let decision = arbiter.decision(Some(output));
            assert_eq!(decision.reason.unwrap().reason, PauseReason::HostFault);
            assert_eq!(decision.reason.unwrap().code, ReasonCode::HostUnavailable);
            assert_eq!(decision.mode, EffectiveMode::Suspended);
            assert_eq!(decision.observers, ObserverDirective::StopAndClear);
            assert_eq!(decision.transition, TransitionPolicy::Bypass);
            // Determinism: repeated evaluation and a clone produce identical decisions.
            assert_eq!(arbiter.clone().decision(Some(output)), decision);
        }
    }

    #[test]
    fn power_policy_may_choose_static_while_higher_reasons_keep_priority() {
        let responses = PowerResponses::new(
            PolicyResponse::Throttle,
            PolicyResponse::Static,
            PolicyResponse::Throttle,
        );
        let mut arbiter = PauseArbiter::new(responses, 1);
        arbiter
            .acquire(PauseReason::Battery, ReasonScope::Global, 0)
            .unwrap();
        let decision = arbiter.decision(None);
        assert_eq!(decision.mode, EffectiveMode::Static);
        assert_eq!(decision.requested_power, Some(PolicyResponse::Static));
        assert_eq!(decision.reason.unwrap().code, ReasonCode::PowerPolicyPause);

        // Requested (static) versus effective (suspended) remains visible under lock.
        arbiter
            .acquire(PauseReason::SessionLocked, ReasonScope::Global, 0)
            .unwrap();
        let decision = arbiter.decision(None);
        assert_eq!(decision.mode, EffectiveMode::Suspended);
        assert_eq!(decision.requested_power, Some(PolicyResponse::Static));
        assert_eq!(decision.reason.unwrap().reason, PauseReason::SessionLocked);

        // Changing settings re-arbitrates without touching active reasons.
        arbiter.set_responses(RESPONSE_SETS[0]);
        arbiter
            .release(PauseReason::SessionLocked, ReasonScope::Global, 1)
            .unwrap();
        let decision = arbiter.decision(None);
        assert_eq!(decision.mode, EffectiveMode::Throttled);
        assert_eq!(decision.reason.unwrap().code, ReasonCode::LowBattery);
    }

    #[test]
    fn global_application_rule_is_distinct_from_per_output_heuristics() {
        let output = monitor(8);
        let mut arbiter = PauseArbiter::new(RESPONSE_SETS[0], 1);
        for reason in [PauseReason::Fullscreen, PauseReason::Coverage] {
            assert_eq!(
                arbiter.acquire(reason, ReasonScope::Global, 0),
                Err(ArbiterError::ScopeNotAllowed { reason })
            );
        }
        for reason in [
            PauseReason::SessionLocked,
            PauseReason::SystemSuspend,
            PauseReason::Battery,
        ] {
            assert_eq!(
                arbiter.acquire(reason, ReasonScope::Output(output), 0),
                Err(ArbiterError::ScopeNotAllowed { reason })
            );
        }
        arbiter
            .acquire(PauseReason::ApplicationRule, ReasonScope::Global, 0)
            .unwrap();
        arbiter
            .acquire(PauseReason::Fullscreen, ReasonScope::Output(output), 0)
            .unwrap();
        // Clearing the per-output heuristic leaves the explicit global rule in force.
        arbiter
            .release(PauseReason::Fullscreen, ReasonScope::Output(output), 1)
            .unwrap();
        let decision = arbiter.decision(Some(output));
        assert_eq!(
            decision.reason.unwrap().reason,
            PauseReason::ApplicationRule
        );
        assert_eq!(decision.reason.unwrap().code, ReasonCode::ApplicationRule);
        assert_eq!(decision.mode, EffectiveMode::Paused);
    }

    #[test]
    fn output_capacity_is_bounded_without_affecting_tracked_outputs() {
        let mut arbiter = PauseArbiter::new(RESPONSE_SETS[0], 1);
        arbiter
            .acquire(PauseReason::Coverage, ReasonScope::Output(monitor(9)), 0)
            .unwrap();
        assert_eq!(
            arbiter.acquire(PauseReason::Coverage, ReasonScope::Output(monitor(10)), 0),
            Err(ArbiterError::OutputCapacity)
        );
        assert_eq!(arbiter.outputs().count(), 1);
        assert!(!arbiter.decision(Some(monitor(9))).is_playing());
    }

    #[test]
    fn session_resume_keeps_suspend_until_reprobe() {
        let mut arbiter = PauseArbiter::new(RESPONSE_SETS[0], 1);
        let mut session = SessionLifecycle::new();
        session.apply(SessionSignal::Locked, &mut arbiter).unwrap();
        session
            .apply(SessionSignal::Suspending, &mut arbiter)
            .unwrap();
        // A reprobe that does not answer a wake cannot clear suspend.
        let early = session
            .apply(SessionSignal::ReprobeCompleted, &mut arbiter)
            .unwrap();
        assert_eq!(early.outcome, None);
        let resumed = session.apply(SessionSignal::Resumed, &mut arbiter).unwrap();
        assert!(resumed.reprobe_required);
        assert!(session.awaiting_reprobe());
        assert!(
            arbiter
                .active_reasons(None)
                .contains(PauseReason::SystemSuspend)
        );
        session
            .apply(SessionSignal::Unlocked, &mut arbiter)
            .unwrap();
        let decision = arbiter.decision(None);
        assert_eq!(decision.mode, EffectiveMode::Suspended);
        assert_eq!(decision.reason.unwrap().code, ReasonCode::SystemSuspend);
        session
            .apply(SessionSignal::ReprobeCompleted, &mut arbiter)
            .unwrap();
        assert!(arbiter.decision(None).is_playing());
        // Duplicated lock notifications are idempotent and a single unlock clears them.
        session.apply(SessionSignal::Locked, &mut arbiter).unwrap();
        let repeat = session.apply(SessionSignal::Locked, &mut arbiter).unwrap();
        assert_eq!(repeat.outcome, Some(SignalOutcome::Unchanged));
        session
            .apply(SessionSignal::Unlocked, &mut arbiter)
            .unwrap();
        assert!(arbiter.decision(None).is_playing());
    }

    /// Status values hold only enum codes, opaque monitor ids and counters: they are `Copy`, so
    /// they cannot carry window titles, process names, paths or other private window content.
    #[test]
    fn status_api_is_plain_data_without_private_window_content() {
        fn assert_plain<T: Copy + Send + Sync + 'static>() {}
        assert_plain::<PauseDecision>();
        let output = monitor(11);
        let mut arbiter = PauseArbiter::new(RESPONSE_SETS[1], 1);
        arbiter
            .acquire(PauseReason::Fullscreen, ReasonScope::Output(output), 0)
            .unwrap();
        arbiter
            .acquire(PauseReason::Battery, ReasonScope::Global, 0)
            .unwrap();
        let statuses: Vec<_> = arbiter.statuses().collect();
        assert_eq!(statuses.len(), 2);
        assert_eq!(statuses[0].output, None);
        assert_eq!(statuses[0].mode, EffectiveMode::Static);
        assert_eq!(statuses[1].output, Some(output));
        assert_eq!(statuses[1].mode, EffectiveMode::Paused);
        // Primary explanation is the higher-priority power reason; the mode comes from the
        // more restrictive fullscreen pause, and both contribute.
        assert_eq!(statuses[1].reason.unwrap().reason, PauseReason::Battery);
        assert_eq!(
            statuses[1].mode_reason.unwrap().reason,
            PauseReason::Fullscreen
        );
        let contributing: Vec<_> = statuses[1].active.iter().collect();
        assert_eq!(
            contributing,
            [PauseReason::Battery, PauseReason::Fullscreen]
        );
    }

    // ---- Integration: policy consumers (assignment controllers) across two outputs ----

    struct Host;

    impl AssignmentHost for Host {
        type Input = u8;
        type Prepared = u8;
        type Attached = u8;
        type Active = u8;

        fn validate(&mut self, _input: &u8) -> Result<(), ReasonCode> {
            Ok(())
        }

        fn prepare(&mut self, input: u8, _cancel: &CancellationToken) -> Result<u8, ReasonCode> {
            Ok(input)
        }

        fn attach_hidden(&mut self, prepared: u8) -> Result<u8, SwitchFailure> {
            Ok(prepared)
        }

        fn switch(
            &mut self,
            _previous: Option<&u8>,
            attached: u8,
            _transition: SwitchTransition,
        ) -> Result<u8, SwitchFailure> {
            Ok(attached)
        }

        fn reconcile_switch(&mut self, _previous: Option<&u8>) -> SwitchResolution<u8> {
            SwitchResolution::Indeterminate
        }
    }

    fn running_controller(id: u8) -> AssignmentController<u8> {
        let mut host = Host;
        let mut controller = AssignmentController::new();
        let job = controller
            .request(
                ApplyInput {
                    assignment: AssignmentId::new([id; 16]).unwrap(),
                    transition: SwitchTransition::UserRequested,
                    payload: id,
                },
                &mut host,
            )
            .unwrap();
        let completion = job.try_execute(&mut host).expect("dispatchable");
        assert_eq!(
            controller.complete_preparation(completion, &mut host),
            CompletionOutcome::Committed
        );
        assert_eq!(controller.snapshot().state, AssignmentState::Running);
        controller
    }

    fn suspend_policy() -> SuspendPolicy {
        SuspendPolicy {
            resources: SuspendResourcePolicy::ReleaseExpensive,
            surface: SurfaceDisposition::Release,
        }
    }

    #[test]
    fn simultaneous_fault_rule_battery_and_coverage_across_two_outputs() {
        let (left, right) = (monitor(12), monitor(13));
        let mut arbiter = PauseArbiter::new(RESPONSE_SETS[0], 2);
        let mut controllers = [
            (left, running_controller(1)),
            (right, running_controller(2)),
        ];
        let sync = |arbiter: &PauseArbiter,
                    controllers: &mut [(MonitorId, AssignmentController<u8>)]| {
            for (output, controller) in controllers.iter_mut() {
                arbiter.sync_controller(Some(*output), controller);
            }
        };

        // Inject everything at once.
        let mut outcomes = vec![
            arbiter.acquire(PauseReason::ApplicationRule, ReasonScope::Global, 0),
            arbiter.acquire(PauseReason::Battery, ReasonScope::Global, 0),
            arbiter.acquire(PauseReason::Coverage, ReasonScope::Output(left), 0),
            arbiter.acquire(PauseReason::HostFault, ReasonScope::Output(right), 0),
        ];
        assert!(
            outcomes
                .drain(..)
                .all(|o| matches!(o, Ok(SignalOutcome::Applied { .. })))
        );
        sync(&arbiter, &mut controllers);

        let left_status = arbiter.decision(Some(left));
        assert_eq!(
            left_status.reason.unwrap().reason,
            PauseReason::ApplicationRule
        );
        assert_eq!(left_status.mode, EffectiveMode::Paused);
        assert_eq!(controllers[0].1.snapshot().state, AssignmentState::Paused);
        assert_eq!(
            controllers[0].1.snapshot().reason,
            Some(ReasonCode::ApplicationRule)
        );

        // Immediate safety on the faulted output only.
        let right_status = arbiter.decision(Some(right));
        assert_eq!(right_status.reason.unwrap().reason, PauseReason::HostFault);
        assert_eq!(
            right_status.reason.unwrap().scope,
            ReasonScope::Output(right)
        );
        assert_eq!(
            controllers[1].1.snapshot().state,
            AssignmentState::Suspended
        );
        assert_eq!(
            pause_action(controllers[1].1.snapshot(), suspend_policy()),
            Ok(PauseAction::Suspend {
                resources: SuspendResourcePolicy::ReleaseExpensive,
                surface: SurfaceDisposition::Release,
                transition: TransitionPolicy::Bypass,
            })
        );
        // Global status sees only global reasons.
        let global = arbiter.decision(None);
        assert_eq!(global.reason.unwrap().reason, PauseReason::ApplicationRule);
        assert!(!global.active.contains(PauseReason::HostFault));
        assert!(!global.active.contains(PauseReason::Coverage));

        // Fault clears on the right output: it falls back to the explicit rule, not playback.
        arbiter
            .release(PauseReason::HostFault, ReasonScope::Output(right), 1)
            .unwrap();
        sync(&arbiter, &mut controllers);
        assert_eq!(controllers[1].1.snapshot().state, AssignmentState::Paused);
        assert_eq!(
            controllers[1].1.snapshot().reason,
            Some(ReasonCode::ApplicationRule)
        );

        // Rule ends: left stays paused for coverage, right throttles for battery.
        arbiter
            .release(PauseReason::ApplicationRule, ReasonScope::Global, 1)
            .unwrap();
        sync(&arbiter, &mut controllers);
        assert_eq!(controllers[0].1.snapshot().state, AssignmentState::Paused);
        assert_eq!(
            controllers[0].1.snapshot().reason,
            Some(ReasonCode::CoverageOptimization)
        );
        assert_eq!(
            controllers[1].1.snapshot().state,
            AssignmentState::Throttled
        );
        assert_eq!(
            controllers[1].1.snapshot().reason,
            Some(ReasonCode::LowBattery)
        );
        assert_eq!(
            arbiter.decision(Some(left)).mode_reason.unwrap().reason,
            PauseReason::Coverage
        );

        arbiter
            .release(PauseReason::Coverage, ReasonScope::Output(left), 1)
            .unwrap();
        arbiter
            .release(PauseReason::Battery, ReasonScope::Global, 1)
            .unwrap();
        sync(&arbiter, &mut controllers);
        for (output, controller) in &controllers {
            assert!(arbiter.decision(Some(*output)).is_playing());
            assert_eq!(controller.snapshot().state, AssignmentState::Running);
            assert_eq!(controller.snapshot().reason, None);
        }
    }
}
