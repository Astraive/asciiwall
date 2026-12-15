// Desktop input policy (INT-005 consent, INT-002 reaction scope). Included into `mod desktop`.
//
// Every passive observation the desktop loop reads goes through one `ConsentGate`: the gate
// decides which native observer grants may exist (`WindowsObserverConsent::from_consent`), drops
// disabled or stale private events from each polled batch, and filters desktop-click
// classifications. Button transitions then pass `ReactionScopePolicy` before any scene sees
// them: desktop-only scope (the default) admits a press only when the observer positively
// classified it as empty wallpaper; global-observed scope is an explicit, visibly distinct
// choice. Nothing here captures, consumes, synthesizes or replays input; it only decides what
// already-observed data may reach a wallpaper scene.

/// User-selected click reaction scope in the control window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ClickScope {
    /// React only to clicks classified as empty wallpaper (needs the window-under-click check).
    #[default]
    DesktopOnly,
    /// React to every observed click, also over windows and the taskbar.
    Everywhere,
}

impl ClickScope {
    const fn toggled(self) -> Self {
        match self {
            Self::DesktopOnly => Self::Everywhere,
            Self::Everywhere => Self::DesktopOnly,
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::DesktopOnly => "Clicks: desktop only",
            Self::Everywhere => "Clicks: everywhere",
        }
    }

    const fn report_name(self) -> &'static str {
        match self {
            Self::DesktopOnly => "desktop-only",
            Self::Everywhere => "global-observed",
        }
    }
}

/// Consented features the desktop reports, in report order.
const REPORTED_CONSENT: [ascii_platform::ConsentFeature; 3] = [
    ascii_platform::ConsentFeature::PointerPosition,
    ascii_platform::ConsentFeature::PointerButtons,
    ascii_platform::ConsentFeature::WindowRectangles,
];

/// Recent desktop-click classifications kept to match button transitions; older entries are
/// stale under `HIT_CLASSIFICATION_MAX_AGE_MS` anyway.
const MAX_RECENT_CLICKS: usize = ascii_platform::MAX_DESKTOP_CLICK_OBSERVATIONS;

/// Counters for diagnostics; never coordinates or targets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ClickPolicyStats {
    qualified: u64,
    suppressed: u64,
}

struct InputPolicy {
    gate: ascii_platform::ConsentGate,
    scope: ascii_platform::ReactionScopePolicy,
    click_scope: ClickScope,
    pointer_requested: bool,
    recent_clicks: [Option<ascii_platform::DesktopClickObservation>; MAX_RECENT_CLICKS],
    recent_len: usize,
    /// Button bits whose press qualified; only their release reaches a scene.
    pressed_qualified: u8,
    /// Result of the last `qualify_step`, committed only when the scene consumed that step, so
    /// re-qualifying an unconsumed step is idempotent.
    pending: Option<(u8, ClickPolicyStats)>,
    stats: ClickPolicyStats,
}

impl InputPolicy {
    fn new() -> Self {
        Self {
            gate: ascii_platform::ConsentGate::new(),
            scope: ascii_platform::ReactionScopePolicy::default(),
            click_scope: ClickScope::DesktopOnly,
            pointer_requested: false,
            recent_clicks: [None; MAX_RECENT_CLICKS],
            recent_len: 0,
            pressed_qualified: 0,
            pending: None,
            stats: ClickPolicyStats::default(),
        }
    }

    const fn click_scope(&self) -> ClickScope {
        self.click_scope
    }

    const fn gate(&self) -> &ascii_platform::ConsentGate {
        &self.gate
    }

    fn gate_mut(&mut self) -> &mut ascii_platform::ConsentGate {
        &mut self.gate
    }

    /// The user's pointer-reaction switch. It consents to pointer position and buttons and,
    /// while the click scope is desktop-only, to the title-free window-under-click check that
    /// desktop-only classification needs. Returns whether any feed's effective state changed.
    fn set_pointer_reactions(&mut self, enabled: bool, now_ms: u64) -> bool {
        self.pointer_requested = enabled;
        self.apply_requests(now_ms)
    }

    /// Selects the click scope. Everywhere is the explicit global-observed acknowledgement.
    fn set_click_scope(&mut self, scope: ClickScope, now_ms: u64) -> bool {
        self.click_scope = scope;
        self.scope = match scope {
            ClickScope::DesktopOnly => self.scope.desktop_only(),
            ClickScope::Everywhere => self.scope.global_observed(true),
        };
        self.clear_clicks();
        self.apply_requests(now_ms)
    }

    fn apply_requests(&mut self, now_ms: u64) -> bool {
        use ascii_platform::ConsentFeature;
        let pointer = self.pointer_requested;
        let classification = pointer && self.click_scope == ClickScope::DesktopOnly;
        let mut changed = false;
        for (feature, wanted) in [
            (ConsentFeature::PointerPosition, pointer),
            (ConsentFeature::PointerButtons, pointer),
            (ConsentFeature::WindowRectangles, classification),
        ] {
            if self.gate.state().requested(feature) != wanted {
                let transition = self.gate.set_requested(feature, wanted, now_ms);
                changed |= !transition.subscribe.is_empty() || !transition.unsubscribe.is_empty();
            }
        }
        if changed {
            self.clear_clicks();
        }
        changed
    }

    /// Session lock suspends every observation feed and clears its transient history.
    fn set_session_locked(&mut self, locked: bool, now_ms: u64) {
        let transition = self.gate.set_session_locked(locked, now_ms);
        if !transition.unsubscribe.is_empty() {
            self.clear_clicks();
        }
    }

    /// An unhealthy host suspends observation feeds without touching playback.
    fn set_host_healthy(&mut self, healthy: bool, now_ms: u64) {
        let transition = self.gate.set_host_healthy(healthy, now_ms);
        if !transition.unsubscribe.is_empty() {
            self.clear_clicks();
        }
    }

    /// Native grants the observer must run with right now.
    fn observer_consent(&self) -> WindowsObserverConsent {
        WindowsObserverConsent::from_consent(self.gate.state())
    }

    /// A fresh observer instance started (its clock begins at `now_ms`).
    fn observer_started(&mut self, now_ms: u64) {
        self.gate.restart_clock(now_ms);
        self.clear_clicks();
    }

    /// The observer stopped; nothing it queued may be used afterwards.
    fn observer_stopped(&mut self) {
        self.clear_clicks();
    }

    /// Whether a legitimate, consented button feed exists for the scope policy.
    fn observer_state(&self, observer_running: bool) -> ascii_platform::ObserverState {
        use ascii_platform::ObserverUnavailableReason as Reason;
        use ascii_platform::{ConsentDisabledReason, ConsentFeature, ObserverState};
        let status = self.gate.status(ConsentFeature::PointerButtons);
        match status.reason {
            None if observer_running => ObserverState::Available,
            None => ObserverState::Unavailable(Reason::Unsupported),
            Some(ConsentDisabledReason::NotRequested | ConsentDisabledReason::OsPromptPending) => {
                ObserverState::Unavailable(Reason::NotConsented)
            }
            Some(ConsentDisabledReason::OsDenied) => ObserverState::Unavailable(Reason::Denied),
            Some(ConsentDisabledReason::OsRevoked) => ObserverState::Unavailable(Reason::Revoked),
            Some(ConsentDisabledReason::Unsupported) => {
                ObserverState::Unavailable(Reason::Unsupported)
            }
            Some(ConsentDisabledReason::SessionLocked | ConsentDisabledReason::HostUnhealthy) => {
                ObserverState::Unavailable(Reason::NotConsented)
            }
        }
    }

    /// Records consented desktop-click classifications for matching against transitions.
    fn record_clicks(&mut self, batch: &ascii_platform::DesktopClickBatch) {
        if batch.overflowed {
            // A dropped classification could be the one a press needs: suppress, never guess.
            self.clear_clicks();
            return;
        }
        for click in batch.clicks[..batch.len].iter().flatten() {
            if self.recent_len == MAX_RECENT_CLICKS {
                self.recent_clicks.copy_within(1.., 0);
                self.recent_len -= 1;
            }
            self.recent_clicks[self.recent_len] = Some(*click);
            self.recent_len += 1;
        }
    }

    fn clear_clicks(&mut self) {
        self.recent_clicks = [None; MAX_RECENT_CLICKS];
        self.recent_len = 0;
        self.pressed_qualified = 0;
        self.pending = None;
    }

    /// The scene consumed the last qualified step: commit its button bookkeeping.
    fn commit_step(&mut self) {
        if let Some((pressed, stats)) = self.pending.take() {
            self.pressed_qualified = pressed;
            self.stats = stats;
        }
    }

    /// Qualified/suppressed press counters (tests and future redacted diagnostics only).
    #[cfg(test)]
    const fn stats(&self) -> ClickPolicyStats {
        self.stats
    }

    /// The freshest classification of `bit` within the hit-age window of `observed_at_ms`.
    fn hit_for(&self, bit: u8, observed_at_ms: u64) -> Option<ascii_platform::HitObservation> {
        self.recent_clicks[..self.recent_len]
            .iter()
            .flatten()
            .filter(|click| click.button == bit)
            .filter(|click| {
                click.observed_at_ms.abs_diff(observed_at_ms)
                    <= ascii_platform::HIT_CLASSIFICATION_MAX_AGE_MS
            })
            .min_by_key(|click| click.observed_at_ms.abs_diff(observed_at_ms))
            .map(|click| ascii_platform::HitObservation {
                target: click.hit.into(),
                observed_at_ms: click.observed_at_ms,
            })
    }

    /// Returns `step` with every button transition the scope policy does not qualify removed.
    /// Position and motion are untouched: they are governed by consent alone.
    fn qualify_step(
        &mut self,
        step: &ascii_platform::PointerStep,
        observer: ascii_platform::ObserverState,
        now_ms: u64,
    ) -> ascii_platform::PointerStep {
        use ascii_platform::{
            PointerButton, PointerEventKind, ReactionButton, ReactionDecision, ReactionEvent,
        };
        let mut qualified = *step;
        qualified.transitions = [None; ascii_platform::MAX_POINTER_TRANSITIONS];
        qualified.transition_count = 0;
        let mut pressed = self.pressed_qualified;
        let mut stats = self.stats;
        for event in step.transitions[..step.transition_count].iter().flatten() {
            let keep = match (event.kind, event.button) {
                (PointerEventKind::ButtonPressed, Some(button)) => {
                    let bit = pointer_button_bit(button);
                    let reaction_button = match button {
                        PointerButton::Left => Some(ReactionButton::Left),
                        PointerButton::Right => Some(ReactionButton::Right),
                        PointerButton::Middle => Some(ReactionButton::Middle),
                        // Auxiliary buttons are not selectable reaction buttons.
                        PointerButton::Auxiliary1 | PointerButton::Auxiliary2 => None,
                    };
                    let decision = reaction_button
                        .zip(event.position)
                        .map(|(button, position)| {
                            self.scope.evaluate(
                                observer,
                                ReactionEvent {
                                    button,
                                    position,
                                    observed_at_ms: event.observed_at_ms,
                                    confidence: event.confidence,
                                    hit: self.hit_for(bit, event.observed_at_ms),
                                },
                                now_ms,
                            )
                        });
                    let react = matches!(decision, Some(ReactionDecision::React(_)));
                    if react {
                        pressed |= bit;
                        stats.qualified = stats.qualified.saturating_add(1);
                    } else {
                        pressed &= !bit;
                        stats.suppressed = stats.suppressed.saturating_add(1);
                    }
                    react
                }
                (PointerEventKind::ButtonReleased, Some(button)) => {
                    let bit = pointer_button_bit(button);
                    let keep = pressed & bit != 0;
                    pressed &= !bit;
                    keep
                }
                (PointerEventKind::ButtonPressed | PointerEventKind::ButtonReleased, None) => false,
                _ => true,
            };
            if keep {
                qualified.transitions[qualified.transition_count] = Some(*event);
                qualified.transition_count += 1;
            }
        }
        self.pending = Some((pressed, stats));
        qualified
    }

    /// Requested/effective consent per reported feature, for the host report: `granted` when
    /// effective, otherwise the stable disabled-reason code. Never contains observed data.
    fn consent_report(&self) -> [(&'static str, &'static str); REPORTED_CONSENT.len()] {
        REPORTED_CONSENT.map(|feature| {
            let status = self.gate.status(feature);
            (
                feature.key(),
                status
                    .reason
                    .map_or("granted", ascii_platform::ConsentDisabledReason::code),
            )
        })
    }
}

const fn pointer_button_bit(button: ascii_platform::PointerButton) -> u8 {
    use ascii_platform::{PointerButton, PointerButtons};
    match button {
        PointerButton::Left => PointerButtons::LEFT,
        PointerButton::Right => PointerButtons::RIGHT,
        PointerButton::Middle => PointerButtons::MIDDLE,
        PointerButton::Auxiliary1 => PointerButtons::AUXILIARY_1,
        PointerButton::Auxiliary2 => PointerButtons::AUXILIARY_2,
    }
}

#[cfg(test)]
mod input_policy_tests {
    use ascii_platform::{
        Confidence, ConsentFeature, DesktopClickBatch, DesktopClickObservation,
        DesktopHitClassification, MAX_DESKTOP_CLICK_OBSERVATIONS, MAX_POINTER_TRANSITIONS,
        ObserverState, ObserverUnavailableReason, OsGrant, PointerButton, PointerEvent,
        PointerEventKind, PointerInputSource, PointerLocation, PointerPosition, PointerStep,
    };

    use super::{ClickScope, InputPolicy};

    fn display() -> ascii_core::MonitorIdentity {
        ascii_core::MonitorIdentity::new(
            ascii_core::MonitorId::new([3; 16]).unwrap(),
            ascii_core::MonitorFallbackMatch::new(0, 0, 1920, 1080).unwrap(),
        )
    }

    fn event(kind: PointerEventKind, button: PointerButton, at: u64) -> PointerEvent {
        PointerEvent {
            kind,
            observed_at_ms: at,
            output: None,
            position: Some(PointerLocation::new(1 << 15, 1 << 15)),
            button: Some(button),
            confidence: Confidence::High,
            source: PointerInputSource::GlobalObserver,
        }
    }

    fn step(events: &[PointerEvent]) -> PointerStep {
        let mut transitions = [None; MAX_POINTER_TRANSITIONS];
        for (slot, event) in transitions.iter_mut().zip(events) {
            *slot = Some(*event);
        }
        PointerStep {
            position: Some(PointerLocation::new(1 << 15, 1 << 15)),
            output: None,
            motion_event: None,
            transitions,
            transition_count: events.len(),
            preview_only: false,
        }
    }

    fn click(hit: DesktopHitClassification, button: u8, at: u64) -> DesktopClickBatch {
        let mut clicks = [None; MAX_DESKTOP_CLICK_OBSERVATIONS];
        clicks[0] = Some(DesktopClickObservation {
            position: PointerPosition {
                display: display(),
                x: 960,
                y: 540,
                observed_at_ms: at,
            },
            button,
            hit,
            observed_at_ms: at,
        });
        DesktopClickBatch {
            clicks,
            len: 1,
            overflowed: false,
        }
    }

    fn press_release(at: u64) -> PointerStep {
        step(&[
            event(PointerEventKind::ButtonPressed, PointerButton::Left, at),
            event(
                PointerEventKind::ButtonReleased,
                PointerButton::Left,
                at + 5,
            ),
        ])
    }

    fn enabled() -> InputPolicy {
        let mut policy = InputPolicy::new();
        policy.set_pointer_reactions(true, 0);
        policy.observer_started(0);
        policy
    }

    #[test]
    fn everything_is_off_until_the_user_enables_pointer_reactions() {
        let policy = InputPolicy::new();
        assert!(policy.observer_consent().is_disabled());
        assert_eq!(policy.click_scope(), ClickScope::DesktopOnly);
        assert_eq!(
            policy.observer_state(false),
            ObserverState::Unavailable(ObserverUnavailableReason::NotConsented)
        );
        assert!(
            policy
                .consent_report()
                .iter()
                .all(|(_, state)| *state == "consent.not-requested")
        );
    }

    #[test]
    fn desktop_only_scope_requests_click_classification_and_global_does_not() {
        let mut policy = enabled();
        let consent = policy.observer_consent();
        assert!(consent.pointer_buttons());
        assert!(consent.window_metadata());
        assert!(consent.desktop_click_classification());

        assert!(policy.set_click_scope(ClickScope::Everywhere, 10));
        let consent = policy.observer_consent();
        assert!(consent.pointer_buttons());
        assert!(!consent.window_metadata());
        assert!(!consent.desktop_click_classification());
        assert_eq!(
            policy.consent_report()[2],
            ("window-rectangles", "consent.not-requested")
        );

        // Turning pointer reactions off releases every grant.
        assert!(policy.set_pointer_reactions(false, 20));
        assert!(policy.observer_consent().is_disabled());
    }

    #[test]
    fn desktop_only_reacts_only_to_positively_classified_empty_wallpaper() {
        let mut policy = enabled();
        let available = policy.observer_state(true);
        assert_eq!(available, ObserverState::Available);

        // No classification at all: suppressed, release dropped too.
        let out = policy.qualify_step(&press_release(100), available, 110);
        assert_eq!(out.transition_count, 0);

        for (hit, reacts) in [
            (DesktopHitClassification::EmptyWallpaper, true),
            (DesktopHitClassification::Occupied, false),
            (DesktopHitClassification::Unknown, false),
        ] {
            policy.record_clicks(&click(hit, ascii_platform::PointerButtons::LEFT, 200));
            let out = policy.qualify_step(&press_release(200), available, 210);
            assert_eq!(out.transition_count, if reacts { 2 } else { 0 }, "{hit:?}");
            policy.clear_clicks();
        }

        // A stale classification (older than the hit window) never qualifies a press.
        policy.record_clicks(&click(
            DesktopHitClassification::EmptyWallpaper,
            ascii_platform::PointerButtons::LEFT,
            1_000,
        ));
        let out = policy.qualify_step(&press_release(2_000), available, 2_010);
        assert_eq!(out.transition_count, 0);
    }

    #[test]
    fn buttons_are_independent_and_right_middle_wheel_default_off() {
        let mut policy = enabled();
        policy.set_click_scope(ClickScope::Everywhere, 0);
        let available = policy.observer_state(true);
        let right = step(&[event(
            PointerEventKind::ButtonPressed,
            PointerButton::Right,
            50,
        )]);
        assert_eq!(
            policy.qualify_step(&right, available, 60).transition_count,
            0
        );
        let left = step(&[event(
            PointerEventKind::ButtonPressed,
            PointerButton::Left,
            50,
        )]);
        assert_eq!(
            policy.qualify_step(&left, available, 60).transition_count,
            1
        );
        let aux = step(&[event(
            PointerEventKind::ButtonPressed,
            PointerButton::Auxiliary1,
            50,
        )]);
        assert_eq!(policy.qualify_step(&aux, available, 60).transition_count, 0);
    }

    #[test]
    fn global_scope_is_explicit_and_unknown_confidence_still_suppresses() {
        let mut policy = enabled();
        policy.set_click_scope(ClickScope::Everywhere, 0);
        let available = policy.observer_state(true);
        // No classification needed in global-observed scope.
        assert_eq!(
            policy
                .qualify_step(&press_release(10), available, 20)
                .transition_count,
            2
        );
        let mut unknown = event(PointerEventKind::ButtonPressed, PointerButton::Left, 30);
        unknown.confidence = Confidence::Unknown;
        assert_eq!(
            policy
                .qualify_step(&step(&[unknown]), available, 40)
                .transition_count,
            0
        );
        assert_eq!(policy.click_scope().report_name(), "global-observed");
    }

    #[test]
    fn no_observer_means_disabled_with_one_reason_and_no_reactions() {
        let mut policy = enabled();
        policy.set_click_scope(ClickScope::Everywhere, 0);
        // Consented but the observer is not running: unavailable, nothing reacts.
        let state = policy.observer_state(false);
        assert!(matches!(state, ObserverState::Unavailable(_)));
        assert_eq!(
            policy
                .qualify_step(&press_release(10), state, 20)
                .transition_count,
            0
        );

        // OS revocation maps to a revoked explanation, not an enabled control.
        policy
            .gate_mut()
            .report_os(ConsentFeature::PointerButtons, OsGrant::Revoked, 30);
        assert_eq!(
            policy.observer_state(true),
            ObserverState::Unavailable(ObserverUnavailableReason::Revoked)
        );
        assert_eq!(
            policy.consent_report()[1],
            ("pointer-buttons", "consent.os-revoked")
        );
    }

    #[test]
    fn revocation_mid_drag_and_session_lock_drop_pending_clicks() {
        let mut policy = enabled();
        policy.record_clicks(&click(
            DesktopHitClassification::EmptyWallpaper,
            ascii_platform::PointerButtons::LEFT,
            100,
        ));
        let available = policy.observer_state(true);
        let press = step(&[event(
            PointerEventKind::ButtonPressed,
            PointerButton::Left,
            100,
        )]);
        assert_eq!(
            policy.qualify_step(&press, available, 105).transition_count,
            1
        );
        policy.commit_step();

        // Consent revoked mid-drag: the release no longer reaches a scene.
        policy.set_pointer_reactions(false, 110);
        let release = step(&[event(
            PointerEventKind::ButtonReleased,
            PointerButton::Left,
            120,
        )]);
        let state = policy.observer_state(false);
        assert_eq!(
            policy.qualify_step(&release, state, 125).transition_count,
            0
        );

        // Lock clears recorded classifications; after unlock old clicks cannot qualify.
        let mut policy = enabled();
        policy.record_clicks(&click(
            DesktopHitClassification::EmptyWallpaper,
            ascii_platform::PointerButtons::LEFT,
            100,
        ));
        policy.set_session_locked(true, 101);
        assert!(policy.gate().history().is_empty());
        assert!(policy.observer_consent().is_disabled());
        policy.set_session_locked(false, 102);
        let out = policy.qualify_step(&press, policy.observer_state(true), 105);
        assert_eq!(out.transition_count, 0);
    }

    #[test]
    fn unconsumed_steps_requalify_identically_until_committed() {
        let mut policy = enabled();
        policy.set_click_scope(ClickScope::Everywhere, 0);
        let available = policy.observer_state(true);
        let press = step(&[event(
            PointerEventKind::ButtonPressed,
            PointerButton::Left,
            10,
        )]);
        policy.qualify_step(&press, available, 12);
        policy.commit_step();
        let release = step(&[event(
            PointerEventKind::ButtonReleased,
            PointerButton::Left,
            20,
        )]);
        // The scene did not step: the same release is offered again and must still pass.
        assert_eq!(
            policy
                .qualify_step(&release, available, 22)
                .transition_count,
            1
        );
        assert_eq!(
            policy
                .qualify_step(&release, available, 24)
                .transition_count,
            1
        );
        policy.commit_step();
        assert_eq!(
            policy
                .qualify_step(&release, available, 26)
                .transition_count,
            0
        );
        assert_eq!(policy.stats().qualified, 1);
    }

    #[test]
    fn overflowed_classification_batches_are_discarded() {
        let mut policy = enabled();
        let mut batch = click(
            DesktopHitClassification::EmptyWallpaper,
            ascii_platform::PointerButtons::LEFT,
            100,
        );
        batch.overflowed = true;
        policy.record_clicks(&batch);
        let out = policy.qualify_step(&press_release(100), policy.observer_state(true), 105);
        assert_eq!(out.transition_count, 0);
    }

    #[test]
    fn motion_is_untouched_by_the_click_scope() {
        let mut policy = enabled();
        let moved = step(&[PointerEvent {
            kind: PointerEventKind::PointerMoved,
            button: None,
            ..event(PointerEventKind::PointerMoved, PointerButton::Left, 10)
        }]);
        let out = policy.qualify_step(&moved, policy.observer_state(true), 20);
        assert_eq!(out.transition_count, 1);
        assert_eq!(out.position, moved.position);
    }
}
