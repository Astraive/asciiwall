//! WPH-003 contract tests: five refresh scopes, live invalidation and bounded host recovery.
//!
//! Every scope is dispatched against instrumented subsystem counters. Each test checks both the
//! intended change and the side effects the scope must not have.

use std::time::Duration;

use ascii_core::Generation;
use ascii_runtime::invalidation::{
    Cancelability, DiscardReason, InvalidationClass, InvalidationError, InvalidationSet,
    JobCompletion, LiveInvalidationConfig, LiveInvalidator, SettingsFingerprint,
};
use ascii_runtime::refresh::{
    HostHealthEvent, LibraryScanSummary, RecoveryAction, RecoveryCause, RecoveryLimits,
    RecoveryState, RefreshController, RefreshError, RefreshOutcome, RefreshRequest, RefreshScope,
    RefreshSubsystems, RestartPolicy, SubsystemError,
};

use InvalidationClass::{Conversion, GlyphAtlas, SceneState, SourceDecoder, UniformOnly};

/// Counters for every subsystem a refresh could touch.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct Counters {
    presents: u32,
    decodes: u32,
    source_commits: u32,
    source_discards: u32,
    clock_resets: u32,
    reseeds: u32,
    history_clears: u32,
    host_attaches: u32,
    device_recreates: u32,
    library_scans: u32,
    network_requests: u32,
}

#[derive(Default)]
struct Instrumented {
    counters: Counters,
    staged: bool,
    source_bytes: u32,
    active_source: u32,
    scene_time: u64,
    seed: u64,
    history: u32,
    attached: bool,
    source_error: Option<SubsystemError>,
    present_error: Option<SubsystemError>,
    host_failures: u32,
    device_failures: u32,
}

impl Instrumented {
    fn new() -> Self {
        Self {
            active_source: 1,
            source_bytes: 1,
            scene_time: 500,
            seed: 7,
            history: 3,
            attached: true,
            ..Self::default()
        }
    }
}

impl RefreshSubsystems for Instrumented {
    fn present_current(&mut self) -> Result<(), SubsystemError> {
        if let Some(error) = self.present_error {
            return Err(error);
        }
        self.counters.presents += 1;
        Ok(())
    }

    fn stage_source(&mut self) -> Result<(), SubsystemError> {
        self.counters.decodes += 1;
        if let Some(error) = self.source_error {
            return Err(error);
        }
        self.staged = true;
        Ok(())
    }

    fn commit_source(&mut self) -> Result<(), SubsystemError> {
        assert!(self.staged, "commit must follow successful validation");
        self.staged = false;
        self.active_source = self.source_bytes;
        self.counters.source_commits += 1;
        Ok(())
    }

    fn discard_staged_source(&mut self) {
        self.staged = false;
        self.counters.source_discards += 1;
    }

    fn restart_scene(&mut self, policy: RestartPolicy) -> Result<(), SubsystemError> {
        if policy.reset_time {
            self.scene_time = 0;
            self.counters.clock_resets += 1;
        }
        if policy.reseed {
            self.seed += 1;
            self.counters.reseeds += 1;
        }
        if policy.clear_history {
            self.history = 0;
            self.counters.history_clears += 1;
        }
        Ok(())
    }

    fn reattach_host(&mut self) -> Result<(), SubsystemError> {
        self.counters.host_attaches += 1;
        if self.host_failures > 0 {
            self.host_failures -= 1;
            return Err(SubsystemError::Unavailable);
        }
        self.attached = true;
        Ok(())
    }

    fn recreate_device(&mut self) -> Result<(), SubsystemError> {
        self.counters.device_recreates += 1;
        if self.device_failures > 0 {
            self.device_failures -= 1;
            return Err(SubsystemError::Failed);
        }
        self.attached = true;
        Ok(())
    }

    fn rescan_local_library(&mut self) -> Result<LibraryScanSummary, SubsystemError> {
        // The trait provides no network capability; the counter proves the fake never needed one.
        self.counters.library_scans += 1;
        Ok(LibraryScanSummary { packages: 2 })
    }
}

const REVISION: u64 = 4;

fn settings(revision: u64) -> SettingsFingerprint {
    SettingsFingerprint::new(revision, revision * 31)
}

fn config() -> LiveInvalidationConfig {
    LiveInvalidationConfig {
        debounce: Duration::from_millis(150),
        max_wait: Duration::from_millis(600),
        max_jobs: 4,
        max_isolated: 2,
    }
}

fn live() -> LiveInvalidator {
    LiveInvalidator::new(config(), Generation::from_value(9), settings(REVISION)).unwrap()
}

fn controller() -> RefreshController {
    RefreshController::new(live(), RecoveryLimits::default(), RestartPolicy::default())
}

fn set(classes: &[InvalidationClass]) -> InvalidationSet {
    InvalidationSet::of(classes)
}

fn at(ms: u64) -> Duration {
    Duration::from_millis(ms)
}

#[test]
fn scope_names_are_stable_and_have_no_catch_all() {
    let names: Vec<_> = RefreshScope::ALL.iter().map(|scope| scope.name()).collect();
    assert_eq!(
        names,
        [
            "redraw",
            "reload-source",
            "restart-scene",
            "reattach-desktop",
            "rescan-library"
        ]
    );
    for scope in RefreshScope::ALL {
        assert_eq!(scope.name().parse::<RefreshScope>(), Ok(scope));
    }
    // Explorer's desktop Refresh is a host-health signal, not a command binding.
    for name in [
        "explorer-refresh",
        "desktop-refresh",
        "all",
        "refresh",
        "",
        "Redraw",
    ] {
        assert!(name.parse::<RefreshScope>().is_err(), "{name}");
    }
    let classes: Vec<_> = InvalidationClass::ALL.iter().map(|c| c.name()).collect();
    assert_eq!(
        classes,
        [
            "uniform-only",
            "scene-state",
            "conversion",
            "glyph-atlas",
            "source-decoder",
            "surface-recreate",
            "controller-restart"
        ]
    );
}

#[test]
fn redraw_presents_without_decode_time_reset_or_invalidation() {
    let mut controller = controller();
    let mut subsystems = Instrumented::new();
    let job = controller
        .live_mut()
        .begin_job(set(&[Conversion]), Cancelability::Cooperative)
        .unwrap();

    let outcome = controller
        .dispatch(
            RefreshRequest::new(RefreshScope::Redraw),
            &mut subsystems,
            at(0),
        )
        .unwrap();

    assert_eq!(outcome, RefreshOutcome::Redrawn);
    assert_eq!(
        subsystems.counters,
        Counters {
            presents: 1,
            ..Counters::default()
        }
    );
    assert_eq!(subsystems.scene_time, 500, "redraw must not reset time");
    assert!(!job.cancellation().is_cancelled());
    assert_eq!(
        controller.live_mut().complete_job(job, "frame"),
        JobCompletion::Accepted("frame")
    );
    assert!(controller.live().pending().is_empty());
}

#[test]
fn reload_source_validates_then_swaps_without_reattach_or_time_reset() {
    let mut controller = controller();
    let mut subsystems = Instrumented::new();
    subsystems.source_bytes = 2;
    let old_decode = controller
        .live_mut()
        .begin_job(set(&[SourceDecoder]), Cancelability::Cooperative)
        .unwrap();
    let scene_job = controller
        .live_mut()
        .begin_job(set(&[SceneState]), Cancelability::Cooperative)
        .unwrap();

    let outcome = controller
        .dispatch(
            RefreshRequest::new(RefreshScope::ReloadSource),
            &mut subsystems,
            at(0),
        )
        .unwrap();

    assert_eq!(
        outcome,
        RefreshOutcome::SourceReloaded {
            host: RecoveryState::Healthy
        }
    );
    assert_eq!(subsystems.active_source, 2);
    assert_eq!(
        subsystems.counters,
        Counters {
            decodes: 1,
            source_commits: 1,
            ..Counters::default()
        }
    );
    assert!(subsystems.attached);
    assert_eq!(subsystems.scene_time, 500);
    assert!(old_decode.cancellation().is_cancelled());
    assert_eq!(
        controller.live_mut().complete_job(old_decode, ()),
        JobCompletion::Discarded(DiscardReason::Superseded(SourceDecoder))
    );
    assert_eq!(
        controller.live_mut().complete_job(scene_job, ()),
        JobCompletion::Accepted(())
    );
    // The replacement conversion is prepared through the debounced plan, not swapped inline.
    assert_eq!(
        controller.live().pending(),
        set(&[Conversion, SourceDecoder])
    );
    assert_eq!(controller.live().assignment(), Generation::from_value(9));
    assert_eq!(controller.live().settings(), settings(REVISION));
}

#[test]
fn rejected_reload_keeps_last_valid_source_and_current_jobs() {
    let mut controller = controller();
    let mut subsystems = Instrumented::new();
    subsystems.source_bytes = 2;
    subsystems.source_error = Some(SubsystemError::Invalid);
    let decode = controller
        .live_mut()
        .begin_job(set(&[SourceDecoder]), Cancelability::Cooperative)
        .unwrap();

    let error = controller
        .dispatch(
            RefreshRequest::new(RefreshScope::ReloadSource),
            &mut subsystems,
            at(0),
        )
        .unwrap_err();

    assert_eq!(error, RefreshError::SourceRejected(SubsystemError::Invalid));
    assert_eq!(
        subsystems.active_source, 1,
        "last valid source stays active"
    );
    assert_eq!(
        subsystems.counters,
        Counters {
            decodes: 1,
            source_discards: 1,
            ..Counters::default()
        }
    );
    assert!(!decode.cancellation().is_cancelled());
    assert_eq!(
        controller.live_mut().complete_job(decode, ()),
        JobCompletion::Accepted(())
    );
    assert!(controller.live().pending().is_empty());
}

#[test]
fn restart_scene_resets_only_policy_state() {
    let mut controller = controller();
    controller.set_restart_policy(RestartPolicy {
        reseed: false,
        reset_time: true,
        clear_history: true,
    });
    let mut subsystems = Instrumented::new();
    let source_job = controller
        .live_mut()
        .begin_job(set(&[SourceDecoder]), Cancelability::Cooperative)
        .unwrap();
    let scene_job = controller
        .live_mut()
        .begin_job(set(&[SceneState]), Cancelability::Cooperative)
        .unwrap();

    let outcome = controller
        .dispatch(
            RefreshRequest::new(RefreshScope::RestartScene),
            &mut subsystems,
            at(0),
        )
        .unwrap();

    assert!(matches!(outcome, RefreshOutcome::SceneRestarted(_)));
    assert_eq!((subsystems.scene_time, subsystems.history), (0, 0));
    assert_eq!(subsystems.seed, 7, "reseed=false keeps the seed");
    assert_eq!(
        subsystems.counters,
        Counters {
            clock_resets: 1,
            history_clears: 1,
            ..Counters::default()
        }
    );
    assert_eq!(subsystems.active_source, 1);
    assert_eq!(
        controller.live_mut().complete_job(source_job, ()),
        JobCompletion::Accepted(())
    );
    assert_eq!(
        controller.live_mut().complete_job(scene_job, ()),
        JobCompletion::Discarded(DiscardReason::Superseded(SceneState))
    );
    assert!(
        controller.live().pending().is_empty(),
        "scene state is cheap"
    );

    controller.set_restart_policy(RestartPolicy {
        reseed: true,
        reset_time: false,
        clear_history: false,
    });
    subsystems.scene_time = 40;
    controller
        .dispatch(
            RefreshRequest::new(RefreshScope::RestartScene),
            &mut subsystems,
            at(1),
        )
        .unwrap();
    assert_eq!((subsystems.seed, subsystems.scene_time), (8, 40));
}

#[test]
fn reattach_desktop_preserves_settings_assignment_and_live_jobs() {
    let mut controller = controller();
    let mut subsystems = Instrumented::new();
    subsystems.attached = false;
    let conversion = controller
        .live_mut()
        .begin_job(set(&[Conversion]), Cancelability::Cooperative)
        .unwrap();

    let outcome = controller
        .dispatch(
            RefreshRequest::new(RefreshScope::ReattachDesktop),
            &mut subsystems,
            at(0),
        )
        .unwrap();

    assert_eq!(
        outcome,
        RefreshOutcome::HostReattached(RecoveryAction::ReattachHost)
    );
    assert!(subsystems.attached);
    assert_eq!(
        subsystems.counters,
        Counters {
            host_attaches: 1,
            ..Counters::default()
        }
    );
    assert_eq!((subsystems.active_source, subsystems.scene_time), (1, 500));
    assert_eq!(controller.live().settings(), settings(REVISION));
    assert_eq!(controller.live().assignment(), Generation::from_value(9));
    assert_eq!(controller.recovery(), RecoveryState::Healthy);
    assert_eq!(
        controller.live_mut().complete_job(conversion, 1),
        JobCompletion::Accepted(1)
    );
}

#[test]
fn rescan_library_is_local_and_touches_nothing_else() {
    let mut controller = controller();
    let mut subsystems = Instrumented::new();

    let outcome = controller
        .dispatch(
            RefreshRequest::new(RefreshScope::RescanLibrary),
            &mut subsystems,
            at(0),
        )
        .unwrap();

    assert_eq!(
        outcome,
        RefreshOutcome::LibraryRescanned(LibraryScanSummary { packages: 2 })
    );
    assert_eq!(
        subsystems.counters,
        Counters {
            library_scans: 1,
            ..Counters::default()
        }
    );
    assert_eq!(subsystems.counters.network_requests, 0);
    assert!(controller.live().pending().is_empty());
}

#[test]
fn stale_settings_view_gets_explicit_conflict_and_no_side_effects() {
    let mut controller = controller();
    // A CLI change committed revision 5 after the editor opened at revision 4.
    controller
        .live_mut()
        .apply_settings(settings(5), set(&[UniformOnly]), at(0))
        .unwrap();
    for scope in RefreshScope::ALL {
        let mut subsystems = Instrumented::new();
        let error = controller
            .dispatch(
                RefreshRequest::at_revision(scope, 4),
                &mut subsystems,
                at(1),
            )
            .unwrap_err();
        assert_eq!(
            error,
            RefreshError::RevisionConflict {
                expected: 4,
                current: 5
            }
        );
        assert_eq!(subsystems.counters, Counters::default(), "{scope}");
    }
    // A stale editor cannot apply its settings over the newer revision either.
    assert_eq!(
        controller
            .live_mut()
            .apply_settings(settings(4), set(&[UniformOnly]), at(2)),
        Err(InvalidationError::StaleRevision {
            requested: 4,
            current: 5
        })
    );
    assert_eq!(controller.live().settings(), settings(5));
    let mut subsystems = Instrumented::new();
    controller
        .dispatch(
            RefreshRequest::at_revision(RefreshScope::Redraw, 5),
            &mut subsystems,
            at(3),
        )
        .unwrap();
    assert_eq!(subsystems.counters.presents, 1);
}

#[test]
fn delayed_conversion_never_overwrites_newer_color_or_charset() {
    // Harness state: what the presenter shows. Color is a uniform applied at present time.
    let mut live = live();
    let mut color: &str;
    let mut charset = "ramp-a";
    let mut presented: Option<(&str, &str)> = None;

    // A slow conversion starts for charset A, then the user changes color.
    let conversion = live
        .begin_job(set(&[Conversion]), Cancelability::Cooperative)
        .unwrap();
    let job_charset = charset;
    let plan = live
        .apply_settings(settings(5), set(&[UniformOnly]), at(0))
        .unwrap();
    assert_eq!(plan.immediate(), set(&[UniformOnly]));
    assert!(plan.deferred().is_empty());
    assert_eq!(plan.cancelled_jobs(), 0);
    color = "amber";
    if let JobCompletion::Accepted(frame_charset) = live.complete_job(conversion, job_charset) {
        presented = Some((frame_charset, color));
    }
    assert_eq!(presented, Some(("ramp-a", "amber")), "newer color survives");

    // A conversion that baked the old color into its cells is rejected after a color change.
    let baked = live
        .begin_job(set(&[Conversion, UniformOnly]), Cancelability::Cooperative)
        .unwrap();
    live.apply_settings(settings(6), set(&[UniformOnly]), at(1))
        .unwrap();
    color = "violet";
    assert_eq!(
        live.complete_job(baked, ("ramp-a", "amber")),
        JobCompletion::Discarded(DiscardReason::Superseded(UniformOnly))
    );

    // A slow conversion for charset A completes after the user switched to charset B.
    let slow = live
        .begin_job(set(&[Conversion]), Cancelability::Cooperative)
        .unwrap();
    let plan = live
        .apply_settings(settings(7), set(&[Conversion]), at(2))
        .unwrap();
    charset = "ramp-b";
    assert_eq!(plan.cancelled_jobs(), 1);
    assert!(slow.cancellation().is_cancelled());
    assert_eq!(
        live.complete_job(slow, "ramp-a"),
        JobCompletion::Discarded(DiscardReason::Superseded(Conversion))
    );

    // A font change forces a new atlas and conversion; an in-flight conversion is superseded.
    let pending = live
        .begin_job(set(&[Conversion]), Cancelability::Cooperative)
        .unwrap();
    let plan = live
        .apply_settings(settings(8), set(&[GlyphAtlas]), at(3))
        .unwrap();
    assert_eq!(plan.classes(), set(&[Conversion, GlyphAtlas]));
    assert_eq!(
        live.complete_job(pending, "ramp-b"),
        JobCompletion::Discarded(DiscardReason::Superseded(Conversion))
    );

    // Only a job started after the latest change lands.
    let fresh = live
        .begin_job(set(&[Conversion]), Cancelability::Cooperative)
        .unwrap();
    assert_eq!(fresh.stamp().settings(), settings(8));
    if let JobCompletion::Accepted(frame_charset) = live.complete_job(fresh, charset) {
        presented = Some((frame_charset, color));
    }
    assert_eq!(presented, Some(("ramp-b", "violet")));
}

#[test]
fn edits_during_seek_with_delayed_jobs_latest_settings_win() {
    let mut live = live();
    // Seek starts a decode and a conversion of the decoded frame.
    let decode = live
        .begin_job(set(&[SourceDecoder]), Cancelability::Cooperative)
        .unwrap();
    let convert = live
        .begin_job(set(&[Conversion]), Cancelability::Cooperative)
        .unwrap();
    // Font, grid and color change while the seek is in flight; then the user seeks again.
    live.apply_settings(settings(5), set(&[GlyphAtlas]), at(0))
        .unwrap();
    live.apply_settings(settings(6), set(&[Conversion]), at(40))
        .unwrap();
    live.apply_settings(settings(7), set(&[UniformOnly]), at(80))
        .unwrap();
    live.invalidate(set(&[SourceDecoder]), at(90)).unwrap();

    assert_eq!(
        live.complete_job(decode, ()),
        JobCompletion::Discarded(DiscardReason::Superseded(SourceDecoder))
    );
    assert_eq!(
        live.complete_job(convert, ()),
        JobCompletion::Discarded(DiscardReason::Superseded(Conversion))
    );
    // Costly work is debounced: nothing is due during the storm, one coalesced batch after it.
    assert_eq!(live.take_due(at(200)), None);
    assert_eq!(
        live.take_due(at(240)),
        Some(set(&[Conversion, GlyphAtlas, SourceDecoder]))
    );
    assert_eq!(live.take_due(at(1_000)), None);
    let replacement = live
        .begin_job(set(&[Conversion]), Cancelability::Cooperative)
        .unwrap();
    assert_eq!(replacement.stamp().settings(), settings(7));
    assert_eq!(
        live.complete_job(replacement, 7),
        JobCompletion::Accepted(7)
    );
}

#[test]
fn debounce_is_bounded_during_a_change_storm() {
    let mut live = live();
    let mut last_plan = None;
    for step in 0..20 {
        let plan = live
            .apply_settings(settings(5 + step), set(&[Conversion]), at(step * 100))
            .unwrap();
        last_plan = Some(plan);
        if step * 100 < 600 {
            assert_eq!(live.take_due(at(step * 100)), None);
        }
    }
    // The first change was at 0 ms; max_wait caps the due time at 600 ms.
    assert_eq!(last_plan.unwrap().due_at(), Some(at(600)));
    assert_eq!(live.take_due(at(600)), Some(set(&[Conversion])));
    // Cheap changes never wait.
    let plan = live
        .apply_settings(settings(100), set(&[UniformOnly, SceneState]), at(700))
        .unwrap();
    assert_eq!(plan.immediate(), set(&[UniformOnly, SceneState]));
    assert_eq!(plan.due_at(), None);
    assert!(live.pending().is_empty());
}

#[test]
fn invalid_changes_are_rejected_before_execution() {
    let mut live = live();
    let job = live
        .begin_job(set(&[Conversion]), Cancelability::Cooperative)
        .unwrap();
    assert_eq!(
        live.apply_settings(settings(5), InvalidationSet::EMPTY, at(0)),
        Err(InvalidationError::EmptyChange)
    );
    assert_eq!(
        live.apply_settings(settings(REVISION), set(&[Conversion]), at(0)),
        Err(InvalidationError::StaleRevision {
            requested: REVISION,
            current: REVISION
        })
    );
    assert_eq!(live.settings(), settings(REVISION));
    assert!(live.pending().is_empty());
    assert!(!job.cancellation().is_cancelled());
    assert_eq!(live.complete_job(job, ()), JobCompletion::Accepted(()));
    assert!(matches!(
        LiveInvalidator::new(
            LiveInvalidationConfig {
                max_jobs: 0,
                ..config()
            },
            Generation::INITIAL,
            settings(0)
        ),
        Err(InvalidationError::InvalidConfig)
    ));
}

#[test]
fn noncancelable_decoders_are_isolated_and_bounded() {
    let mut live = live();
    let stuck = live
        .begin_job(set(&[SourceDecoder]), Cancelability::NonCancelable)
        .unwrap();
    let plan = live.invalidate(set(&[SourceDecoder]), at(0)).unwrap();
    assert_eq!((plan.cancelled_jobs(), plan.isolated_jobs()), (0, 1));
    assert_eq!((live.active_jobs(), live.isolated_jobs()), (0, 1));
    assert!(stuck.cancellation().is_cancelled());

    let second = live
        .begin_job(set(&[SourceDecoder]), Cancelability::NonCancelable)
        .unwrap();
    // One isolated plus one live non-cancelable job could fill the two isolation slots.
    assert_eq!(
        live.begin_job(set(&[SourceDecoder]), Cancelability::NonCancelable)
            .unwrap_err(),
        InvalidationError::IsolationLimit
    );
    // Cooperative work is still admitted.
    let cooperative = live
        .begin_job(set(&[Conversion]), Cancelability::Cooperative)
        .unwrap();

    assert_eq!(
        live.complete_job(stuck, "old bytes"),
        JobCompletion::Discarded(DiscardReason::Superseded(SourceDecoder))
    );
    assert_eq!(live.isolated_jobs(), 0);
    assert_eq!(
        live.complete_job(second, "new bytes"),
        JobCompletion::Accepted("new bytes")
    );
    live.abandon_job(cooperative);
    assert_eq!(live.active_jobs(), 0);
}

#[test]
fn job_limit_and_assignment_replacement_are_bounded() {
    let mut live = live();
    let jobs: Vec<_> = (0..4)
        .map(|_| {
            live.begin_job(set(&[Conversion]), Cancelability::Cooperative)
                .unwrap()
        })
        .collect();
    assert_eq!(
        live.begin_job(set(&[Conversion]), Cancelability::Cooperative)
            .unwrap_err(),
        InvalidationError::JobLimit
    );
    assert_eq!(
        live.replace_assignment(Generation::from_value(9)),
        Err(InvalidationError::StaleGeneration {
            requested: Generation::from_value(9),
            current: Generation::from_value(9)
        })
    );
    live.replace_assignment(Generation::from_value(10)).unwrap();
    assert_eq!(live.active_jobs(), 0);
    for job in jobs {
        assert!(job.cancellation().is_cancelled());
        assert_eq!(
            live.complete_job(job, ()),
            JobCompletion::Discarded(DiscardReason::StaleGeneration)
        );
    }
}

#[test]
fn gpu_loss_routes_to_device_recovery_not_source_reload() {
    let mut controller = controller();
    let mut subsystems = Instrumented::new();
    subsystems.device_failures = 1;
    let conversion = controller
        .live_mut()
        .begin_job(set(&[Conversion]), Cancelability::Cooperative)
        .unwrap();

    let error = controller
        .handle_host_event(HostHealthEvent::GpuDeviceLost, &mut subsystems, at(0))
        .unwrap_err();
    let recovering = RecoveryState::Recovering {
        cause: RecoveryCause::GpuDeviceLost,
        attempts: 1,
    };
    assert_eq!(
        error,
        RefreshError::RecoveryFailed {
            error: SubsystemError::Failed,
            state: recovering
        }
    );

    // Redraw during GPU loss is an explicit unavailability, not a blanket reattach.
    assert_eq!(
        controller.dispatch(
            RefreshRequest::new(RefreshScope::Redraw),
            &mut subsystems,
            at(1)
        ),
        Err(RefreshError::HostUnavailable(recovering))
    );
    // Reload during GPU loss still updates the source independently of host recovery.
    subsystems.source_bytes = 2;
    assert_eq!(
        controller.dispatch(
            RefreshRequest::new(RefreshScope::ReloadSource),
            &mut subsystems,
            at(2)
        ),
        Ok(RefreshOutcome::SourceReloaded { host: recovering })
    );
    // Concurrent CLI revision update while the device is lost: settings advance, no reattach.
    controller
        .live_mut()
        .apply_settings(settings(5), set(&[UniformOnly]), at(3))
        .unwrap();

    assert_eq!(
        controller.handle_host_event(HostHealthEvent::GpuDeviceLost, &mut subsystems, at(4)),
        Ok(Some(RecoveryAction::RecreateDevice))
    );
    assert_eq!(controller.recovery(), RecoveryState::Healthy);
    assert_eq!(
        subsystems.counters,
        Counters {
            device_recreates: 2,
            decodes: 1,
            source_commits: 1,
            ..Counters::default()
        }
    );
    assert_eq!(subsystems.counters.host_attaches, 0);
    assert_eq!(controller.live().assignment(), Generation::from_value(9));
    assert_eq!(controller.live().settings(), settings(5));
    // A color-only change and device recovery do not invalidate the conversion.
    assert_eq!(
        controller.live_mut().complete_job(conversion, ()),
        JobCompletion::Discarded(DiscardReason::Superseded(Conversion)),
        "the reload, not GPU recovery, superseded the conversion"
    );
}

#[test]
fn repeated_gpu_failure_exhausts_and_only_manual_reattach_retries() {
    let mut controller = controller();
    let mut subsystems = Instrumented::new();
    subsystems.device_failures = 10;
    for attempt in 1..=3_u8 {
        let error = controller
            .handle_host_event(
                HostHealthEvent::GpuDeviceLost,
                &mut subsystems,
                at(u64::from(attempt)),
            )
            .unwrap_err();
        assert!(matches!(error, RefreshError::RecoveryFailed { .. }));
    }
    let exhausted = RecoveryState::Exhausted {
        cause: RecoveryCause::GpuDeviceLost,
        attempts: 3,
    };
    assert_eq!(controller.recovery(), exhausted);
    // Further health events stop retrying automatically.
    assert_eq!(
        controller.handle_host_event(HostHealthEvent::SurfaceLost, &mut subsystems, at(10)),
        Ok(None)
    );
    assert_eq!(subsystems.counters.device_recreates, 3);
    // A failed manual retry stays exhausted after exactly one attempt.
    assert!(
        controller
            .dispatch(
                RefreshRequest::new(RefreshScope::ReattachDesktop),
                &mut subsystems,
                at(11)
            )
            .is_err()
    );
    assert_eq!(subsystems.counters.device_recreates, 4);
    assert!(matches!(
        controller.recovery(),
        RecoveryState::Exhausted { .. }
    ));
    // A successful manual retry recreates the device (the cause) and recovers.
    subsystems.device_failures = 0;
    assert_eq!(
        controller.dispatch(
            RefreshRequest::new(RefreshScope::ReattachDesktop),
            &mut subsystems,
            at(12)
        ),
        Ok(RefreshOutcome::HostReattached(
            RecoveryAction::RecreateDevice
        ))
    );
    assert_eq!(controller.recovery(), RecoveryState::Healthy);
    assert_eq!(
        (
            subsystems.counters.decodes,
            subsystems.counters.clock_resets
        ),
        (0, 0)
    );
    assert_eq!(controller.live().assignment(), Generation::from_value(9));
}

#[test]
fn repeated_shell_restart_preserves_assignment_with_bounded_recovery() {
    let mut controller = controller();
    let mut subsystems = Instrumented::new();
    // Five shell restarts inside the window each reattach.
    for second in 0..5 {
        assert_eq!(
            controller.handle_host_event(
                HostHealthEvent::ShellRestarted,
                &mut subsystems,
                Duration::from_secs(second)
            ),
            Ok(Some(RecoveryAction::ReattachHost))
        );
        assert_eq!(controller.recovery(), RecoveryState::Healthy);
    }
    // The sixth inside the window is a restart storm: explicit exhausted state, no call.
    assert_eq!(
        controller.handle_host_event(
            HostHealthEvent::ShellRestarted,
            &mut subsystems,
            Duration::from_secs(5)
        ),
        Ok(None)
    );
    assert_eq!(
        controller.recovery(),
        RecoveryState::Exhausted {
            cause: RecoveryCause::HostDetached,
            attempts: 0
        }
    );
    assert_eq!(
        subsystems.counters,
        Counters {
            host_attaches: 5,
            ..Counters::default()
        }
    );
    assert_eq!(controller.live().assignment(), Generation::from_value(9));
    assert_eq!(controller.live().settings(), settings(REVISION));
    assert_eq!((subsystems.active_source, subsystems.scene_time), (1, 500));

    // The user reattaches explicitly; later, isolated restarts outside the window recover.
    controller
        .dispatch(
            RefreshRequest::new(RefreshScope::ReattachDesktop),
            &mut subsystems,
            Duration::from_secs(6),
        )
        .unwrap();
    assert_eq!(controller.recovery(), RecoveryState::Healthy);
    assert_eq!(
        controller.handle_host_event(
            HostHealthEvent::ShellRestarted,
            &mut subsystems,
            Duration::from_secs(200)
        ),
        Ok(Some(RecoveryAction::ReattachHost))
    );
}

#[test]
fn shell_restart_reattach_failures_are_bounded_per_incident() {
    let mut controller = controller();
    let mut subsystems = Instrumented::new();
    subsystems.host_failures = 2;
    for _ in 0..2 {
        assert!(
            controller
                .handle_host_event(HostHealthEvent::ShellRestarted, &mut subsystems, at(0))
                .is_err()
        );
    }
    assert_eq!(
        controller.recovery(),
        RecoveryState::Recovering {
            cause: RecoveryCause::HostDetached,
            attempts: 2
        }
    );
    // A GPU loss during host recovery upgrades the action to device recreation.
    assert_eq!(
        controller.handle_host_event(HostHealthEvent::GpuDeviceLost, &mut subsystems, at(1)),
        Ok(Some(RecoveryAction::RecreateDevice))
    );
    assert_eq!(controller.recovery(), RecoveryState::Healthy);
    assert_eq!(
        (
            subsystems.counters.host_attaches,
            subsystems.counters.device_recreates
        ),
        (2, 1)
    );
}
