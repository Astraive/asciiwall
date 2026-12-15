//! Opt-in per-user autostart, crash-loop suppression, and safe-mode launch policy (PWR-004).
//!
//! This module is portable policy; it performs no native calls. A desktop host supplies:
//!
//! - an [`AutostartStore`] backed by the desktop's per-user startup mechanism (on Windows the
//!   current user's `Run` key). [`AutostartController`] refuses any store that is not per-user, so
//!   autostart never becomes a privileged or machine-wide daemon. Enabling, disabling, and removal
//!   touch only the startup entry: they never load the current scene, decoder, or host, so they keep
//!   working when the last assignment is corrupt or a media worker is hung.
//! - a persisted [`StartupGuard`] record. The guard counts launches that failed (or never finished)
//!   while restoring the same last assignment. After [`CrashLoopPolicy::threshold`] consecutive
//!   failures it suppresses automatic loading and every later launch opens safe mode until the user
//!   explicitly repairs ([`StartupGuard::user_repaired`]) or chooses a different assignment
//!   ([`StartupGuard::assignment_changed`]). Elapsed time alone never clears suppression, and the
//!   current package cannot influence the decision: startup ownership belongs to the user's
//!   installation, not to package content.
//! - an [`AttachBackoff`] that bounds how long an autostart launch waits for the desktop shell to
//!   become ready before giving up quietly.
//!
//! Safe mode ([`LaunchDecision::SafeMode`]) loads no last wallpaper; the host opens only its
//! controller so the user can repair, choose another wallpaper, disable autostart, or exit.
//!
//! # Persistence protocol
//!
//! The host MUST persist the guard after [`StartupGuard::decide`] returns
//! [`LaunchDecision::Restore`] and before it loads the assignment. A crash, forced kill, or logout
//! during restore then leaves `attempt_in_progress` set, and the next launch counts it as a failure.
//! The host persists again after [`StartupGuard::record_success`] or
//! [`StartupGuard::record_failure`]. An unreadable record opens safe mode rather than guessing.

use std::{fmt, time::Duration};

use serde::{Deserialize, Serialize};

/// Largest accepted assignment identity, in UTF-8 bytes.
pub const MAX_ASSIGNMENT_ID_BYTES: usize = 256;
/// Largest accepted persisted guard record, in bytes.
pub const MAX_GUARD_RECORD_BYTES: usize = 1024;
/// Largest supported crash-loop threshold.
pub const MAX_CRASH_LOOP_THRESHOLD: u32 = 16;
/// Largest accepted autostart entry name, in UTF-8 bytes.
pub const MAX_AUTOSTART_NAME_BYTES: usize = 64;
/// Largest accepted autostart command line, in UTF-8 bytes.
pub const MAX_AUTOSTART_COMMAND_BYTES: usize = 2048;
/// Largest number of attach attempts an [`AttachBackoff`] may allow.
pub const MAX_ATTACH_ATTEMPTS: u32 = 32;
/// Largest single attach backoff delay.
pub const MAX_ATTACH_DELAY: Duration = Duration::from_secs(30);

const GUARD_RECORD_VERSION: u32 = 1;

/// Opaque identity of the assignment a launch would restore, including its version.
///
/// A change of identity (another wallpaper, or a repaired/updated version of it) counts as the user
/// changing the assignment and clears crash-loop suppression.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct AssignmentId(String);

impl AssignmentId {
    /// Validates a bounded, printable identity.
    ///
    /// # Errors
    ///
    /// Returns [`StartupError::InvalidAssignment`] for an empty, oversized, or control-character
    /// identity.
    pub fn new(value: impl Into<String>) -> Result<Self, StartupError> {
        let value = value.into();
        if value.is_empty()
            || value.len() > MAX_ASSIGNMENT_ID_BYTES
            || value.chars().any(char::is_control)
        {
            return Err(StartupError::InvalidAssignment);
        }
        Ok(Self(value))
    }

    /// The identity text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// How many consecutive failed restores of one assignment are tolerated before suppression.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CrashLoopPolicy {
    threshold: u32,
}

impl CrashLoopPolicy {
    /// Documented default: three failed launches of the same assignment.
    pub const DEFAULT: Self = Self { threshold: 3 };

    /// Creates a policy with `1..=MAX_CRASH_LOOP_THRESHOLD` tolerated failures.
    ///
    /// # Errors
    ///
    /// Returns [`StartupError::InvalidPolicy`] outside that range.
    pub const fn new(threshold: u32) -> Result<Self, StartupError> {
        if threshold == 0 || threshold > MAX_CRASH_LOOP_THRESHOLD {
            return Err(StartupError::InvalidPolicy);
        }
        Ok(Self { threshold })
    }

    /// Consecutive failures that trigger suppression.
    #[must_use]
    pub const fn threshold(self) -> u32 {
        self.threshold
    }
}

impl Default for CrashLoopPolicy {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// What launched the process.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum LaunchRequest {
    /// Ordinary launch (user or per-user autostart): restore the last assignment if allowed.
    Normal,
    /// The user explicitly asked for safe mode.
    SafeMode,
}

/// Why a launch opened safe mode.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum SafeModeReason {
    /// The user requested safe mode.
    Requested,
    /// Repeated failed restores of the same assignment suppressed automatic loading.
    CrashLoopSuppressed {
        /// Consecutive failures recorded for the assignment.
        failures: u32,
    },
    /// The persisted guard record could not be read; the guard does not guess.
    GuardStateUnreadable,
    /// There is no last assignment to restore.
    NoAssignment,
}

/// Launch decision for the host.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LaunchDecision {
    /// Restore this assignment. Persist the guard before loading it.
    Restore(AssignmentId),
    /// Load no last wallpaper; open the controller only.
    SafeMode(SafeModeReason),
}

/// Persisted crash-loop guard for startup restoration.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct StartupGuard {
    assignment: Option<AssignmentId>,
    consecutive_failures: u32,
    attempt_in_progress: bool,
    suppressed: bool,
    unreadable: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct GuardRecord {
    version: u32,
    assignment: Option<String>,
    consecutive_failures: u32,
    attempt_in_progress: bool,
    suppressed: bool,
    unreadable: bool,
}

impl StartupGuard {
    /// A guard with no history.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The guard used when the persisted record exists but cannot be parsed. Every launch opens
    /// safe mode until the user repairs or chooses an assignment.
    #[must_use]
    pub fn unreadable() -> Self {
        Self {
            unreadable: true,
            ..Self::default()
        }
    }

    /// Loads a persisted record. `None` (no record yet) yields a fresh guard; a malformed, oversized,
    /// or unknown-version record yields [`StartupGuard::unreadable`].
    #[must_use]
    pub fn load(record: Option<&str>) -> Self {
        match record {
            None => Self::new(),
            Some(text) => Self::parse(text).unwrap_or_else(|_| Self::unreadable()),
        }
    }

    /// Parses a persisted record strictly.
    ///
    /// # Errors
    ///
    /// Returns [`StartupError::CorruptRecord`] for oversized, malformed, unknown-version, or
    /// out-of-range content.
    pub fn parse(text: &str) -> Result<Self, StartupError> {
        if text.len() > MAX_GUARD_RECORD_BYTES {
            return Err(StartupError::CorruptRecord);
        }
        let record: GuardRecord =
            serde_json::from_str(text).map_err(|_| StartupError::CorruptRecord)?;
        if record.version != GUARD_RECORD_VERSION
            || record.consecutive_failures > MAX_CRASH_LOOP_THRESHOLD
        {
            return Err(StartupError::CorruptRecord);
        }
        let assignment = record
            .assignment
            .map(AssignmentId::new)
            .transpose()
            .map_err(|_| StartupError::CorruptRecord)?;
        Ok(Self {
            assignment,
            consecutive_failures: record.consecutive_failures,
            attempt_in_progress: record.attempt_in_progress,
            suppressed: record.suppressed,
            unreadable: record.unreadable,
        })
    }

    /// Serializes the bounded record the host persists.
    #[must_use]
    pub fn to_record(&self) -> String {
        let record = GuardRecord {
            version: GUARD_RECORD_VERSION,
            assignment: self.assignment.as_ref().map(|id| id.0.clone()),
            consecutive_failures: self.consecutive_failures,
            attempt_in_progress: self.attempt_in_progress,
            suppressed: self.suppressed,
            unreadable: self.unreadable,
        };
        // Serializing plain scalars and strings cannot fail.
        serde_json::to_string(&record).unwrap_or_default()
    }

    /// Decides this launch and, for [`LaunchDecision::Restore`], marks an attempt in progress.
    ///
    /// An attempt left in progress by the previous launch (crash, forced kill, or logout during
    /// restore) is counted as a failure first. A different `current` assignment than the one the
    /// failures were recorded for clears the history.
    pub fn decide(
        &mut self,
        request: LaunchRequest,
        current: Option<&AssignmentId>,
        policy: CrashLoopPolicy,
    ) -> LaunchDecision {
        if self.unreadable {
            return LaunchDecision::SafeMode(SafeModeReason::GuardStateUnreadable);
        }
        if self.assignment.as_ref() != current {
            self.reset(current.cloned());
        }
        if self.attempt_in_progress {
            self.attempt_in_progress = false;
            self.count_failure(policy);
        }
        if request == LaunchRequest::SafeMode {
            return LaunchDecision::SafeMode(SafeModeReason::Requested);
        }
        let Some(assignment) = current else {
            return LaunchDecision::SafeMode(SafeModeReason::NoAssignment);
        };
        if self.suppressed || self.consecutive_failures >= policy.threshold {
            self.suppressed = true;
            return LaunchDecision::SafeMode(SafeModeReason::CrashLoopSuppressed {
                failures: self.consecutive_failures,
            });
        }
        self.attempt_in_progress = true;
        LaunchDecision::Restore(assignment.clone())
    }

    /// The restore reached steady state: clear the failure count.
    pub fn record_success(&mut self) {
        self.attempt_in_progress = false;
        self.consecutive_failures = 0;
    }

    /// The restore failed (attach, preparation, or activation). Suppresses at the threshold.
    pub fn record_failure(&mut self, policy: CrashLoopPolicy) {
        self.attempt_in_progress = false;
        self.count_failure(policy);
    }

    /// The user explicitly repaired the assignment or asked to retry it: clear suppression.
    pub fn user_repaired(&mut self) {
        let assignment = self.assignment.take();
        self.reset(assignment);
    }

    /// The user chose another assignment (or none): clear history for the new choice.
    pub fn assignment_changed(&mut self, assignment: Option<AssignmentId>) {
        self.reset(assignment);
    }

    /// Whether automatic loading is suppressed.
    #[must_use]
    pub fn is_suppressed(&self) -> bool {
        self.suppressed || self.unreadable
    }

    /// Consecutive failures recorded for the tracked assignment.
    #[must_use]
    pub fn consecutive_failures(&self) -> u32 {
        self.consecutive_failures
    }

    /// Whether a restore attempt is marked in progress.
    #[must_use]
    pub fn attempt_in_progress(&self) -> bool {
        self.attempt_in_progress
    }

    /// The assignment the history belongs to.
    #[must_use]
    pub fn assignment(&self) -> Option<&AssignmentId> {
        self.assignment.as_ref()
    }

    fn count_failure(&mut self, policy: CrashLoopPolicy) {
        self.consecutive_failures = self
            .consecutive_failures
            .saturating_add(1)
            .min(MAX_CRASH_LOOP_THRESHOLD);
        if self.consecutive_failures >= policy.threshold {
            self.suppressed = true;
        }
    }

    fn reset(&mut self, assignment: Option<AssignmentId>) {
        *self = Self {
            assignment,
            ..Self::default()
        };
    }
}

/// Bounded exponential backoff for attaching after the desktop becomes ready.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AttachBackoff {
    initial: Duration,
    max_delay: Duration,
    max_attempts: u32,
    attempts: u32,
}

impl AttachBackoff {
    /// Creates a backoff that doubles from `initial` up to `max_delay`, for `max_attempts` tries.
    ///
    /// # Errors
    ///
    /// Returns [`StartupError::InvalidPolicy`] for a zero initial delay, `max_delay` below
    /// `initial` or above [`MAX_ATTACH_DELAY`], or attempts outside `1..=MAX_ATTACH_ATTEMPTS`.
    pub fn new(
        initial: Duration,
        max_delay: Duration,
        max_attempts: u32,
    ) -> Result<Self, StartupError> {
        if initial.is_zero()
            || max_delay < initial
            || max_delay > MAX_ATTACH_DELAY
            || max_attempts == 0
            || max_attempts > MAX_ATTACH_ATTEMPTS
        {
            return Err(StartupError::InvalidPolicy);
        }
        Ok(Self {
            initial,
            max_delay,
            max_attempts,
            attempts: 0,
        })
    }

    /// The delay before the next attempt, or `None` once every attempt is used.
    pub fn next_delay(&mut self) -> Option<Duration> {
        if self.attempts >= self.max_attempts {
            return None;
        }
        let delay = self.delay_for(self.attempts);
        self.attempts += 1;
        Some(delay)
    }

    /// Attempts consumed so far.
    #[must_use]
    pub const fn attempts(&self) -> u32 {
        self.attempts
    }

    /// Upper bound on the total wait across every attempt.
    #[must_use]
    pub fn total_budget(&self) -> Duration {
        (0..self.max_attempts)
            .map(|index| self.delay_for(index))
            .sum()
    }

    fn delay_for(&self, index: u32) -> Duration {
        let factor = 1_u32.checked_shl(index.min(31)).unwrap_or(u32::MAX);
        self.initial
            .checked_mul(factor)
            .map_or(self.max_delay, |delay| delay.min(self.max_delay))
    }
}

/// Which accounts a startup mechanism applies to.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum StartupScope {
    /// The signed-in user only (Windows `HKCU\...\Run`, XDG autostart, login items).
    CurrentUser,
    /// Every user or a system service; requires privilege and is never used.
    Machine,
}

/// A validated per-user startup entry.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct AutostartEntry {
    name: String,
    command: String,
}

impl AutostartEntry {
    /// Validates a bounded entry name and command line.
    ///
    /// # Errors
    ///
    /// Returns [`StartupError::InvalidEntry`] for empty, oversized, or control-character text, or a
    /// name containing a path separator.
    pub fn new(name: impl Into<String>, command: impl Into<String>) -> Result<Self, StartupError> {
        let name = name.into();
        let command = command.into();
        let name_ok = !name.is_empty()
            && name.len() <= MAX_AUTOSTART_NAME_BYTES
            && !name.contains(['\\', '/'])
            && !name.chars().any(char::is_control);
        let command_ok = !command.trim().is_empty()
            && command.len() <= MAX_AUTOSTART_COMMAND_BYTES
            && !command.chars().any(char::is_control);
        if !name_ok || !command_ok {
            return Err(StartupError::InvalidEntry);
        }
        Ok(Self { name, command })
    }

    /// The entry name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The command line the desktop runs at login.
    #[must_use]
    pub fn command(&self) -> &str {
        &self.command
    }
}

/// Per-user startup mechanism supplied by the platform host.
pub trait AutostartStore {
    /// The scope this store writes to.
    fn scope(&self) -> StartupScope;
    /// Reads the command registered under `name`.
    ///
    /// # Errors
    ///
    /// Returns [`AutostartError`] when the mechanism cannot be read.
    fn read(&self, name: &str) -> Result<Option<String>, AutostartError>;
    /// Registers or replaces the command under `name`.
    ///
    /// # Errors
    ///
    /// Returns [`AutostartError`] when the mechanism cannot be written.
    fn write(&mut self, name: &str, command: &str) -> Result<(), AutostartError>;
    /// Removes `name`; returns whether an entry existed.
    ///
    /// # Errors
    ///
    /// Returns [`AutostartError`] when the mechanism cannot be written.
    fn delete(&mut self, name: &str) -> Result<bool, AutostartError>;
}

/// Current registration state.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AutostartStatus {
    /// No entry is registered.
    Disabled,
    /// This installation's entry is registered.
    Enabled,
    /// An entry with this name exists but runs a different command (moved or stale install).
    Mismatched(String),
}

/// Autostart failures, distinguishing denied, unavailable, invalid, and unknown outcomes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AutostartError {
    /// The store is machine-wide or privileged; AsciiWall never registers there.
    PrivilegedScope,
    /// The platform denied access.
    Denied,
    /// The startup mechanism is not available in this session.
    Unavailable,
    /// A write did not read back as written.
    VerificationFailed,
    /// Any other platform failure, with a bounded description.
    Unknown(String),
}

impl fmt::Display for AutostartError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PrivilegedScope => {
                formatter.write_str("autostart is per-user only; machine-wide startup is refused")
            }
            Self::Denied => formatter.write_str("access to the per-user startup entry was denied"),
            Self::Unavailable => {
                formatter.write_str("the per-user startup mechanism is unavailable")
            }
            Self::VerificationFailed => {
                formatter.write_str("the startup entry did not read back as written")
            }
            Self::Unknown(detail) => write!(formatter, "startup entry update failed: {detail}"),
        }
    }
}

impl std::error::Error for AutostartError {}

/// Enables, disables, and removes the per-user startup entry.
///
/// It depends only on the store and the entry: no scene, decoder, package, or host is touched.
#[derive(Debug)]
pub struct AutostartController<S> {
    store: S,
    entry: AutostartEntry,
}

impl<S: AutostartStore> AutostartController<S> {
    /// Creates a controller for `entry` on a per-user `store`.
    ///
    /// # Errors
    ///
    /// Returns [`AutostartError::PrivilegedScope`] for a machine-wide store.
    pub fn new(store: S, entry: AutostartEntry) -> Result<Self, AutostartError> {
        if store.scope() != StartupScope::CurrentUser {
            return Err(AutostartError::PrivilegedScope);
        }
        Ok(Self { store, entry })
    }

    /// Registers the entry and verifies it reads back.
    ///
    /// # Errors
    ///
    /// Returns the store's error, or [`AutostartError::VerificationFailed`].
    pub fn enable(&mut self) -> Result<(), AutostartError> {
        self.store.write(self.entry.name(), self.entry.command())?;
        match self.store.read(self.entry.name())? {
            Some(command) if command == self.entry.command() => Ok(()),
            _ => Err(AutostartError::VerificationFailed),
        }
    }

    /// Removes the entry, whatever command it holds; idempotent. Returns whether one existed.
    ///
    /// # Errors
    ///
    /// Returns the store's error, or [`AutostartError::VerificationFailed`].
    pub fn disable(&mut self) -> Result<bool, AutostartError> {
        let existed = self.store.delete(self.entry.name())?;
        if self.store.read(self.entry.name())?.is_some() {
            return Err(AutostartError::VerificationFailed);
        }
        Ok(existed)
    }

    /// Uninstall path: same as [`Self::disable`]; kept separate so removal never depends on UI or
    /// scene state.
    ///
    /// # Errors
    ///
    /// Returns the store's error, or [`AutostartError::VerificationFailed`].
    pub fn remove(&mut self) -> Result<bool, AutostartError> {
        self.disable()
    }

    /// APP-001 upgrade of a self-registered entry: when the entry still runs exactly
    /// `legacy_command` (this installation's command under the executable's pre-rename name), it
    /// is rewritten to this entry's command and verified. Any other command, such as another
    /// installation's or a user's own edit, is left untouched. Returns whether it migrated.
    ///
    /// # Errors
    ///
    /// Returns the store's error, or [`AutostartError::VerificationFailed`].
    pub fn migrate_from(&mut self, legacy_command: &str) -> Result<bool, AutostartError> {
        match self.store.read(self.entry.name())? {
            Some(command) if command == legacy_command && command != self.entry.command() => {
                self.enable()?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// Reads the registration state.
    ///
    /// # Errors
    ///
    /// Returns the store's error.
    pub fn status(&self) -> Result<AutostartStatus, AutostartError> {
        Ok(match self.store.read(self.entry.name())? {
            None => AutostartStatus::Disabled,
            Some(command) if command == self.entry.command() => AutostartStatus::Enabled,
            Some(command) => AutostartStatus::Mismatched(command),
        })
    }

    /// The managed entry.
    #[must_use]
    pub fn entry(&self) -> &AutostartEntry {
        &self.entry
    }

    /// The underlying store.
    #[must_use]
    pub fn store(&self) -> &S {
        &self.store
    }

    /// Returns the underlying store.
    #[must_use]
    pub fn into_store(self) -> S {
        self.store
    }
}

/// Invalid startup input.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum StartupError {
    /// An assignment identity is empty, oversized, or contains control characters.
    InvalidAssignment,
    /// A policy bound is out of range.
    InvalidPolicy,
    /// A persisted guard record is malformed.
    CorruptRecord,
    /// An autostart entry name or command is invalid.
    InvalidEntry,
}

impl fmt::Display for StartupError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::InvalidAssignment => "invalid startup assignment identity",
            Self::InvalidPolicy => "startup policy bound out of range",
            Self::CorruptRecord => "startup guard record is corrupt",
            Self::InvalidEntry => "invalid autostart entry",
        })
    }
}

impl std::error::Error for StartupError {}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(text: &str) -> AssignmentId {
        AssignmentId::new(text).unwrap()
    }

    #[test]
    fn assignment_and_entry_validation_is_bounded() {
        assert!(AssignmentId::new("").is_err());
        assert!(AssignmentId::new("a\nb").is_err());
        assert!(AssignmentId::new("x".repeat(MAX_ASSIGNMENT_ID_BYTES + 1)).is_err());
        assert!(AutostartEntry::new("a/b", "cmd").is_err());
        assert!(AutostartEntry::new("AsciiWall", " ").is_err());
        assert!(CrashLoopPolicy::new(0).is_err());
        assert!(CrashLoopPolicy::new(MAX_CRASH_LOOP_THRESHOLD + 1).is_err());
    }

    #[test]
    fn record_round_trips_and_rejects_corruption() {
        let mut guard = StartupGuard::new();
        let wallpaper = id("scene:particles@1");
        guard.decide(
            LaunchRequest::Normal,
            Some(&wallpaper),
            CrashLoopPolicy::DEFAULT,
        );
        let restored = StartupGuard::parse(&guard.to_record()).unwrap();
        assert_eq!(restored, guard);
        assert_eq!(StartupGuard::load(Some("{")), StartupGuard::unreadable());
        assert_eq!(
            StartupGuard::load(Some(&"x".repeat(MAX_GUARD_RECORD_BYTES + 1))),
            StartupGuard::unreadable()
        );
        let future = guard.to_record().replace("\"version\":1", "\"version\":2");
        assert!(StartupGuard::parse(&future).is_err());
    }

    #[test]
    fn backoff_doubles_caps_and_stops() {
        let mut backoff =
            AttachBackoff::new(Duration::from_millis(100), Duration::from_millis(350), 4).unwrap();
        assert_eq!(
            backoff.total_budget(),
            Duration::from_millis(100 + 200 + 350 + 350)
        );
        let delays: Vec<_> = std::iter::from_fn(|| backoff.next_delay()).collect();
        assert_eq!(
            delays,
            [100, 200, 350, 350].map(Duration::from_millis).to_vec()
        );
        assert_eq!(backoff.next_delay(), None);
        assert!(AttachBackoff::new(Duration::ZERO, Duration::from_secs(1), 1).is_err());
        assert!(AttachBackoff::new(Duration::from_secs(1), Duration::from_secs(31), 1).is_err());
    }
}
