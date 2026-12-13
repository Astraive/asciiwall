//! Cancellable long-task progress (UIX-001).
//!
//! Long work (import, conversion, package export, preparing a wallpaper candidate) reports
//! named phases. A percentage is shown only for counts the application measured itself (items
//! in a local batch, bytes of a local file it is reading). There is deliberately no way to
//! build a percentage from a media duration: container durations are untrusted input and can
//! be missing, wrong or hostile, so decoding work stays phase-based ("Step 2 of 4").
//!
//! Every running task can be cancelled. Cancel emits one [`ProgressCommand::Cancel`]; reports
//! that arrive after it are ignored, so a late phase can never resurrect a cancelled task.

use crate::errors::UserError;

/// Maximum phases a task may declare.
pub const MAX_PHASES: usize = 16;

/// Where a measured total comes from. Media durations are intentionally not a source.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CountSource {
    /// Items in a batch the application enumerated itself.
    LocalItems,
    /// Bytes of a local file whose size the application read from the file system.
    LocalBytes,
}

/// A measured count inside the current phase.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MeasuredCount {
    pub done: u64,
    pub total: u64,
    pub source: CountSource,
}

/// Lifecycle of a long task.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TaskState {
    Running,
    /// Cancel was requested; the worker has not confirmed yet.
    Cancelling,
    Cancelled,
    Finished,
    Failed(UserError),
}

/// Command a task view emits to its worker.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProgressCommand {
    Cancel { task: u64 },
}

/// Why a task could not be created or updated.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProgressError {
    NoPhases,
    TooManyPhases,
    UnknownPhase,
    /// `done` exceeds `total`, or `total` is zero.
    InvalidCount,
    /// The task is no longer running.
    NotRunning,
}

/// A long task with phase-based progress.
#[derive(Clone, Debug)]
pub struct LongTask {
    id: u64,
    title: String,
    phases: Vec<&'static str>,
    phase: usize,
    count: Option<MeasuredCount>,
    state: TaskState,
}

impl LongTask {
    /// Starts a task in its first phase.
    pub fn start(
        id: u64,
        title: impl Into<String>,
        phases: &[&'static str],
    ) -> Result<Self, ProgressError> {
        if phases.is_empty() {
            return Err(ProgressError::NoPhases);
        }
        if phases.len() > MAX_PHASES {
            return Err(ProgressError::TooManyPhases);
        }
        Ok(Self {
            id,
            title: title.into(),
            phases: phases.to_vec(),
            phase: 0,
            count: None,
            state: TaskState::Running,
        })
    }

    #[must_use]
    pub const fn id(&self) -> u64 {
        self.id
    }

    #[must_use]
    pub const fn state(&self) -> &TaskState {
        &self.state
    }

    /// Moves to `phase` (by index). Phases never move backwards; the measured count resets.
    pub fn enter_phase(&mut self, phase: usize) -> Result<(), ProgressError> {
        self.ensure_running()?;
        if phase >= self.phases.len() || phase < self.phase {
            return Err(ProgressError::UnknownPhase);
        }
        if phase != self.phase {
            self.phase = phase;
            self.count = None;
        }
        Ok(())
    }

    /// Records a count the application measured itself within the current phase.
    pub fn measure(
        &mut self,
        done: u64,
        total: u64,
        source: CountSource,
    ) -> Result<(), ProgressError> {
        self.ensure_running()?;
        if total == 0 || done > total {
            return Err(ProgressError::InvalidCount);
        }
        self.count = Some(MeasuredCount {
            done,
            total,
            source,
        });
        Ok(())
    }

    /// Requests cancellation. Returns the command only for the first request on a running task.
    pub fn cancel(&mut self) -> Option<ProgressCommand> {
        (self.state == TaskState::Running).then(|| {
            self.state = TaskState::Cancelling;
            ProgressCommand::Cancel { task: self.id }
        })
    }

    /// The worker confirmed cancellation.
    pub fn cancelled(&mut self) {
        if matches!(self.state, TaskState::Running | TaskState::Cancelling) {
            self.state = TaskState::Cancelled;
            self.count = None;
        }
    }

    /// The worker finished. Ignored after a cancel request.
    pub fn finish(&mut self) {
        if self.state == TaskState::Running {
            self.state = TaskState::Finished;
        }
    }

    /// The worker failed. Ignored after a cancel request.
    pub fn fail(&mut self, error: UserError) {
        if self.state == TaskState::Running {
            self.state = TaskState::Failed(error);
        }
    }

    /// Whether a Cancel control is offered.
    #[must_use]
    pub fn can_cancel(&self) -> bool {
        self.state == TaskState::Running
    }

    /// Percentage for a measured count; `None` while progress is phase-only.
    #[must_use]
    pub fn percent(&self) -> Option<u8> {
        let count = self.count.filter(|_| self.state == TaskState::Running)?;
        let percent = u128::from(count.done) * 100 / u128::from(count.total);
        u8::try_from(percent).ok()
    }

    /// Progress text: the phase, and a measured count when one exists.
    #[must_use]
    pub fn label(&self) -> String {
        let phase = format!(
            "Step {} of {}: {}",
            self.phase + 1,
            self.phases.len(),
            self.phases[self.phase]
        );
        match &self.state {
            TaskState::Running => match (self.count, self.percent()) {
                (Some(count), Some(percent)) => {
                    let unit = match count.source {
                        CountSource::LocalItems => "items",
                        CountSource::LocalBytes => "bytes",
                    };
                    format!(
                        "{}: {phase} ({} of {} {unit}, {percent}%)",
                        self.title, count.done, count.total
                    )
                }
                _ => format!("{}: {phase}", self.title),
            },
            TaskState::Cancelling => format!("{}: cancelling…", self.title),
            TaskState::Cancelled => {
                format!("{}: cancelled. Nothing was changed.", self.title)
            }
            TaskState::Finished => format!("{}: done.", self.title),
            TaskState::Failed(error) => format!("{}: {}", self.title, error.message()),
        }
    }

    fn ensure_running(&self) -> Result<(), ProgressError> {
        if self.state == TaskState::Running {
            Ok(())
        } else {
            Err(ProgressError::NotRunning)
        }
    }
}
