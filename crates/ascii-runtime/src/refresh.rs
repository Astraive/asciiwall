//! Five explicit refresh scopes and bounded host-health recovery.
//!
//! `docs/interaction/refresh-and-live-editing.md` defines five operations that must never collapse
//! into one application reset:
//!
//! | Scope | Touches | Never touches |
//! |---|---|---|
//! | `redraw` | presentation of current state | decoder, clock, library, host attachment |
//! | `reload-source` | source validation, then swap | host attachment, clock, library |
//! | `restart-scene` | seed/time/history per [`RestartPolicy`] | source, package import, library, host |
//! | `reattach-desktop` | native host/surface relationship | settings, assignment, source, clock |
//! | `rescan-library` | local library metadata | network, assignment, source, host |
//!
//! [`RefreshController`] dispatches each scope to exactly those [`RefreshSubsystems`] operations.
//! Windows Explorer's desktop Refresh is deliberately **not** a command binding: it is not a
//! portable event, and shell invalidation is a host-health signal. Native owners report health
//! through [`RefreshController::handle_host_event`], which routes shell/surface loss to host
//! reattachment and GPU loss to device recreation, never to source reload, and bounds repeated
//! failures with an explicit [`RecoveryState`].
//!
//! Refresh never writes settings. A request may carry the settings revision its issuer observed;
//! a mismatch is an explicit [`RefreshError::RevisionConflict`] so a stale editor cannot act on, or
//! re-apply, settings older than a newer CLI change.

use std::collections::VecDeque;
use std::fmt;
use std::str::FromStr;
use std::time::Duration;

use crate::invalidation::{InvalidationClass, InvalidationError, InvalidationSet, LiveInvalidator};

/// A named refresh operation.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum RefreshScope {
    /// Present current state again.
    Redraw,
    /// Re-read changed local media or scene after validation.
    ReloadSource,
    /// Reset seed, time and history according to the user's restart policy.
    RestartScene,
    /// Rebuild a lost native host/surface relationship.
    ReattachDesktop,
    /// Discover local package metadata changes.
    RescanLibrary,
}

impl RefreshScope {
    /// Every scope in documentation order.
    pub const ALL: [Self; 5] = [
        Self::Redraw,
        Self::ReloadSource,
        Self::RestartScene,
        Self::ReattachDesktop,
        Self::RescanLibrary,
    ];

    /// Stable controller/CLI name (`asciiwall refresh --scope <name>`).
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Redraw => "redraw",
            Self::ReloadSource => "reload-source",
            Self::RestartScene => "restart-scene",
            Self::ReattachDesktop => "reattach-desktop",
            Self::RescanLibrary => "rescan-library",
        }
    }

    /// Runtime invalidation the scope performs on the live pipeline.
    #[must_use]
    pub fn invalidates(self) -> InvalidationSet {
        match self {
            // Reattachment is host recovery with current settings; it supersedes no live job.
            Self::Redraw | Self::ReattachDesktop | Self::RescanLibrary => InvalidationSet::EMPTY,
            Self::ReloadSource => InvalidationSet::of(&[InvalidationClass::SourceDecoder]),
            Self::RestartScene => InvalidationSet::of(&[InvalidationClass::SceneState]),
        }
    }
}

impl fmt::Display for RefreshScope {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.name())
    }
}

/// An unrecognized refresh scope name. There is no catch-all or Explorer-refresh alias.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UnknownRefreshScope;

impl fmt::Display for UnknownRefreshScope {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(
            "unknown refresh scope; expected redraw, reload-source, restart-scene, \
             reattach-desktop or rescan-library",
        )
    }
}

impl std::error::Error for UnknownRefreshScope {}

impl FromStr for RefreshScope {
    type Err = UnknownRefreshScope;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|scope| scope.name() == name)
            .ok_or(UnknownRefreshScope)
    }
}

/// What `restart-scene` resets. Package import and library state are never part of a restart.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RestartPolicy {
    /// Draw a new seed instead of replaying the current one.
    pub reseed: bool,
    /// Reset scene time to zero.
    pub reset_time: bool,
    /// Clear accumulated history such as trails or feedback buffers.
    pub clear_history: bool,
}

impl Default for RestartPolicy {
    fn default() -> Self {
        Self {
            reseed: false,
            reset_time: true,
            clear_history: true,
        }
    }
}

/// A subsystem's explicit failure category.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SubsystemError {
    /// The operation is not permitted (policy or permission).
    Denied,
    /// The resource is missing or temporarily inaccessible.
    Unavailable,
    /// The resource exists but failed validation.
    Invalid,
    /// The subsystem is in a state where the operation is not valid.
    InvalidState,
    /// The operation started and failed.
    Failed,
}

/// Local library rescan summary.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct LibraryScanSummary {
    /// Local packages whose metadata was discovered or refreshed.
    pub packages: usize,
}

/// Subsystem operations a controller exposes to refresh. Each method must touch only its own
/// subsystem; [`RefreshController`] guarantees which methods each scope calls.
pub trait RefreshSubsystems {
    /// Presents the current frame and uniforms again, without decoding or advancing time.
    fn present_current(&mut self) -> Result<(), SubsystemError>;
    /// Re-reads and validates the active local source into a staged candidate; no swap.
    fn stage_source(&mut self) -> Result<(), SubsystemError>;
    /// Atomically swaps the validated candidate in.
    fn commit_source(&mut self) -> Result<(), SubsystemError>;
    /// Drops a staged candidate; the last valid source stays active.
    fn discard_staged_source(&mut self);
    /// Resets scene seed/time/history as requested.
    fn restart_scene(&mut self, policy: RestartPolicy) -> Result<(), SubsystemError>;
    /// Rebuilds the native host/surface relationship with current settings.
    fn reattach_host(&mut self) -> Result<(), SubsystemError>;
    /// Recreates the lost GPU device and its surface resources with current settings.
    fn recreate_device(&mut self) -> Result<(), SubsystemError>;
    /// Rescans managed local library roots only. Implementations receive no network capability
    /// and must not fetch a remote catalog.
    fn rescan_local_library(&mut self) -> Result<LibraryScanSummary, SubsystemError>;
}

/// A host-health event reported by the native owner.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HostHealthEvent {
    /// The desktop shell restarted (for example Explorer); the surface parent is gone.
    ShellRestarted,
    /// The native surface was destroyed or detached.
    SurfaceLost,
    /// The GPU device was lost or reset.
    GpuDeviceLost,
}

/// The cause of an ongoing recovery.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoveryCause {
    /// Shell restart or surface loss.
    HostDetached,
    /// GPU device loss.
    GpuDeviceLost,
}

/// Bounded host recovery state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoveryState {
    /// The host is attached and presenting.
    Healthy,
    /// Recovery is in progress; `attempts` failed so far.
    Recovering { cause: RecoveryCause, attempts: u8 },
    /// Automatic recovery stopped after the attempt or incident bound. Only an explicit
    /// `reattach-desktop` refresh retries.
    Exhausted { cause: RecoveryCause, attempts: u8 },
}

/// Bounds for host recovery.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RecoveryLimits {
    /// Failed automatic attempts per incident before recovery is exhausted.
    pub max_attempts: u8,
    /// Incidents tolerated inside `incident_window` before recovery is exhausted.
    pub max_incidents: usize,
    /// Window for counting repeated shell restarts or device losses.
    pub incident_window: Duration,
}

impl Default for RecoveryLimits {
    fn default() -> Self {
        Self {
            max_attempts: 3,
            max_incidents: 5,
            incident_window: Duration::from_secs(60),
        }
    }
}

/// A host recovery action routed to the host, never to the source pipeline.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoveryAction {
    /// Rebuild the host/surface relationship.
    ReattachHost,
    /// Recreate the GPU device, then its surfaces.
    RecreateDevice,
}

impl RecoveryCause {
    const fn action(self) -> RecoveryAction {
        match self {
            Self::HostDetached => RecoveryAction::ReattachHost,
            Self::GpuDeviceLost => RecoveryAction::RecreateDevice,
        }
    }
}

/// Bounded host-health recovery bookkeeping.
#[derive(Debug)]
pub struct HostRecovery {
    limits: RecoveryLimits,
    state: RecoveryState,
    incidents: VecDeque<Duration>,
}

impl HostRecovery {
    /// Creates healthy recovery bookkeeping.
    #[must_use]
    pub fn new(limits: RecoveryLimits) -> Self {
        Self {
            limits,
            state: RecoveryState::Healthy,
            incidents: VecDeque::with_capacity(limits.max_incidents.saturating_add(1)),
        }
    }

    /// Current recovery state.
    #[must_use]
    pub const fn state(&self) -> RecoveryState {
        self.state
    }

    /// Records a health event and returns the action to run, if automatic recovery may proceed.
    pub fn on_event(&mut self, event: HostHealthEvent, now: Duration) -> Option<RecoveryAction> {
        let cause = match event {
            HostHealthEvent::ShellRestarted | HostHealthEvent::SurfaceLost => {
                RecoveryCause::HostDetached
            }
            HostHealthEvent::GpuDeviceLost => RecoveryCause::GpuDeviceLost,
        };
        match self.state {
            RecoveryState::Exhausted {
                cause: current,
                attempts,
            } => {
                // A GPU loss upgrades the cause so a manual retry recreates the device.
                self.state = RecoveryState::Exhausted {
                    cause: Self::stronger(current, cause),
                    attempts,
                };
                return None;
            }
            RecoveryState::Recovering {
                cause: current,
                attempts,
            } => {
                // The same incident is still being recovered; a GPU loss upgrades its cause.
                let cause = Self::stronger(current, cause);
                self.state = RecoveryState::Recovering { cause, attempts };
                return Some(cause.action());
            }
            RecoveryState::Healthy => {}
        }
        while self
            .incidents
            .front()
            .is_some_and(|at| now.saturating_sub(*at) > self.limits.incident_window)
        {
            self.incidents.pop_front();
        }
        self.incidents.push_back(now);
        if self.incidents.len() > self.limits.max_incidents {
            self.incidents.pop_front();
            self.state = RecoveryState::Exhausted { cause, attempts: 0 };
            return None;
        }
        self.state = RecoveryState::Recovering { cause, attempts: 0 };
        Some(cause.action())
    }

    /// Records the result of a recovery action and returns the new state.
    pub fn record(&mut self, succeeded: bool) -> RecoveryState {
        let (cause, attempts) = match self.state {
            RecoveryState::Healthy => return self.state,
            RecoveryState::Recovering { cause, attempts }
            | RecoveryState::Exhausted { cause, attempts } => (cause, attempts),
        };
        self.state = if succeeded {
            RecoveryState::Healthy
        } else {
            let attempts = attempts.saturating_add(1);
            if attempts >= self.limits.max_attempts {
                RecoveryState::Exhausted { cause, attempts }
            } else {
                RecoveryState::Recovering { cause, attempts }
            }
        };
        self.state
    }

    /// An explicit user `reattach-desktop`: one more attempt, even when exhausted.
    fn manual_action(&mut self) -> RecoveryAction {
        match self.state {
            RecoveryState::Healthy => {
                self.state = RecoveryState::Recovering {
                    cause: RecoveryCause::HostDetached,
                    attempts: 0,
                };
                RecoveryAction::ReattachHost
            }
            RecoveryState::Recovering { cause, .. } => cause.action(),
            RecoveryState::Exhausted { cause, attempts } => {
                // Keep the failure count; a failed manual retry stays exhausted.
                self.state = RecoveryState::Recovering {
                    cause,
                    attempts: attempts.min(self.limits.max_attempts.saturating_sub(1)),
                };
                cause.action()
            }
        }
    }

    const fn stronger(left: RecoveryCause, right: RecoveryCause) -> RecoveryCause {
        match (left, right) {
            (RecoveryCause::GpuDeviceLost, _) | (_, RecoveryCause::GpuDeviceLost) => {
                RecoveryCause::GpuDeviceLost
            }
            _ => RecoveryCause::HostDetached,
        }
    }
}

/// One refresh request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RefreshRequest {
    /// The requested scope.
    pub scope: RefreshScope,
    /// The settings revision the issuer observed, if it acts on a settings view.
    pub expected_settings_revision: Option<u64>,
}

impl RefreshRequest {
    /// A request without a revision expectation.
    #[must_use]
    pub const fn new(scope: RefreshScope) -> Self {
        Self {
            scope,
            expected_settings_revision: None,
        }
    }

    /// A request issued from a settings view at `revision`.
    #[must_use]
    pub const fn at_revision(scope: RefreshScope, revision: u64) -> Self {
        Self {
            scope,
            expected_settings_revision: Some(revision),
        }
    }
}

/// What a successful refresh did.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RefreshOutcome {
    /// Current state was presented again.
    Redrawn,
    /// A validated source replaced the active one; the host may still be recovering.
    SourceReloaded { host: RecoveryState },
    /// Scene state was reset per policy.
    SceneRestarted(RestartPolicy),
    /// The host relationship was rebuilt with the named action.
    HostReattached(RecoveryAction),
    /// Local library metadata was rescanned.
    LibraryRescanned(LibraryScanSummary),
}

/// Explicit refresh failures. None of them falls back to a broader reset.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RefreshError {
    /// The issuer's settings view is older or newer than the committed revision.
    RevisionConflict { expected: u64, current: u64 },
    /// The host cannot present now; the recovery state says why.
    HostUnavailable(RecoveryState),
    /// The source candidate failed validation or could not be read; the last valid source stays.
    SourceRejected(SubsystemError),
    /// The scoped subsystem failed.
    Subsystem {
        scope: RefreshScope,
        error: SubsystemError,
    },
    /// Host recovery failed; the state is bounded.
    RecoveryFailed {
        error: SubsystemError,
        state: RecoveryState,
    },
    /// The live pipeline rejected the invalidation.
    Invalidation(InvalidationError),
}

impl fmt::Display for RefreshError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RevisionConflict { expected, current } => write!(
                formatter,
                "settings revision conflict: request observed {expected}, current is {current}"
            ),
            Self::HostUnavailable(state) => write!(formatter, "host unavailable: {state:?}"),
            Self::SourceRejected(error) => {
                write!(
                    formatter,
                    "source rejected ({error:?}); last valid source kept"
                )
            }
            Self::Subsystem { scope, error } => write!(formatter, "{scope} failed: {error:?}"),
            Self::RecoveryFailed { error, state } => {
                write!(
                    formatter,
                    "host recovery failed ({error:?}); state {state:?}"
                )
            }
            Self::Invalidation(error) => write!(formatter, "invalidation rejected: {error}"),
        }
    }
}

impl std::error::Error for RefreshError {}

/// Dispatches refresh scopes and host-health recovery against one live pipeline.
#[derive(Debug)]
pub struct RefreshController {
    live: LiveInvalidator,
    recovery: HostRecovery,
    restart_policy: RestartPolicy,
}

impl RefreshController {
    /// Creates a controller over an existing live invalidator.
    #[must_use]
    pub fn new(
        live: LiveInvalidator,
        limits: RecoveryLimits,
        restart_policy: RestartPolicy,
    ) -> Self {
        Self {
            live,
            recovery: HostRecovery::new(limits),
            restart_policy,
        }
    }

    /// The live invalidation pipeline.
    #[must_use]
    pub const fn live(&self) -> &LiveInvalidator {
        &self.live
    }

    /// Mutable access for settings edits and job completion.
    pub fn live_mut(&mut self) -> &mut LiveInvalidator {
        &mut self.live
    }

    /// Current host recovery state.
    #[must_use]
    pub const fn recovery(&self) -> RecoveryState {
        self.recovery.state()
    }

    /// Updates the user's restart policy (a committed setting).
    pub fn set_restart_policy(&mut self, policy: RestartPolicy) {
        self.restart_policy = policy;
    }

    /// Runs one refresh scope. Validation (revision, host health) happens before any subsystem
    /// call; each scope calls only its documented subsystem operations.
    pub fn dispatch<S: RefreshSubsystems>(
        &mut self,
        request: RefreshRequest,
        subsystems: &mut S,
        now: Duration,
    ) -> Result<RefreshOutcome, RefreshError> {
        let current = self.live.settings().revision();
        if let Some(expected) = request.expected_settings_revision
            && expected != current
        {
            return Err(RefreshError::RevisionConflict { expected, current });
        }
        match request.scope {
            RefreshScope::Redraw => {
                if self.recovery.state() != RecoveryState::Healthy {
                    return Err(RefreshError::HostUnavailable(self.recovery.state()));
                }
                subsystems
                    .present_current()
                    .map_err(|error| Self::subsystem(request.scope, error))?;
                Ok(RefreshOutcome::Redrawn)
            }
            RefreshScope::ReloadSource => {
                if let Err(error) = subsystems.stage_source() {
                    subsystems.discard_staged_source();
                    return Err(RefreshError::SourceRejected(error));
                }
                // Stale decodes and conversions of the old bytes must not land after the swap.
                if let Err(error) = self.live.invalidate(request.scope.invalidates(), now) {
                    subsystems.discard_staged_source();
                    return Err(RefreshError::Invalidation(error));
                }
                if let Err(error) = subsystems.commit_source() {
                    subsystems.discard_staged_source();
                    return Err(RefreshError::SourceRejected(error));
                }
                Ok(RefreshOutcome::SourceReloaded {
                    host: self.recovery.state(),
                })
            }
            RefreshScope::RestartScene => {
                let policy = self.restart_policy;
                subsystems
                    .restart_scene(policy)
                    .map_err(|error| Self::subsystem(request.scope, error))?;
                self.live
                    .invalidate(request.scope.invalidates(), now)
                    .map_err(RefreshError::Invalidation)?;
                Ok(RefreshOutcome::SceneRestarted(policy))
            }
            RefreshScope::ReattachDesktop => {
                let action = self.recovery.manual_action();
                self.run_recovery(action, subsystems)
                    .map(RefreshOutcome::HostReattached)
            }
            RefreshScope::RescanLibrary => subsystems
                .rescan_local_library()
                .map(RefreshOutcome::LibraryRescanned)
                .map_err(|error| Self::subsystem(request.scope, error)),
        }
    }

    /// Handles a native host-health event. Shell/surface loss reattaches the host and GPU loss
    /// recreates the device; neither reloads the source nor changes the assignment or settings.
    /// Returns `Ok(None)` when automatic recovery is exhausted.
    pub fn handle_host_event<S: RefreshSubsystems>(
        &mut self,
        event: HostHealthEvent,
        subsystems: &mut S,
        now: Duration,
    ) -> Result<Option<RecoveryAction>, RefreshError> {
        let Some(action) = self.recovery.on_event(event, now) else {
            return Ok(None);
        };
        self.run_recovery(action, subsystems).map(Some)
    }

    fn run_recovery<S: RefreshSubsystems>(
        &mut self,
        action: RecoveryAction,
        subsystems: &mut S,
    ) -> Result<RecoveryAction, RefreshError> {
        let result = match action {
            RecoveryAction::ReattachHost => subsystems.reattach_host(),
            RecoveryAction::RecreateDevice => subsystems.recreate_device(),
        };
        let state = self.recovery.record(result.is_ok());
        result
            .map(|()| action)
            .map_err(|error| RefreshError::RecoveryFailed { error, state })
    }

    const fn subsystem(scope: RefreshScope, error: SubsystemError) -> RefreshError {
        RefreshError::Subsystem { scope, error }
    }
}
