//! Hierarchical cancellation, generation invalidation, observer revocation, urgent event priority,
//! and hung-worker supervision (COR-006).
//!
//! The documented hierarchy is application -> assignment -> source/decode job ->
//! frame/conversion/export job; observers hang below the application or an assignment. Each
//! [`CancelScope`] wraps an [`ascii_core::CancellationToken`] so the same token can be passed to
//! core conversion APIs.
//!
//! # Guarantees
//!
//! - Cancelling a scope records its [`CancelReason`], cancels its token, and then cancels every
//!   live descendant before [`CancelScope::cancel`] returns. A cancelled scope refuses new children,
//!   so no new work can start below it.
//! - [`CancelScope::invalidate_children`] advances the scope's child [`Generation`] and cancels all
//!   children created under the previous generation while the scope itself stays live.
//! - Output is published only through [`CancelScope::commit`]. The publish closure runs inside the
//!   scope token's short commit gate after checking every ancestor for cancellation and generation
//!   invalidation. A noninterruptible operation may therefore finish, but its stale output is
//!   dropped and reported as [`CommitOutcome::Discarded`]. Once `cancel` or `invalidate_children`
//!   returns, no descendant can commit.
//! - Cancelling an observer scope clears its [`SensitiveHistory`] before `cancel` returns.
//!   [`ObserverRegistry::revoke`] does this immediately; it never waits for a visual transition.
//! - [`PriorityInbox`] delivers Stop before revocation before state events before cosmetic events,
//!   and an accepted Stop discards queued and new cosmetic events.
//! - [`Supervisor`] reports workers that miss heartbeats or ignore cancellation for longer than its
//!   documented [`SupervisorPolicy`], and cancels their scopes so late output is discarded.
//!
//! # Locking
//!
//! Each scope has one children lock. Child creation and generation invalidation take it; cancel
//! takes it only to collect children and releases it before recursing. The publish closure passed to
//! `commit` runs while the token's commit gate is held, so it MUST be short, nonblocking, and MUST
//! NOT cancel any scope. Sensitive-history locks are leaf locks and are never held while calling
//! user code.
//!
//! This module performs no native calls. Terminating a hung process or thread is the host's job;
//! the supervisor only decides when that is required.

use std::{
    collections::VecDeque,
    fmt,
    sync::{
        Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak,
        atomic::{AtomicU8, AtomicU64, Ordering},
    },
};

use ascii_core::{CancellationToken, Generation};

use crate::clock::MonoTime;

const NANOS_PER_MILLI: u64 = 1_000_000;

/// The kind of leaf job below a source/decode scope.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum JobKind {
    /// Producing or presenting one frame.
    Frame,
    /// Converting a raster to an ASCII grid.
    Conversion,
    /// Exporting media or a snapshot to a file.
    Export,
}

/// A level in the cancellation hierarchy.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum CancelLevel {
    /// The process-wide root.
    Application,
    /// One wallpaper assignment.
    Assignment,
    /// A source or decode job feeding an assignment.
    Source,
    /// A frame, conversion, or export job.
    Job(JobKind),
    /// A permission-gated observer (pointer, window, or media access).
    Observer,
}

impl CancelLevel {
    /// Returns whether `child` may be created directly below `self`.
    #[must_use]
    pub const fn can_parent(self, child: Self) -> bool {
        matches!(
            (self, child),
            (Self::Application, Self::Assignment | Self::Observer)
                | (Self::Assignment, Self::Source | Self::Observer)
                | (Self::Source, Self::Job(_))
        )
    }
}

/// Why a scope was cancelled. The first recorded reason wins and descendants inherit it.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum CancelReason {
    /// The user or controller stopped the assignment.
    Stop = 1,
    /// A newer generation replaced this work.
    Superseded = 2,
    /// A permission needed by an observer was revoked.
    PermissionRevoked = 3,
    /// Normal application shutdown.
    Shutdown = 4,
    /// Session logout or operating-system shutdown.
    Logout = 5,
    /// The host lost its controller channel.
    ControllerLost = 6,
    /// The supervisor declared the worker hung.
    WorkerTimeout = 7,
    /// The raw core token was cancelled without a recorded reason.
    Unspecified = 8,
}

impl CancelReason {
    const fn from_u8(value: u8) -> Option<Self> {
        Some(match value {
            1 => Self::Stop,
            2 => Self::Superseded,
            3 => Self::PermissionRevoked,
            4 => Self::Shutdown,
            5 => Self::Logout,
            6 => Self::ControllerLost,
            7 => Self::WorkerTimeout,
            8 => Self::Unspecified,
            _ => return None,
        })
    }
}

/// Cancellation and hierarchy failures.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CancelError {
    /// The scope or one of its ancestors is cancelled or invalidated; no new work may start.
    Cancelled(CancelReason),
    /// The requested child level cannot be created below the parent level.
    InvalidHierarchy {
        /// Level of the would-be parent.
        parent: CancelLevel,
        /// Requested child level.
        child: CancelLevel,
    },
    /// The child generation counter is exhausted.
    GenerationExhausted,
    /// A bounded container was requested with zero capacity.
    InvalidCapacity,
}

impl fmt::Display for CancelError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled(reason) => write!(formatter, "work was cancelled ({reason:?})"),
            Self::InvalidHierarchy { parent, child } => {
                write!(formatter, "{child:?} cannot be created below {parent:?}")
            }
            Self::GenerationExhausted => formatter.write_str("child generation exhausted"),
            Self::InvalidCapacity => formatter.write_str("capacity must be nonzero"),
        }
    }
}

impl std::error::Error for CancelError {}

/// Result of [`CancelScope::commit`].
#[derive(Debug, Eq, PartialEq)]
pub enum CommitOutcome<R> {
    /// The scope chain was current and the publish closure ran.
    Committed(R),
    /// The scope chain was cancelled or invalidated; the output was dropped unpublished.
    Discarded(CancelReason),
}

impl<R> CommitOutcome<R> {
    /// Returns whether the output was published.
    #[must_use]
    pub const fn is_committed(&self) -> bool {
        matches!(self, Self::Committed(_))
    }
}

/// Tree-wide commit counters for diagnostics and tests.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CommitStats {
    /// Outputs published through `commit`.
    pub committed: u64,
    /// Stale outputs dropped by `commit`.
    pub discarded: u64,
}

#[derive(Default)]
struct TreeCounters {
    committed: AtomicU64,
    discarded: AtomicU64,
}

trait ClearOnCancel: Send + Sync {
    fn clear(&self);
}

struct ScopeNode {
    level: CancelLevel,
    parent: Option<Arc<ScopeNode>>,
    generation: Generation,
    child_generation: AtomicU64,
    token: Arc<CancellationToken>,
    reason: AtomicU8,
    children: Mutex<Vec<Weak<ScopeNode>>>,
    sensitive: OnceLock<Weak<dyn ClearOnCancel>>,
    counters: Arc<TreeCounters>,
}

impl ScopeNode {
    fn recorded_reason(&self) -> Option<CancelReason> {
        CancelReason::from_u8(self.reason.load(Ordering::Acquire))
    }

    fn own_cancel_reason(&self) -> Option<CancelReason> {
        self.token
            .is_cancelled()
            .then(|| self.recorded_reason().unwrap_or(CancelReason::Unspecified))
    }

    /// Returns why this scope chain is stale, checking the scope itself and every ancestor.
    fn stale_reason(&self) -> Option<CancelReason> {
        let mut node = self;
        loop {
            if let Some(reason) = node.own_cancel_reason() {
                return Some(reason);
            }
            let parent = node.parent.as_deref()?;
            if node.generation.value() != parent.child_generation.load(Ordering::Acquire) {
                return Some(
                    parent
                        .own_cancel_reason()
                        .unwrap_or(CancelReason::Superseded),
                );
            }
            node = parent;
        }
    }

    fn lock_children(&self) -> MutexGuard<'_, Vec<Weak<ScopeNode>>> {
        self.children.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn cancel(&self, reason: CancelReason) {
        let _ = self
            .reason
            .compare_exchange(0, reason as u8, Ordering::AcqRel, Ordering::Acquire);
        // Waits for an in-progress commit on this scope, then refuses later commits.
        self.token.cancel();
        if let Some(sensitive) = self.sensitive.get().and_then(Weak::upgrade) {
            sensitive.clear();
        }
        let children: Vec<Arc<ScopeNode>> = {
            let mut children = self.lock_children();
            let live = children.iter().filter_map(Weak::upgrade).collect();
            children.clear();
            live
        };
        let inherited = self.recorded_reason().unwrap_or(reason);
        for child in children {
            child.cancel(inherited);
        }
    }
}

/// A cloneable handle to one node of the cancellation hierarchy.
#[derive(Clone)]
pub struct CancelScope {
    node: Arc<ScopeNode>,
}

impl fmt::Debug for CancelScope {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CancelScope")
            .field("level", &self.node.level)
            .field("generation", &self.node.generation)
            .field("cancelled", &self.is_cancelled())
            .finish_non_exhaustive()
    }
}

impl CancelScope {
    /// Creates a new application root.
    #[must_use]
    pub fn application() -> Self {
        Self {
            node: Arc::new(ScopeNode {
                level: CancelLevel::Application,
                parent: None,
                generation: Generation::INITIAL,
                child_generation: AtomicU64::new(Generation::INITIAL.value()),
                token: Arc::new(CancellationToken::new()),
                reason: AtomicU8::new(0),
                children: Mutex::new(Vec::new()),
                sensitive: OnceLock::new(),
                counters: Arc::new(TreeCounters::default()),
            }),
        }
    }

    /// Creates a child scope in the current child generation.
    ///
    /// # Errors
    ///
    /// Returns [`CancelError::InvalidHierarchy`] for a level that cannot be nested here and
    /// [`CancelError::Cancelled`] when this scope or an ancestor is cancelled or invalidated.
    pub fn child(&self, level: CancelLevel) -> Result<Self, CancelError> {
        if !self.node.level.can_parent(level) {
            return Err(CancelError::InvalidHierarchy {
                parent: self.node.level,
                child: level,
            });
        }
        let mut children = self.node.lock_children();
        // Checked under the children lock: `cancel` sets the token before collecting children,
        // so a child is either refused here or collected and cancelled there.
        if let Some(reason) = self.node.stale_reason() {
            return Err(CancelError::Cancelled(reason));
        }
        children.retain(|child| child.strong_count() > 0);
        let child = Arc::new(ScopeNode {
            level,
            parent: Some(Arc::clone(&self.node)),
            generation: Generation::from_value(self.node.child_generation.load(Ordering::Acquire)),
            child_generation: AtomicU64::new(Generation::INITIAL.value()),
            token: Arc::new(CancellationToken::new()),
            reason: AtomicU8::new(0),
            children: Mutex::new(Vec::new()),
            sensitive: OnceLock::new(),
            counters: Arc::clone(&self.node.counters),
        });
        children.push(Arc::downgrade(&child));
        Ok(Self { node: child })
    }

    /// Cancels this scope and every live descendant, returning after all of them are cancelled.
    ///
    /// The first recorded reason wins; descendants inherit this scope's recorded reason.
    pub fn cancel(&self, reason: CancelReason) {
        self.node.cancel(reason);
    }

    /// Cancels live children whose level matches `filter`, leaving this scope live.
    ///
    /// Returns the number of children that were live before this call.
    pub fn cancel_children(
        &self,
        reason: CancelReason,
        mut filter: impl FnMut(CancelLevel) -> bool,
    ) -> usize {
        let selected: Vec<Arc<ScopeNode>> = {
            let mut children = self.node.lock_children();
            let mut selected = Vec::new();
            children.retain(|child| match child.upgrade() {
                Some(child) if filter(child.level) => {
                    selected.push(child);
                    false
                }
                Some(_) => true,
                None => false,
            });
            selected
        };
        let mut live = 0;
        for child in &selected {
            if !child.token.is_cancelled() {
                live += 1;
            }
            child.cancel(reason);
        }
        live
    }

    /// Advances the child generation and cancels every child of the previous generation.
    ///
    /// This scope stays live; later [`Self::child`] calls use the returned generation.
    ///
    /// # Errors
    ///
    /// Returns [`CancelError::Cancelled`] if this scope is stale or
    /// [`CancelError::GenerationExhausted`] if the counter cannot advance.
    pub fn invalidate_children(&self, reason: CancelReason) -> Result<Generation, CancelError> {
        let (next, stale) = {
            let mut children = self.node.lock_children();
            if let Some(stale) = self.node.stale_reason() {
                return Err(CancelError::Cancelled(stale));
            }
            let current =
                Generation::from_value(self.node.child_generation.load(Ordering::Acquire));
            let next = current
                .checked_next()
                .ok_or(CancelError::GenerationExhausted)?;
            self.node
                .child_generation
                .store(next.value(), Ordering::Release);
            let stale: Vec<Arc<ScopeNode>> = children.iter().filter_map(Weak::upgrade).collect();
            children.clear();
            (next, stale)
        };
        for child in stale {
            child.cancel(reason);
        }
        Ok(next)
    }

    /// Publishes `output` only if this scope chain is still current.
    ///
    /// `publish` runs inside the token's commit gate after every ancestor is checked. Keep it
    /// short and nonblocking, and do not cancel any scope from it. Stale output is dropped
    /// outside the gate and reported as [`CommitOutcome::Discarded`].
    pub fn commit<T, R>(&self, output: T, publish: impl FnOnce(T) -> R) -> CommitOutcome<R> {
        let node = &*self.node;
        let gated = node
            .token
            .commit_if_not_cancelled(move || match node.stale_reason() {
                Some(reason) => Err((reason, output)),
                None => Ok(publish(output)),
            });
        match gated {
            Ok(Ok(published)) => {
                node.counters.committed.fetch_add(1, Ordering::Relaxed);
                CommitOutcome::Committed(published)
            }
            Ok(Err((reason, output))) => {
                drop(output);
                node.counters.discarded.fetch_add(1, Ordering::Relaxed);
                CommitOutcome::Discarded(reason)
            }
            Err(_) => {
                node.counters.discarded.fetch_add(1, Ordering::Relaxed);
                CommitOutcome::Discarded(node.stale_reason().unwrap_or(CancelReason::Unspecified))
            }
        }
    }

    /// Cooperative cancellation point for long-running work.
    ///
    /// # Errors
    ///
    /// Returns [`CancelError::Cancelled`] when this scope chain is cancelled or invalidated.
    pub fn check(&self) -> Result<(), CancelError> {
        self.node
            .stale_reason()
            .map_or(Ok(()), |reason| Err(CancelError::Cancelled(reason)))
    }

    /// Returns whether this scope or an ancestor is cancelled or invalidated.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.node.stale_reason().is_some()
    }

    /// Returns why this scope chain is stale, if it is.
    #[must_use]
    pub fn cancel_reason(&self) -> Option<CancelReason> {
        self.node.stale_reason()
    }

    /// Returns this scope's level.
    #[must_use]
    pub fn level(&self) -> CancelLevel {
        self.node.level
    }

    /// Returns the parent generation in which this scope was created.
    #[must_use]
    pub fn generation(&self) -> Generation {
        self.node.generation
    }

    /// Returns the generation that new children of this scope receive.
    #[must_use]
    pub fn child_generation(&self) -> Generation {
        Generation::from_value(self.node.child_generation.load(Ordering::Acquire))
    }

    /// Returns the number of live, uncancelled direct children.
    #[must_use]
    pub fn live_children(&self) -> usize {
        self.node
            .lock_children()
            .iter()
            .filter_map(Weak::upgrade)
            .filter(|child| !child.token.is_cancelled())
            .count()
    }

    /// Returns the core token for this scope, for APIs that take a [`CancellationToken`].
    ///
    /// The token reflects only this scope's own cancellation, which parent cancellation always
    /// propagates to. Cancelling it directly records [`CancelReason::Unspecified`] and does not
    /// cancel descendants; use [`Self::cancel`] instead.
    #[must_use]
    pub fn token(&self) -> &Arc<CancellationToken> {
        &self.node.token
    }

    /// Returns the tree-wide commit counters.
    #[must_use]
    pub fn commit_stats(&self) -> CommitStats {
        CommitStats {
            committed: self.node.counters.committed.load(Ordering::Relaxed),
            discarded: self.node.counters.discarded.load(Ordering::Relaxed),
        }
    }
}

/// A permission that gates an observer and its sensitive history.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ObservationPermission {
    /// Global pointer-position observation.
    Pointer,
    /// Foreground/window observation.
    Window,
    /// Access to user media or a media folder.
    Media,
}

struct HistoryInner<T> {
    scope: CancelScope,
    capacity: usize,
    samples: Mutex<VecDeque<T>>,
}

impl<T> HistoryInner<T> {
    fn lock(&self) -> MutexGuard<'_, VecDeque<T>> {
        self.samples.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<T: Send> ClearOnCancel for HistoryInner<T> {
    fn clear(&self) {
        // Replace rather than clear so the backing allocation is released too.
        let cleared = std::mem::take(&mut *self.lock());
        drop(cleared);
    }
}

/// A bounded observer history that is cleared whenever its observer scope is cancelled.
///
/// Samples can be recorded only while the observer scope chain is current. Cancelling the
/// observer, any ancestor, or revoking its permission clears the history before the cancelling call
/// returns, and later records are refused.
pub struct SensitiveHistory<T> {
    inner: Arc<HistoryInner<T>>,
}

impl<T> fmt::Debug for SensitiveHistory<T> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SensitiveHistory")
            .field("len", &self.len())
            .field("capacity", &self.inner.capacity)
            .finish_non_exhaustive()
    }
}

impl<T: Send + 'static> SensitiveHistory<T> {
    fn new(scope: CancelScope, capacity: usize) -> Self {
        let inner = Arc::new(HistoryInner {
            scope,
            capacity,
            samples: Mutex::new(VecDeque::new()),
        });
        let erased: Arc<dyn ClearOnCancel> = inner.clone();
        let _ = inner.scope.node.sensitive.set(Arc::downgrade(&erased));
        Self { inner }
    }

    /// Records a sample, evicting the oldest one at capacity.
    ///
    /// # Errors
    ///
    /// Returns [`CancelError::Cancelled`] after the observer was revoked or cancelled.
    pub fn record(&self, sample: T) -> Result<(), CancelError> {
        let mut samples = self.inner.lock();
        // Checked under the history lock: cancellation sets the token before clearing.
        self.inner.scope.check()?;
        if samples.len() == self.inner.capacity {
            samples.pop_front();
        }
        samples.push_back(sample);
        Ok(())
    }
}

impl<T> SensitiveHistory<T> {
    /// Returns the number of retained samples.
    #[must_use]
    pub fn len(&self) -> usize {
        self.inner.lock().len()
    }

    /// Returns whether no samples are retained.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns the observer scope.
    #[must_use]
    pub fn scope(&self) -> &CancelScope {
        &self.inner.scope
    }

    /// Returns a copy of the retained samples, oldest first.
    #[must_use]
    pub fn snapshot(&self) -> Vec<T>
    where
        T: Clone,
    {
        self.inner.lock().iter().cloned().collect()
    }
}

struct ObserverEntry {
    permission: ObservationPermission,
    scope: Weak<ScopeNode>,
}

/// Tracks permission-gated observers so revocation can stop them immediately.
pub struct ObserverRegistry {
    parent: CancelScope,
    entries: Mutex<Vec<ObserverEntry>>,
}

impl fmt::Debug for ObserverRegistry {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ObserverRegistry")
            .field("parent", &self.parent)
            .finish_non_exhaustive()
    }
}

impl ObserverRegistry {
    /// Creates a registry whose observers are children of `parent`.
    #[must_use]
    pub fn new(parent: CancelScope) -> Self {
        Self {
            parent,
            entries: Mutex::new(Vec::new()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Vec<ObserverEntry>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Starts an observer for `permission` with a bounded sensitive history.
    ///
    /// # Errors
    ///
    /// Returns [`CancelError::InvalidCapacity`] for zero capacity, or a hierarchy/cancellation
    /// error when the parent cannot accept new observers.
    pub fn subscribe<T: Send + 'static>(
        &self,
        permission: ObservationPermission,
        capacity: usize,
    ) -> Result<SensitiveHistory<T>, CancelError> {
        if capacity == 0 {
            return Err(CancelError::InvalidCapacity);
        }
        // Lock order: registry entries, then the parent's children. Holding the entries lock while
        // creating the scope keeps a concurrent revoke from missing the new observer.
        let mut entries = self.lock();
        let scope = self.parent.child(CancelLevel::Observer)?;
        entries.retain(|entry| {
            entry
                .scope
                .upgrade()
                .is_some_and(|node| !node.token.is_cancelled())
        });
        entries.push(ObserverEntry {
            permission,
            scope: Arc::downgrade(&scope.node),
        });
        drop(entries);
        Ok(SensitiveHistory::new(scope, capacity))
    }

    fn cancel_matching(
        &self,
        reason: CancelReason,
        mut matches: impl FnMut(ObservationPermission) -> bool,
    ) -> usize {
        let selected: Vec<Arc<ScopeNode>> = {
            let mut entries = self.lock();
            let mut selected = Vec::new();
            entries.retain(|entry| match entry.scope.upgrade() {
                Some(node) if matches(entry.permission) => {
                    selected.push(node);
                    false
                }
                Some(node) => !node.token.is_cancelled(),
                None => false,
            });
            selected
        };
        let mut stopped = 0;
        for node in selected {
            if !node.token.is_cancelled() {
                stopped += 1;
            }
            // Cancels the observer and clears its history before returning.
            node.cancel(reason);
        }
        stopped
    }

    /// Revokes `permission`: cancels its observers and clears their histories now.
    ///
    /// This does not consult or wait for any transition. Returns the number of live observers
    /// stopped.
    pub fn revoke(&self, permission: ObservationPermission) -> usize {
        self.cancel_matching(CancelReason::PermissionRevoked, |candidate| {
            candidate == permission
        })
    }

    /// Cancels every observer, clearing all histories. Returns the number of live observers stopped.
    pub fn unsubscribe_all(&self, reason: CancelReason) -> usize {
        self.cancel_matching(reason, |_| true)
    }

    /// Returns the number of live observers for `permission`.
    #[must_use]
    pub fn active(&self, permission: ObservationPermission) -> usize {
        self.lock()
            .iter()
            .filter(|entry| entry.permission == permission)
            .filter_map(|entry| entry.scope.upgrade())
            .filter(|node| node.stale_reason().is_none())
            .count()
    }
}

/// Delivery priority of a lifecycle event, highest first.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum EventPriority {
    /// Stop: always delivered first and never displaced by other events.
    Stop,
    /// Permission revocation.
    Revocation,
    /// Ordered state changes (apply, settings, topology).
    State,
    /// Cosmetic scene events (transitions, animations, pointer reactions).
    Cosmetic,
}

const PRIORITY_COUNT: usize = 4;

const fn priority_index(priority: EventPriority) -> usize {
    match priority {
        EventPriority::Stop => 0,
        EventPriority::Revocation => 1,
        EventPriority::State => 2,
        EventPriority::Cosmetic => 3,
    }
}

/// Why [`PriorityInbox::push`] refused an event; the event is returned to the caller.
#[derive(Debug, Eq, PartialEq)]
pub enum InboxRejection<E> {
    /// A pending Stop outranks cosmetic events.
    StopPending(E),
    /// The class queue is full.
    Full(E),
}

/// A bounded per-priority inbox in which Stop outranks every other event class.
///
/// Stop is coalesced into one slot and never refused. Accepting Stop discards queued cosmetic
/// events and refuses new ones until the Stop is popped. Each other class has its own bounded FIFO,
/// so a cosmetic flood cannot delay Stop, revocation, or state events.
#[derive(Debug)]
pub struct PriorityInbox<E> {
    capacity: usize,
    queues: [VecDeque<E>; PRIORITY_COUNT],
    discarded_cosmetic: u64,
}

impl<E> PriorityInbox<E> {
    /// Creates an inbox with `capacity` slots per nonstop class.
    ///
    /// # Errors
    ///
    /// Returns [`CancelError::InvalidCapacity`] for zero capacity.
    pub fn new(capacity: usize) -> Result<Self, CancelError> {
        if capacity == 0 {
            return Err(CancelError::InvalidCapacity);
        }
        Ok(Self {
            capacity,
            queues: [
                VecDeque::with_capacity(1),
                VecDeque::with_capacity(capacity),
                VecDeque::with_capacity(capacity),
                VecDeque::with_capacity(capacity),
            ],
            discarded_cosmetic: 0,
        })
    }

    /// Queues an event.
    ///
    /// # Errors
    ///
    /// Returns the event when a cosmetic event arrives while Stop is pending, or when its class
    /// queue is full. Stop is never refused; a duplicate Stop is coalesced and dropped.
    pub fn push(&mut self, priority: EventPriority, event: E) -> Result<(), InboxRejection<E>> {
        let stop_pending = !self.queues[0].is_empty();
        match priority {
            EventPriority::Stop => {
                if !stop_pending {
                    self.queues[0].push_back(event);
                }
                let dropped = self.queues[priority_index(EventPriority::Cosmetic)].len();
                self.queues[priority_index(EventPriority::Cosmetic)].clear();
                self.discarded_cosmetic += dropped as u64;
                Ok(())
            }
            EventPriority::Cosmetic if stop_pending => {
                self.discarded_cosmetic += 1;
                Err(InboxRejection::StopPending(event))
            }
            _ => {
                let queue = &mut self.queues[priority_index(priority)];
                if queue.len() == self.capacity {
                    return Err(InboxRejection::Full(event));
                }
                queue.push_back(event);
                Ok(())
            }
        }
    }

    /// Pops the highest-priority event.
    pub fn pop(&mut self) -> Option<(EventPriority, E)> {
        const ORDER: [EventPriority; PRIORITY_COUNT] = [
            EventPriority::Stop,
            EventPriority::Revocation,
            EventPriority::State,
            EventPriority::Cosmetic,
        ];
        ORDER.into_iter().find_map(|priority| {
            self.queues[priority_index(priority)]
                .pop_front()
                .map(|event| (priority, event))
        })
    }

    /// Returns whether a Stop is waiting.
    #[must_use]
    pub fn stop_pending(&self) -> bool {
        !self.queues[0].is_empty()
    }

    /// Returns the number of queued events.
    #[must_use]
    pub fn len(&self) -> usize {
        self.queues.iter().map(VecDeque::len).sum()
    }

    /// Returns whether no events are queued.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns how many cosmetic events Stop has discarded or refused.
    #[must_use]
    pub fn discarded_cosmetic(&self) -> u64 {
        self.discarded_cosmetic
    }
}

/// Default time a registered worker may go without a heartbeat: 2 s.
pub const HUNG_WORKER_HEARTBEAT_TIMEOUT_NS: u64 = 2_000 * NANOS_PER_MILLI;
/// Default time a worker may keep running after its scope is cancelled: 500 ms.
pub const WORKER_CANCEL_GRACE_NS: u64 = 500 * NANOS_PER_MILLI;

/// Supervisor timeouts, in nanoseconds of [`MonoTime`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SupervisorPolicy {
    /// A worker silent for longer than this is terminated.
    pub heartbeat_timeout_ns: u64,
    /// A worker still registered this long after its scope was observed cancelled is terminated.
    pub cancel_grace_ns: u64,
}

impl SupervisorPolicy {
    /// The documented defaults: 2 s heartbeat timeout and 500 ms cancellation grace.
    pub const DEFAULT: Self = Self {
        heartbeat_timeout_ns: HUNG_WORKER_HEARTBEAT_TIMEOUT_NS,
        cancel_grace_ns: WORKER_CANCEL_GRACE_NS,
    };
}

impl Default for SupervisorPolicy {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Identity of a supervised worker.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct WorkerId(u64);

impl WorkerId {
    /// Returns the raw identifier.
    #[must_use]
    pub const fn value(self) -> u64 {
        self.0
    }
}

/// Why the supervisor requires a worker to be terminated.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TerminationCause {
    /// No heartbeat within the heartbeat timeout.
    MissedHeartbeat,
    /// Still running after the cancellation grace elapsed.
    IgnoredCancellation,
    /// Still running when shutdown reached its worker-termination phase.
    Shutdown,
}

/// A worker the host must terminate now. Its scope is already cancelled.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Termination {
    /// The worker to terminate.
    pub worker: WorkerId,
    /// Why termination is required.
    pub cause: TerminationCause,
}

/// Supervisor failures.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SupervisorError {
    /// The worker is not registered (exited or already terminated).
    UnknownWorker,
}

struct WorkerRecord {
    id: WorkerId,
    scope: CancelScope,
    last_heartbeat: MonoTime,
    cancel_observed: Option<MonoTime>,
}

/// Detects hung or cancellation-ignoring workers. Single-owner; the controller polls it.
pub struct Supervisor {
    policy: SupervisorPolicy,
    next_id: u64,
    workers: Vec<WorkerRecord>,
}

impl fmt::Debug for Supervisor {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Supervisor")
            .field("policy", &self.policy)
            .field("active", &self.workers.len())
            .finish_non_exhaustive()
    }
}

impl Supervisor {
    /// Creates a supervisor with `policy`.
    #[must_use]
    pub fn new(policy: SupervisorPolicy) -> Self {
        Self {
            policy,
            next_id: 0,
            workers: Vec::new(),
        }
    }

    /// Returns the policy.
    #[must_use]
    pub fn policy(&self) -> SupervisorPolicy {
        self.policy
    }

    /// Registers a worker running under `scope`.
    pub fn register(&mut self, scope: CancelScope, now: MonoTime) -> WorkerId {
        let id = WorkerId(self.next_id);
        self.next_id = self.next_id.wrapping_add(1);
        self.workers.push(WorkerRecord {
            id,
            scope,
            last_heartbeat: now,
            cancel_observed: None,
        });
        id
    }

    /// Records liveness for `worker`.
    ///
    /// # Errors
    ///
    /// Returns [`SupervisorError::UnknownWorker`] when the worker is not registered.
    pub fn heartbeat(&mut self, worker: WorkerId, now: MonoTime) -> Result<(), SupervisorError> {
        let record = self
            .workers
            .iter_mut()
            .find(|record| record.id == worker)
            .ok_or(SupervisorError::UnknownWorker)?;
        record.last_heartbeat = record.last_heartbeat.max(now);
        Ok(())
    }

    /// Records that `worker` exited on its own. Returns whether it was registered.
    pub fn exited(&mut self, worker: WorkerId) -> bool {
        let before = self.workers.len();
        self.workers.retain(|record| record.id != worker);
        self.workers.len() != before
    }

    /// Returns the number of registered workers.
    #[must_use]
    pub fn active(&self) -> usize {
        self.workers.len()
    }

    /// Returns workers that must be terminated at `now`, cancelling and unregistering them.
    ///
    /// A cancellation is timed from the first poll that observes it, so poll at least as often
    /// as the cancellation grace.
    pub fn poll(&mut self, now: MonoTime) -> Vec<Termination> {
        let policy = self.policy;
        let mut terminations = Vec::new();
        self.workers.retain_mut(|record| {
            let silent = now
                .as_nanos()
                .saturating_sub(record.last_heartbeat.as_nanos());
            let cause = if record.scope.is_cancelled() {
                let observed = *record.cancel_observed.get_or_insert(now);
                (now.as_nanos().saturating_sub(observed.as_nanos()) >= policy.cancel_grace_ns)
                    .then_some(TerminationCause::IgnoredCancellation)
            } else {
                (silent > policy.heartbeat_timeout_ns).then_some(TerminationCause::MissedHeartbeat)
            };
            match cause {
                Some(cause) => {
                    record.scope.cancel(CancelReason::WorkerTimeout);
                    terminations.push(Termination {
                        worker: record.id,
                        cause,
                    });
                    false
                }
                None => true,
            }
        });
        terminations
    }

    /// Cancels and unregisters every remaining worker, returning them for termination.
    pub fn terminate_remaining(&mut self, cause: TerminationCause) -> Vec<Termination> {
        self.workers
            .drain(..)
            .map(|record| {
                record.scope.cancel(CancelReason::WorkerTimeout);
                Termination {
                    worker: record.id,
                    cause,
                }
            })
            .collect()
    }
}

impl Default for Supervisor {
    fn default() -> Self {
        Self::new(SupervisorPolicy::DEFAULT)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hierarchy_rejects_invalid_nesting() {
        let app = CancelScope::application();
        assert_eq!(
            app.child(CancelLevel::Source).unwrap_err(),
            CancelError::InvalidHierarchy {
                parent: CancelLevel::Application,
                child: CancelLevel::Source,
            }
        );
        let assignment = app.child(CancelLevel::Assignment).unwrap();
        let source = assignment.child(CancelLevel::Source).unwrap();
        let job = source.child(CancelLevel::Job(JobKind::Export)).unwrap();
        assert!(job.child(CancelLevel::Job(JobKind::Frame)).is_err());
        assert!(source.child(CancelLevel::Observer).is_err());
    }

    #[test]
    fn first_reason_wins_and_is_inherited() {
        let app = CancelScope::application();
        let assignment = app.child(CancelLevel::Assignment).unwrap();
        let source = assignment.child(CancelLevel::Source).unwrap();
        assignment.cancel(CancelReason::Stop);
        app.cancel(CancelReason::Shutdown);
        assert_eq!(source.cancel_reason(), Some(CancelReason::Stop));
        assert_eq!(app.cancel_reason(), Some(CancelReason::Shutdown));
    }

    #[test]
    fn raw_token_cancel_is_unspecified() {
        let app = CancelScope::application();
        let assignment = app.child(CancelLevel::Assignment).unwrap();
        assignment.token().cancel();
        assert_eq!(
            assignment.commit((), |()| ()),
            CommitOutcome::Discarded(CancelReason::Unspecified)
        );
    }

    #[test]
    fn inbox_rejects_zero_capacity_and_coalesces_stop() {
        assert!(PriorityInbox::<u8>::new(0).is_err());
        let mut inbox = PriorityInbox::new(1).unwrap();
        inbox.push(EventPriority::Stop, 1).unwrap();
        inbox.push(EventPriority::Stop, 2).unwrap();
        assert_eq!(inbox.len(), 1);
        assert_eq!(inbox.pop(), Some((EventPriority::Stop, 1)));
        inbox.push(EventPriority::State, 3).unwrap();
        assert_eq!(
            inbox.push(EventPriority::State, 4),
            Err(InboxRejection::Full(4))
        );
    }
}
