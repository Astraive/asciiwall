//! Portable translation of session, power, and display lifecycle notifications into
//! [`PauseArbiter`](crate::power::PauseArbiter) reasons (PWR-001).
//!
//! A native host (PWR-002) subscribes to the operating-system notifications and forwards them
//! here in delivery order. This module performs no native calls. It stamps each forwarded
//! signal with its own monotonically increasing sequence, so it must be the only producer of
//! the global [`PauseReason::SessionLocked`], [`PauseReason::SystemSuspend`], and global
//! [`PauseReason::DisplaySleep`] keys.
//!
//! Resume does not clear the suspend reason: the host must reprobe topology and capabilities
//! first and then report [`SessionSignal::ReprobeCompleted`]. Until then presentation stays
//! suspended, so stale handles or capabilities are never used after wake.

use crate::power::{ArbiterError, PauseArbiter, PauseReason, ReasonScope, SignalOutcome};

/// One session, power, or display lifecycle notification.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum SessionSignal {
    /// The session was locked or switched away from.
    Locked,
    /// The session was unlocked or switched back to.
    Unlocked,
    /// The system is entering sleep or hibernation.
    Suspending,
    /// The system woke; the host must reprobe before presentation resumes.
    Resumed,
    /// The host completed a fresh topology/capability reprobe after wake.
    ReprobeCompleted,
    /// The console display turned off or went to sleep.
    DisplayOff,
    /// The console display turned on.
    DisplayOn,
}

/// Host work requested by a lifecycle transition, in addition to the arbitrated decision.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct SessionEffect {
    /// Arbiter outcome of the translated update, or `None` when the signal changes no reason.
    pub outcome: Option<SignalOutcome>,
    /// The host must refresh topology and capabilities, verify handles, rebase clocks, and then
    /// report [`SessionSignal::ReprobeCompleted`].
    pub reprobe_required: bool,
}

/// Sequencer and translator for global session lifecycle reasons.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SessionLifecycle {
    next_sequence: u64,
    awaiting_reprobe: bool,
}

impl SessionLifecycle {
    /// Creates a translator starting at sequence zero.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            next_sequence: 0,
            awaiting_reprobe: false,
        }
    }

    /// Returns true after wake until a reprobe is reported.
    #[must_use]
    pub const fn awaiting_reprobe(&self) -> bool {
        self.awaiting_reprobe
    }

    fn stamp(&mut self) -> u64 {
        let sequence = self.next_sequence;
        self.next_sequence = self.next_sequence.saturating_add(1);
        sequence
    }

    /// Applies one notification to the arbiter. Repeated notifications are idempotent.
    pub fn apply(
        &mut self,
        signal: SessionSignal,
        arbiter: &mut PauseArbiter,
    ) -> Result<SessionEffect, ArbiterError> {
        let (reason, present) = match signal {
            SessionSignal::Locked => (PauseReason::SessionLocked, true),
            SessionSignal::Unlocked => (PauseReason::SessionLocked, false),
            SessionSignal::Suspending => {
                self.awaiting_reprobe = false;
                (PauseReason::SystemSuspend, true)
            }
            SessionSignal::Resumed => {
                self.awaiting_reprobe = true;
                return Ok(SessionEffect {
                    outcome: None,
                    reprobe_required: true,
                });
            }
            SessionSignal::ReprobeCompleted => {
                if !self.awaiting_reprobe {
                    // A reprobe that is not answering a wake (for example one finished while
                    // the system is still suspending) must not clear the suspend reason.
                    return Ok(SessionEffect {
                        outcome: None,
                        reprobe_required: false,
                    });
                }
                self.awaiting_reprobe = false;
                (PauseReason::SystemSuspend, false)
            }
            SessionSignal::DisplayOff => (PauseReason::DisplaySleep, true),
            SessionSignal::DisplayOn => (PauseReason::DisplaySleep, false),
        };
        let sequence = self.stamp();
        let outcome = arbiter.update(reason, ReasonScope::Global, present, sequence)?;
        Ok(SessionEffect {
            outcome: Some(outcome),
            reprobe_required: false,
        })
    }
}
