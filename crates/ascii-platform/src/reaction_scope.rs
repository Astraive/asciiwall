//! Conservative reaction-scope policy for passive pointer and click effects.
//!
//! This module only decides whether an already-observed event may produce a wallpaper reaction
//! intent. It never captures, consumes, synthesizes, or replays input: every type is plain data,
//! the evaluator takes events by value, and nothing here can hand an event back to a host. A
//! pass-through surface is not an observer, so with no observer feed the policy reports a
//! disabled explanation instead of enabled controls.

use crate::{Confidence, PointerLocation};

/// Maximum age of a hit classification before it is treated as stale and suppressed.
pub const HIT_CLASSIFICATION_MAX_AGE_MS: u64 = 250;

/// Reaction scope. The default is [`ReactionScope::DesktopOnly`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ReactionScope {
    /// React only to events positively classified as empty wallpaper.
    #[default]
    DesktopOnly,
    /// React to every observed event; requires an explicit, separate user acknowledgement.
    GlobalObserved,
}

/// What a passive hit test found under the pointer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HitTarget {
    /// Positively identified empty wallpaper (the only target desktop-only scope accepts).
    EmptyWallpaper,
    /// Desktop icon or shell item.
    Icon,
    /// Context menu or other transient popup.
    ContextMenu,
    /// Application window.
    AppWindow,
    /// Marquee/drag-selection in progress.
    DragSelection,
    /// Taskbar.
    Taskbar,
    /// Other desktop chrome (widgets, docks, panels).
    DesktopChrome,
    /// Coarse non-wallpaper result from an adapter that cannot say more.
    Occupied,
    /// Ambiguous, missing, or untrusted classification.
    Unknown,
}

/// A hit classification with the time it was made.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HitObservation {
    pub target: HitTarget,
    pub observed_at_ms: u64,
}

/// Mouse button kinds a reaction can be enabled for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReactionButton {
    Left,
    Right,
    Middle,
    Wheel,
}

/// Independent per-button enablement. Wheel reaction is off by default.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReactionButtons {
    pub left: bool,
    pub right: bool,
    pub middle: bool,
    pub wheel: bool,
}

impl Default for ReactionButtons {
    fn default() -> Self {
        Self {
            left: true,
            right: false,
            middle: false,
            wheel: false,
        }
    }
}

impl ReactionButtons {
    #[must_use]
    pub const fn allows(self, button: ReactionButton) -> bool {
        match button {
            ReactionButton::Left => self.left,
            ReactionButton::Right => self.right,
            ReactionButton::Middle => self.middle,
            ReactionButton::Wheel => self.wheel,
        }
    }
}

/// Whether a legitimate observation feed exists for the selected scope.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ObserverState {
    /// A consented passive feed is delivering events.
    Available,
    /// No feed: unsupported, not consented, denied, or revoked.
    Unavailable(ObserverUnavailableReason),
}

/// Why no observer is available; used for a single explanation, never a repeated permission ask.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ObserverUnavailableReason {
    Unsupported,
    NotConsented,
    Denied,
    Revoked,
    /// Pass-through surface or layer-shell without a separate observation feed.
    PassThroughOnly,
}

/// One observed button or wheel event handed to the policy.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReactionEvent {
    pub button: ReactionButton,
    pub position: PointerLocation,
    pub observed_at_ms: u64,
    pub confidence: Confidence,
    pub hit: Option<HitObservation>,
}

/// Why an event produced no reaction.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SuppressionReason {
    ObserverUnavailable,
    ButtonDisabled,
    GlobalScopeNotAcknowledged,
    UnknownConfidence,
    HitMissing,
    HitStale,
    HitUnknown,
    HitNotWallpaper(HitTarget),
}

/// Reaction intent. It carries only normalized data, never the original event or any handle.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReactionIntent {
    pub button: ReactionButton,
    pub position: PointerLocation,
    pub observed_at_ms: u64,
    pub scope: ReactionScope,
    /// True for global-observed intents so the UI can show them distinctly.
    pub visibly_global: bool,
}

/// Policy outcome.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReactionDecision {
    React(ReactionIntent),
    Suppress(SuppressionReason),
}

/// State of the scope controls for the settings UI.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScopeControls {
    Enabled,
    /// Controls are shown disabled with one explanation; no permission is re-requested.
    Disabled(ObserverUnavailableReason),
}

/// User-selected reaction scope and button toggles.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ReactionScopePolicy {
    scope: ReactionScope,
    buttons: ReactionButtons,
    global_acknowledged: bool,
}

impl ReactionScopePolicy {
    #[must_use]
    pub const fn scope(self) -> ReactionScope {
        self.scope
    }

    #[must_use]
    pub const fn buttons(self) -> ReactionButtons {
        self.buttons
    }

    #[must_use]
    pub const fn with_buttons(mut self, buttons: ReactionButtons) -> Self {
        self.buttons = buttons;
        self
    }

    /// Select desktop-only scope (also clears any global acknowledgement).
    #[must_use]
    pub const fn desktop_only(mut self) -> Self {
        self.scope = ReactionScope::DesktopOnly;
        self.global_acknowledged = false;
        self
    }

    /// Select explicit global-observed scope after the user acknowledged the broader scope.
    #[must_use]
    pub const fn global_observed(mut self, acknowledged: bool) -> Self {
        self.scope = ReactionScope::GlobalObserved;
        self.global_acknowledged = acknowledged;
        self
    }

    /// Controls are only enabled when a legitimate observer exists.
    #[must_use]
    pub const fn controls(observer: ObserverState) -> ScopeControls {
        match observer {
            ObserverState::Available => ScopeControls::Enabled,
            ObserverState::Unavailable(reason) => ScopeControls::Disabled(reason),
        }
    }

    /// Decide whether one observed event may produce a reaction intent. `now_ms` is the
    /// monotonic evaluation time used to reject stale classifications.
    #[must_use]
    pub fn evaluate(
        self,
        observer: ObserverState,
        event: ReactionEvent,
        now_ms: u64,
    ) -> ReactionDecision {
        use ReactionDecision::Suppress;
        if observer != ObserverState::Available {
            return Suppress(SuppressionReason::ObserverUnavailable);
        }
        if !self.buttons.allows(event.button) {
            return Suppress(SuppressionReason::ButtonDisabled);
        }
        if event.confidence == Confidence::Unknown {
            return Suppress(SuppressionReason::UnknownConfidence);
        }
        match self.scope {
            ReactionScope::GlobalObserved => {
                if !self.global_acknowledged {
                    return Suppress(SuppressionReason::GlobalScopeNotAcknowledged);
                }
            }
            ReactionScope::DesktopOnly => {
                let Some(hit) = event.hit else {
                    return Suppress(SuppressionReason::HitMissing);
                };
                if hit.observed_at_ms > now_ms
                    || now_ms - hit.observed_at_ms > HIT_CLASSIFICATION_MAX_AGE_MS
                    || hit.observed_at_ms
                        > event
                            .observed_at_ms
                            .saturating_add(HIT_CLASSIFICATION_MAX_AGE_MS)
                    || event.observed_at_ms
                        > hit
                            .observed_at_ms
                            .saturating_add(HIT_CLASSIFICATION_MAX_AGE_MS)
                {
                    return Suppress(SuppressionReason::HitStale);
                }
                match hit.target {
                    HitTarget::EmptyWallpaper => {}
                    HitTarget::Unknown => return Suppress(SuppressionReason::HitUnknown),
                    other => return Suppress(SuppressionReason::HitNotWallpaper(other)),
                }
            }
        }
        ReactionDecision::React(ReactionIntent {
            button: event.button,
            position: event.position,
            observed_at_ms: event.observed_at_ms,
            scope: self.scope,
            visibly_global: self.scope == ReactionScope::GlobalObserved,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL_TARGETS: [HitTarget; 9] = [
        HitTarget::EmptyWallpaper,
        HitTarget::Icon,
        HitTarget::ContextMenu,
        HitTarget::AppWindow,
        HitTarget::DragSelection,
        HitTarget::Taskbar,
        HitTarget::DesktopChrome,
        HitTarget::Occupied,
        HitTarget::Unknown,
    ];
    const ALL_BUTTONS: [ReactionButton; 4] = [
        ReactionButton::Left,
        ReactionButton::Right,
        ReactionButton::Middle,
        ReactionButton::Wheel,
    ];

    fn all_on() -> ReactionButtons {
        ReactionButtons {
            left: true,
            right: true,
            middle: true,
            wheel: true,
        }
    }

    fn event(button: ReactionButton, target: Option<HitTarget>, hit_at: u64) -> ReactionEvent {
        ReactionEvent {
            button,
            position: PointerLocation::new(10, 20),
            observed_at_ms: 1_000,
            confidence: Confidence::High,
            hit: target.map(|target| HitObservation {
                target,
                observed_at_ms: hit_at,
            }),
        }
    }

    #[test]
    fn defaults_are_desktop_only_with_wheel_off() {
        let policy = ReactionScopePolicy::default();
        assert_eq!(policy.scope(), ReactionScope::DesktopOnly);
        assert!(!policy.buttons().wheel);
        let decision = policy.evaluate(
            ObserverState::Available,
            event(
                ReactionButton::Wheel,
                Some(HitTarget::EmptyWallpaper),
                1_000,
            ),
            1_000,
        );
        assert_eq!(
            decision,
            ReactionDecision::Suppress(SuppressionReason::ButtonDisabled)
        );
    }

    #[test]
    fn desktop_only_reacts_only_to_fresh_empty_wallpaper_for_every_enabled_button() {
        let policy = ReactionScopePolicy::default().with_buttons(all_on());
        for button in ALL_BUTTONS {
            for target in ALL_TARGETS {
                let decision = policy.evaluate(
                    ObserverState::Available,
                    event(button, Some(target), 990),
                    1_000,
                );
                if target == HitTarget::EmptyWallpaper {
                    let ReactionDecision::React(intent) = decision else {
                        panic!("empty wallpaper must react: {decision:?}");
                    };
                    assert_eq!(intent.button, button);
                    assert!(!intent.visibly_global);
                } else if target == HitTarget::Unknown {
                    assert_eq!(
                        decision,
                        ReactionDecision::Suppress(SuppressionReason::HitUnknown)
                    );
                } else {
                    assert_eq!(
                        decision,
                        ReactionDecision::Suppress(SuppressionReason::HitNotWallpaper(target))
                    );
                }
            }
        }
    }

    #[test]
    fn missing_and_stale_classification_suppress_desktop_only() {
        let policy = ReactionScopePolicy::default();
        assert_eq!(
            policy.evaluate(
                ObserverState::Available,
                event(ReactionButton::Left, None, 0),
                1_000
            ),
            ReactionDecision::Suppress(SuppressionReason::HitMissing)
        );
        for hit_at in [0, 1_000 - HIT_CLASSIFICATION_MAX_AGE_MS - 1, 1_500] {
            assert_eq!(
                policy.evaluate(
                    ObserverState::Available,
                    event(
                        ReactionButton::Left,
                        Some(HitTarget::EmptyWallpaper),
                        hit_at
                    ),
                    1_000
                ),
                ReactionDecision::Suppress(SuppressionReason::HitStale),
                "hit_at={hit_at}"
            );
        }
        // Stale relative to the event even when fresh relative to now.
        let mut late = event(ReactionButton::Left, Some(HitTarget::EmptyWallpaper), 1_000);
        late.observed_at_ms = 1_000 + HIT_CLASSIFICATION_MAX_AGE_MS + 1;
        assert_eq!(
            policy.evaluate(ObserverState::Available, late, late.observed_at_ms),
            ReactionDecision::Suppress(SuppressionReason::HitStale)
        );
    }

    #[test]
    fn unknown_hit_result_suppresses_desktop_only_under_every_button_toggle() {
        for mask in 0u8..16 {
            let buttons = ReactionButtons {
                left: mask & 1 != 0,
                right: mask & 2 != 0,
                middle: mask & 4 != 0,
                wheel: mask & 8 != 0,
            };
            let policy = ReactionScopePolicy::default().with_buttons(buttons);
            for button in ALL_BUTTONS {
                for hit in [None, Some(HitTarget::Unknown)] {
                    assert!(matches!(
                        policy.evaluate(ObserverState::Available, event(button, hit, 1_000), 1_000),
                        ReactionDecision::Suppress(_)
                    ));
                }
            }
        }
    }

    #[test]
    fn buttons_are_independent() {
        let policy = ReactionScopePolicy::default().with_buttons(ReactionButtons {
            left: false,
            right: true,
            middle: false,
            wheel: false,
        });
        let wallpaper = Some(HitTarget::EmptyWallpaper);
        let run = |button| {
            policy.evaluate(
                ObserverState::Available,
                event(button, wallpaper, 1_000),
                1_000,
            )
        };
        assert!(matches!(
            run(ReactionButton::Right),
            ReactionDecision::React(_)
        ));
        for button in [
            ReactionButton::Left,
            ReactionButton::Middle,
            ReactionButton::Wheel,
        ] {
            assert_eq!(
                run(button),
                ReactionDecision::Suppress(SuppressionReason::ButtonDisabled)
            );
        }
    }

    #[test]
    fn global_observed_requires_acknowledgement_and_is_visibly_distinct() {
        let unacked = ReactionScopePolicy::default()
            .with_buttons(all_on())
            .global_observed(false);
        assert_eq!(
            unacked.evaluate(
                ObserverState::Available,
                event(ReactionButton::Left, Some(HitTarget::AppWindow), 1_000),
                1_000
            ),
            ReactionDecision::Suppress(SuppressionReason::GlobalScopeNotAcknowledged)
        );
        let acked = unacked.global_observed(true);
        for target in ALL_TARGETS {
            let ReactionDecision::React(intent) = acked.evaluate(
                ObserverState::Available,
                event(ReactionButton::Left, Some(target), 0),
                1_000,
            ) else {
                panic!("global-observed reacts regardless of target");
            };
            assert!(intent.visibly_global);
            assert_eq!(intent.scope, ReactionScope::GlobalObserved);
        }
        // Returning to desktop-only drops the acknowledgement.
        assert!(
            !acked
                .desktop_only()
                .global_observed(false)
                .global_acknowledged
        );
    }

    #[test]
    fn unknown_confidence_suppresses_under_both_scopes() {
        let mut unknown = event(ReactionButton::Left, Some(HitTarget::EmptyWallpaper), 1_000);
        unknown.confidence = Confidence::Unknown;
        for policy in [
            ReactionScopePolicy::default(),
            ReactionScopePolicy::default().global_observed(true),
        ] {
            assert_eq!(
                policy.evaluate(ObserverState::Available, unknown, 1_000),
                ReactionDecision::Suppress(SuppressionReason::UnknownConfidence)
            );
        }
    }

    #[test]
    fn no_observer_disables_controls_and_suppresses_everything() {
        for reason in [
            ObserverUnavailableReason::Unsupported,
            ObserverUnavailableReason::NotConsented,
            ObserverUnavailableReason::Denied,
            ObserverUnavailableReason::Revoked,
            ObserverUnavailableReason::PassThroughOnly,
        ] {
            let state = ObserverState::Unavailable(reason);
            assert_eq!(
                ReactionScopePolicy::controls(state),
                ScopeControls::Disabled(reason)
            );
            for policy in [
                ReactionScopePolicy::default().with_buttons(all_on()),
                ReactionScopePolicy::default()
                    .with_buttons(all_on())
                    .global_observed(true),
            ] {
                assert_eq!(
                    policy.evaluate(
                        state,
                        event(ReactionButton::Left, Some(HitTarget::EmptyWallpaper), 1_000),
                        1_000
                    ),
                    ReactionDecision::Suppress(SuppressionReason::ObserverUnavailable)
                );
            }
        }
        assert_eq!(
            ReactionScopePolicy::controls(ObserverState::Available),
            ScopeControls::Enabled
        );
    }

    #[test]
    fn evaluation_takes_events_by_value_and_never_mutates_policy() {
        // Policy and event are Copy plain data: evaluating twice is identical and leaves no
        // consumption path for the original input.
        let policy = ReactionScopePolicy::default();
        let e = event(ReactionButton::Left, Some(HitTarget::EmptyWallpaper), 1_000);
        assert_eq!(
            policy.evaluate(ObserverState::Available, e, 1_000),
            policy.evaluate(ObserverState::Available, e, 1_000)
        );
    }
}
