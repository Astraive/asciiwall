//! Ephemeral, generation-safe window metadata snapshots and conservative decay.
//!
//! [`WindowTracker`] normalizes metadata that a platform adapter reports about application windows
//! above the wallpaper: session-local handles with object generations, desktop bounds, output
//! membership, minimized/cloaked/fullscreen/workspace state when available, optional z-order, and
//! an observation timestamp with confidence. It never reads application content: there are no
//! title, document-name, process-path, screenshot or OCR fields, and no type here implements
//! serialization, so a snapshot cannot be persisted by accident.
//!
//! # Generations and races
//!
//! Native window identifiers (for example `HWND` values) are reused after a window is destroyed.
//! Adapters therefore report an opaque token paired with an object generation that advances every
//! time the token is observed as a new window (the platform observer's `WindowIdentity`). Every move, state change and remove validates that
//! generation, so a delayed event for a destroyed window cannot update the window that reused its
//! handle. Removed generations leave a bounded tombstone so a late create or snapshot entry cannot
//! resurrect them. A snapshot taken before an already-applied newer event keeps the newer value.
//!
//! # Unknown is not zero
//!
//! Missing geometry stays [`None`]; it is never replaced with a zero-sized or zero-position
//! rectangle. Out-of-range rectangles are rejected as invalid instead of being clamped into a
//! fabricated obstacle. State-only feeds (for example a Wayland toplevel list without global
//! rectangles) may drive the fullscreen signal but never produce obstacles or move effects.
//!
//! # Decay, loss, lock and workspaces
//!
//! Records not re-observed within `stale_after_ns` fade linearly over `stale_fade_ns` and are then
//! expired, so a missing remove event cannot freeze a permanent invisible obstacle. Feed loss
//! clears the capability immediately and fades the remaining influence over the declared
//! `loss_fade_ns`; the animation itself never depends on window metadata. Lock clears the snapshot
//! immediately. A workspace change enters a bounded rebuild during which membership is recomputed
//! and move/lifecycle effects are suppressed, so a desktop switch cannot burst fake motion.

use std::collections::{BTreeMap, VecDeque};

use ascii_core::coordinates::{CoordinateError, DesktopLogicalRect, OutputTransform, SurfaceRect};
use ascii_core::events::MonotonicInstant;
use ascii_core::{Generation, MonitorId};

/// Maximum number of outputs a single window may report membership for.
pub const MAX_WINDOW_OUTPUTS: usize = 16;

/// Adapter-local opaque window token (not an OS handle); it may be reused after destruction.
///
/// Together with [`WindowKey::generation`] it carries the same semantics as the platform
/// observer's `WindowIdentity`: the generation must change whenever the value is reused.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct WindowHandle(u64);

impl WindowHandle {
    /// Wraps an adapter-supplied session-local handle value.
    #[must_use]
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// Returns the raw session-local value.
    #[must_use]
    pub const fn value(self) -> u64 {
        self.0
    }
}

/// A handle plus the object generation that distinguishes reuses of that handle.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct WindowKey {
    handle: WindowHandle,
    generation: Generation,
}

impl WindowKey {
    /// Pairs a handle with the adapter's object generation for it.
    #[must_use]
    pub const fn new(handle: WindowHandle, generation: Generation) -> Self {
        Self { handle, generation }
    }

    /// Returns the session-local handle.
    #[must_use]
    pub const fn handle(self) -> WindowHandle {
        self.handle
    }

    /// Returns the object generation.
    #[must_use]
    pub const fn generation(self) -> Generation {
        self.generation
    }
}

/// Session-local virtual desktop / workspace identifier.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct WorkspaceId(u64);

impl WorkspaceId {
    /// Wraps an adapter-supplied session-local workspace value.
    #[must_use]
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// Returns the raw session-local value.
    #[must_use]
    pub const fn value(self) -> u64 {
        self.0
    }
}

/// Adapter classification used to filter windows that must never become obstacles.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WindowClass {
    /// An ordinary application window.
    Application,
    /// A window owned by this process (wallpaper host, settings UI, tray flyout).
    OwnProcess,
    /// Shell chrome such as the taskbar, desktop icons layer or notification area.
    ShellChrome,
}

/// What the current window feed can supply.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WindowFeedCapability {
    /// No feed: no obstacles, no effects, unknown fullscreen state.
    Unavailable,
    /// Window state and output membership only; geometry effects stay disabled.
    StateOnly,
    /// Window state plus global rectangles.
    Geometry,
}

/// Why a previously active feed stopped.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FeedLossReason {
    /// The user or OS revoked permission for window metadata.
    PermissionDenied,
    /// The adapter or compositor bridge stopped delivering metadata.
    Unavailable,
}

/// How a rectangle was obtained.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GeometryConfidence {
    /// Reported directly by the native API in desktop logical units.
    Native,
    /// Derived or normalized (DPI/border adjustment, compositor estimate).
    Estimated,
}

/// Available window state; `None` means unknown, never `false`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct WindowState {
    /// Minimized / iconic state.
    pub minimized: Option<bool>,
    /// Cloaked (hidden by the compositor, e.g. on another virtual desktop).
    pub cloaked: Option<bool>,
    /// Fullscreen or borderless-fullscreen state.
    pub fullscreen: Option<bool>,
    /// Workspace the window belongs to.
    pub workspace: Option<WorkspaceId>,
}

/// Partial state update; `None` leaves the corresponding field unchanged.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct WindowStatePatch {
    /// New minimized state, when reported.
    pub minimized: Option<bool>,
    /// New cloaked state, when reported.
    pub cloaked: Option<bool>,
    /// New fullscreen state, when reported.
    pub fullscreen: Option<bool>,
    /// New workspace, when reported.
    pub workspace: Option<WorkspaceId>,
}

/// Bounded, duplicate-free set of outputs a window belongs to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OutputMembership(Vec<MonitorId>);

impl OutputMembership {
    /// Creates a membership list; duplicates are removed and more than
    /// [`MAX_WINDOW_OUTPUTS`] distinct outputs is rejected.
    pub fn new(outputs: &[MonitorId]) -> Result<Self, WindowError> {
        let mut unique: Vec<MonitorId> = Vec::with_capacity(outputs.len().min(MAX_WINDOW_OUTPUTS));
        for output in outputs {
            if unique.contains(output) {
                continue;
            }
            if unique.len() == MAX_WINDOW_OUTPUTS {
                return Err(WindowError::CapacityExceeded);
            }
            unique.push(*output);
        }
        Ok(Self(unique))
    }

    /// Returns whether the output is a member.
    #[must_use]
    pub fn contains(&self, output: MonitorId) -> bool {
        self.0.contains(&output)
    }

    /// Returns the member outputs.
    #[must_use]
    pub fn outputs(&self) -> &[MonitorId] {
        &self.0
    }
}

/// Metadata reported for a window at creation or in a snapshot. No content fields exist.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowAttributes {
    /// Filtering class; only [`WindowClass::Application`] windows are tracked.
    pub class: WindowClass,
    /// Desktop logical bounds, or `None` when unknown.
    pub bounds: Option<DesktopLogicalRect>,
    /// How `bounds` was obtained.
    pub confidence: GeometryConfidence,
    /// Available window state.
    pub state: WindowState,
    /// Output membership when the feed reports it independently of bounds.
    pub outputs: Option<OutputMembership>,
    /// Front-to-back order (0 = topmost) when available.
    pub z_order: Option<u32>,
}

impl WindowAttributes {
    /// Creates application attributes with unknown geometry and state.
    #[must_use]
    pub fn unknown() -> Self {
        Self {
            class: WindowClass::Application,
            bounds: None,
            confidence: GeometryConfidence::Estimated,
            state: WindowState::default(),
            outputs: None,
            z_order: None,
        }
    }

    /// Creates application attributes with known bounds and otherwise unknown state.
    #[must_use]
    pub fn with_bounds(bounds: DesktopLogicalRect, confidence: GeometryConfidence) -> Self {
        Self {
            bounds: Some(bounds),
            confidence,
            ..Self::unknown()
        }
    }
}

/// One window in a full snapshot (initial query or periodic repair).
#[derive(Clone, Debug, PartialEq)]
pub struct WindowSnapshotEntry {
    /// Handle and generation.
    pub key: WindowKey,
    /// Reported metadata.
    pub attributes: WindowAttributes,
}

/// Incremental change reported by an adapter.
#[derive(Clone, Debug, PartialEq)]
pub enum WindowEventKind {
    /// A new window (or a new generation of a reused handle) appeared.
    Created(WindowAttributes),
    /// Bounds changed; resize storms simply replace the latest shape.
    Moved {
        /// New desktop logical bounds.
        bounds: DesktopLogicalRect,
        /// How `bounds` was obtained.
        confidence: GeometryConfidence,
        /// Updated output membership, when reported.
        outputs: Option<OutputMembership>,
    },
    /// Minimized/cloaked/fullscreen/workspace state changed.
    StateChanged(WindowStatePatch),
    /// Z-order changed or became unknown.
    ZOrderChanged(Option<u32>),
    /// The window was destroyed.
    Destroyed,
}

/// An adapter event with its receiving-clock timestamp.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowEvent {
    /// Target window.
    pub key: WindowKey,
    /// When the adapter observed the change.
    pub at: MonotonicInstant,
    /// The change.
    pub kind: WindowEventKind,
}

/// Effect trigger produced by a qualified event; consumers decide whether an effect is enabled.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WindowEffect {
    /// A window appeared (`open-close-ripple`).
    Opened(WindowKey),
    /// A window was destroyed (`open-close-ripple`).
    Closed(WindowKey),
    /// A window with known geometry moved (`window-wake`).
    Moved {
        /// Window that moved.
        key: WindowKey,
        /// Previous desktop bounds.
        from: DesktopLogicalRect,
        /// New desktop bounds.
        to: DesktopLogicalRect,
    },
}

/// Distinguishable window-metadata failures.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WindowError {
    /// A configuration bound is zero or inconsistent.
    InvalidConfig,
    /// The feed was revoked by permission; metadata is denied.
    Denied,
    /// No feed is active.
    Unavailable,
    /// The session is locked; metadata is cleared until unlock.
    Locked,
    /// The handle is not tracked (never seen, filtered, expired or cleared).
    UnknownWindow,
    /// The event targets a different object generation than the tracked window.
    StaleGeneration,
    /// The event is older than the window's latest applied observation.
    OutOfOrder,
    /// Timestamps belong to another clock epoch or lie in the future.
    ClockMismatch,
    /// The rectangle is outside configured coordinate or size bounds.
    InvalidGeometry,
    /// The window-count or membership bound would be exceeded.
    CapacityExceeded,
    /// The event-rate bound was exceeded; a repair snapshot is requested.
    RateLimited,
    /// The output transform belongs to an old topology generation.
    StaleTopology,
}

impl From<CoordinateError> for WindowError {
    fn from(error: CoordinateError) -> Self {
        match error {
            CoordinateError::StaleGeneration => Self::StaleTopology,
            _ => Self::InvalidGeometry,
        }
    }
}

/// Bounds and timings for a [`WindowTracker`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowTrackerConfig {
    /// Maximum tracked windows.
    pub max_windows: usize,
    /// Maximum remembered removed generations.
    pub max_tombstones: usize,
    /// Maximum absolute desktop coordinate of any rectangle edge, in logical units.
    pub max_coordinate: f64,
    /// Maximum rectangle width or height, in logical units.
    pub max_extent: f64,
    /// Sustained event rate admitted per second.
    pub max_events_per_second: u32,
    /// Event burst admitted above the sustained rate.
    pub event_burst: u32,
    /// Age after which an unconfirmed record starts to fade.
    pub stale_after_ns: u64,
    /// Fade duration for stale records.
    pub stale_fade_ns: u64,
    /// Declared fade duration after feed loss.
    pub loss_fade_ns: u64,
    /// Low-frequency repair interval, or `None` where the platform cannot re-query.
    pub repair_interval_ns: Option<u64>,
    /// Upper bound on a workspace/unlock rebuild without a repair snapshot.
    pub rebuild_settle_ns: u64,
    /// Minimum spacing of move effects per window.
    pub move_effect_interval_ns: u64,
}

impl Default for WindowTrackerConfig {
    fn default() -> Self {
        Self {
            max_windows: 256,
            max_tombstones: 512,
            max_coordinate: 1_048_576.0,
            max_extent: 65_536.0,
            max_events_per_second: 240,
            event_burst: 480,
            stale_after_ns: 3_000_000_000,
            stale_fade_ns: 1_000_000_000,
            loss_fade_ns: 500_000_000,
            repair_interval_ns: Some(1_000_000_000),
            rebuild_settle_ns: 500_000_000,
            move_effect_interval_ns: 33_000_000,
        }
    }
}

impl WindowTrackerConfig {
    /// Rejects zero bounds and a staleness window shorter than the repair interval.
    pub fn validate(&self) -> Result<(), WindowError> {
        let finite_positive = |value: f64| value.is_finite() && value > 0.0;
        if self.max_windows == 0
            || self.max_tombstones == 0
            || !finite_positive(self.max_coordinate)
            || !finite_positive(self.max_extent)
            || self.max_events_per_second == 0
            || self.event_burst == 0
            || self.stale_after_ns == 0
            || self.stale_fade_ns == 0
            || self.loss_fade_ns == 0
            || self.rebuild_settle_ns == 0
        {
            return Err(WindowError::InvalidConfig);
        }
        if let Some(interval) = self.repair_interval_ns
            && (interval == 0 || interval >= self.stale_after_ns)
        {
            return Err(WindowError::InvalidConfig);
        }
        Ok(())
    }
}

/// Per-output fullscreen signal; unknown is distinct from inactive.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FullscreenSignal {
    /// A tracked, visible window is fullscreen on the output.
    Active,
    /// The feed is active and no tracked window is fullscreen there.
    Inactive,
    /// No feed or lock: the caller's conservative policy decides.
    Unknown,
}

/// A window rectangle clipped to one output, with its current influence weight.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowObstacle {
    /// Window the obstacle belongs to.
    pub key: WindowKey,
    /// Clipped, rotated rectangle in the output's surface pixels.
    pub surface: SurfaceRect,
    /// Influence in `(0, 1]`: freshness decay times feed-loss decay.
    pub weight: f64,
    /// How the source rectangle was obtained.
    pub confidence: GeometryConfidence,
    /// Front-to-back order when available.
    pub z_order: Option<u32>,
}

/// Outcome of applying a full snapshot.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SnapshotReport {
    /// Windows now tracked that were not before.
    pub inserted: usize,
    /// Tracked windows whose metadata the snapshot refreshed.
    pub refreshed: usize,
    /// Tracked windows kept because an event newer than the snapshot already updated them.
    pub kept_newer: usize,
    /// Tracked windows removed because the snapshot no longer lists them.
    pub removed: usize,
    /// Entries ignored because a newer generation or tombstone supersedes them.
    pub stale: usize,
    /// Own-process and shell-chrome entries filtered out.
    pub filtered: usize,
    /// Entries whose bounds were invalid and are recorded as unknown.
    pub invalid_geometry: usize,
    /// Entries dropped by the window-count bound.
    pub over_capacity: usize,
}

/// Running diagnostic counters; contain no identifiers.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct WindowCounters {
    /// Events rejected for a stale generation or tombstone.
    pub stale_generation: u64,
    /// Events rejected as older than the latest observation.
    pub out_of_order: u64,
    /// Events dropped by the rate bound.
    pub rate_limited: u64,
    /// Own-process and shell-chrome creations ignored.
    pub filtered: u64,
    /// Effects suppressed during a workspace/unlock rebuild.
    pub suppressed_effects: u64,
    /// Records removed by staleness or loss decay.
    pub expired: u64,
}

/// A tracked window record. Exposes metadata only; there is no title or content.
#[derive(Clone, Debug, PartialEq)]
pub struct TrackedWindow {
    key: WindowKey,
    bounds: Option<DesktopLogicalRect>,
    confidence: GeometryConfidence,
    state: WindowState,
    outputs: Option<OutputMembership>,
    z_order: Option<u32>,
    observed_at: MonotonicInstant,
    last_move_effect: Option<MonotonicInstant>,
}

impl TrackedWindow {
    /// Returns the handle and generation.
    #[must_use]
    pub const fn key(&self) -> WindowKey {
        self.key
    }

    /// Returns the desktop bounds, or `None` when unknown.
    #[must_use]
    pub const fn bounds(&self) -> Option<DesktopLogicalRect> {
        self.bounds
    }

    /// Returns how the bounds were obtained.
    #[must_use]
    pub const fn confidence(&self) -> GeometryConfidence {
        self.confidence
    }

    /// Returns the available state.
    #[must_use]
    pub const fn state(&self) -> WindowState {
        self.state
    }

    /// Returns reported output membership.
    #[must_use]
    pub const fn outputs(&self) -> Option<&OutputMembership> {
        self.outputs.as_ref()
    }

    /// Returns the z-order when available.
    #[must_use]
    pub const fn z_order(&self) -> Option<u32> {
        self.z_order
    }

    /// Returns when the record was last confirmed.
    #[must_use]
    pub const fn observed_at(&self) -> MonotonicInstant {
        self.observed_at
    }
}

#[derive(Clone, Copy, Debug)]
struct Tombstone {
    generation: Generation,
    removed_at: MonotonicInstant,
}

#[derive(Clone, Copy, Debug)]
struct TokenBucket {
    tokens_milli: u64,
    capacity_milli: u64,
    rate_per_second: u64,
    last: Option<MonotonicInstant>,
}

impl TokenBucket {
    fn new(rate_per_second: u32, burst: u32) -> Self {
        let capacity_milli = u64::from(burst).saturating_mul(1000);
        Self {
            tokens_milli: capacity_milli,
            capacity_milli,
            rate_per_second: u64::from(rate_per_second),
            last: None,
        }
    }

    fn take(&mut self, now: MonotonicInstant) -> bool {
        match self.last.map(|last| now.duration_since(last)) {
            Some(Some(elapsed)) => {
                let refill =
                    u128::from(elapsed) * u128::from(self.rate_per_second) * 1000 / 1_000_000_000;
                let refill = u64::try_from(refill).unwrap_or(u64::MAX);
                self.tokens_milli = self
                    .tokens_milli
                    .saturating_add(refill)
                    .min(self.capacity_milli);
                self.last = Some(now);
            }
            // A new clock epoch restarts the bucket full; an earlier instant refills nothing.
            Some(None) if self.last.is_some_and(|last| last.epoch() != now.epoch()) => {
                self.tokens_milli = self.capacity_milli;
                self.last = Some(now);
            }
            Some(None) => {}
            None => self.last = Some(now),
        }
        if self.tokens_milli >= 1000 {
            self.tokens_milli -= 1000;
            true
        } else {
            false
        }
    }
}

/// Bounded, generation-safe window metadata state for one session.
#[derive(Debug)]
pub struct WindowTracker {
    config: WindowTrackerConfig,
    capability: WindowFeedCapability,
    geometry_before_loss: bool,
    loss: Option<(FeedLossReason, MonotonicInstant)>,
    locked: bool,
    records: BTreeMap<WindowHandle, TrackedWindow>,
    tombstones: BTreeMap<WindowHandle, Tombstone>,
    tombstone_order: VecDeque<(WindowHandle, Generation)>,
    current_workspace: Option<WorkspaceId>,
    rebuild_started: Option<MonotonicInstant>,
    last_snapshot: Option<MonotonicInstant>,
    repair_requested: bool,
    bucket: TokenBucket,
    counters: WindowCounters,
}

impl WindowTracker {
    /// Creates an empty tracker with no active feed.
    pub fn new(config: WindowTrackerConfig) -> Result<Self, WindowError> {
        config.validate()?;
        Ok(Self {
            config,
            capability: WindowFeedCapability::Unavailable,
            geometry_before_loss: false,
            loss: None,
            locked: false,
            records: BTreeMap::new(),
            tombstones: BTreeMap::new(),
            tombstone_order: VecDeque::new(),
            current_workspace: None,
            rebuild_started: None,
            last_snapshot: None,
            repair_requested: true,
            bucket: TokenBucket::new(config.max_events_per_second, config.event_burst),
            counters: WindowCounters::default(),
        })
    }

    /// Returns the configuration.
    #[must_use]
    pub const fn config(&self) -> &WindowTrackerConfig {
        &self.config
    }

    /// Returns the current feed capability.
    #[must_use]
    pub const fn capability(&self) -> WindowFeedCapability {
        self.capability
    }

    /// Returns why the feed was lost, if it was.
    #[must_use]
    pub fn loss_reason(&self) -> Option<FeedLossReason> {
        self.loss.map(|(reason, _)| reason)
    }

    /// Returns whether the session is locked.
    #[must_use]
    pub const fn is_locked(&self) -> bool {
        self.locked
    }

    /// Returns whether a workspace/unlock rebuild is suppressing effects.
    #[must_use]
    pub const fn is_rebuilding(&self) -> bool {
        self.rebuild_started.is_some()
    }

    /// Returns the number of tracked windows.
    #[must_use]
    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// Returns whether no windows are tracked.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// Returns diagnostic counters.
    #[must_use]
    pub const fn counters(&self) -> WindowCounters {
        self.counters
    }

    /// Returns the tracked record for a handle.
    #[must_use]
    pub fn window(&self, handle: WindowHandle) -> Option<&TrackedWindow> {
        self.records.get(&handle)
    }

    /// Returns the active workspace, when known.
    #[must_use]
    pub const fn current_workspace(&self) -> Option<WorkspaceId> {
        self.current_workspace
    }

    /// Activates (or changes) the feed capability. Clears any loss decay; requests a repair.
    pub fn set_capability(&mut self, capability: WindowFeedCapability) {
        if capability == WindowFeedCapability::Unavailable {
            self.records.clear();
            self.loss = None;
            self.geometry_before_loss = false;
        } else {
            self.loss = None;
        }
        self.capability = capability;
        self.repair_requested = true;
    }

    /// Clears the capability immediately and fades remaining influence over `loss_fade_ns`.
    pub fn feed_lost(&mut self, reason: FeedLossReason, now: MonotonicInstant) {
        if self.capability != WindowFeedCapability::Unavailable {
            self.geometry_before_loss = self.capability == WindowFeedCapability::Geometry;
        }
        self.capability = WindowFeedCapability::Unavailable;
        self.loss = Some((reason, now));
        self.rebuild_started = None;
        self.repair_requested = true;
    }

    /// Clears every record immediately; events and snapshots are rejected until [`Self::unlock`].
    pub fn lock(&mut self) {
        self.locked = true;
        self.records.clear();
        self.rebuild_started = None;
        self.repair_requested = true;
    }

    /// Ends the lock and starts a bounded rebuild that waits for a fresh snapshot.
    pub fn unlock(&mut self, now: MonotonicInstant) {
        if self.locked {
            self.locked = false;
            self.rebuild_started = Some(now);
            self.repair_requested = true;
        }
    }

    /// Switches the active workspace: membership is rebuilt before any move effect is produced.
    pub fn workspace_changed(&mut self, workspace: Option<WorkspaceId>, now: MonotonicInstant) {
        self.current_workspace = workspace;
        self.rebuild_started = Some(now);
        self.repair_requested = true;
        for record in self.records.values_mut() {
            record.last_move_effect = None;
        }
    }

    /// Returns whether the adapter should run a low-frequency repair query now.
    #[must_use]
    pub fn needs_repair(&self, now: MonotonicInstant) -> bool {
        if self.locked || self.capability == WindowFeedCapability::Unavailable {
            return false;
        }
        if self.repair_requested {
            return true;
        }
        match (self.config.repair_interval_ns, self.last_snapshot) {
            (Some(interval), Some(last)) => {
                now.duration_since(last).is_none_or(|age| age >= interval)
            }
            (Some(_), None) => true,
            (None, _) => false,
        }
    }

    /// Replaces membership from a full query taken at `captured_at`, tolerating query races.
    ///
    /// Snapshots never produce effects. Entries are expected front-to-back; entries past the
    /// window-count bound are dropped.
    pub fn apply_snapshot(
        &mut self,
        entries: &[WindowSnapshotEntry],
        captured_at: MonotonicInstant,
        now: MonotonicInstant,
    ) -> Result<SnapshotReport, WindowError> {
        self.ensure_active()?;
        if now.duration_since(captured_at).is_none() {
            return Err(WindowError::ClockMismatch);
        }
        let mut report = SnapshotReport::default();
        let mut next: BTreeMap<WindowHandle, TrackedWindow> = BTreeMap::new();
        let mut superseded: Vec<WindowKey> = Vec::new();

        for entry in entries {
            let key = entry.key;
            if entry.attributes.class != WindowClass::Application {
                report.filtered += 1;
                continue;
            }
            if self.tombstoned(key) {
                report.stale += 1;
                continue;
            }
            if let Some(existing) = next.get(&key.handle)
                && existing.key.generation >= key.generation
            {
                report.stale += 1;
                continue;
            }
            if !next.contains_key(&key.handle) && next.len() >= self.config.max_windows {
                report.over_capacity += 1;
                continue;
            }
            match self.records.get(&key.handle) {
                Some(current) if current.key.generation > key.generation => {
                    report.stale += 1;
                    continue;
                }
                Some(current)
                    if current.key.generation == key.generation
                        && current
                            .observed_at
                            .duration_since(captured_at)
                            .is_some_and(|d| d > 0) =>
                {
                    report.kept_newer += 1;
                    next.insert(key.handle, current.clone());
                    continue;
                }
                Some(current) if current.key.generation < key.generation => {
                    superseded.push(current.key);
                }
                _ => {}
            }
            let (bounds, invalid) = self.checked_bounds(entry.attributes.bounds);
            if invalid {
                report.invalid_geometry += 1;
            }
            let previous = self
                .records
                .get(&key.handle)
                .filter(|current| current.key == key);
            if previous.is_some() {
                report.refreshed += 1;
            } else {
                report.inserted += 1;
            }
            next.insert(
                key.handle,
                TrackedWindow {
                    key,
                    bounds,
                    confidence: entry.attributes.confidence,
                    state: entry.attributes.state,
                    outputs: entry.attributes.outputs.clone(),
                    z_order: entry.attributes.z_order,
                    observed_at: captured_at,
                    last_move_effect: previous.and_then(|current| current.last_move_effect),
                },
            );
        }

        // Keep windows created or updated after the query; drop the rest as removed.
        for (handle, record) in &self.records {
            if next.contains_key(handle) {
                continue;
            }
            let newer = record
                .observed_at
                .duration_since(captured_at)
                .is_some_and(|d| d > 0);
            if newer && next.len() < self.config.max_windows {
                report.kept_newer += 1;
                next.insert(*handle, record.clone());
            } else {
                report.removed += 1;
                superseded.push(record.key);
            }
        }
        for key in superseded {
            if next.get(&key.handle).is_none_or(|record| record.key != key) {
                self.remember_removed(key, now);
            }
        }
        self.records = next;
        self.last_snapshot = Some(now);
        self.repair_requested = false;
        self.rebuild_started = None;
        Ok(report)
    }

    /// Applies one incremental event, validating its generation and the rate bound.
    pub fn apply_event(
        &mut self,
        event: &WindowEvent,
        now: MonotonicInstant,
    ) -> Result<Option<WindowEffect>, WindowError> {
        self.ensure_active()?;
        if now.duration_since(event.at).is_none() {
            return Err(WindowError::ClockMismatch);
        }
        self.settle_rebuild(now);
        if !self.bucket.take(now) {
            self.counters.rate_limited += 1;
            self.repair_requested = true;
            return Err(WindowError::RateLimited);
        }
        let key = event.key;
        match &event.kind {
            WindowEventKind::Created(attributes) => {
                self.apply_created(key, attributes, event.at, now)
            }
            WindowEventKind::Destroyed => {
                self.validated(key, event.at)?;
                self.records.remove(&key.handle);
                self.remember_removed(key, now);
                Ok(self.lifecycle_effect(WindowEffect::Closed(key)))
            }
            WindowEventKind::Moved {
                bounds,
                confidence,
                outputs,
            } => {
                self.validated(key, event.at)?;
                if !self.bounds_in_range(*bounds) {
                    return Err(WindowError::InvalidGeometry);
                }
                let geometry = self.capability == WindowFeedCapability::Geometry;
                let rebuilding = self.rebuild_started.is_some();
                let interval = self.config.move_effect_interval_ns;
                let workspace = self.current_workspace;
                let record = self
                    .records
                    .get_mut(&key.handle)
                    .ok_or(WindowError::UnknownWindow)?;
                let from = record.bounds;
                record.bounds = Some(*bounds);
                record.confidence = *confidence;
                if let Some(outputs) = outputs {
                    record.outputs = Some(outputs.clone());
                }
                record.observed_at = event.at;
                let Some(from) = from else {
                    return Ok(None);
                };
                if from == *bounds || !geometry || !visible(record, workspace) {
                    return Ok(None);
                }
                if rebuilding {
                    self.counters.suppressed_effects += 1;
                    return Ok(None);
                }
                let spaced = record
                    .last_move_effect
                    .is_none_or(|last| event.at.duration_since(last).is_none_or(|d| d >= interval));
                if !spaced {
                    return Ok(None);
                }
                record.last_move_effect = Some(event.at);
                Ok(Some(WindowEffect::Moved {
                    key,
                    from,
                    to: *bounds,
                }))
            }
            WindowEventKind::StateChanged(patch) => {
                self.validated(key, event.at)?;
                let record = self
                    .records
                    .get_mut(&key.handle)
                    .ok_or(WindowError::UnknownWindow)?;
                if let Some(value) = patch.minimized {
                    record.state.minimized = Some(value);
                }
                if let Some(value) = patch.cloaked {
                    record.state.cloaked = Some(value);
                }
                if let Some(value) = patch.fullscreen {
                    record.state.fullscreen = Some(value);
                }
                if let Some(value) = patch.workspace {
                    record.state.workspace = Some(value);
                }
                record.observed_at = event.at;
                Ok(None)
            }
            WindowEventKind::ZOrderChanged(z_order) => {
                self.validated(key, event.at)?;
                let record = self
                    .records
                    .get_mut(&key.handle)
                    .ok_or(WindowError::UnknownWindow)?;
                record.z_order = *z_order;
                record.observed_at = event.at;
                Ok(None)
            }
        }
    }

    /// Removes fully decayed records and ends an overdue rebuild. Returns the number removed.
    pub fn expire(&mut self, now: MonotonicInstant) -> usize {
        self.settle_rebuild(now);
        let before = self.records.len();
        let mut expired = Vec::new();
        for record in self.records.values() {
            if self.weight(record, now) <= 0.0 {
                expired.push(record.key);
            }
        }
        for key in expired {
            self.records.remove(&key.handle);
            self.remember_removed(key, now);
        }
        let removed = before - self.records.len();
        self.counters.expired += removed as u64;
        removed
    }

    /// Returns the current influence of a tracked window in `[0, 1]`.
    #[must_use]
    pub fn influence(&self, handle: WindowHandle, now: MonotonicInstant) -> f64 {
        self.records
            .get(&handle)
            .map_or(0.0, |record| self.weight(record, now))
    }

    /// Returns visible window rectangles clipped to one output, in its surface pixels.
    ///
    /// Empty unless the feed supplies geometry (or is decaying after geometry loss). Windows with
    /// unknown bounds, known minimized/cloaked state, another known workspace or zero weight are
    /// skipped; unknown geometry is never reported as a rectangle.
    pub fn obstacles(
        &self,
        output: &OutputTransform,
        current_generation: Generation,
        now: MonotonicInstant,
    ) -> Result<Vec<WindowObstacle>, WindowError> {
        if !output.generation().is_current(current_generation) {
            return Err(WindowError::StaleTopology);
        }
        if self.locked || !self.geometry_enabled() {
            return Ok(Vec::new());
        }
        let mut obstacles = Vec::new();
        for record in self.records.values() {
            let Some(bounds) = record.bounds else {
                continue;
            };
            if !visible(record, self.current_workspace) {
                continue;
            }
            let weight = self.weight(record, now);
            if weight <= 0.0 {
                continue;
            }
            if let Some(surface) =
                output.clip_desktop_rect_to_surface(current_generation, bounds)?
            {
                obstacles.push(WindowObstacle {
                    key: record.key,
                    surface,
                    weight,
                    confidence: record.confidence,
                    z_order: record.z_order,
                });
            }
        }
        Ok(obstacles)
    }

    /// Returns the fullscreen signal for one output; works for state-only feeds.
    ///
    /// Membership uses reported outputs first and, when geometry is available, bounds overlap.
    pub fn fullscreen(
        &self,
        output: &OutputTransform,
        current_generation: Generation,
        now: MonotonicInstant,
    ) -> Result<FullscreenSignal, WindowError> {
        if !output.generation().is_current(current_generation) {
            return Err(WindowError::StaleTopology);
        }
        if self.locked || self.capability == WindowFeedCapability::Unavailable {
            return Ok(FullscreenSignal::Unknown);
        }
        let geometry = self.capability == WindowFeedCapability::Geometry;
        for record in self.records.values() {
            if record.state.fullscreen != Some(true)
                || !visible(record, self.current_workspace)
                || self.weight(record, now) <= 0.0
            {
                continue;
            }
            let member = match (&record.outputs, record.bounds) {
                (Some(outputs), _) => outputs.contains(output.monitor_id()),
                (None, Some(bounds)) if geometry => output
                    .clip_desktop_rect_to_surface(current_generation, bounds)?
                    .is_some(),
                _ => false,
            };
            if member {
                return Ok(FullscreenSignal::Active);
            }
        }
        Ok(FullscreenSignal::Inactive)
    }

    fn apply_created(
        &mut self,
        key: WindowKey,
        attributes: &WindowAttributes,
        at: MonotonicInstant,
        now: MonotonicInstant,
    ) -> Result<Option<WindowEffect>, WindowError> {
        if attributes.class != WindowClass::Application {
            self.counters.filtered += 1;
            return Ok(None);
        }
        if self.tombstoned(key) {
            self.counters.stale_generation += 1;
            return Err(WindowError::StaleGeneration);
        }
        let replaced = match self.records.get(&key.handle) {
            Some(current) if current.key.generation >= key.generation => {
                self.counters.stale_generation += 1;
                return Err(WindowError::StaleGeneration);
            }
            Some(current) => Some(current.key),
            None => None,
        };
        if replaced.is_none() && self.records.len() >= self.config.max_windows {
            self.repair_requested = true;
            return Err(WindowError::CapacityExceeded);
        }
        if let Some(old) = replaced {
            self.records.remove(&old.handle);
            self.remember_removed(old, now);
        }
        let (bounds, _) = self.checked_bounds(attributes.bounds);
        self.records.insert(
            key.handle,
            TrackedWindow {
                key,
                bounds,
                confidence: attributes.confidence,
                state: attributes.state,
                outputs: attributes.outputs.clone(),
                z_order: attributes.z_order,
                observed_at: at,
                last_move_effect: None,
            },
        );
        Ok(self.lifecycle_effect(WindowEffect::Opened(key)))
    }

    fn ensure_active(&self) -> Result<(), WindowError> {
        if self.locked {
            return Err(WindowError::Locked);
        }
        match (self.capability, self.loss) {
            (WindowFeedCapability::Unavailable, Some((FeedLossReason::PermissionDenied, _))) => {
                Err(WindowError::Denied)
            }
            (WindowFeedCapability::Unavailable, _) => Err(WindowError::Unavailable),
            _ => Ok(()),
        }
    }

    fn validated(&mut self, key: WindowKey, at: MonotonicInstant) -> Result<(), WindowError> {
        let Some(record) = self.records.get(&key.handle) else {
            if self.tombstoned(key) {
                self.counters.stale_generation += 1;
                return Err(WindowError::StaleGeneration);
            }
            return Err(WindowError::UnknownWindow);
        };
        if record.key.generation != key.generation {
            self.counters.stale_generation += 1;
            return Err(WindowError::StaleGeneration);
        }
        if at.duration_since(record.observed_at).is_none() {
            self.counters.out_of_order += 1;
            return Err(WindowError::OutOfOrder);
        }
        Ok(())
    }

    fn lifecycle_effect(&mut self, effect: WindowEffect) -> Option<WindowEffect> {
        if self.rebuild_started.is_some() {
            self.counters.suppressed_effects += 1;
            None
        } else {
            Some(effect)
        }
    }

    fn settle_rebuild(&mut self, now: MonotonicInstant) {
        if let Some(started) = self.rebuild_started
            && now
                .duration_since(started)
                .is_none_or(|elapsed| elapsed >= self.config.rebuild_settle_ns)
        {
            self.rebuild_started = None;
        }
    }

    fn tombstoned(&self, key: WindowKey) -> bool {
        self.tombstones
            .get(&key.handle)
            .is_some_and(|tombstone| tombstone.generation >= key.generation)
    }

    fn remember_removed(&mut self, key: WindowKey, now: MonotonicInstant) {
        let entry = self.tombstones.entry(key.handle).or_insert(Tombstone {
            generation: key.generation,
            removed_at: now,
        });
        if entry.generation <= key.generation {
            entry.generation = key.generation;
            entry.removed_at = now;
        }
        self.tombstone_order.push_back((key.handle, key.generation));
        while self.tombstone_order.len() > self.config.max_tombstones {
            if let Some((handle, generation)) = self.tombstone_order.pop_front()
                && self
                    .tombstones
                    .get(&handle)
                    .is_some_and(|tombstone| tombstone.generation == generation)
                && !self
                    .tombstone_order
                    .iter()
                    .any(|(queued, _)| *queued == handle)
            {
                self.tombstones.remove(&handle);
            }
        }
    }

    fn checked_bounds(
        &self,
        bounds: Option<DesktopLogicalRect>,
    ) -> (Option<DesktopLogicalRect>, bool) {
        match bounds {
            Some(rect) if self.bounds_in_range(rect) => (Some(rect), false),
            Some(_) => (None, true),
            None => (None, false),
        }
    }

    fn bounds_in_range(&self, rect: DesktopLogicalRect) -> bool {
        let limit = self.config.max_coordinate;
        let right = rect.left() + rect.width();
        let bottom = rect.top() + rect.height();
        rect.width() <= self.config.max_extent
            && rect.height() <= self.config.max_extent
            && rect.left().abs() <= limit
            && rect.top().abs() <= limit
            && right.abs() <= limit
            && bottom.abs() <= limit
    }

    fn geometry_enabled(&self) -> bool {
        match self.capability {
            WindowFeedCapability::Geometry => true,
            WindowFeedCapability::StateOnly => false,
            WindowFeedCapability::Unavailable => self.loss.is_some() && self.geometry_before_loss,
        }
    }

    fn weight(&self, record: &TrackedWindow, now: MonotonicInstant) -> f64 {
        let freshness = fade(
            now.duration_since(record.observed_at),
            self.config.stale_after_ns,
            self.config.stale_fade_ns,
        );
        let loss = match self.loss {
            Some((_, at)) if self.capability == WindowFeedCapability::Unavailable => {
                fade(now.duration_since(at), 0, self.config.loss_fade_ns)
            }
            _ => 1.0,
        };
        freshness * loss
    }
}

/// Full weight through `hold_ns`, then a linear fade to zero over `fade_ns`.
/// An age from another epoch (or a future observation) counts as fully expired.
fn fade(age: Option<u64>, hold_ns: u64, fade_ns: u64) -> f64 {
    let Some(age) = age else {
        return 0.0;
    };
    if age <= hold_ns {
        return 1.0;
    }
    let into_fade = age - hold_ns;
    if into_fade >= fade_ns {
        0.0
    } else {
        1.0 - (into_fade as f64 / fade_ns as f64)
    }
}

fn visible(record: &TrackedWindow, workspace: Option<WorkspaceId>) -> bool {
    if record.state.minimized == Some(true) || record.state.cloaked == Some(true) {
        return false;
    }
    match (workspace, record.state.workspace) {
        (Some(current), Some(member)) => current == member,
        _ => true,
    }
}
