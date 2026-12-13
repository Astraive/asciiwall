use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Instant;

use ascii_core::CancellationToken;

use crate::{Error, Failure, Outcome};

const RUNNING: u8 = 0;
const COMMITTING: u8 = 1;
const FINISHED_WITHOUT_COMMIT: u8 = 2;

#[derive(Clone, Copy)]
#[repr(u8)]
pub(crate) enum Stop {
    Requested = 3,
    Disconnected = 4,
    TimedOut = 5,
}

/// State shared between the job worker and the authenticated pipe owner. A job must do its
/// expensive work in bounded, cancellable staging and reserve `begin_commit` for its final,
/// short publication step. No job runs on the pipe owner or in an OS/UI callback.
pub struct JobContext {
    deadline: Instant,
    phase: AtomicU8,
    progress: AtomicU8,
    cancellation: CancellationToken,
}

impl JobContext {
    pub(crate) fn new(deadline: Instant) -> Self {
        Self {
            deadline,
            phase: AtomicU8::new(RUNNING),
            progress: AtomicU8::new(0),
            cancellation: CancellationToken::new(),
        }
    }

    /// Use this in bounded core operations on private staging, not to publish live state.
    #[must_use]
    pub const fn cancellation(&self) -> &CancellationToken {
        &self.cancellation
    }

    /// Check between bounded work units and before starting another blocking operation.
    pub fn checkpoint(&self) -> Result<(), Failure> {
        self.expire();
        match self.phase.load(Ordering::Acquire) {
            RUNNING | COMMITTING | FINISHED_WITHOUT_COMMIT => Ok(()),
            stopped => Err(stop_reason(stopped)),
        }
    }

    /// Linearize cancellation against publication. Obtain this once, while holding the
    /// authoritative state owner's transaction and after rechecking generation and revision.
    /// After it succeeds, finish the short publication and return its actual outcome: a later
    /// cancellation cannot undo it. Do not do blocking work or wait on the pipe in this phase.
    pub fn begin_commit(&self) -> Result<(), Failure> {
        self.expire();
        match self
            .phase
            .compare_exchange(RUNNING, COMMITTING, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) => Ok(()),
            Err(COMMITTING | FINISHED_WITHOUT_COMMIT) => Err(Failure::OperationFailed),
            Err(stopped) => Err(stop_reason(stopped)),
        }
    }

    /// Publishes one replaceable progress value without waiting for the client. The wire
    /// may coalesce intermediate updates, but never sends a duplicate or a regression.
    pub fn report_progress(&self, percent: u8) -> Result<(), Error> {
        if percent >= 100 {
            return Err(Error::InvalidProgress);
        }
        self.progress
            .try_update(Ordering::Release, Ordering::Relaxed, |last| {
                (last <= percent).then_some(percent + 1)
            })
            .map(|_| ())
            .map_err(|_| Error::InvalidProgress)
    }

    pub(crate) fn latest_progress(&self) -> Option<u8> {
        self.progress.load(Ordering::Acquire).checked_sub(1)
    }

    pub(crate) fn expire(&self) {
        if Instant::now() >= self.deadline {
            self.stop(Stop::TimedOut);
        }
    }

    pub(crate) fn stop(&self, reason: Stop) -> bool {
        if self
            .phase
            .compare_exchange(RUNNING, reason as u8, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            self.cancellation.cancel();
            true
        } else {
            false
        }
    }

    pub(crate) fn commit_started(&self) -> bool {
        self.phase.load(Ordering::Acquire) == COMMITTING
    }

    pub(crate) fn panicked(&self) -> Outcome {
        let outcome = if self.commit_started() {
            Outcome::Indeterminate
        } else {
            Outcome::Failed {
                reason: Failure::OperationFailed,
            }
        };
        self.finish(outcome, false)
    }

    pub(crate) fn finish(&self, outcome: Outcome, mutating: bool) -> Outcome {
        self.expire();
        match self.phase.compare_exchange(
            RUNNING,
            FINISHED_WITHOUT_COMMIT,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_)
                if mutating
                    && matches!(
                        outcome,
                        Outcome::Succeeded { .. } | Outcome::SucceededWithoutResult { .. }
                    ) =>
            {
                Outcome::Failed {
                    reason: Failure::OperationFailed,
                }
            }
            Ok(_) | Err(COMMITTING | FINISHED_WITHOUT_COMMIT) => outcome,
            Err(stopped) => Outcome::Failed {
                reason: stop_reason(stopped),
            },
        }
    }
}

fn stop_reason(phase: u8) -> Failure {
    match phase {
        phase if phase == Stop::Requested as u8 => Failure::Cancelled,
        phase if phase == Stop::Disconnected as u8 => Failure::Disconnected,
        phase if phase == Stop::TimedOut as u8 => Failure::TimedOut,
        _ => unreachable!("non-cancellation phase"),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn deadline_prevents_publication_and_cancels_core_work() {
        let context = JobContext::new(Instant::now());
        assert_eq!(context.begin_commit(), Err(Failure::TimedOut));
        assert!(context.cancellation().is_cancelled());
        assert!(!context.stop(Stop::Requested));
        assert_eq!(
            context.finish(
                Outcome::Failed {
                    reason: Failure::OperationFailed
                },
                true
            ),
            Outcome::Failed {
                reason: Failure::TimedOut
            },
        );
    }

    #[test]
    fn cancellation_and_commit_are_exclusive_and_first_stop_wins() {
        let deadline = Instant::now() + Duration::from_secs(10);
        let context = JobContext::new(deadline);
        assert!(context.stop(Stop::Requested));
        assert!(!context.stop(Stop::Disconnected));
        assert_eq!(context.begin_commit(), Err(Failure::Cancelled));

        let context = JobContext::new(deadline);
        assert_eq!(context.begin_commit(), Ok(()));
        assert!(!context.stop(Stop::Requested));
        assert!(!context.stop(Stop::Disconnected));
        assert!(!context.cancellation().is_cancelled());
        let outcome = || Outcome::Succeeded {
            revision: Some(2),
            result: serde_json::Value::Null,
        };
        assert_eq!(context.finish(outcome(), true), outcome());

        let context = JobContext::new(deadline);
        assert_eq!(
            context.finish(outcome(), true),
            Outcome::Failed {
                reason: Failure::OperationFailed
            }
        );
    }
}
