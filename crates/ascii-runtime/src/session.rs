//! Portable session, power, display, and shell lifecycle (PWR-001, PWR-002).
//!
//! [`SessionLifecycle`] translates session, power, and display notifications into
//! [`PauseArbiter`](crate::power::PauseArbiter) reasons. It stamps each forwarded signal with its
//! own monotonically increasing sequence, so it must be the only producer of the global
//! [`PauseReason::SessionLocked`], [`PauseReason::SystemSuspend`], and global
//! [`PauseReason::DisplaySleep`] keys. Lock, disconnect (fast user switch or remote disconnect)
//! and the secure desktop (login, UAC) are independent facts folded into the one lock reason, so
//! an unlock never clears a disconnect and vice versa.
//!
//! Resume does not clear the suspend reason: the host must reprobe topology and capabilities
//! first and then report [`SessionSignal::ReprobeCompleted`]. Until then presentation stays
//! suspended, so stale handles or capabilities are never used after wake. A wake whose suspend
//! notification was missed still asserts the suspend reason.
//!
//! [`LifecycleCoordinator`] (PWR-002) builds the safety contract on top of that translation. It
//! owns the arbiter and is the only producer of the global [`PauseReason::InvalidHost`] and
//! [`PauseReason::HostFault`] keys. It performs no native calls and never blocks: every method
//! returns synchronously with the work the host must do, so the host can acknowledge OS sleep,
//! lock, and logout immediately and never keeps the system awake for a transition or render.
//!
//! * **Presentation gate.** Decode requests, frames, and job completions carry a
//!   [`LifecycleEpoch`]. Any lock, suspend, display sleep, disconnect, secure desktop, shell or
//!   compositor loss, or stop closes the gate and advances the epoch before the method returns,
//!   so no frame after the notification is admitted and no completion started earlier can
//!   publish to a destroyed or retired surface.
//! * **Observer feeds.** Closing the gate stops every running feed and requests that window and
//!   input histories be cleared. Reopening never restarts a feed by itself: the host must
//!   revalidate permissions, and only feeds that were running before the block *and* are still
//!   granted restart. A feed that was never granted, or whose grant was withdrawn meanwhile,
//!   stays off.
//! * **Resume.** Wake requires a reprobe whose topology generation is newer than the one seen
//!   before suspend. Reopening rebases the frame clock at the reopen instant, so the first frame
//!   delta is zero and later deltas are clamped; missed hours are never simulated or decoded.
//! * **Shell recovery.** Explorer, compositor, or display-manager loss is an invalid-host pause
//!   that retires native leases and schedules a bounded, backed-off, stoppable recovery. A
//!   recovery attempt belongs to one epoch; a stale attempt cannot clear a newer loss.
//! * **Session isolation.** Writable IPC is authorized only for the owning user session and is
//!   revoked on every disconnect, so a session or user switch never inherits a writer.
//! * **Exit.** Only a normal user stop on a healthy, unblocked host may animate; forced stop,
//!   permission loss, OS shutdown, and crash take the immediate path.

use core::{fmt, num::NonZeroU64};

use crate::StopKind;
use crate::cancel::CancelReason;
use crate::clock::MonoTime;
use crate::pause::{PlaybackPositionPolicy, ResumeClock, ResumePlan};
use crate::power::{
    ArbiterError, ObserverDirective, PauseArbiter, PauseReason, PowerResponses, ReasonScope,
    SignalOutcome,
};
use crate::transition::HostHealth;

/// One session, power, or display lifecycle notification.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum SessionSignal {
    /// The session was locked.
    Locked,
    /// The session was unlocked.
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
    /// The session was switched away from (fast user switch) or its remote client disconnected.
    Disconnected,
    /// The session was switched back to or its remote client reconnected. The host must
    /// reprobe because the console or remote topology may differ.
    Reconnected,
    /// A secure desktop (login, UAC, credential prompt) replaced the user desktop.
    SecureDesktopEntered,
    /// The secure desktop closed and the user desktop is active again.
    SecureDesktopLeft,
}

impl SessionSignal {
    /// Returns true when the signal makes presentation unsafe until a matching clear.
    #[must_use]
    pub const fn is_blocking(self) -> bool {
        matches!(
            self,
            Self::Locked
                | Self::Suspending
                | Self::Resumed
                | Self::DisplayOff
                | Self::Disconnected
                | Self::SecureDesktopEntered
        )
    }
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
    locked: bool,
    disconnected: bool,
    secure_desktop: bool,
}

impl SessionLifecycle {
    /// Creates a translator starting at sequence zero.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            next_sequence: 0,
            awaiting_reprobe: false,
            locked: false,
            disconnected: false,
            secure_desktop: false,
        }
    }

    /// Returns true after wake until a reprobe is reported.
    #[must_use]
    pub const fn awaiting_reprobe(&self) -> bool {
        self.awaiting_reprobe
    }

    /// Returns true while the session is locked, disconnected, or on a secure desktop.
    #[must_use]
    pub const fn session_blocked(&self) -> bool {
        self.locked || self.disconnected || self.secure_desktop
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
        let mut reprobe_required = false;
        let (reason, present) = match signal {
            SessionSignal::Locked
            | SessionSignal::Unlocked
            | SessionSignal::Disconnected
            | SessionSignal::Reconnected
            | SessionSignal::SecureDesktopEntered
            | SessionSignal::SecureDesktopLeft => {
                match signal {
                    SessionSignal::Locked => self.locked = true,
                    SessionSignal::Unlocked => self.locked = false,
                    SessionSignal::Disconnected => self.disconnected = true,
                    SessionSignal::Reconnected => {
                        self.disconnected = false;
                        reprobe_required = true;
                    }
                    SessionSignal::SecureDesktopEntered => self.secure_desktop = true,
                    _ => self.secure_desktop = false,
                }
                (PauseReason::SessionLocked, self.session_blocked())
            }
            SessionSignal::Suspending => {
                self.awaiting_reprobe = false;
                (PauseReason::SystemSuspend, true)
            }
            SessionSignal::Resumed => {
                // Assert suspend even if the suspend notification itself was missed, so a wake
                // can never present with stale handles before the reprobe.
                self.awaiting_reprobe = true;
                reprobe_required = true;
                (PauseReason::SystemSuspend, true)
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
            reprobe_required,
        })
    }
}

/// Presentation epoch. Work stamped with an older epoch is stale and must never publish.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct LifecycleEpoch(u64);

impl LifecycleEpoch {
    /// Raw epoch value for diagnostics.
    #[must_use]
    pub const fn value(self) -> u64 {
        self.0
    }
}

/// One window or input observer feed that must not cross a lock or session boundary.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum ObserverFeed {
    /// Global pointer position.
    PointerPosition,
    /// Pointer button state.
    PointerButtons,
    /// Window rectangles above the wallpaper.
    WindowRectangles,
    /// Window state (minimized, fullscreen, cloaked).
    WindowState,
}

impl ObserverFeed {
    /// Every feed.
    pub const ALL: [Self; 4] = [
        Self::PointerPosition,
        Self::PointerButtons,
        Self::WindowRectangles,
        Self::WindowState,
    ];

    const fn bit(self) -> u8 {
        match self {
            Self::PointerPosition => 1,
            Self::PointerButtons => 2,
            Self::WindowRectangles => 4,
            Self::WindowState => 8,
        }
    }
}

/// Fixed-size set of [`ObserverFeed`] values.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct FeedSet(u8);

impl FeedSet {
    /// The empty set.
    pub const EMPTY: Self = Self(0);

    /// Builds a set from a slice of feeds.
    #[must_use]
    pub fn of(feeds: &[ObserverFeed]) -> Self {
        feeds.iter().fold(Self::EMPTY, |set, feed| set.with(*feed))
    }

    /// Returns true when `feed` is present.
    #[must_use]
    pub const fn contains(self, feed: ObserverFeed) -> bool {
        self.0 & feed.bit() != 0
    }

    /// Returns true when no feed is present.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Returns the set with `feed` added.
    #[must_use]
    pub const fn with(self, feed: ObserverFeed) -> Self {
        Self(self.0 | feed.bit())
    }

    /// Returns the set with `feed` removed.
    #[must_use]
    pub const fn without(self, feed: ObserverFeed) -> Self {
        Self(self.0 & !feed.bit())
    }

    /// Feeds present in either set.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Feeds present in `self` but not in `other`.
    #[must_use]
    pub const fn difference(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    /// Feeds present in both sets.
    #[must_use]
    pub const fn intersection(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    /// Present feeds in declaration order.
    pub fn iter(self) -> impl Iterator<Item = ObserverFeed> {
        ObserverFeed::ALL
            .into_iter()
            .filter(move |feed| self.contains(*feed))
    }
}

/// Opaque identity of the user session that owns this runtime.
///
/// `user` is a local digest of the user identity (for example of the Windows user SID); the
/// runtime never stores the account name. `session` is the operating-system session number.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct SessionKey {
    user: [u8; 32],
    session: u32,
}

impl SessionKey {
    /// Builds a key; an all-zero user digest is rejected because it identifies nobody.
    pub fn new(user_digest: [u8; 32], session: u32) -> Result<Self, LifecycleError> {
        if user_digest == [0; 32] {
            return Err(LifecycleError::InvalidSessionKey);
        }
        Ok(Self {
            user: user_digest,
            session,
        })
    }

    /// Operating-system session number.
    #[must_use]
    pub const fn session(self) -> u32 {
        self.session
    }
}

/// Authorization for one writable IPC peer, valid for one owner session generation.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct IpcWriterGrant {
    owner: SessionKey,
    generation: u64,
}

/// Shell component whose loss invalidates the native presentation host.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ShellComponent {
    /// Windows Explorer (desktop and `WorkerW` parenting).
    Explorer,
    /// The desktop window manager or Wayland compositor.
    Compositor,
    /// An X11 or display-manager host.
    DisplayManager,
}

/// Bounds for shell/compositor recovery.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RecoveryPolicy {
    /// Reattach attempts before giving up; 1 through [`RecoveryPolicy::MAX_ATTEMPTS`].
    pub max_attempts: u8,
    /// Delay before the first attempt.
    pub initial_backoff_ns: NonZeroU64,
    /// Upper bound for the doubled delay between attempts.
    pub max_backoff_ns: NonZeroU64,
}

impl RecoveryPolicy {
    /// Largest accepted attempt bound.
    pub const MAX_ATTEMPTS: u8 = 16;

    /// Five attempts starting at 500 ms, doubling up to 8 s.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            max_attempts: 5,
            initial_backoff_ns: NonZeroU64::new(500_000_000).expect("nonzero"),
            max_backoff_ns: NonZeroU64::new(8_000_000_000).expect("nonzero"),
        }
    }

    const fn is_valid(&self) -> bool {
        self.max_attempts >= 1
            && self.max_attempts <= Self::MAX_ATTEMPTS
            && self.initial_backoff_ns.get() <= self.max_backoff_ns.get()
    }

    fn backoff_ns(&self, attempt: u8) -> u64 {
        let shift = u32::from(attempt.saturating_sub(1)).min(63);
        self.initial_backoff_ns
            .get()
            .checked_shl(shift)
            .unwrap_or(u64::MAX)
            .min(self.max_backoff_ns.get())
    }
}

impl Default for RecoveryPolicy {
    fn default() -> Self {
        Self::new()
    }
}

/// Coordinator configuration.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LifecyclePolicy {
    /// Largest simulation/frame delta one frame may account for after reopening.
    pub max_frame_delta_ns: NonZeroU64,
    /// Source-selected media position behavior on resume (restore or realign).
    pub position: PlaybackPositionPolicy,
    /// Shell/compositor recovery bounds.
    pub recovery: RecoveryPolicy,
    /// Power-policy responses for the owned arbiter.
    pub responses: PowerResponses,
    /// Maximum outputs tracked by the owned arbiter.
    pub max_outputs: usize,
}

impl LifecyclePolicy {
    /// A 250 ms frame clamp, restore-position resume, default recovery bounds, and 16 outputs.
    #[must_use]
    pub const fn new(responses: PowerResponses) -> Self {
        Self {
            max_frame_delta_ns: NonZeroU64::new(250_000_000).expect("nonzero"),
            position: PlaybackPositionPolicy::RestoreSavedPosition,
            recovery: RecoveryPolicy::new(),
            responses,
            max_outputs: 16,
        }
    }
}

/// Work the host must perform after one lifecycle call, before handling the next event.
///
/// Nothing here asks the host to wait: the host performs the listed work without delaying the
/// operating system's sleep, lock, logout, or shutdown.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct LifecycleActions {
    /// The gate closed: stop issuing decode requests and frames now.
    pub stop_decode: bool,
    /// Stop these running observer feeds now.
    pub stop_feeds: FeedSet,
    /// Clear retained window and input histories now (does not wait for any transition).
    pub clear_histories: bool,
    /// Cancel nonessential background jobs (prefetch, bake, thumbnail) with this reason.
    pub cancel_nonessential: Option<CancelReason>,
    /// Persist already validated, bounded state (no export or finalization).
    pub persist_state: bool,
    /// Release fragile native surfaces and device resources.
    pub release_surfaces: bool,
    /// Retire every native presentation lease; a new attach is required.
    pub retire_leases: bool,
    /// Writable IPC peers lost their grants and must be disconnected.
    pub revoke_ipc_writers: bool,
    /// Refresh topology and capabilities, verify handles, then call
    /// [`LifecycleCoordinator::reprobe_completed`] or [`LifecycleCoordinator::host_recovered`].
    pub reprobe_required: bool,
    /// The gate reopened: reset temporal histories before the next publication.
    pub reset_temporal_history: bool,
    /// The gate reopened: these feeds were running before the block and need a fresh permission
    /// check through [`LifecycleCoordinator::revalidate_feeds`] before they may restart.
    pub revalidate_feeds: FeedSet,
    /// The gate reopened with this resume plan (clock rebased at the reopen instant).
    pub resume: Option<ResumePlan>,
    /// Epoch after the call; work stamped with an older epoch is stale.
    pub epoch: Option<LifecycleEpoch>,
}

/// Proof that a host reprobe observed current topology.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReprobeReport {
    /// Topology generation of the fresh probe; must be newer than the pre-block generation.
    pub topology_generation: u64,
    /// Latest external event sequence observed by the probe; older events are discarded.
    pub latest_external_event: u64,
}

/// Recovery state for a lost shell or compositor.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoveryStep {
    /// No recovery is pending.
    Idle,
    /// Wait until the given instant before the next attempt.
    Wait {
        /// Earliest instant of the next attempt.
        until: MonoTime,
    },
    /// Attempt a reattach now; report success with this epoch.
    Attempt {
        /// One-based attempt number.
        attempt: u8,
        /// Epoch the attempt belongs to.
        epoch: LifecycleEpoch,
        /// Component that was lost.
        component: ShellComponent,
    },
    /// Every attempt failed; the host stays paused with a host fault.
    Exhausted,
    /// Recovery was stopped by the user or a stop request.
    Stopped,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Recovery {
    Idle,
    Pending {
        component: ShellComponent,
        attempts: u8,
        next_at: MonoTime,
        floor: u64,
    },
    Exhausted,
    Stopped,
}

/// Why the runtime is stopping.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum StopCause {
    /// A normal user-requested stop.
    User,
    /// A forced termination.
    Forced,
    /// A required permission or consent was withdrawn.
    PermissionLost,
    /// Operating-system shutdown, restart, or logout.
    OsShutdown,
    /// Crash or unrecoverable runtime error.
    Crash,
}

/// How to leave presentation for one stop request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ExitPlan {
    /// True only for a normal user stop on a healthy, unblocked host.
    pub animate: bool,
    /// Health to pass to [`crate::transition::TransitionController::request_exit`].
    pub health: HostHealth,
    /// Assignment stop kind.
    pub stop_kind: StopKind,
    /// Cancellation reason for in-flight work.
    pub cancel: CancelReason,
}

/// A lifecycle request could not be applied.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LifecycleError {
    /// The owned arbiter rejected an update.
    Arbiter(ArbiterError),
    /// Policy bounds are invalid.
    InvalidPolicy,
    /// A session key with an all-zero user digest.
    InvalidSessionKey,
    /// `ReprobeCompleted` must be reported through [`LifecycleCoordinator::reprobe_completed`].
    ReprobeNeedsReport,
    /// No wake or reconnect is waiting for a reprobe.
    NoReprobePending,
    /// The reprobe did not observe a topology newer than the pre-block generation.
    StaleTopology,
    /// No shell recovery is pending.
    NotRecovering,
    /// The recovery attempt belongs to an older epoch.
    StaleRecoveryAttempt,
    /// The peer belongs to another user or session.
    CrossSession,
    /// The feed is not granted.
    FeedNotGranted,
    /// Feeds may not start while presentation is blocked.
    Blocked,
    /// Feeds must be revalidated after the block before any may start.
    RevalidationRequired,
    /// The runtime is stopping or stopped.
    Stopped,
}

impl fmt::Display for LifecycleError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            Self::Arbiter(error) => return error.fmt(formatter),
            Self::InvalidPolicy => "invalid lifecycle policy",
            Self::InvalidSessionKey => "invalid session key",
            Self::ReprobeNeedsReport => "reprobe completion needs a topology report",
            Self::NoReprobePending => "no reprobe is pending",
            Self::StaleTopology => "reprobe did not observe current topology",
            Self::NotRecovering => "no shell recovery is pending",
            Self::StaleRecoveryAttempt => "recovery attempt belongs to an older epoch",
            Self::CrossSession => "peer belongs to another session",
            Self::FeedNotGranted => "observer feed is not granted",
            Self::Blocked => "presentation is blocked",
            Self::RevalidationRequired => "observer feeds need revalidation",
            Self::Stopped => "runtime is stopped",
        };
        formatter.write_str(text)
    }
}

impl std::error::Error for LifecycleError {}

impl From<ArbiterError> for LifecycleError {
    fn from(error: ArbiterError) -> Self {
        Self::Arbiter(error)
    }
}

/// Frame admission result.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FrameStep {
    /// Render one frame for `epoch`, advancing simulation by at most the clamped delta.
    Render {
        /// Epoch to stamp on the frame's decode and conversion work.
        epoch: LifecycleEpoch,
        /// Elapsed time to simulate, clamped; zero on the first frame after reopening.
        delta_ns: u64,
    },
    /// Presentation is blocked; do not decode or render.
    Blocked,
}

/// Safety coordinator for lock, suspend, session switch, shell loss, and stop.
#[derive(Clone, Debug)]
pub struct LifecycleCoordinator {
    policy: LifecyclePolicy,
    arbiter: PauseArbiter,
    session: SessionLifecycle,
    owner: SessionKey,
    host_sequence: u64,
    epoch: u64,
    open: bool,
    stopped: bool,
    clock: ResumeClock,
    topology_generation: u64,
    topology_floor: Option<u64>,
    reprobe_pending: bool,
    grants: FeedSet,
    running: FeedSet,
    revalidation: Option<FeedSet>,
    ipc_generation: u64,
    recovery: Recovery,
}

impl LifecycleCoordinator {
    /// Creates an open coordinator for `owner` whose frame clock starts at `now`.
    pub fn new(
        policy: LifecyclePolicy,
        owner: SessionKey,
        now: MonoTime,
    ) -> Result<Self, LifecycleError> {
        if !policy.recovery.is_valid() || policy.max_outputs == 0 {
            return Err(LifecycleError::InvalidPolicy);
        }
        Ok(Self {
            policy,
            arbiter: PauseArbiter::new(policy.responses, policy.max_outputs),
            session: SessionLifecycle::new(),
            owner,
            host_sequence: 0,
            epoch: 0,
            open: true,
            stopped: false,
            clock: ResumeClock::new(now.as_nanos(), 0, policy.max_frame_delta_ns),
            topology_generation: 0,
            topology_floor: None,
            reprobe_pending: false,
            grants: FeedSet::EMPTY,
            running: FeedSet::EMPTY,
            revalidation: None,
            ipc_generation: 0,
            recovery: Recovery::Idle,
        })
    }

    /// The owned arbiter (for decisions and status views).
    #[must_use]
    pub const fn arbiter(&self) -> &PauseArbiter {
        &self.arbiter
    }

    /// Mutable arbiter access for other reason producers (user pause, rules, power, visibility).
    ///
    /// Callers must not produce the global lifecycle, invalid-host, or host-fault keys.
    pub fn arbiter_mut(&mut self) -> &mut PauseArbiter {
        &mut self.arbiter
    }

    /// Current presentation epoch.
    #[must_use]
    pub const fn epoch(&self) -> LifecycleEpoch {
        LifecycleEpoch(self.epoch)
    }

    /// Whether decode requests and frames are currently admitted.
    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.open
    }

    /// Running observer feeds.
    #[must_use]
    pub const fn running_feeds(&self) -> FeedSet {
        self.running
    }

    /// Owning user session.
    #[must_use]
    pub const fn owner(&self) -> SessionKey {
        self.owner
    }

    fn compute_open(&self) -> bool {
        !self.stopped
            && !self.reprobe_pending
            && self.arbiter.decision(None).observers == ObserverDirective::Allowed
    }

    fn close(&mut self, actions: &mut LifecycleActions) {
        // Advance the epoch on every blocking event, even when already closed, so nothing
        // issued under any earlier state can publish.
        self.epoch = self.epoch.saturating_add(1);
        actions.stop_decode = true;
        actions.clear_histories = true;
        actions.cancel_nonessential = Some(CancelReason::Superseded);
        if self.open {
            actions.stop_feeds = self.running;
            self.running = FeedSet::EMPTY;
        }
        // Every block requires a fresh permission check before any feed may start again.
        self.revalidation = Some(
            self.revalidation
                .unwrap_or(FeedSet::EMPTY)
                .union(actions.stop_feeds),
        );
        self.open = false;
    }

    fn settle(&mut self, now: MonoTime, latest_event: u64, actions: &mut LifecycleActions) {
        let open = self.compute_open();
        if open && !self.open {
            self.open = true;
            let plan =
                self.clock
                    .resume_after_reprobe(now.as_nanos(), latest_event, self.policy.position);
            actions.resume = Some(plan);
            actions.reset_temporal_history = true;
            actions.revalidate_feeds = self.revalidation.unwrap_or(FeedSet::EMPTY);
        } else if !open && self.open {
            self.close(actions);
        }
        actions.epoch = Some(self.epoch());
    }

    /// Records the topology generation the host currently presents to.
    pub fn observe_topology(&mut self, generation: u64) {
        self.topology_generation = self.topology_generation.max(generation);
    }

    fn require_reprobe(&mut self, actions: &mut LifecycleActions) {
        let floor = self.topology_generation;
        self.topology_floor = Some(self.topology_floor.map_or(floor, |old| old.max(floor)));
        self.reprobe_pending = true;
        actions.retire_leases = true;
        actions.reprobe_required = true;
    }

    /// Applies one session, power, or display notification at `now`.
    ///
    /// Blocking signals close the gate and advance the epoch before returning. The call never
    /// waits, so the host can acknowledge the operating system immediately.
    pub fn signal(
        &mut self,
        signal: SessionSignal,
        now: MonoTime,
    ) -> Result<LifecycleActions, LifecycleError> {
        if signal == SessionSignal::ReprobeCompleted {
            return Err(LifecycleError::ReprobeNeedsReport);
        }
        let mut actions = LifecycleActions::default();
        let effect = self.session.apply(signal, &mut self.arbiter)?;
        if signal.is_blocking() {
            self.close(&mut actions);
        }
        match signal {
            SessionSignal::Suspending => {
                actions.persist_state = true;
                actions.release_surfaces = true;
            }
            SessionSignal::Resumed => self.require_reprobe(&mut actions),
            SessionSignal::Disconnected => {
                actions.persist_state = true;
                actions.release_surfaces = true;
                actions.revoke_ipc_writers = true;
                self.ipc_generation = self.ipc_generation.saturating_add(1);
            }
            SessionSignal::Reconnected if effect.reprobe_required => {
                self.require_reprobe(&mut actions);
            }
            _ => {}
        }
        self.settle(now, 0, &mut actions);
        Ok(actions)
    }

    /// Reports a completed reprobe after wake or reconnect.
    ///
    /// The report must observe a topology generation newer than the one presented before the
    /// block; otherwise presentation stays suspended. Reopening rebases the frame clock at `now`.
    pub fn reprobe_completed(
        &mut self,
        report: ReprobeReport,
        now: MonoTime,
    ) -> Result<LifecycleActions, LifecycleError> {
        if !self.reprobe_pending {
            return Err(LifecycleError::NoReprobePending);
        }
        if let Some(floor) = self.topology_floor
            && report.topology_generation <= floor
        {
            return Err(LifecycleError::StaleTopology);
        }
        self.topology_floor = None;
        self.observe_topology(report.topology_generation);
        let mut actions = LifecycleActions::default();
        self.session
            .apply(SessionSignal::ReprobeCompleted, &mut self.arbiter)?;
        self.reprobe_pending = false;
        self.settle(now, report.latest_external_event, &mut actions);
        Ok(actions)
    }

    fn arbiter_has_global(&self, reason: PauseReason) -> bool {
        self.arbiter.active_reasons(None).contains(reason)
    }

    fn host_update(&mut self, reason: PauseReason, present: bool) -> Result<(), LifecycleError> {
        let sequence = self.host_sequence;
        self.host_sequence = self.host_sequence.saturating_add(1);
        self.arbiter
            .update(reason, ReasonScope::Global, present, sequence)?;
        Ok(())
    }

    /// Explorer, compositor, or display-manager loss: invalid-host pause, retired leases, and a
    /// bounded recovery schedule. A loss during recovery keeps the attempt count, so repeated
    /// losses cannot extend recovery beyond the policy bound.
    pub fn host_lost(
        &mut self,
        component: ShellComponent,
        now: MonoTime,
    ) -> Result<LifecycleActions, LifecycleError> {
        let mut actions = LifecycleActions::default();
        self.host_update(PauseReason::InvalidHost, true)?;
        self.close(&mut actions);
        actions.retire_leases = true;
        actions.release_surfaces = true;
        actions.reprobe_required = true;
        let generation = self.topology_generation;
        self.recovery = match self.recovery {
            _ if self.stopped => Recovery::Stopped,
            Recovery::Exhausted | Recovery::Stopped => self.recovery,
            Recovery::Pending {
                attempts, floor, ..
            } => Recovery::Pending {
                component,
                attempts,
                next_at: self.next_attempt_at(now, attempts),
                floor: floor.max(generation),
            },
            Recovery::Idle => Recovery::Pending {
                component,
                attempts: 0,
                next_at: self.next_attempt_at(now, 0),
                floor: generation,
            },
        };
        self.settle(now, 0, &mut actions);
        Ok(actions)
    }

    fn next_attempt_at(&self, now: MonoTime, attempts: u8) -> MonoTime {
        MonoTime::from_nanos(
            now.as_nanos()
                .saturating_add(self.policy.recovery.backoff_ns(attempts.saturating_add(1))),
        )
    }

    /// Restarts an exhausted or stopped recovery on an explicit user request.
    pub fn restart_recovery(&mut self, now: MonoTime) -> Result<(), LifecycleError> {
        if self.stopped {
            return Err(LifecycleError::Stopped);
        }
        if !matches!(self.recovery, Recovery::Exhausted | Recovery::Stopped)
            || !self.arbiter_has_global(PauseReason::InvalidHost)
        {
            return Err(LifecycleError::NotRecovering);
        }
        self.host_update(PauseReason::HostFault, false)?;
        self.recovery = Recovery::Pending {
            component: ShellComponent::Explorer,
            attempts: 0,
            next_at: self.next_attempt_at(now, 0),
            floor: self.topology_generation,
        };
        Ok(())
    }

    /// Advances the recovery schedule. Returns at most one attempt per call.
    pub fn poll_recovery(&mut self, now: MonoTime) -> Result<RecoveryStep, LifecycleError> {
        match self.recovery {
            Recovery::Idle => Ok(RecoveryStep::Idle),
            Recovery::Stopped => Ok(RecoveryStep::Stopped),
            Recovery::Exhausted => Ok(RecoveryStep::Exhausted),
            Recovery::Pending {
                component,
                attempts,
                next_at,
                floor,
            } => {
                if now < next_at {
                    return Ok(RecoveryStep::Wait { until: next_at });
                }
                if attempts >= self.policy.recovery.max_attempts {
                    self.recovery = Recovery::Exhausted;
                    self.host_update(PauseReason::HostFault, true)?;
                    return Ok(RecoveryStep::Exhausted);
                }
                let attempt = attempts + 1;
                self.recovery = Recovery::Pending {
                    component,
                    attempts: attempt,
                    next_at: self.next_attempt_at(now, attempt),
                    floor,
                };
                Ok(RecoveryStep::Attempt {
                    attempt,
                    epoch: self.epoch(),
                    component,
                })
            }
        }
    }

    /// Reports a successful reattach for `epoch` with a fresh topology reprobe.
    ///
    /// An attempt from an older epoch (a newer loss happened meanwhile) is rejected, so stale
    /// recovery work cannot resurrect a destroyed surface.
    pub fn host_recovered(
        &mut self,
        epoch: LifecycleEpoch,
        report: ReprobeReport,
        now: MonoTime,
    ) -> Result<LifecycleActions, LifecycleError> {
        let Recovery::Pending { floor, .. } = self.recovery else {
            return Err(LifecycleError::NotRecovering);
        };
        if epoch != self.epoch() {
            return Err(LifecycleError::StaleRecoveryAttempt);
        }
        if report.topology_generation <= floor {
            return Err(LifecycleError::StaleTopology);
        }
        self.observe_topology(report.topology_generation);
        self.recovery = Recovery::Idle;
        self.host_update(PauseReason::InvalidHost, false)?;
        let mut actions = LifecycleActions::default();
        self.settle(now, report.latest_external_event, &mut actions);
        Ok(actions)
    }

    /// Stops shell recovery; the host stays paused until a new attach is requested.
    pub fn stop_recovery(&mut self) {
        if matches!(self.recovery, Recovery::Pending { .. }) {
            self.recovery = Recovery::Stopped;
        }
    }

    /// Records the feeds the user currently grants. Withdrawn grants stop running feeds now.
    pub fn set_feed_grants(&mut self, granted: FeedSet) -> LifecycleActions {
        let mut actions = LifecycleActions::default();
        let withdrawn = self.running.difference(granted);
        self.grants = granted;
        if !withdrawn.is_empty() {
            self.running = self.running.intersection(granted);
            actions.stop_feeds = withdrawn;
            actions.clear_histories = true;
        }
        if let Some(pending) = self.revalidation {
            self.revalidation = Some(pending.intersection(granted));
        }
        actions.epoch = Some(self.epoch());
        actions
    }

    /// Starts one feed. Refused while blocked, before revalidation, or without a grant.
    pub fn start_feed(&mut self, feed: ObserverFeed) -> Result<(), LifecycleError> {
        if self.stopped {
            return Err(LifecycleError::Stopped);
        }
        if !self.open {
            return Err(LifecycleError::Blocked);
        }
        if self.revalidation.is_some() {
            return Err(LifecycleError::RevalidationRequired);
        }
        if !self.grants.contains(feed) {
            return Err(LifecycleError::FeedNotGranted);
        }
        self.running = self.running.with(feed);
        Ok(())
    }

    /// Completes post-block permission revalidation with the grants the host just verified.
    ///
    /// Returns the feeds that restart: those running before the block that are still granted.
    pub fn revalidate_feeds(&mut self, verified: FeedSet) -> Result<FeedSet, LifecycleError> {
        if self.stopped {
            return Err(LifecycleError::Stopped);
        }
        if !self.open {
            return Err(LifecycleError::Blocked);
        }
        self.grants = verified;
        let restart = self
            .revalidation
            .take()
            .unwrap_or(FeedSet::EMPTY)
            .intersection(verified);
        self.running = self.running.union(restart).intersection(verified);
        Ok(restart)
    }

    /// Admits one frame. Closed gates admit nothing; the delta is clamped and zero right after
    /// reopening, so missed time is never replayed.
    pub fn begin_frame(&mut self, now: MonoTime) -> FrameStep {
        if !self.open {
            return FrameStep::Blocked;
        }
        FrameStep::Render {
            epoch: self.epoch(),
            delta_ns: self.clock.tick_delta_ns(now.as_nanos()),
        }
    }

    /// Admits a new decode request stamped with `epoch`.
    #[must_use]
    pub const fn admit_decode(&self, epoch: LifecycleEpoch) -> bool {
        self.open && epoch.0 == self.epoch
    }

    /// Admits a job completion (decode, conversion, Apply, seek) stamped with `epoch`; stale
    /// completions are discarded and never presented.
    #[must_use]
    pub const fn admit_completion(&self, epoch: LifecycleEpoch) -> bool {
        self.open && epoch.0 == self.epoch
    }

    /// Authorizes a writable IPC peer. Only the owning user session is accepted.
    pub fn authorize_ipc_writer(&self, peer: SessionKey) -> Result<IpcWriterGrant, LifecycleError> {
        if self.stopped {
            return Err(LifecycleError::Stopped);
        }
        if peer != self.owner {
            return Err(LifecycleError::CrossSession);
        }
        if self.session.disconnected {
            return Err(LifecycleError::Blocked);
        }
        Ok(IpcWriterGrant {
            owner: self.owner,
            generation: self.ipc_generation,
        })
    }

    /// Returns whether a previously issued writer grant is still valid.
    #[must_use]
    pub fn ipc_writer_valid(&self, grant: IpcWriterGrant) -> bool {
        !self.stopped
            && grant.owner == self.owner
            && grant.generation == self.ipc_generation
            && !self.session.disconnected
    }

    /// Stops presentation. The gate closes immediately for every cause; only a normal user stop
    /// on a healthy, unblocked host may animate.
    pub fn plan_exit(&mut self, cause: StopCause) -> (ExitPlan, LifecycleActions) {
        let healthy = self.open && matches!(self.recovery, Recovery::Idle);
        let blocked_by_lifecycle = self.session.session_blocked()
            || self.arbiter_has_global(PauseReason::SystemSuspend)
            || self.arbiter_has_global(PauseReason::DisplaySleep);
        let health = match cause {
            StopCause::User if healthy => HostHealth::Healthy,
            StopCause::User if blocked_by_lifecycle => HostHealth::Locked,
            StopCause::User => HostHealth::SurfaceBroken,
            StopCause::Forced | StopCause::PermissionLost | StopCause::OsShutdown => {
                HostHealth::ShuttingDown
            }
            StopCause::Crash => HostHealth::SurfaceBroken,
        };
        let (stop_kind, cancel) = match cause {
            StopCause::User => (StopKind::User, CancelReason::Stop),
            StopCause::PermissionLost => (StopKind::Security, CancelReason::PermissionRevoked),
            StopCause::OsShutdown => (StopKind::Forced, CancelReason::Shutdown),
            StopCause::Forced | StopCause::Crash => (StopKind::Forced, CancelReason::Stop),
        };
        let plan = ExitPlan {
            animate: health == HostHealth::Healthy,
            health,
            stop_kind,
            cancel,
        };
        let mut actions = LifecycleActions::default();
        self.stopped = true;
        self.stop_recovery();
        if matches!(cause, StopCause::PermissionLost | StopCause::Crash) {
            self.grants = FeedSet::EMPTY;
        }
        self.close(&mut actions);
        actions.cancel_nonessential = Some(cancel);
        actions.revoke_ipc_writers = true;
        actions.persist_state = !matches!(cause, StopCause::Crash);
        actions.epoch = Some(self.epoch());
        (plan, actions)
    }
}

/// Media position after resume, computed without decoding or simulating the gap.
///
/// `RestoreSavedPosition` returns the paused position. `RealignToClock` advances by the elapsed
/// wall time, wrapped into a looping source's duration, or saturated for a finite source.
#[must_use]
pub fn resume_media_position(
    policy: PlaybackPositionPolicy,
    paused_at_us: i64,
    elapsed_ns: u64,
    loop_duration_us: Option<NonZeroU64>,
) -> i64 {
    let paused = paused_at_us.max(0);
    match policy {
        PlaybackPositionPolicy::RestoreSavedPosition => paused,
        PlaybackPositionPolicy::RealignToClock => {
            let elapsed_us = elapsed_ns / 1_000;
            match loop_duration_us {
                Some(duration) => {
                    let duration = duration.get();
                    let base = (paused as u64) % duration;
                    let offset = elapsed_us % duration;
                    i64::try_from((base + offset) % duration).unwrap_or(i64::MAX)
                }
                None => paused.saturating_add(i64::try_from(elapsed_us).unwrap_or(i64::MAX)),
            }
        }
    }
}
