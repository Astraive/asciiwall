use ascii_core::{Generation, MonitorFallbackMatch, MonitorId, MonitorIdentity};
use ascii_platform::{
    Admission, ConsentDisabledReason, ConsentFeature, ConsentGate, FeedEvent, HostEvent,
    HostEventQueue, OsGrant, PointerButtons, PointerButtonsUpdate, PointerPosition, WindowIdentity,
    WindowRectangle, WindowState,
};

fn display() -> MonitorIdentity {
    MonitorIdentity::new(
        MonitorId::new([7; 16]).unwrap(),
        MonitorFallbackMatch::new(0, 0, 1920, 1080).unwrap(),
    )
}

fn pointer(at: u64) -> FeedEvent {
    FeedEvent::PointerPosition(PointerPosition {
        display: display(),
        x: 10,
        y: 20,
        observed_at_ms: at,
    })
}

fn buttons(at: u64) -> FeedEvent {
    FeedEvent::PointerButtons(PointerButtonsUpdate {
        buttons: PointerButtons::new(PointerButtons::LEFT).unwrap(),
        observed_at_ms: at,
    })
}

fn window(id: u64, at: u64) -> FeedEvent {
    FeedEvent::WindowRectangle(WindowRectangle {
        window: WindowIdentity::new(id, Generation::from_value(1)),
        display: Some(display()),
        left: 1,
        top: 2,
        width: 300,
        height: 200,
        observed_at_ms: at,
    })
}

fn all_enabled() -> ConsentGate {
    let mut gate = ConsentGate::new();
    for feature in [
        ConsentFeature::PointerPosition,
        ConsentFeature::PointerButtons,
        ConsentFeature::WindowRectangles,
        ConsentFeature::WindowState,
    ] {
        gate.set_requested(feature, true, 0);
    }
    gate
}

#[test]
fn everything_is_off_by_default_and_owes_no_prompt() {
    let mut gate = ConsentGate::new();
    for feature in ConsentFeature::ALL {
        let status = gate.status(feature);
        assert!(!status.requested && !status.effective);
        assert_eq!(status.reason, Some(ConsentDisabledReason::NotRequested));
        assert!(!gate.take_os_prompt(feature));
    }
    assert_eq!(
        gate.admit(pointer(5)),
        Admission::DiscardedDisabled(ConsentFeature::PointerPosition)
    );
    assert!(gate.history().is_empty());
    assert!(!ConsentFeature::AudioCapture.default_requested());
    assert!(!ConsentFeature::OnlineCatalog.default_requested());
}

#[test]
fn toggle_off_unsubscribes_and_clears_only_that_feature() {
    let mut gate = all_enabled();
    assert_eq!(gate.admit(pointer(1)), Admission::Accepted);
    assert_eq!(gate.admit(buttons(1)), Admission::Accepted);
    assert_eq!(gate.admit(window(1, 1)), Admission::Accepted);

    let transition = gate.set_requested(ConsentFeature::PointerPosition, false, 2);
    assert!(
        transition
            .unsubscribe
            .contains(ConsentFeature::PointerPosition)
    );
    assert!(
        !transition
            .unsubscribe
            .contains(ConsentFeature::PointerButtons)
    );
    assert!(gate.history().pointer().is_none());
    assert!(gate.history().buttons().is_some());
    assert_eq!(gate.history().windows().len(), 1);
}

#[test]
fn os_revocation_never_leaves_a_granted_indicator_and_keeps_other_features() {
    let mut gate = all_enabled();
    gate.report_os(ConsentFeature::PointerPosition, OsGrant::Granted, 1);
    assert!(gate.status(ConsentFeature::PointerPosition).effective);
    gate.admit(pointer(2));

    let transition = gate.report_os(ConsentFeature::PointerPosition, OsGrant::Revoked, 3);
    assert!(
        transition
            .unsubscribe
            .contains(ConsentFeature::PointerPosition)
    );
    let status = gate.status(ConsentFeature::PointerPosition);
    assert!(status.requested, "the user request is preserved");
    assert!(!status.effective, "but the effective indicator is off");
    assert_eq!(status.reason, Some(ConsentDisabledReason::OsRevoked));
    assert!(gate.history().pointer().is_none());
    assert!(gate.status(ConsentFeature::WindowRectangles).effective);
}

#[test]
fn api_denial_disables_only_the_affected_feature() {
    let mut gate = all_enabled();
    gate.report_os(ConsentFeature::WindowRectangles, OsGrant::Denied, 1);
    assert_eq!(
        gate.admit(window(1, 2)),
        Admission::DiscardedDisabled(ConsentFeature::WindowRectangles)
    );
    assert_eq!(gate.admit(pointer(2)), Admission::Accepted);
    // Non-gated feeds (lock, battery, scale) keep flowing.
    assert_eq!(
        gate.admit(FeedEvent::Tray {
            available: true,
            observed_at_ms: 2
        }),
        Admission::Accepted
    );
}

#[test]
fn lock_suspends_observation_and_clears_history_then_resumes() {
    let mut gate = all_enabled();
    gate.admit(pointer(1));
    gate.admit(window(1, 1));
    let transition = gate.set_session_locked(true, 5);
    assert!(
        transition
            .unsubscribe
            .contains(ConsentFeature::PointerPosition)
    );
    assert!(gate.history().is_empty());
    assert_eq!(
        gate.status(ConsentFeature::PointerPosition).reason,
        Some(ConsentDisabledReason::SessionLocked)
    );
    let resumed = gate.set_session_locked(false, 9);
    assert!(resumed.subscribe.contains(ConsentFeature::PointerPosition));
    // Events queued while locked are older than the resume epoch.
    assert_eq!(
        gate.admit(pointer(6)),
        Admission::DiscardedStale(ConsentFeature::PointerPosition)
    );
    assert_eq!(gate.admit(pointer(9)), Admission::Accepted);
}

#[test]
fn rapid_toggle_discards_events_queued_before_reenable() {
    let mut gate = ConsentGate::new();
    gate.set_requested(ConsentFeature::PointerButtons, true, 10);
    let mut queue = HostEventQueue::new();
    queue.push(HostEvent::Feed(buttons(11)), 1);
    queue.push(HostEvent::Feed(buttons(12)), 1);

    gate.set_requested(ConsentFeature::PointerButtons, false, 13);
    gate.set_requested(ConsentFeature::PointerButtons, true, 14);

    let summary = gate.admit_batch(&queue.drain());
    assert_eq!(summary.accepted, 0);
    assert_eq!(summary.discarded, 2);
    assert!(gate.history().buttons().is_none());
}

#[test]
fn queued_events_after_revoke_are_discarded_not_retained() {
    let mut gate = all_enabled();
    let mut queue = HostEventQueue::new();
    queue.push(HostEvent::Feed(pointer(1)), 1);
    queue.push(HostEvent::Feed(window(4, 1)), 1);
    queue.push(
        HostEvent::Feed(FeedEvent::WindowState {
            window: WindowIdentity::new(4, Generation::from_value(1)),
            state: WindowState::Fullscreen,
            observed_at_ms: 1,
        }),
        1,
    );
    gate.set_requested(ConsentFeature::PointerPosition, false, 2);
    gate.report_os(ConsentFeature::WindowRectangles, OsGrant::Revoked, 2);
    let summary = gate.admit_batch(&queue.drain());
    assert_eq!(summary.discarded, 2);
    assert_eq!(summary.accepted, 1);
    assert!(gate.history().pointer().is_none());
    assert!(gate.history().windows().is_empty());
    assert_eq!(gate.history().window_state_count(), 1);
}

#[test]
fn unsupported_and_denied_never_prompt_repeatedly() {
    let mut gate = ConsentGate::new();
    gate.report_os(ConsentFeature::PointerPosition, OsGrant::PromptRequired, 0);
    assert!(
        !gate.take_os_prompt(ConsentFeature::PointerPosition),
        "not enabled yet"
    );
    gate.set_requested(ConsentFeature::PointerPosition, true, 1);
    assert!(gate.take_os_prompt(ConsentFeature::PointerPosition));
    assert!(
        !gate.take_os_prompt(ConsentFeature::PointerPosition),
        "only once"
    );

    gate.set_requested(ConsentFeature::WindowRectangles, true, 1);
    gate.report_os(ConsentFeature::WindowRectangles, OsGrant::Unsupported, 2);
    assert!(!gate.take_os_prompt(ConsentFeature::WindowRectangles));
    assert_eq!(
        gate.status(ConsentFeature::WindowRectangles).reason,
        Some(ConsentDisabledReason::Unsupported)
    );

    gate.set_requested(ConsentFeature::PointerButtons, true, 1);
    gate.report_os(ConsentFeature::PointerButtons, OsGrant::Denied, 2);
    assert!(!gate.take_os_prompt(ConsentFeature::PointerButtons));
}

#[test]
fn history_is_bounded_and_reasons_map_to_capability_states() {
    let mut gate = all_enabled();
    for id in 0..40 {
        gate.admit(window(id, 1));
    }
    assert_eq!(
        gate.history().windows().len(),
        ascii_platform::MAX_TRANSIENT_WINDOWS
    );
    use ascii_platform::{CapabilityAvailability as A, CapabilityReason as R};
    assert_eq!(
        ConsentDisabledReason::OsRevoked.capability(),
        (A::Denied, R::PermissionRevoked)
    );
    assert_eq!(
        ConsentDisabledReason::Unsupported.capability(),
        (A::Unsupported, R::UnsupportedByHost)
    );
}

#[test]
fn filtered_batches_contain_only_admitted_feed_events_in_order() {
    let mut gate = ConsentGate::new();
    gate.set_requested(ConsentFeature::PointerButtons, true, 5);
    let mut queue = HostEventQueue::new();
    queue.push(HostEvent::Feed(pointer(6)), 1); // position not consented
    queue.push(HostEvent::Feed(buttons(4)), 1); // queued before the enable epoch
    queue.push(HostEvent::Feed(buttons(7)), 1);
    queue.push(HostEvent::Feed(window(1, 8)), 1); // windows not consented
    queue.push(HostEvent::Feed(buttons(9)), 1);
    let (batch, summary) = gate.filter_batch(queue.drain());
    assert_eq!(summary.accepted, 2);
    assert_eq!(summary.discarded, 3);
    let kept: Vec<_> = batch.iter().copied().collect();
    assert_eq!(
        kept,
        vec![HostEvent::Feed(buttons(7)), HostEvent::Feed(buttons(9))]
    );
    assert_eq!(batch.len(), 2);
    assert!(gate.history().pointer().is_none());
    assert!(gate.history().windows().is_empty());

    // Revocation: the next batch carries no private event at all and history is gone.
    gate.set_requested(ConsentFeature::PointerButtons, false, 10);
    let mut queue = HostEventQueue::new();
    queue.push(HostEvent::Feed(buttons(11)), 1);
    let (batch, summary) = gate.filter_batch(queue.drain());
    assert!(batch.is_empty());
    assert_eq!(summary.discarded, 1);
    assert!(gate.history().buttons().is_none());
}

#[test]
fn admits_at_follows_effective_state_and_enable_epoch() {
    let mut gate = ConsentGate::new();
    assert!(!gate.admits_at(ConsentFeature::PointerButtons, 100));
    gate.set_requested(ConsentFeature::PointerButtons, true, 50);
    assert!(!gate.admits_at(ConsentFeature::PointerButtons, 49));
    assert!(gate.admits_at(ConsentFeature::PointerButtons, 50));
    gate.set_session_locked(true, 60);
    assert!(!gate.admits_at(ConsentFeature::PointerButtons, 61));
    gate.set_session_locked(false, 70);
    // Unlock re-subscribes with a new epoch: clicks queued during the lock stay out.
    assert!(!gate.admits_at(ConsentFeature::PointerButtons, 65));
    assert!(gate.admits_at(ConsentFeature::PointerButtons, 70));
}

#[cfg(windows)]
#[test]
fn observer_grants_derive_only_from_effective_consent() {
    use ascii_platform::WindowsObserverConsent;

    let mut gate = ConsentGate::new();
    let none = WindowsObserverConsent::from_consent(gate.state());
    assert!(none.is_disabled());

    gate.set_requested(ConsentFeature::PointerPosition, true, 0);
    let pointer_only = WindowsObserverConsent::from_consent(gate.state());
    assert!(pointer_only.pointer_buttons());
    assert!(!pointer_only.window_metadata());
    assert!(!pointer_only.desktop_click_classification());

    gate.set_requested(ConsentFeature::PointerButtons, true, 0);
    gate.set_requested(ConsentFeature::WindowRectangles, true, 0);
    let classified = WindowsObserverConsent::from_consent(gate.state());
    assert!(classified.pointer_buttons());
    assert!(classified.window_metadata());
    assert!(classified.desktop_click_classification());

    // OS revocation of window access removes window metadata and classification at once.
    gate.report_os(ConsentFeature::WindowRectangles, OsGrant::Revoked, 1);
    let revoked = WindowsObserverConsent::from_consent(gate.state());
    assert!(revoked.pointer_buttons());
    assert!(!revoked.window_metadata());
    assert!(!revoked.desktop_click_classification());

    // A locked session grants nothing.
    gate.set_session_locked(true, 2);
    assert!(WindowsObserverConsent::from_consent(gate.state()).is_disabled());
}

#[test]
fn non_private_host_events_pass_the_filter_untouched() {
    let mut gate = ConsentGate::new();
    let health = HostEvent::HealthChanged {
        previous: ascii_platform::HostHealth::Healthy,
        current: ascii_platform::HostHealth::Degraded,
        revision: 3,
    };
    let mut queue = HostEventQueue::new();
    queue.push(HostEvent::Feed(pointer(1)), 1);
    queue.push(health, 1);
    let (batch, summary) = gate.filter_batch(queue.drain());
    assert_eq!(batch.iter().copied().collect::<Vec<_>>(), vec![health]);
    assert_eq!((summary.accepted, summary.discarded), (1, 1));
}

#[test]
fn restart_clock_rebases_epochs_for_a_fresh_feed_instance() {
    let mut gate = ConsentGate::new();
    gate.set_requested(ConsentFeature::PointerButtons, true, 5_000);
    assert!(!gate.admits_at(ConsentFeature::PointerButtons, 10));
    // A fresh observer whose clock starts at zero replaced the old one.
    gate.restart_clock(0);
    assert!(gate.admits_at(ConsentFeature::PointerButtons, 10));
    assert_eq!(gate.admit(buttons(10)), Admission::Accepted);
    // Features that are not effective stay closed.
    assert!(!gate.admits_at(ConsentFeature::PointerPosition, 10));
}
