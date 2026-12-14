//! Portable per-feature consent state, revocation and queued-event filtering.
//!
//! Application consent is independent of any OS grant. A feature is effective only when the user
//! requested it, the OS/protocol allows it, the session is unlocked and the host is healthy.
//! Changing any input immediately tears down the affected feed's transient history; no other
//! feature is touched. Nothing here prompts: [`ConsentGate::take_os_prompt`] is the only prompt
//! trigger and is never reached by import, apply or ordinary rendering.

use crate::{
    CapabilityAvailability, CapabilityReason, FeedEvent, HostEvent, HostEventBatch,
    PointerButtonsUpdate, PointerPosition, WindowRectangle,
};

/// Maximum window rectangles retained as transient in-memory history.
pub const MAX_TRANSIENT_WINDOWS: usize = 10;

/// A user-consentable capability. Rendering is deliberately absent: it needs no consent.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum ConsentFeature {
    /// Passive global pointer position.
    PointerPosition,
    /// Passive pointer button state and click effects.
    PointerButtons,
    /// Window rectangles (never titles or contents).
    WindowRectangles,
    /// Coarse window/fullscreen state.
    WindowState,
    /// Analysis of a user-chosen audio file.
    FileAudioAnalysis,
    /// System audio or microphone capture; outside the v1 baseline.
    AudioCapture,
    /// Online catalog downloads.
    OnlineCatalog,
}

impl ConsentFeature {
    /// All consentable features in stable order.
    pub const ALL: [Self; 7] = [
        Self::PointerPosition,
        Self::PointerButtons,
        Self::WindowRectangles,
        Self::WindowState,
        Self::FileAudioAnalysis,
        Self::AudioCapture,
        Self::OnlineCatalog,
    ];

    const fn bit(self) -> u8 {
        1 << (self as u8)
    }

    /// Stable machine-readable key.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::PointerPosition => "pointer-position",
            Self::PointerButtons => "pointer-buttons",
            Self::WindowRectangles => "window-rectangles",
            Self::WindowState => "window-state",
            Self::FileAudioAnalysis => "file-audio-analysis",
            Self::AudioCapture => "audio-capture",
            Self::OnlineCatalog => "online-catalog",
        }
    }

    /// What is observed, for the settings panel.
    #[must_use]
    pub const fn observed_data(self) -> &'static str {
        match self {
            Self::PointerPosition => "Current pointer position",
            Self::PointerButtons => "Passive button state and click position",
            Self::WindowRectangles => "Window bounds only, no titles or contents",
            Self::WindowState => "Coarse window and fullscreen state",
            Self::FileAudioAnalysis => "Samples of the audio file you choose",
            Self::AudioCapture => "Protected system audio or microphone stream",
            Self::OnlineCatalog => "Explicit HTTP downloads from the catalog",
        }
    }

    /// Where the data is processed, for the settings panel.
    #[must_use]
    pub const fn processing(self) -> &'static str {
        match self {
            Self::OnlineCatalog => "Downloaded over the network on request; nothing is uploaded",
            _ => "Processed locally in memory; never stored or sent",
        }
    }

    /// The disable action surfaced beside the indicator.
    #[must_use]
    pub const fn disable_action(self) -> &'static str {
        "Turn this switch off to stop the feed and clear its recent history"
    }

    /// Feeds that are not user-enabled by default beyond the explicit switch (all of them).
    #[must_use]
    pub const fn default_requested(self) -> bool {
        false
    }

    /// Maps a feed event to the consent feature that governs it; `None` means ungated.
    #[must_use]
    pub const fn for_feed(event: &FeedEvent) -> Option<Self> {
        match event {
            FeedEvent::PointerPosition(_) => Some(Self::PointerPosition),
            FeedEvent::PointerButtons(_) => Some(Self::PointerButtons),
            FeedEvent::WindowRectangle(_) => Some(Self::WindowRectangles),
            FeedEvent::WindowState { .. } => Some(Self::WindowState),
            _ => None,
        }
    }
}

/// OS or protocol grant state, reported independently of application consent.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OsGrant {
    /// No OS gate applies (Windows/X11 technical access) or none was established.
    NotRequired,
    /// The OS requires a prompt that has not been resolved.
    PromptRequired,
    /// The OS granted access.
    Granted,
    /// The OS or user denied access.
    Denied,
    /// The OS withdrew a previously granted permission.
    Revoked,
    /// The OS/protocol cannot provide this feed; asking again cannot help.
    Unsupported,
}

/// Why a feature is not effective. Exactly one reason, in precedence order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConsentDisabledReason {
    /// The user has not enabled the feature.
    NotRequested,
    /// The protocol or host cannot provide it; never prompts again.
    Unsupported,
    /// The OS denied it.
    OsDenied,
    /// The OS revoked a prior grant.
    OsRevoked,
    /// The OS prompt is pending or has not yet been shown.
    OsPromptPending,
    /// The session is locked.
    SessionLocked,
    /// The host reported an unhealthy state.
    HostUnhealthy,
}

impl ConsentDisabledReason {
    /// Stable machine-readable code for logs and UI.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::NotRequested => "consent.not-requested",
            Self::Unsupported => "consent.unsupported",
            Self::OsDenied => "consent.os-denied",
            Self::OsRevoked => "consent.os-revoked",
            Self::OsPromptPending => "consent.os-prompt-pending",
            Self::SessionLocked => "consent.session-locked",
            Self::HostUnhealthy => "consent.host-unhealthy",
        }
    }

    /// Capability availability/reason pair to publish for this state.
    #[must_use]
    pub const fn capability(self) -> (CapabilityAvailability, CapabilityReason) {
        match self {
            Self::NotRequested | Self::OsPromptPending => (
                CapabilityAvailability::PermissionRequired,
                CapabilityReason::PermissionRequired,
            ),
            Self::Unsupported => (
                CapabilityAvailability::Unsupported,
                CapabilityReason::UnsupportedByHost,
            ),
            Self::OsDenied => (
                CapabilityAvailability::Denied,
                CapabilityReason::PermissionDenied,
            ),
            Self::OsRevoked => (
                CapabilityAvailability::Denied,
                CapabilityReason::PermissionRevoked,
            ),
            Self::SessionLocked => (
                CapabilityAvailability::TemporarilyUnavailable,
                CapabilityReason::SessionUnavailable,
            ),
            Self::HostUnhealthy => (
                CapabilityAvailability::TemporarilyUnavailable,
                CapabilityReason::TemporaryFailure,
            ),
        }
    }
}

/// Requested/effective status for one feature; the indicator follows `effective`, never `requested`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ConsentStatus {
    /// Feature described.
    pub feature: ConsentFeature,
    /// The user's switch.
    pub requested: bool,
    /// Intersection of request, OS state, session and health.
    pub effective: bool,
    /// Present exactly when `effective` is false.
    pub reason: Option<ConsentDisabledReason>,
    /// OS grant state as last reported.
    pub os: OsGrant,
}

/// Work the caller must perform after a consent input changed.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ConsentTransition {
    /// Features whose feed must be unsubscribed now.
    pub unsubscribe: FeatureSet,
    /// Features whose feed may be subscribed now.
    pub subscribe: FeatureSet,
}

/// Fixed bit set of consent features.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FeatureSet(u8);

impl FeatureSet {
    /// Empty set.
    #[must_use]
    pub const fn empty() -> Self {
        Self(0)
    }

    /// Whether `feature` is present.
    #[must_use]
    pub const fn contains(self, feature: ConsentFeature) -> bool {
        self.0 & feature.bit() != 0
    }

    /// Whether the set is empty.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    const fn insert(&mut self, feature: ConsentFeature) {
        self.0 |= feature.bit();
    }

    /// Iterates members in stable order.
    pub fn iter(self) -> impl Iterator<Item = ConsentFeature> {
        ConsentFeature::ALL
            .into_iter()
            .filter(move |feature| self.contains(*feature))
    }
}

/// Pure consent inputs and their intersection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ConsentState {
    requested: u8,
    os: [OsGrant; ConsentFeature::ALL.len()],
    session_locked: bool,
    host_healthy: bool,
}

impl Default for ConsentState {
    fn default() -> Self {
        Self {
            requested: 0,
            os: [OsGrant::NotRequired; ConsentFeature::ALL.len()],
            session_locked: false,
            host_healthy: true,
        }
    }
}

impl ConsentState {
    /// Everything off; no prompt owed.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether the user switch is on.
    #[must_use]
    pub const fn requested(&self, feature: ConsentFeature) -> bool {
        self.requested & feature.bit() != 0
    }

    /// Status with the single highest-precedence reason when disabled.
    #[must_use]
    pub fn status(&self, feature: ConsentFeature) -> ConsentStatus {
        let os = self.os[feature as usize];
        let requested = self.requested(feature);
        let reason = if !requested {
            Some(ConsentDisabledReason::NotRequested)
        } else {
            match os {
                OsGrant::Unsupported => Some(ConsentDisabledReason::Unsupported),
                OsGrant::Denied => Some(ConsentDisabledReason::OsDenied),
                OsGrant::Revoked => Some(ConsentDisabledReason::OsRevoked),
                OsGrant::PromptRequired => Some(ConsentDisabledReason::OsPromptPending),
                OsGrant::NotRequired | OsGrant::Granted => {
                    if !self.host_healthy {
                        Some(ConsentDisabledReason::HostUnhealthy)
                    } else if self.session_locked && Self::lock_sensitive(feature) {
                        Some(ConsentDisabledReason::SessionLocked)
                    } else {
                        None
                    }
                }
            }
        };
        ConsentStatus {
            feature,
            requested,
            effective: reason.is_none(),
            reason,
            os,
        }
    }

    /// Whether the feed is effective now.
    #[must_use]
    pub fn is_effective(&self, feature: ConsentFeature) -> bool {
        self.status(feature).effective
    }

    const fn lock_sensitive(feature: ConsentFeature) -> bool {
        matches!(
            feature,
            ConsentFeature::PointerPosition
                | ConsentFeature::PointerButtons
                | ConsentFeature::WindowRectangles
                | ConsentFeature::WindowState
                | ConsentFeature::AudioCapture
        )
    }

    /// Every feature that is effective now.
    #[must_use]
    pub fn effective_features(&self) -> FeatureSet {
        self.effective_set()
    }

    fn effective_set(&self) -> FeatureSet {
        let mut set = FeatureSet::empty();
        for feature in ConsentFeature::ALL {
            if self.is_effective(feature) {
                set.insert(feature);
            }
        }
        set
    }

    fn transition_from(&self, before: FeatureSet) -> ConsentTransition {
        let after = self.effective_set();
        let mut transition = ConsentTransition::default();
        for feature in ConsentFeature::ALL {
            match (before.contains(feature), after.contains(feature)) {
                (true, false) => transition.unsubscribe.insert(feature),
                (false, true) => transition.subscribe.insert(feature),
                _ => {}
            }
        }
        transition
    }
}

/// Bounded in-memory history for the pointer and window feeds. Never serialized or logged.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TransientHistory {
    pointer: Option<PointerPosition>,
    buttons: Option<PointerButtonsUpdate>,
    windows: Vec<WindowRectangle>,
    window_states: usize,
}

impl TransientHistory {
    /// Latest pointer position, if the feed is live.
    #[must_use]
    pub const fn pointer(&self) -> Option<PointerPosition> {
        self.pointer
    }

    /// Latest button state, if the feed is live.
    #[must_use]
    pub const fn buttons(&self) -> Option<PointerButtonsUpdate> {
        self.buttons
    }

    /// Retained window rectangles.
    #[must_use]
    pub fn windows(&self) -> &[WindowRectangle] {
        &self.windows
    }

    /// Number of coarse window-state observations seen since the feed went live.
    #[must_use]
    pub const fn window_state_count(&self) -> usize {
        self.window_states
    }

    /// True when nothing is retained.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.pointer.is_none()
            && self.buttons.is_none()
            && self.windows.is_empty()
            && self.window_states == 0
    }

    fn clear(&mut self, feature: ConsentFeature) {
        match feature {
            ConsentFeature::PointerPosition => self.pointer = None,
            ConsentFeature::PointerButtons => self.buttons = None,
            ConsentFeature::WindowRectangles => self.windows.clear(),
            ConsentFeature::WindowState => self.window_states = 0,
            _ => {}
        }
    }

    fn record(&mut self, event: FeedEvent) {
        match event {
            FeedEvent::PointerPosition(value) => self.pointer = Some(value),
            FeedEvent::PointerButtons(value) => self.buttons = Some(value),
            FeedEvent::WindowRectangle(value) => {
                if let Some(slot) = self
                    .windows
                    .iter_mut()
                    .find(|existing| existing.window == value.window)
                {
                    *slot = value;
                } else if self.windows.len() < MAX_TRANSIENT_WINDOWS {
                    self.windows.push(value);
                }
            }
            FeedEvent::WindowState { .. } => {
                self.window_states = self.window_states.saturating_add(1);
            }
            _ => {}
        }
    }
}

/// Outcome of offering one feed event to the gate.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Admission {
    /// The event was recorded (or is not consent-gated and passes through).
    Accepted,
    /// The feed is not effective; the private event was dropped.
    DiscardedDisabled(ConsentFeature),
    /// The event predates the feed's current enable epoch (queued before a revoke/re-enable).
    DiscardedStale(ConsentFeature),
}

/// Counts for one filtered batch; contains no event data.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AdmissionSummary {
    /// Events accepted or passed through.
    pub accepted: usize,
    /// Private events discarded.
    pub discarded: usize,
}

/// Consent state plus the transient history it governs.
#[derive(Clone, Debug, Default)]
pub struct ConsentGate {
    state: ConsentState,
    history: TransientHistory,
    enabled_since_ms: [u64; ConsentFeature::ALL.len()],
    prompted: u8,
}

impl ConsentGate {
    /// All features off; nothing subscribed; no history.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Current pure state.
    #[must_use]
    pub const fn state(&self) -> &ConsentState {
        &self.state
    }

    /// Current transient history.
    #[must_use]
    pub const fn history(&self) -> &TransientHistory {
        &self.history
    }

    /// Status of one feature.
    #[must_use]
    pub fn status(&self, feature: ConsentFeature) -> ConsentStatus {
        self.state.status(feature)
    }

    /// Applies the user's switch. Turning a feature off immediately clears only its history.
    pub fn set_requested(
        &mut self,
        feature: ConsentFeature,
        enabled: bool,
        now_ms: u64,
    ) -> ConsentTransition {
        let before = self.state.effective_set();
        if enabled {
            self.state.requested |= feature.bit();
        } else {
            self.state.requested &= !feature.bit();
        }
        self.finish(before, now_ms)
    }

    /// Records an OS/protocol state change; a revocation never leaves a granted indicator.
    pub fn report_os(
        &mut self,
        feature: ConsentFeature,
        grant: OsGrant,
        now_ms: u64,
    ) -> ConsentTransition {
        let before = self.state.effective_set();
        self.state.os[feature as usize] = grant;
        if grant == OsGrant::Unsupported {
            self.prompted |= feature.bit();
        }
        self.finish(before, now_ms)
    }

    /// Records session lock changes; locked sessions suspend observation feeds.
    pub fn set_session_locked(&mut self, locked: bool, now_ms: u64) -> ConsentTransition {
        let before = self.state.effective_set();
        self.state.session_locked = locked;
        self.finish(before, now_ms)
    }

    /// Records host health; an unhealthy host suspends observation feeds.
    pub fn set_host_healthy(&mut self, healthy: bool, now_ms: u64) -> ConsentTransition {
        let before = self.state.effective_set();
        self.state.host_healthy = healthy;
        self.finish(before, now_ms)
    }

    fn finish(&mut self, before: FeatureSet, now_ms: u64) -> ConsentTransition {
        let transition = self.state.transition_from(before);
        for feature in transition.unsubscribe.iter() {
            self.history.clear(feature);
        }
        for feature in transition.subscribe.iter() {
            self.enabled_since_ms[feature as usize] = now_ms;
        }
        transition
    }

    /// Returns true at most once per feature, and only when the user enabled it while the OS
    /// requires a prompt. Denied, revoked and unsupported states never prompt again.
    pub fn take_os_prompt(&mut self, feature: ConsentFeature) -> bool {
        let status = self.state.status(feature);
        let owed = status.requested
            && status.os == OsGrant::PromptRequired
            && self.prompted & feature.bit() == 0;
        if owed {
            self.prompted |= feature.bit();
        }
        owed
    }

    /// Offers one feed event. Disabled or stale private events are dropped, not retained.
    pub fn admit(&mut self, event: FeedEvent) -> Admission {
        let Some(feature) = ConsentFeature::for_feed(&event) else {
            return Admission::Accepted;
        };
        if !self.state.is_effective(feature) {
            return Admission::DiscardedDisabled(feature);
        }
        if feed_observed_at(&event) < self.enabled_since_ms[feature as usize] {
            return Admission::DiscardedStale(feature);
        }
        self.history.record(event);
        Admission::Accepted
    }

    /// The feed source was replaced by a fresh instance whose clock reads `now_ms` (a new
    /// observer starts at zero). Every effective feature's enable epoch moves to `now_ms` in the
    /// new clock domain. The caller must already have revoked the previous instance, so none of
    /// its queued events can reach [`Self::admit`]. Requested, OS, lock and health state and the
    /// transient history are unchanged.
    pub fn restart_clock(&mut self, now_ms: u64) {
        for feature in self.state.effective_set().iter() {
            self.enabled_since_ms[feature as usize] = now_ms;
        }
    }

    /// Whether an observation of `feature` made at `observed_at_ms` would be admitted now: the
    /// feature is effective and the observation postdates its current enable epoch. Used for
    /// adapter-local observations (for example desktop-click classifications) that are not
    /// shared feed events.
    #[must_use]
    pub fn admits_at(&self, feature: ConsentFeature, observed_at_ms: u64) -> bool {
        self.state.is_effective(feature)
            && observed_at_ms >= self.enabled_since_ms[feature as usize]
    }

    /// Filters a polled batch in place: disabled or stale private feed events are removed and
    /// never recorded; capability, health and surface events pass untouched. The returned batch
    /// is the only one the event loop may read.
    pub fn filter_batch(
        &mut self,
        mut batch: HostEventBatch,
    ) -> (HostEventBatch, AdmissionSummary) {
        let mut summary = AdmissionSummary::default();
        batch.retain(|event| {
            let admitted = match event {
                HostEvent::Feed(feed) => self.admit(*feed) == Admission::Accepted,
                _ => true,
            };
            if admitted {
                summary.accepted += 1;
            } else {
                summary.discarded += 1;
            }
            admitted
        });
        (batch, summary)
    }

    /// Filters a polled batch; capability, health and surface events pass untouched.
    pub fn admit_batch(&mut self, batch: &HostEventBatch) -> AdmissionSummary {
        let mut summary = AdmissionSummary::default();
        for event in batch.iter() {
            let admitted = match event {
                HostEvent::Feed(feed) => self.admit(*feed) == Admission::Accepted,
                _ => true,
            };
            if admitted {
                summary.accepted += 1;
            } else {
                summary.discarded += 1;
            }
        }
        summary
    }
}

const fn feed_observed_at(event: &FeedEvent) -> u64 {
    match event {
        FeedEvent::PointerPosition(value) => value.observed_at_ms,
        FeedEvent::PointerButtons(value) => value.observed_at_ms,
        FeedEvent::WindowRectangle(value) => value.observed_at_ms,
        FeedEvent::WindowState { observed_at_ms, .. } => *observed_at_ms,
        _ => u64::MAX,
    }
}
