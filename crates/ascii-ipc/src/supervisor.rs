use std::time::{Duration, Instant};

use ascii_core::AssignmentId;

const WINDOW: Duration = Duration::from_secs(5 * 60);
const MAX_RETRIES: usize = 3;
const INITIAL_BACKOFF: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RestartDecision {
    RetryAt(Instant),
    Disabled,
}

/// Proposed default, not reliability data. Keep one policy per assignment; exhaustion does not
/// stop other assignments. Start and retry decisions must be serialized by the owning controller.
pub struct RestartPolicy {
    assignment: AssignmentId,
    attempts: [Option<Instant>; MAX_RETRIES],
    decision: Option<RestartDecision>,
}

impl RestartPolicy {
    #[must_use]
    pub const fn new(assignment: AssignmentId) -> Self {
        Self {
            assignment,
            attempts: [None; MAX_RETRIES],
            decision: None,
        }
    }

    #[must_use]
    pub const fn assignment(&self) -> AssignmentId {
        self.assignment
    }

    /// Reports an owned host crash (or failed restart). Duplicate failure notifications while
    /// waiting cannot program another retry or defer an existing retry.
    pub fn failed(&mut self, now: Instant) -> RestartDecision {
        if let Some(decision) = self.decision {
            return decision;
        }
        self.expire(now);
        let count = self.attempts.iter().flatten().count();
        let decision = if count == MAX_RETRIES {
            RestartDecision::Disabled
        } else {
            now.checked_add(INITIAL_BACKOFF * (1 << count))
                .map_or(RestartDecision::Disabled, RestartDecision::RetryAt)
        };
        self.decision = Some(decision);
        decision
    }

    /// Consumes a single due retry permit before attempting the (possibly failing) native launch.
    pub fn take_retry(&mut self, now: Instant) -> bool {
        let Some(RestartDecision::RetryAt(due)) = self.decision else {
            return false;
        };
        if now < due {
            return false;
        }
        self.expire(now);
        let Some(slot) = self.attempts.iter_mut().find(|slot| slot.is_none()) else {
            self.decision = Some(RestartDecision::Disabled);
            return false;
        };
        *slot = Some(now);
        self.decision = None;
        true
    }

    fn expire(&mut self, now: Instant) {
        for attempt in &mut self.attempts {
            if attempt.is_some_and(|time| now.saturating_duration_since(time) >= WINDOW) {
                *attempt = None;
            }
        }
    }
}
